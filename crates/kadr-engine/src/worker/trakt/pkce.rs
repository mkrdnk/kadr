//! One verifier and state per browser sign-in. Dropping the login future
//! cancels the callback and discards both values.
use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use url::Url;

const LOCAL: &str = "http://127.0.0.1:47831/trakt/callback";
const ADDRESS: &str = "127.0.0.1:47831";
const MAX_CALLBACK: usize = 8192;

pub(super) struct Attempt {
    language: Language,
    verifier: String,
    state: String,
    redirect: String,
}

fn nonce() -> Result<String, Failure> {
    let mut random = [0; 32];
    OsRng
        .try_fill_bytes(&mut random)
        .map_err(|_| Failure::Invalid)?;
    Ok(URL_SAFE_NO_PAD.encode(random))
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

impl Attempt {
    pub fn new(language: Language) -> Result<Self, Failure> {
        let redirect = option_env!("KADR_TRAKT_REDIRECT_URI")
            .filter(|s| !s.is_empty())
            .unwrap_or(LOCAL);
        if redirect != LOCAL {
            let url = Url::parse(redirect).map_err(|_| Failure::CallbackUnavailable)?;
            if url.scheme() != "https"
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err(Failure::CallbackUnavailable);
            }
        }
        Ok(Self {
            language,
            verifier: nonce()?,
            state: nonce()?,
            redirect: redirect.into(),
        })
    }
    fn url(&self, id: &str) -> String {
        let mut url = Url::parse("https://auth.trakt.tv/oauth/authorize").unwrap();
        url.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", id),
            ("redirect_uri", &self.redirect),
            ("state", &self.state),
            ("code_challenge", &challenge(&self.verifier)),
            ("code_challenge_method", "S256"),
        ]);
        url.into()
    }
    fn exchange(self, id: &str, code: String) -> Value {
        json!({"grant_type":"authorization_code","client_id":id,"redirect_uri":self.redirect,"code":code,"code_verifier":self.verifier})
    }
    // Ignore unrelated browser traffic. A forged callback cannot consume a login.
    fn parse(&self, raw: &str) -> Result<Option<String>, Failure> {
        if raw.len() > MAX_CALLBACK || raw.contains('#') {
            return Ok(None);
        }
        let Some((base, query)) = raw.split_once('?') else {
            return Ok(None);
        };
        if base != self.redirect {
            return Ok(None);
        }
        let mut state = None;
        let mut code = None;
        let mut denied = false;
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            match key.as_ref() {
                "state" if state.is_none() => state = Some(value),
                "code" if code.is_none() && !value.is_empty() => code = Some(value.into_owned()),
                "state" | "code" => return Ok(None),
                "error" => denied = true,
                _ => {}
            }
        }
        if state.as_deref() != Some(&self.state) {
            return Ok(None);
        }
        if denied {
            return Err(Failure::Denied);
        }
        Ok(code)
    }
    async fn receive(&self, mut socket: TcpStream) -> Result<Option<String>, Failure> {
        let mut buf = [0; MAX_CALLBACK];
        let mut used = 0;
        while !buf[..used].windows(4).any(|s| s == b"\r\n\r\n") {
            let Ok(n) = socket.read(&mut buf[used..]).await else {
                return Ok(None);
            };
            if n == 0 {
                return Ok(None);
            }
            used += n;
        }
        let Ok(request) = std::str::from_utf8(&buf[..used]) else {
            return Ok(None);
        };
        let mut lines = request.lines();
        let Some(path) = lines
            .next()
            .and_then(|line| line.strip_prefix("GET "))
            .and_then(|s| s.strip_suffix(" HTTP/1.1"))
        else {
            return Ok(None);
        };
        if !lines.take_while(|line| !line.is_empty()).any(|line| {
            line.split_once(':').is_some_and(|(key, value)| {
                key.eq_ignore_ascii_case("host") && value.trim() == ADDRESS
            })
        }) {
            return Ok(None);
        }
        let result = self.parse(&format!("http://{ADDRESS}{path}"));
        let language = self.language;
        let (status, class, symbol, title, message) = match &result {
            Ok(Some(_)) => (
                "200 OK",
                "accepted",
                "M6 16l7 7L26 9",
                language.text("Вернитесь в Kadr", "Return to Kadr"),
                language.text(
                    "Завершите вход через Trakt в приложении.",
                    "Finish signing in with Trakt in the app.",
                ),
            ),
            _ => (
                "400 Bad Request",
                "error",
                "M16 6v13m0 6v.2",
                if matches!(result, Err(Failure::Denied)) {
                    language.text("Вход отменён", "Sign-in cancelled")
                } else {
                    language.text("Ссылка недействительна", "Invalid sign-in link")
                },
                language.text(
                    "Вернитесь в Kadr и попробуйте войти через Trakt ещё раз.",
                    "Return to Kadr and try signing in with Trakt again.",
                ),
            ),
        };
        // Only static strings belong in the page. Never reflect the callback URL.
        let page = include_str!("callback.html")
            .replace("{{lang}}", language.code())
            .replace(
                "{{logo}}",
                include_str!("../../../../../packaging/branding/logo.svg"),
            )
            .replace("{{status}}", class)
            .replace("{{symbol}}", symbol)
            .replace("{{title}}", title)
            .replace("{{message}}", message)
            .replace(
                "{{hint}}",
                language.text("Эту вкладку можно закрыть", "You can close this tab"),
            );
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
             Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\
             Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; img-src data:; frame-ancestors 'none'\r\n\
             Connection: close\r\n\r\n{page}"
        );
        let _ = socket.write_all(response.as_bytes()).await;
        result
    }
    async fn wait(&self, service: &Service) -> Result<String, Failure> {
        let url = self.url(service.id);
        if self.redirect == LOCAL {
            let listener = TcpListener::bind(ADDRESS)
                .await
                .map_err(|_| Failure::CallbackUnavailable)?;
            service.status(Status::Authorize { url, paste: None });
            loop {
                let (socket, _) = listener
                    .accept()
                    .await
                    .map_err(|_| Failure::CallbackUnavailable)?;
                if let Ok(result) = timeout(Duration::from_secs(3), self.receive(socket)).await
                    && let Some(code) = result?
                {
                    return Ok(code);
                }
            }
        }
        let (tx, mut rx) = mpsc::channel(1);
        service.status(Status::Authorize {
            url,
            paste: Some(tx),
        });
        let raw = rx.recv().await.ok_or(Failure::Invalid)?;
        self.parse(raw.trim())?.ok_or(Failure::Denied)
    }
    pub async fn authorize(self, service: &Service) -> Result<Value, Failure> {
        let code = timeout(Duration::from_secs(600), self.wait(service))
            .await
            .map_err(|_| Failure::Http(410))??;
        Ok(self.exchange(service.id, code))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rfc7636_vector_and_unique_attempts() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let a = Attempt::new(Language::Russian).unwrap();
        let b = Attempt::new(Language::Russian).unwrap();
        assert_ne!(a.state, b.state);
        assert_ne!(a.verifier, b.verifier);
        assert_eq!(a.verifier.len(), 43);
        let url = Url::parse(&a.url("test")).unwrap();
        let query = url
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(query["code_challenge"], challenge(&a.verifier));
        assert!(!url.as_str().contains(&a.verifier));
        let body = a.exchange("test", "code".into());
        assert_eq!(
            body["redirect_uri"].as_str(),
            Some(query["redirect_uri"].as_ref())
        );
        assert_eq!(body.as_object().unwrap().len(), 5);
    }
    #[test]
    fn callback_requires_exact_redirect_and_unique_state() {
        let a = Attempt::new(Language::Russian).unwrap();
        let prefix = format!("{}?state={}", a.redirect, a.state);
        for raw in [
            format!("{prefix}&code=a&code=b"),
            format!("{prefix}&state=b&code=a"),
            format!("{}?code=b&state=no", a.redirect),
            format!("https://example.invalid/?state={}&code=a", a.state),
        ] {
            assert_eq!(a.parse(&raw), Ok(None));
        }
        assert_eq!(
            a.parse(&format!("{prefix}&error=access_denied")),
            Err(Failure::Denied)
        );
        assert_eq!(
            a.parse(&format!("{prefix}&code=a%2Bb")),
            Ok(Some("a+b".into()))
        );
    }
    async fn callback(
        language: Language,
        query: &str,
    ) -> (Result<Option<String>, Failure>, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut a = Attempt::new(language).unwrap();
        a.redirect = LOCAL.into();
        let mut browser = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (socket, _) = listener.accept().await.unwrap();
        let request = format!(
            "GET /trakt/callback?state={}&{query} HTTP/1.1\r\nHost: {ADDRESS}\r\n\r\n",
            a.state
        );
        browser.write_all(request.as_bytes()).await.unwrap();
        let result = a.receive(socket).await;
        let mut response = String::new();
        browser.read_to_string(&mut response).await.unwrap();
        assert!(response.contains("Content-Type: text/html; charset=utf-8"));
        assert!(response.contains("Cache-Control: no-store"));
        assert!(response.contains("Referrer-Policy: no-referrer"));
        assert!(response.contains(include_str!("../../../../../packaging/branding/logo.svg")));
        assert!(!response.contains("{{"));
        assert!(!response.contains(&a.state));
        assert!(!response.contains("fixture-code"));
        (result, response)
    }

    #[tokio::test]
    async fn loopback_returns_code_without_echoing_it() {
        let (result, response) = callback(Language::Russian, "code=fixture-code").await;
        assert_eq!(result.unwrap().as_deref(), Some("fixture-code"));
        assert!(response.starts_with("HTTP/1.1 200"));
        assert!(response.contains(r#"<html lang="ru">"#));
        assert!(response.contains("<h1>Вернитесь в Kadr</h1>"));
    }

    #[tokio::test]
    async fn loopback_explains_denied_and_invalid_sign_ins() {
        let (result, response) = callback(Language::English, "error=access_denied").await;
        assert_eq!(result, Err(Failure::Denied));
        assert!(response.starts_with("HTTP/1.1 400"));
        assert!(response.contains(r#"<html lang="en">"#));
        assert!(response.contains("<h1>Sign-in cancelled</h1>"));

        let (result, response) = callback(Language::Russian, "code=fixture-code&code=b").await;
        assert_eq!(result, Ok(None));
        assert!(response.starts_with("HTTP/1.1 400"));
        assert!(response.contains("<h1>Ссылка недействительна</h1>"));
    }
}
