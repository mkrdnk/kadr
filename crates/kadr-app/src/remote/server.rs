use std::{
    collections::HashMap,
    error::Error as _,
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    extract::{
        Request, State,
        ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use http_body_util::LengthLimitError;
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use serde::Serialize;
use tokio::{
    net::{TcpListener, TcpStream},
    runtime::Handle,
    sync::{mpsc, watch},
    task::{JoinHandle, JoinSet},
    time::{self, Instant, MissedTickBehavior},
};
use tokio_util::sync::CancellationToken;

use super::{
    auth::{
        Auth, Client, Device, DeviceId, PairError, PairedDevice, PairingInfo, SESSION_LIFETIME,
    },
    limits::{Budget, RateLimit},
    network,
    protocol::{
        Command, MAX_COMMAND_BYTES, MAX_PAIR_BYTES, MAX_STATE_BYTES, PairRequest, ProtocolError,
        Snapshot, VERSION,
    },
};

const COMMAND_QUEUE: usize = 64;
const MAX_CONNECTIONS: usize = 48;
const MAX_PEER_CONNECTIONS: usize = 8;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(3);
const DISPLACED_CLOSE_CODE: u16 = 4001;

/// The complete embedded web bundle supplied by the desktop application.
#[derive(Clone, Copy)]
pub struct WebAssets {
    pub index_html: &'static [u8],
    pub remote_css: &'static [u8],
    pub remote_js: &'static [u8],
    pub manifest: &'static [u8],
    pub icon_svg: &'static [u8],
    pub apple_touch_icon: &'static [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteStatus {
    Running,
    /// The bound IP is no longer available on its original interface. Start a new service to rebind.
    InterfaceChanged,
    ListenerFailed,
    Stopped,
}

/// Owns the listener, pairing grants, and device sessions. Dropping this handle cancels the service.
pub struct RemoteServer {
    core: Arc<Core>,
    addr: SocketAddr,
    status: watch::Receiver<RemoteStatus>,
    task: Option<JoinHandle<()>>,
}

/// An application command leased to the service, device, and WebSocket that submitted it.
pub struct QueuedCommand {
    device: Arc<Device>,
    connection: CancellationToken,
    service: CancellationToken,
    command: Command,
}

impl QueuedCommand {
    /// Apply synchronously on the desktop thread if the originating connection is still current.
    /// The callback must not re-enter connection or device revocation APIs.
    pub fn dispatch<R>(self, apply: impl FnOnce(Command) -> R) -> Option<R> {
        self.device
            .dispatch(&self.connection, &self.service, || apply(self.command))
    }
}

struct Core {
    assets: WebAssets,
    authority: String,
    base_url: String,
    cookie_name: String,
    csp: HeaderValue,
    stop: CancellationToken,
    auth: Mutex<Auth>,
    details: watch::Sender<()>,
    snapshot: watch::Sender<Utf8Bytes>,
    commands: mpsc::Sender<QueuedCommand>,
    request_limit: RateLimit,
    pair_limit: RateLimit,
    message_limit: RateLimit,
}

impl RemoteServer {
    pub fn start(
        runtime: &Handle,
        addr: SocketAddr,
        assets: WebAssets,
        initial: Snapshot,
    ) -> io::Result<(Self, mpsc::Receiver<QueuedCommand>)> {
        if (!addr.ip().is_loopback() && !network::usable(addr.ip()))
            || matches!(addr, SocketAddr::V6(v6) if v6.scope_id() != 0 || v6.flowinfo() != 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "remote requires a concrete unscoped LAN address",
            ));
        }
        let interface = if addr.ip().is_loopback() {
            None
        } else {
            let ip = addr.ip();
            let name = network::interface_key(ip)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::AddrNotAvailable,
                    "remote interface is unavailable",
                )
            })?;
            Some((name, ip))
        };
        let listener = std::net::TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let listener = {
            let _context = runtime.enter();
            TcpListener::from_std(listener)?
        };
        let authority = match (addr.ip(), addr.port()) {
            (IpAddr::V4(ip), 80) => ip.to_string(),
            (IpAddr::V6(ip), 80) => format!("[{ip}]"),
            _ => addr.to_string(),
        };
        let base_url = format!("http://{authority}");
        let csp = HeaderValue::from_str(&format!(
            concat!(
                "default-src 'self'; connect-src 'self' ws://{}; ",
                "object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
            ),
            authority,
        ))
        .map_err(|_| io::Error::other("remote origin could not be configured"))?;
        let snapshot = initial.encoded().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "remote state is too large")
        })?;
        let mut auth = Auth::new();
        auth.renew(&base_url, Instant::now())?;
        let (commands, receiver) = mpsc::channel(COMMAND_QUEUE);
        let (status_tx, status) = watch::channel(RemoteStatus::Running);
        let core = Arc::new(Core {
            assets,
            authority,
            base_url,
            cookie_name: format!("kadr_remote_{}", addr.port()),
            csp,
            stop: CancellationToken::new(),
            auth: Mutex::new(auth),
            details: watch::channel(()).0,
            snapshot: watch::channel(snapshot.into()).0,
            commands,
            request_limit: RateLimit::new(240, 40, Duration::from_secs(1)),
            pair_limit: RateLimit::new(12, 4, Duration::from_secs(60)),
            message_limit: RateLimit::new(200, 36, Duration::from_secs(1)),
        });
        let task = runtime.spawn(serve(listener, interface, Arc::clone(&core), status_tx));
        Ok((
            Self {
                core,
                addr,
                status,
                task: Some(task),
            },
            receiver,
        ))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> &str {
        &self.core.base_url
    }

    pub fn subscribe_status(&self) -> watch::Receiver<RemoteStatus> {
        self.status.clone()
    }

    /// Signals that pairing details or the device list should be read again.
    pub fn subscribe_details(&self) -> watch::Receiver<()> {
        self.core.details.subscribe()
    }

    /// Publish the complete current state. Oversized snapshots leave the last snapshot in place.
    pub fn publish(&self, snapshot: Snapshot) -> bool {
        if self.core.stop.is_cancelled() {
            return false;
        }
        let Some(encoded) = snapshot.encoded() else {
            return false;
        };
        self.core.snapshot.send_if_modified(|latest| {
            if latest.as_str() == encoded {
                return false;
            }
            *latest = encoded.into();
            true
        });
        true
    }

    pub fn pairing(&self) -> Option<PairingInfo> {
        if self.core.stop.is_cancelled() {
            return None;
        }
        self.core
            .auth
            .lock()
            .expect("remote auth lock")
            .pairing(Instant::now())
    }

    /// Replace the current pairing grant. Existing sessions remain paired.
    pub fn renew_pairing(&self) -> io::Result<PairingInfo> {
        if self.core.stop.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "remote service has stopped",
            ));
        }
        let info = self
            .core
            .auth
            .lock()
            .expect("remote auth lock")
            .renew(&self.core.base_url, Instant::now())?;
        self.core.details.send_replace(());
        Ok(info)
    }

    pub fn devices(&self) -> Vec<PairedDevice> {
        if self.core.stop.is_cancelled() {
            return Vec::new();
        }
        self.core
            .auth
            .lock()
            .expect("remote auth lock")
            .devices(Instant::now())
    }

    pub fn revoke(&self, id: DeviceId) -> bool {
        let device = self.core.auth.lock().expect("remote auth lock").remove(id);
        if let Some(device) = device {
            device.revoke();
            self.core.details.send_replace(());
            true
        } else {
            false
        }
    }

    pub fn revoke_all(&self) {
        let devices = self
            .core
            .auth
            .lock()
            .expect("remote auth lock")
            .take_devices();
        for device in devices {
            device.revoke();
        }
        self.core.details.send_replace(());
    }

    /// Cancels the service and waits for the listener to close.
    pub async fn shutdown(mut self) {
        self.core.stop.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for RemoteServer {
    fn drop(&mut self) {
        self.core.stop.cancel();
    }
}

async fn serve(
    listener: TcpListener,
    interface: Option<(String, IpAddr)>,
    core: Arc<Core>,
    status: watch::Sender<RemoteStatus>,
) {
    let router = router(Arc::clone(&core));
    let slots = Arc::new(ConnectionSlots::default());
    let mut connections = JoinSet::new();
    let mut maintenance =
        time::interval_at(Instant::now() + MAINTENANCE_INTERVAL, MAINTENANCE_INTERVAL);
    maintenance.set_missed_tick_behavior(MissedTickBehavior::Skip);

    let terminal_status = loop {
        tokio::select! {
            biased;
            _ = core.stop.cancelled() => break RemoteStatus::Stopped,
            _ = maintenance.tick() => {
                if let Some((name, ip)) = &interface
                    && network::interface_key(*ip).ok().flatten().as_ref() != Some(name)
                {
                    break RemoteStatus::InterfaceChanged;
                }
                if core.auth.lock().expect("remote auth lock").reap(Instant::now()) {
                    core.details.send_replace(());
                }
            }
            _ = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept() => match accepted {
                Ok((socket, address)) => {
                    let ip = address.ip();
                    if let Some(permit) = slots.acquire(ip) {
                        let peer = Peer { ip, _permit: Arc::new(permit) };
                        let service = router.clone().layer(Extension(peer));
                        connections.spawn(serve_connection(socket, service));
                    }
                }
                Err(error) if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted
                ) => {}
                Err(_) => break RemoteStatus::ListenerFailed,
            },
        }
    };
    core.stop.cancel();
    drop(listener);
    connections.shutdown().await;
    status.send_replace(terminal_status);
}

