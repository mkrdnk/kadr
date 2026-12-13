use std::{net::SocketAddr, time::Duration};

use futures_util::{SinkExt, StreamExt};
use reqwest::{Client, Response, StatusCode, header};
use serde_json::{Value, json};
use tokio::{
    net::TcpStream,
    runtime::Handle,
    sync::mpsc,
    time::{self, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error as WebSocketError, Message, client::IntoClientRequest},
};

use super::{
    Action, Command, Direction, Playback, QueuedCommand, RemoteServer, RemoteStatus, Snapshot,
    TextInput, Track, WebAssets,
    protocol::{MAX_COMMAND_BYTES, MAX_STATE_BYTES, ProtocolError},
};

const ASSETS: WebAssets = WebAssets {
    index_html: b"index test",
    remote_css: b"css test",
    remote_js: b"js test",
    manifest: b"manifest test",
    icon_svg: b"svg test",
    apple_touch_icon: b"png test",
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Fixture {
    server: RemoteServer,
    commands: mpsc::Receiver<QueuedCommand>,
    http: Client,
}

impl Fixture {
    fn new() -> Self {
        let (server, commands) = start(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
        Self {
            server,
            commands,
            http: Client::builder()
                .http1_only()
                .no_proxy()
                .pool_max_idle_per_host(0)
                .timeout(Duration::from_secs(3))
                .build()
                .unwrap(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.server.base_url())
    }

    async fn pair(&self, body: Value) -> Response {
        self.http
            .post(self.url("/api/pair"))
            .header(header::ORIGIN, self.server.base_url())
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn pair_device(&self, name: &str) -> String {
        let pairing = self.server.renew_pairing().unwrap();
        let token = pairing.url.split_once("#pair=").unwrap().1;
        accepted_cookie(
            self.pair(json!({"version":1,"token":token,"name":name}))
                .await,
        )
        .await
    }

    async fn session(&self, cookie: &str) -> StatusCode {
        self.http
            .get(self.url("/api/session"))
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap()
            .status()
    }

    async fn socket(&self, cookie: &str) -> Socket {
        self.try_socket(Some(self.server.base_url()), Some(cookie), None)
            .await
            .unwrap()
    }

    async fn try_socket(
        &self,
        origin: Option<&str>,
        cookie: Option<&str>,
        host: Option<&str>,
    ) -> Result<Socket, WebSocketError> {
        let url = self.url("/ws").replacen("http://", "ws://", 1);
        let mut request = url.into_client_request().unwrap();
        for (name, value) in [
            (header::ORIGIN, origin),
            (header::COOKIE, cookie),
            (header::HOST, host),
        ] {
            if let Some(value) = value {
                request.headers_mut().insert(name, value.parse().unwrap());
            }
        }
        let (socket, _) = timeout(Duration::from_secs(3), connect_async(request))
            .await
            .unwrap()?;
        Ok(socket)
    }

    async fn queued(&mut self) -> QueuedCommand {
        timeout(Duration::from_secs(3), self.commands.recv())
            .await
            .unwrap()
            .unwrap()
    }
}

fn start(addr: SocketAddr) -> std::io::Result<(RemoteServer, mpsc::Receiver<QueuedCommand>)> {
    RemoteServer::start(&Handle::current(), addr, ASSETS, snapshot("library"))
}

fn snapshot(screen: &str) -> Snapshot {
    Snapshot {
        screen: screen.into(),
        screen_label: "Библиотека".into(),
        active_title: Some("A movie".into()),
        actions: vec![Action::Navigate, Action::SelectSubtitleTrack],
        text_input: Some(TextInput {
            id: "catalog-search".into(),
            label: "Search".into(),
            text: "Матрица".into(),
        }),
        playback: Some(Playback {
            title: "A movie".into(),
            episode: None,
            position: Some(50.5),
            duration: None,
            seekable: false,
            paused: false,
            muted: true,
            buffering: false,
            volume: 70,
            fullscreen: true,
            audio_tracks: vec![Track {
                id: "audio:10000000000000002".into(),
                label: "Russian".into(),
                selected: true,
            }],
            subtitle_tracks: vec![],
        }),
    }
}

async fn accepted_cookie(response: Response) -> String {
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(cookie.contains("; HttpOnly; SameSite=Strict; Max-Age=43200"));
    assert!(cookie.contains("; Path=/"));
    let credential = cookie.split_once(';').unwrap().0.to_owned();
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"version":1,"type":"paired"})
    );
    credential
}

async fn receive_json(socket: &mut Socket) -> Value {
    timeout(Duration::from_secs(3), async {
        loop {
            match socket.next().await.unwrap().unwrap() {
                Message::Text(text) => return serde_json::from_str(text.as_str()).unwrap(),
                Message::Ping(_) => socket.flush().await.unwrap(),
                _ => panic!("unexpected websocket message"),
            }
        }
    })
    .await
    .unwrap()
}

async fn send_command(socket: &mut Socket, text: &str) {
    socket.send(Message::Text(text.into())).await.unwrap();
}

async fn expect_socket_closed(socket: &mut Socket) {
    timeout(Duration::from_secs(3), async {
        loop {
            match socket.next().await {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                Some(Ok(_)) => {}
            }
        }
    })
    .await
    .unwrap();
}

async fn advance_clock(duration: Duration) {
    time::pause();
    time::advance(duration).await;
    time::resume();
}

#[test]
fn command_parser_requires_versions_types_and_bounded_fields() {
    assert_eq!(
        Command::parse(r#"{"version":1,"type":"navigate","direction":"up"}"#),
        Ok(Command::Navigate {
            direction: Direction::Up
        }),
    );
    assert_eq!(
        Command::parse(r#"{"version":1,"type":"select_subtitle_track","id":null}"#),
        Ok(Command::SelectSubtitleTrack { id: None }),
    );
    assert_eq!(
        Command::parse(r#"{"version":1,"type":"select_audio_track","id":"18014398509481984"}"#),
        Ok(Command::SelectAudioTrack {
            id: "18014398509481984".to_owned()
        }),
    );
    assert_eq!(
        Command::parse(r#"{"version":1,"type":"seek_relative","seconds":-15}"#),
        Ok(Command::SeekRelative { seconds: -15 }),
    );
    assert_eq!(
        Command::parse(
            r#"{"version":1,"type":"input_text","text":"Матрица","input_id":"catalog-search"}"#
        ),
        Ok(Command::InputText {
            text: "Матрица".to_owned(),
            input_id: Some("catalog-search".to_owned()),
        }),
    );
    assert_eq!(
        Command::parse(r#"{"version":1,"type":"submit_text"}"#),
        Ok(Command::SubmitText { input_id: None }),
    );
    assert_eq!(
        Command::parse(r#"{"version":2,"type":"select"}"#),
        Err(ProtocolError::UnsupportedVersion),
    );
    for malformed in [
        "",
        r#"[]"#,
        r#"{"type":"select"}"#,
        r#"{"version":1,"version":2,"type":"select"}"#,
        r#"{"version":1,"type":"select","type":"home"}"#,
        r#"{"version":1,"type":"select","extra":0}"#,
        r#"{"version":1,"type":"navigate","direction":"north"}"#,
        r#"{"version":1,"type":"navigate","direction":"up","extra":0}"#,
        r#"{"version":1,"type":"seek_to","seconds":-1}"#,
        r#"{"version":1,"type":"set_volume","volume":101}"#,
        r#"{"version":1,"type":"set_volume","volume":1.5}"#,
        r#"{"version":1,"type":"input_text","text":"line\nnext"}"#,
        r#"{"version":1,"type":"input_text","text":"zero\u0000"}"#,
        r#"{"version":1,"type":"input_text","text":"line\u2028next"}"#,
        r#"{"version":1,"type":"submit_text","input_id":null}"#,
        r#"{"version":1,"type":"submit_text","input_id":"with space"}"#,
        r#"{"version":1,"type":"select_subtitle_track"}"#,
        r#"{"version":1,"type":"select_subtitle_track","id":0}"#,
        r#"{"version":1,"type":"heartbeat"}"#,
    ] {
        assert_eq!(
            Command::parse(malformed),
            Err(ProtocolError::Invalid),
            "{malformed}"
        );
    }
    assert_eq!(
        Command::parse(
            &json!({"version":1,"type":"input_text","text":"x".repeat(2049)}).to_string()
        ),
        Err(ProtocolError::Invalid),
    );
    assert_eq!(
        Command::parse(&" ".repeat(MAX_COMMAND_BYTES + 1)),
        Err(ProtocolError::Oversize),
    );
}

#[tokio::test]
async fn http_serves_only_exact_host_and_uses_security_headers() {
    let fixture = Fixture::new();
    for (path, content_type, body) in [
        ("/", "text/html; charset=utf-8", ASSETS.index_html),
        ("/remote.css", "text/css; charset=utf-8", ASSETS.remote_css),
        (
            "/remote.js",
            "text/javascript; charset=utf-8",
            ASSETS.remote_js,
        ),
        (
            "/manifest.webmanifest",
            "application/manifest+json",
            ASSETS.manifest,
        ),
        ("/icon.svg", "image/svg+xml", ASSETS.icon_svg),
        (
            "/apple-touch-icon.png",
            "image/png",
            ASSETS.apple_touch_icon,
        ),
    ] {
        let response = fixture.http.get(fixture.url(path)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers[header::CONTENT_TYPE], content_type);
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        assert!(
            headers[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'")
        );
        assert!(!headers.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
        assert_eq!(response.bytes().await.unwrap().as_ref(), body);
    }
    for host in ["localhost", "127.0.0.1", "127.0.0.1:0", "evil.example"] {
        let response = fixture
            .http
            .get(fixture.url("/"))
            .header(header::HOST, host)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    let response = fixture
        .http
        .request(reqwest::Method::OPTIONS, fixture.url("/api/pair"))
        .header(header::ORIGIN, "http://evil.example")
        .header("access-control-request-method", "POST")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert!(
        !response
            .headers()
            .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
    );
}

#[tokio::test]
async fn pair_and_session_enforce_origin_and_cookie_authentication() {
    let fixture = Fixture::new();
    assert_eq!(fixture.session("").await, StatusCode::UNAUTHORIZED);
    for origin in [None, Some("null"), Some("http://evil.example")] {
        let mut request = fixture.http.post(fixture.url("/api/pair")).json(&json!({}));
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        assert_eq!(
            request.send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    let cookie = fixture.pair_device("Phone").await;
    assert_eq!(fixture.session(&cookie).await, StatusCode::NO_CONTENT);
    for (name, value) in [
        (header::ORIGIN, "http://evil.example"),
        (header::REFERER, "http://evil.example/"),
        (
            header::HeaderName::from_static("sec-fetch-site"),
            "cross-site",
        ),
    ] {
        let response = fixture
            .http
            .get(fixture.url("/api/session"))
            .header(name, value)
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let duplicated = format!("{cookie}; {cookie}");
    assert_eq!(fixture.session(&duplicated).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn pair_rejects_bad_json_wrong_version_and_oversize() {
    let fixture = Fixture::new();
    let version = fixture
        .pair(json!({"version":2,"pin":"000000","name":"Phone"}))
        .await;
    assert_eq!(version.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        version.json::<Value>().await.unwrap()["code"],
        "unsupported_version"
    );
    let cases = [
        ("application/json", "{".to_owned(), StatusCode::BAD_REQUEST),
        (
            "application/json",
            " ".repeat(1025),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
        (
            "text/plain",
            "{}".to_owned(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
    ];
    for (kind, body, status) in cases {
        let response = fixture
            .http
            .post(fixture.url("/api/pair"))
            .header(header::CONTENT_TYPE, kind)
            .header(header::ORIGIN, fixture.server.base_url())
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(
            response.json::<Value>().await.unwrap()["code"],
            "invalid_request"
        );
    }
    assert!(fixture.server.devices().is_empty());
}

#[tokio::test]
async fn qr_grant_is_rotatable_single_use_and_expiring() {
    let fixture = Fixture::new();
    let mut changes = fixture.server.subscribe_details();
    let old = fixture.server.pairing().unwrap();
    let active = fixture.server.renew_pairing().unwrap();
    assert!(changes.has_changed().unwrap());
    assert_eq!(active.qr.modules.len(), active.qr.size * active.qr.size);
    assert!(active.qr.modules.contains(&true));
    assert_ne!(old.qr.modules, active.qr.modules);
    assert!(active.url.starts_with(&fixture.url("/#pair=")));

    let pair_body = |url: &str| {
        let (_, token) = url.split_once("#pair=").unwrap();
        json!({"version":1,"token":token,"name":"  My phone  "})
    };
    assert_eq!(
        fixture.pair(pair_body(&old.url)).await.status(),
        StatusCode::UNAUTHORIZED
    );

    changes.borrow_and_update();
    let cookie = accepted_cookie(fixture.pair(pair_body(&active.url)).await).await;
    assert!(changes.has_changed().unwrap());
    assert_eq!(fixture.server.devices()[0].name, "My phone");
    assert_eq!(fixture.session(&cookie).await, StatusCode::NO_CONTENT);
    assert!(fixture.server.pairing().is_none());
    assert_eq!(
        fixture.pair(pair_body(&active.url)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        fixture
            .pair(json!({"version":1,"pin":active.pin,"name":"Other"}))
            .await
            .status(),
        StatusCode::UNAUTHORIZED,
    );

    let expiring = fixture.server.renew_pairing().unwrap();
    advance_clock(Duration::from_secs(301)).await;
    assert!(fixture.server.pairing().is_none());
    assert_eq!(
        fixture.pair(pair_body(&expiring.url)).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn pin_throttle_rejects_even_the_correct_pin_until_the_window_resets() {
    let fixture = Fixture::new();
    let pin = fixture.server.pairing().unwrap().pin;
    let wrong = if pin == "000000" { "000001" } else { "000000" };
    for _ in 0..4 {
        let response = fixture
            .pair(json!({"version":1,"pin":wrong,"name":"Phone"}))
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let body = json!({"version":1,"pin":pin,"name":"Phone"});
    let response = fixture.pair(body.clone()).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        response.json::<Value>().await.unwrap()["code"],
        "rate_limited"
    );
    advance_clock(Duration::from_secs(61)).await;
    let cookie = accepted_cookie(fixture.pair(body).await).await;
    assert_eq!(fixture.session(&cookie).await, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn websocket_authenticates_and_relays_only_valid_commands_and_latest_state() {
    let mut fixture = Fixture::new();
    let cookie = fixture.pair_device("Phone").await;
    for (origin, credential, host, status) in [
        (None, Some(cookie.as_str()), None, StatusCode::FORBIDDEN),
        (
            Some("http://evil.example"),
            Some(cookie.as_str()),
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            Some(fixture.server.base_url()),
            Some(cookie.as_str()),
            Some("localhost"),
            StatusCode::FORBIDDEN,
        ),
        (
            Some(fixture.server.base_url()),
            None,
            None,
            StatusCode::UNAUTHORIZED,
        ),
    ] {
        let Err(WebSocketError::Http(response)) =
            fixture.try_socket(origin, credential, host).await
        else {
            panic!("expected websocket handshake rejection");
        };
        assert_eq!(response.status(), status);
    }
    let mut socket = fixture.socket(&cookie).await;
    let initial = receive_json(&mut socket).await;
    assert_eq!(
        initial,
        json!({
            "version":1,"type":"state","state":{
                "screen":"library","screen_label":"Библиотека","active_title":"A movie",
                "actions":["navigate","select_subtitle_track"],
                "text_input":{"id":"catalog-search","label":"Search","text":"Матрица"},
                "playback":{
                    "title":"A movie","episode":null,"position":50.5,"duration":null,"seekable":false,
                    "paused":false,"muted":true,"buffering":false,"volume":70,"fullscreen":true,
                    "audio_tracks":[{"id":"audio:10000000000000002","label":"Russian","selected":true}],
                    "subtitle_tracks":[]
                }
            }
        })
    );
    assert!(fixture.server.publish(snapshot("details")));
    assert!(fixture.server.publish(snapshot("player")));
    assert!(
        !fixture
            .server
            .publish(snapshot(&"x".repeat(MAX_STATE_BYTES)))
    );
    assert_eq!(receive_json(&mut socket).await["state"]["screen"], "player");

    for (text, code) in [
        (r#"{"version":5,"type":"select"}"#, "unsupported_version"),
        (r#"{"version":1,"type":"navigate"}"#, "invalid_command"),
        ("{", "invalid_command"),
    ] {
        send_command(&mut socket, text).await;
        assert_eq!(
            receive_json(&mut socket).await,
            json!({"version":1,"type":"error","code":code})
        );
        assert!(fixture.commands.try_recv().is_err());
    }
    send_command(
        &mut socket,
        r#"{"version":1,"type":"navigate","direction":"left"}"#,
    )
    .await;
    assert_eq!(
        fixture.queued().await.dispatch(|command| command),
        Some(Command::Navigate {
            direction: Direction::Left
        }),
    );
    send_command(&mut socket, &" ".repeat(MAX_COMMAND_BYTES + 1)).await;
    expect_socket_closed(&mut socket).await;
    assert!(fixture.commands.try_recv().is_err());
}

#[tokio::test]
async fn full_command_queue_returns_busy_without_overwriting_commands() {
    let mut fixture = Fixture::new();
    let cookie = fixture.pair_device("Phone").await;
    let mut socket = fixture.socket(&cookie).await;
    receive_json(&mut socket).await;
    let capacity = fixture.commands.max_capacity();
    for batch in (0..capacity).step_by(16) {
        for _ in batch..(batch + 16).min(capacity) {
            send_command(&mut socket, r#"{"version":1,"type":"select"}"#).await;
        }
        send_command(&mut socket, "{}").await;
        assert_eq!(receive_json(&mut socket).await["code"], "invalid_command");
        advance_clock(Duration::from_secs(2)).await;
    }
    send_command(&mut socket, r#"{"version":1,"type":"back"}"#).await;
    assert_eq!(receive_json(&mut socket).await["code"], "busy");
    for _ in 0..capacity {
        let command = fixture.commands.try_recv().unwrap();
        assert_eq!(command.dispatch(|command| command), Some(Command::Select));
    }
    assert!(fixture.commands.try_recv().is_err());
}

#[tokio::test]
async fn device_cap_preserves_a_pairing_grant_until_a_session_is_revoked() {
    let fixture = Fixture::new();
    for index in 0..16 {
        if index > 0 && index % 4 == 0 {
            advance_clock(Duration::from_secs(61)).await;
        }
        fixture.pair_device("Phone").await;
    }
    advance_clock(Duration::from_secs(61)).await;
    let pin = fixture.server.renew_pairing().unwrap().pin;
    let body = json!({"version":1,"pin":pin,"name":"Other"});
    let response = fixture.pair(body.clone()).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.json::<Value>().await.unwrap()["code"], "busy");
    assert!(fixture.server.revoke(fixture.server.devices()[0].id));
    accepted_cookie(fixture.pair(body).await).await;
    assert_eq!(fixture.server.devices().len(), 16);
}

#[tokio::test]
async fn stale_commands_are_dropped_on_replacement_disconnect_and_revoke() {
    let mut fixture = Fixture::new();
    let phone = fixture.pair_device("Phone").await;
    let tablet = fixture.pair_device("Tablet").await;
    let mut changes = fixture.server.subscribe_details();
    assert!(!fixture.server.devices()[0].connected);
    let mut old_socket = fixture.socket(&phone).await;
    receive_json(&mut old_socket).await;
    assert!(changes.has_changed().unwrap());
    assert!(fixture.server.devices()[0].connected);
    send_command(&mut old_socket, r#"{"version":1,"type":"select"}"#).await;
    let replaced = fixture.queued().await;

    let mut socket = fixture.socket(&phone).await;
    receive_json(&mut socket).await;
    assert!(replaced.dispatch(|_| ()).is_none());
    let replaced_close = timeout(Duration::from_secs(3), old_socket.next())
        .await
        .unwrap();
    assert!(
        matches!(replaced_close, Some(Ok(Message::Close(Some(frame)))) if u16::from(frame.code) == 4001)
    );
    assert!(fixture.server.devices()[0].connected);

    send_command(&mut socket, r#"{"version":1,"type":"home"}"#).await;
    let disconnected = fixture.queued().await;
    changes.borrow_and_update();
    socket.close(None).await.unwrap();
    expect_socket_closed(&mut socket).await;
    assert!(changes.has_changed().unwrap());
    assert!(!fixture.server.devices()[0].connected);
    assert!(disconnected.dispatch(|_| ()).is_none());

    let mut socket = fixture.socket(&phone).await;
    receive_json(&mut socket).await;
    let mut other = fixture.socket(&tablet).await;
    receive_json(&mut other).await;
    send_command(&mut socket, r#"{"version":1,"type":"back"}"#).await;
    let revoked = fixture.queued().await;
    let id = fixture.server.devices()[0].id;
    assert!(fixture.server.revoke(id));
    assert!(!fixture.server.revoke(id));
    assert!(revoked.dispatch(|_| ()).is_none());
    assert_eq!(fixture.session(&phone).await, StatusCode::UNAUTHORIZED);
    expect_socket_closed(&mut socket).await;

    assert_eq!(fixture.session(&tablet).await, StatusCode::NO_CONTENT);
    send_command(&mut other, r#"{"version":1,"type":"back"}"#).await;
    assert_eq!(
        fixture.queued().await.dispatch(|command| command),
        Some(Command::Back)
    );
    fixture.server.revoke_all();
    expect_socket_closed(&mut other).await;
    assert_eq!(fixture.session(&tablet).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn heartbeat_is_observable_and_silent_peers_disconnect() {
    let fixture = Fixture::new();
    let cookie = fixture.pair_device("Phone").await;
    let mut socket = fixture.socket(&cookie).await;
    receive_json(&mut socket).await;
    advance_clock(Duration::from_secs(16)).await;
    assert_eq!(
        receive_json(&mut socket).await,
        json!({"version":1,"type":"heartbeat"})
    );
    send_command(&mut socket, "{}").await;
    assert_eq!(receive_json(&mut socket).await["code"], "invalid_command");

    advance_clock(Duration::from_secs(15)).await;
    let ping = timeout(Duration::from_secs(3), socket.next())
        .await
        .unwrap();
    assert!(matches!(ping, Some(Ok(Message::Ping(_)))));
    // Tungstenite queues the automatic Pong. Do not poll the socket again until the
    // server observes the missed deadline, so that Pong never reaches the server.
    let mut changes = fixture.server.subscribe_details();
    advance_clock(Duration::from_secs(16)).await;
    timeout(Duration::from_secs(3), changes.changed())
        .await
        .unwrap()
        .unwrap();
    assert!(!fixture.server.devices()[0].connected);
    expect_socket_closed(&mut socket).await;
    assert_eq!(fixture.session(&cookie).await, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn expired_session_stops_http_websocket_and_queued_commands() {
    let mut fixture = Fixture::new();
    let cookie = fixture.pair_device("Phone").await;
    let mut socket = fixture.socket(&cookie).await;
    receive_json(&mut socket).await;
    send_command(&mut socket, r#"{"version":1,"type":"select"}"#).await;
    let command = fixture.queued().await;
    advance_clock(Duration::from_secs(12 * 60 * 60 + 1)).await;
    assert_eq!(fixture.session(&cookie).await, StatusCode::UNAUTHORIZED);
    assert!(fixture.server.devices().is_empty());
    assert!(command.dispatch(|_| ()).is_none());
    expect_socket_closed(&mut socket).await;
}

#[tokio::test]
async fn dropping_server_closes_listener_and_invalidates_queued_commands() {
    let mut fixture = Fixture::new();
    let cookie = fixture.pair_device("Phone").await;
    let mut socket = fixture.socket(&cookie).await;
    receive_json(&mut socket).await;
    send_command(&mut socket, r#"{"version":1,"type":"select"}"#).await;
    let command = fixture.queued().await;
    let addr = fixture.server.local_addr();
    let mut changes = fixture.server.subscribe_status();
    drop(fixture.server);
    assert!(command.dispatch(|_| ()).is_none());
    timeout(Duration::from_secs(3), changes.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*changes.borrow(), RemoteStatus::Stopped);
    assert!(TcpStream::connect(addr).await.is_err());
    expect_socket_closed(&mut socket).await;
}

#[tokio::test]
async fn refuses_wildcard_and_scoped_bind_addresses() {
    for addr in ["0.0.0.0:0", "[::]:0", "[fe80::1%1]:0"] {
        let err = start(addr.parse().unwrap()).err().unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ipv6_uses_a_bracketed_origin() {
    let (server, _) = match start("[::1]:0".parse().unwrap()) {
        Ok(service) => service,
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(libc::EADDRNOTAVAIL | libc::EAFNOSUPPORT)
            ) =>
        {
            return;
        }
        Err(error) => panic!("IPv6 loopback bind failed: {error}"),
    };
    assert_eq!(
        server.base_url(),
        format!("http://[::1]:{}", server.local_addr().port()),
    );
    let http = Client::builder().no_proxy().build().unwrap();
    let response = http.get(server.base_url()).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    server.shutdown().await;
}
