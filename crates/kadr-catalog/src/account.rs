//! Authenticated calls share the catalogue's transport, proxy and privacy switch.
use super::*;

pub struct Reply {
    pub data: Value,
    pub pages: u32,
    pub total: Option<usize>,
}

#[derive(Debug, PartialEq)]
pub enum Failure {
    Http(u16),
    Retry(u64),
    Invalid,
    PageChanged,
    Vault,
    Storage,
    Offline,
    Denied,
    CallbackUnavailable,
}

pub fn media(data: &Value, kind: MediaKind) -> Option<Media> {
    trakt::media(data, kind)
}

pub fn identity(id: &str) -> Option<(MediaKind, u64)> {
    trakt::provider_id(id).ok()
}

impl Client {
    pub async fn account(
        &self,
        path: &str,
        token: Option<&str>,
        body: Option<&Value>,
    ) -> Result<Reply, Failure> {
        if !self.options.enabled {
            return Err(Failure::Offline);
        }
        let url = account_url(path, token.is_some())?;
        #[cfg(test)]
        let url = self.fixture_url(url);
        let mut request = match body {
            Some(Value::Null)
                if token.is_some()
                    && (path.starts_with("recommendations/movies/")
                        || path.starts_with("recommendations/shows/")
                        || path
                            .strip_prefix("sync/playback/")
                            .is_some_and(|id| id.parse::<u64>().is_ok_and(|id| id > 0))) =>
            {
                self.http.delete(url)
            }
            Some(data) => self.http.post(url).body(data.to_string()),
            None => self.http.get(url),
        }
        .header("content-type", "application/json")
        .header("trakt-api-version", "2")
        .header(
            "trakt-api-key",
            self.client_id.clone().ok_or(Failure::Invalid)?,
        );
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let mut response = request.send().await.map_err(|_| Failure::Offline)?;
        let header = |key| response.headers().get(key).and_then(|v| v.to_str().ok());
        match response.status().as_u16() {
            200 | 201 | 204 => (),
            429 => {
                return Err(Failure::Retry(
                    header("retry-after")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(60),
                ));
            }
            code => return Err(Failure::Http(code)),
        }
        let total = header("x-pagination-item-count").and_then(|v| v.parse().ok());
        let pages = header("x-pagination-page-count")
            .map(str::parse)
            .transpose()
            .map_err(|_| Failure::Invalid)?
            .unwrap_or(1);
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Offline)? {
            if chunk.len() > BODY_LIMIT - bytes.len() {
                return Err(Failure::Invalid);
            }
            bytes.extend_from_slice(&chunk);
        }
        let data = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).map_err(|_| Failure::Invalid)?
        };
        Ok(Reply { data, pages, total })
    }
}

impl Client {
    /// Never forward OAuth headers to the image host.
    pub async fn avatar(&self, raw: &str) -> Option<Vec<u8>> {
        let url = Url::parse(raw).ok()?;
        if !self.options.enabled
            || url.scheme() != "https"
            || url.port().is_some()
            || !matches!(
                url.host_str()?,
                "walter.trakt.tv"
                    | "walter-r2.trakt.tv"
                    | "media.trakt.tv"
                    | "secure.gravatar.com"
                    | "www.gravatar.com"
                    | "gravatar.com"
            )
        {
            return None;
        }
        let mut response = self
            .http
            .get(url)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > 1024 * 1024 {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        Some(bytes)
    }
}

fn account_url(path: &str, bearer: bool) -> Result<Url, Failure> {
    match path {
        "oauth/token" | "oauth/revoke" if !bearer => {
            Url::parse(&format!("https://auth.trakt.tv/{path}")).map_err(|_| Failure::Invalid)
        }
        _ => {
            let url = Url::parse(&format!("{TRAKT}/{path}")).map_err(|_| Failure::Invalid)?;
            if !trakt::api_url(&url) || url.path().starts_with("/oauth/") {
                return Err(Failure::Invalid);
            }
            Ok(url)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_oauth_goes_to_auth_host() {
        for route in ["oauth/token", "oauth/revoke"] {
            assert_eq!(
                account_url(route, false).unwrap().host_str(),
                Some("auth.trakt.tv")
            );
            assert!(account_url(route, true).is_err());
        }
        assert_eq!(
            account_url("users/settings", true).unwrap().host_str(),
            Some("api.trakt.tv")
        );
    }
}