async fn serve_connection(socket: TcpStream, router: Router) {
    let _ = time::timeout(
        Duration::from_secs(30),
        http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(REQUEST_TIMEOUT)
            .max_buf_size(16 * 1024)
            .max_headers(40)
            .serve_connection(TokioIo::new(socket), TowerToHyperService::new(router))
            .with_upgrades(),
    )
    .await;
}

#[derive(Default)]
struct ConnectionSlots {
    counts: Mutex<ConnectionCounts>,
}

#[derive(Default)]
struct ConnectionCounts {
    total: usize,
    peers: HashMap<IpAddr, usize>,
}

struct ConnectionPermit {
    slots: Arc<ConnectionSlots>,
    ip: IpAddr,
}

impl ConnectionSlots {
    fn acquire(self: &Arc<Self>, ip: IpAddr) -> Option<ConnectionPermit> {
        let mut counts = self.counts.lock().expect("remote connection lock");
        if counts.total == MAX_CONNECTIONS {
            return None;
        }
        let peer = counts.peers.entry(ip).or_default();
        if *peer == MAX_PEER_CONNECTIONS {
            return None;
        }
        *peer += 1;
        counts.total += 1;
        Some(ConnectionPermit {
            slots: Arc::clone(self),
            ip,
        })
    }
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        let mut counts = self.slots.counts.lock().expect("remote connection lock");
        counts.total -= 1;
        if let Some(peer) = counts.peers.get_mut(&self.ip) {
            *peer -= 1;
            if *peer == 0 {
                counts.peers.remove(&self.ip);
            }
        }
    }
}

#[derive(Clone)]
struct Peer {
    ip: IpAddr,
    _permit: Arc<ConnectionPermit>,
}

fn router(core: Arc<Core>) -> Router {
    Router::new()
        .route("/", get(static_asset))
        .route("/remote.css", get(static_asset))
        .route("/remote.js", get(static_asset))
        .route("/manifest.webmanifest", get(static_asset))
        .route("/icon.svg", get(static_asset))
        .route("/apple-touch-icon.png", get(static_asset))
        .route("/api/pair", post(pair))
        .route("/api/session", get(session))
        .route("/ws", get(websocket))
        .fallback(|| async { error_response(StatusCode::NOT_FOUND, "not_found") })
        .layer(middleware::from_fn_with_state(
            Arc::clone(&core),
            guard_http,
        ))
        .with_state(core)
}

async fn guard_http(
    State(core): State<Arc<Core>>,
    Extension(peer): Extension<Peer>,
    request: Request,
    next: Next,
) -> Response {
    let mut response = if core.stop.is_cancelled() {
        error_response(StatusCode::SERVICE_UNAVAILABLE, "unavailable")
    } else if request.uri().authority().is_some()
        || single_header(request.headers(), header::HOST) != Ok(Some(&core.authority))
    {
        error_response(StatusCode::FORBIDDEN, "forbidden")
    } else if !core.request_limit.allow(peer.ip) {
        error_response(StatusCode::TOO_MANY_REQUESTS, "rate_limited")
    } else {
        next.run(request).await
    };
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, core.csp.clone());
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    response
}

async fn static_asset(State(core): State<Arc<Core>>, uri: Uri) -> Response {
    let (content_type, bytes) = match uri.path() {
        "/" => ("text/html; charset=utf-8", core.assets.index_html),
        "/remote.css" => ("text/css; charset=utf-8", core.assets.remote_css),
        "/remote.js" => ("text/javascript; charset=utf-8", core.assets.remote_js),
        "/manifest.webmanifest" => ("application/manifest+json", core.assets.manifest),
        "/icon.svg" => ("image/svg+xml", core.assets.icon_svg),
        "/apple-touch-icon.png" => ("image/png", core.assets.apple_touch_icon),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([(header::CONTENT_TYPE, content_type)], bytes).into_response()
}

fn single_header(headers: &HeaderMap, name: HeaderName) -> Result<Option<&str>, ()> {
    let values = headers.get_all(name);
    let mut values = values.iter();
    let first = values
        .next()
        .map(|value| value.to_str().map_err(|_| ()))
        .transpose()?;
    if values.next().is_some() {
        return Err(());
    }
    Ok(first)
}

fn same_origin(headers: &HeaderMap, core: &Core, require_origin: bool) -> bool {
    let origin_matches = match single_header(headers, header::ORIGIN) {
        Ok(Some(origin)) => origin == core.base_url,
        Ok(None) => !require_origin,
        Err(()) => false,
    };
    origin_matches
        && matches!(
            single_header(headers, HeaderName::from_static("sec-fetch-site")),
            Ok(None | Some("same-origin"))
        )
        && match single_header(headers, header::REFERER) {
            Ok(Some(referer)) => referer.parse::<Uri>().is_ok_and(|uri| {
                uri.scheme_str() == Some("http")
                    && uri
                        .authority()
                        .is_some_and(|authority| authority.as_str() == core.authority)
            }),
            Ok(None) => true,
            Err(()) => false,
        }
}

async fn pair(
    State(core): State<Arc<Core>>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    if !same_origin(request.headers(), &core, true) {
        return error_response(StatusCode::FORBIDDEN, "forbidden");
    }
    if !core.pair_limit.allow(peer.ip) {
        return error_response(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    if !single_header(request.headers(), header::CONTENT_TYPE)
        .ok()
        .flatten()
        .and_then(|kind| kind.split(';').next())
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
    {
        return error_response(StatusCode::UNSUPPORTED_MEDIA_TYPE, "invalid_request");
    }
    let body = match time::timeout(
        REQUEST_TIMEOUT,
        to_bytes(request.into_body(), MAX_PAIR_BYTES),
    )
    .await
    {
        Ok(Ok(body)) => body,
        Ok(Err(error))
            if error
                .source()
                .is_some_and(|source| source.is::<LengthLimitError>()) =>
        {
            return error_response(StatusCode::PAYLOAD_TOO_LARGE, "invalid_request");
        }
        Ok(Err(_)) => return error_response(StatusCode::BAD_REQUEST, "invalid_request"),
        Err(_) => return error_response(StatusCode::REQUEST_TIMEOUT, "invalid_request"),
    };
    let request = match PairRequest::parse(&body) {
        Ok(request) => request,
        Err(ProtocolError::UnsupportedVersion) => {
            return error_response(StatusCode::BAD_REQUEST, "unsupported_version");
        }
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "invalid_request"),
    };
    if core.stop.is_cancelled() {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
    }
    let paired = core
        .auth
        .lock()
        .expect("remote auth lock")
        .pair(request, Instant::now());
    match paired {
        Ok(secret) => {
            core.details.send_replace(());
            let cookie = format!(
                "{}={secret}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
                core.cookie_name,
                SESSION_LIFETIME.as_secs()
            );
            (
                [(header::SET_COOKIE, cookie)],
                json_response(
                    StatusCode::OK,
                    &Envelope {
                        version: VERSION,
                        kind: "paired",
                    },
                ),
            )
                .into_response()
        }
        Err(PairError::Invalid) => error_response(StatusCode::UNAUTHORIZED, "invalid_pairing"),
        Err(PairError::Capacity) => error_response(StatusCode::SERVICE_UNAVAILABLE, "busy"),
        Err(PairError::Unavailable) => {
            error_response(StatusCode::SERVICE_UNAVAILABLE, "unavailable")
        }
    }
}

async fn session(State(core): State<Arc<Core>>, request: Request) -> Response {
    if !same_origin(request.headers(), &core, false) {
        return error_response(StatusCode::FORBIDDEN, "forbidden");
    }
    if authenticated(request.headers(), &core).is_some() {
        StatusCode::NO_CONTENT.into_response()
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

fn authenticated(headers: &HeaderMap, core: &Core) -> Option<Arc<Device>> {
    let mut secrets = single_header(headers, header::COOKIE)
        .ok()??
        .split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .filter_map(|(name, value)| (name == core.cookie_name).then_some(value));
    let secret = secrets.next()?;
    if secrets.next().is_some() || secret.len() != 43 {
        return None;
    }
    core.auth
        .lock()
        .expect("remote auth lock")
        .authenticate(secret, Instant::now())
}

async fn websocket(
    State(core): State<Arc<Core>>,
    Extension(peer): Extension<Peer>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !same_origin(&headers, &core, true) {
        return error_response(StatusCode::FORBIDDEN, "forbidden");
    }
    let Some(device) = authenticated(&headers, &core) else {
        return error_response(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    ws.read_buffer_size(MAX_COMMAND_BYTES)
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_STATE_BYTES * 2)
        .max_frame_size(MAX_COMMAND_BYTES)
        .max_message_size(MAX_COMMAND_BYTES)
        .on_upgrade(move |socket| run_socket(socket, core, peer, device))
}

async fn run_socket(mut socket: WebSocket, core: Arc<Core>, peer: Peer, device: Arc<Device>) {
    if core.stop.is_cancelled() {
        return;
    }
    let Some(client) = device.connect(core.details.clone()) else {
        return;
    };
    relay(&mut socket, &core, peer.ip, &client).await;

    if client.was_displaced() {
        // The old lease has already been cancelled. Bound this final write separately.
        let close = Message::Close(Some(CloseFrame {
            code: DISPLACED_CLOSE_CODE,
            reason: "connection replaced".into(),
        }));
        tokio::select! {
            _ = core.stop.cancelled() => {}
            _ = time::timeout(WRITE_TIMEOUT, socket.send(close)) => {}
        }
    }
}

async fn relay(socket: &mut WebSocket, core: &Core, ip: IpAddr, client: &Client) {
    let mut snapshots = core.snapshot.subscribe();
    let mut heartbeat = time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut sequence = 0u64;
    let mut awaiting_pong = false;
    let mut budget = Budget::new();

    let initial = snapshots.borrow_and_update().clone();
    if !send_ws(socket, Message::Text(initial), core, client).await {
        return;
    }
    loop {
        let message = tokio::select! {
            _ = core.stop.cancelled() => break,
            _ = client.lifetime().cancelled() => break,
            _ = time::sleep_until(client.device.expires) => break,
            state = snapshots.changed() => {
                if state.is_err() {
                    break;
                }
                Message::Text(snapshots.borrow_and_update().clone())
            }
            _ = heartbeat.tick() => {
                if awaiting_pong {
                    break;
                }
                sequence = sequence.wrapping_add(1);
                awaiting_pong = true;
                if !send_ws(
                    socket,
                    Message::Ping(sequence.to_be_bytes().to_vec().into()),
                    core,
                    client,
                ).await {
                    break;
                }
                Message::Text(json(&Envelope { version: VERSION, kind: "heartbeat" }).into())
            }
            incoming = socket.recv() => {
                let Some(Ok(incoming)) = incoming else {
                    break;
                };
                if matches!(incoming, Message::Close(_)) {
                    break;
                }
                if !budget.take(24, Duration::from_secs(1), Instant::now())
                    || !core.message_limit.allow(ip)
                {
                    send_ws(socket, ws_error("rate_limited"), core, client).await;
                    break;
                }
                match incoming {
                    Message::Text(text) => match Command::parse(text.as_str()) {
                        Ok(command) => {
                            let queued = QueuedCommand {
                                device: Arc::clone(&client.device),
                                connection: client.lifetime().clone(),
                                service: core.stop.clone(),
                                command,
                            };
                            match core.commands.try_send(queued) {
                                Ok(()) => continue,
                                Err(mpsc::error::TrySendError::Full(_)) => ws_error("busy"),
                                Err(mpsc::error::TrySendError::Closed(_)) => break,
                            }
                        }
                        Err(ProtocolError::UnsupportedVersion) => ws_error("unsupported_version"),
                        Err(_) => ws_error("invalid_command"),
                    },
                    Message::Pong(body) => {
                        if body.as_ref() == sequence.to_be_bytes() {
                            awaiting_pong = false;
                        }
                        continue;
                    }
                    Message::Ping(_) => continue,
                    Message::Binary(_) => ws_error("invalid_command"),
                    Message::Close(_) => break,
                }
            }
        };
        if !send_ws(socket, message, core, client).await {
            break;
        }
    }
}

async fn send_ws(socket: &mut WebSocket, message: Message, core: &Core, client: &Client) -> bool {
    tokio::select! {
        biased;
        _ = core.stop.cancelled() => false,
        _ = client.lifetime().cancelled() => false,
        _ = time::sleep_until(client.device.expires) => false,
        result = time::timeout(WRITE_TIMEOUT, socket.send(message)) => matches!(result, Ok(Ok(()))),
    }
}

#[derive(Serialize)]
struct Envelope {
    version: u64,
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Serialize)]
struct ErrorEnvelope {
    #[serde(flatten)]
    envelope: Envelope,
    code: &'static str,
}

fn error_envelope(code: &'static str) -> ErrorEnvelope {
    ErrorEnvelope {
        envelope: Envelope {
            version: VERSION,
            kind: "error",
        },
        code,
    }
}

fn json_response(status: StatusCode, body: &impl Serialize) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        Body::from(json(body)),
    )
        .into_response()
}

fn error_response(status: StatusCode, code: &'static str) -> Response {
    json_response(status, &error_envelope(code))
}

fn ws_error(code: &'static str) -> Message {
    Message::Text(json(&error_envelope(code)).into())
}

fn json(body: &impl Serialize) -> String {
    serde_json::to_string(body).expect("remote response must serialize")
}
