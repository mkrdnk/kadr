//! Explicit, read-only Trakt metadata requests. No automatic media sources.
//! The desktop supplies the public application Client ID from local preferences.
//! Construction is offline; missing/invalid configuration is reported only after
//! the caller's consent and cancellation gates, on an explicit request.
//!
//! `Client::catalog` requests bounded server-ranked popular/trending pages with
//! genre/year filters; `Client::genres` loads official labels and slugs. Home
//! `browse` and `search` retain their original first-page behavior. Details use
//! optional `ratings?extended=all` enrichment, preserving the card on failure.
//! Episode screenshots remain absent unless the returned URL passes the existing
//! public image allowlist: official docs currently give no episode path example.
#![forbid(unsafe_code)]

mod browse;
mod catalog;
pub mod commons;
pub mod popcorn;
pub mod rutracker;
pub mod torznab;
mod trakt;

pub use browse::BrowseCatalog;
pub use catalog::{CatalogPage, CatalogQuery, CatalogSort, Genre, YearRange};
pub use trakt::is_public_catalog_image;

use kadr_core::catalog::{Episode, ExternalRating, Media, MediaKind};
use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fmt, time::Duration};
pub use tokio_util::sync::CancellationToken;
use url::Url;

const BODY_LIMIT: usize = 4 * 1024 * 1024;
const SEARCH_LIMIT: usize = 20;
const TRAKT: &str = "https://api.trakt.tv";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// Details and the release dates from the same Trakt response. Older cached
/// cards have no dates, and their episodes remain browsable.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MediaDetails {
    #[serde(flatten)]
    pub media: Media,
    #[serde(default)]
    pub episode_airings: Option<Vec<EpisodeAiring>>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EpisodeAiring {
    pub season: u16,
    pub number: u16,
    /// Validated UTC Unix timestamp in seconds.
    pub first_aired_at: i64,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// A privacy switch: disabled clients never issue metadata requests.
    pub enabled: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Errors contain no Client IDs, URLs, queries, bodies, or nested HTTP errors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Disabled,
    Cancelled,
    MissingClientId,
    InvalidQuery,
    InvalidCatalogQuery,
    InvalidId,
    NotFound,
    Network,
    Timeout,
    RateLimited,
    Http(u16),
    TooLarge,
    InvalidResponse,
}

impl Error {
    pub fn message(&self, language: kadr_core::language::Language) -> String {
        let message = match self {
            Self::Disabled => language.text("Включите онлайн-каталог в настройках.", "Enable the online catalog in Settings."),
            Self::Cancelled => language.text("Запрос к каталогу отменён.", "The catalog request was cancelled."),
            Self::MissingClientId => language.text(
                "Каталог Trakt не настроен. Укажите публичный Client ID приложения в настройках Kadr. [TRAKT_MISSING_CLIENT_ID]",
                "Trakt is not configured. Set the public application Client ID in Kadr settings. [TRAKT_MISSING_CLIENT_ID]",
            ),
            Self::InvalidQuery => language.text("Введите название длиной от 1 до 200 символов.", "Enter a title between 1 and 200 characters long."),
            Self::InvalidCatalogQuery => language.text("Каталог не поддерживает выбранные фильтры или номер страницы.", "The catalog doesn’t support the selected filters or page number."),
            Self::InvalidId => language.text("Некорректный идентификатор карточки.", "Invalid title ID."),
            Self::NotFound => language.text("Эта карточка сейчас недоступна.", "This title is unavailable."),
            Self::Network => {
                language.text("Не удалось связаться с каталогом. Проверьте подключение и повторите поиск.", "Couldn’t reach the catalog. Check your connection and try again.")
            }
            Self::Timeout => {
                language.text("Каталог не успел ответить. Попробуйте ещё раз.", "The catalog request timed out. Try again.")
            }
            Self::RateLimited => {
                language.text("Слишком много запросов к каталогу. Подождите несколько секунд и попробуйте снова.", "Too many catalog requests. Wait a few seconds and try again.")
            }
            Self::Http(status @ (401 | 403)) => {
                return kadr_core::localized_format!(
                    language,
                    "Trakt отклонил запрос (HTTP {status}). Проверьте Client ID в настройках Kadr.",
                    "Trakt rejected the request (HTTP {status}). Check the Client ID in Kadr settings."
                );
            }
            Self::Http(status) => {
                return kadr_core::localized_format!(
                    language,
                    "Каталог вернул ошибку HTTP {status}. Попробуйте позже.",
                    "The catalog returned HTTP {status}. Try again later."
                );
            }
            Self::TooLarge => language.text("Ответ каталога слишком большой. Попробуйте уточнить запрос.", "The catalog response is too large. Try a more specific query."),
            Self::InvalidResponse => language.text("Не удалось прочитать ответ каталога. Попробуйте позже.", "Couldn’t read the catalog response. Try again later."),
        };
        message.to_owned()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message(kadr_core::language::Language::default()))
    }
}

impl std::error::Error for Error {}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    options: Options,
    client_id: Option<HeaderValue>,
    #[cfg(test)]
    fixture_origin: Option<Url>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("options", &self.options)
            .field("client_id", &"[redacted]")
            .finish_non_exhaustive()
    }
}

impl Client {
    /// No network activity. A missing or invalid Client ID does not prevent startup.
    pub fn new(options: Options) -> Result<Self, Error> {
        Self::new_with_proxy(options, None)
    }

    /// Construct offline with an optional unauthenticated proxy endpoint.
    /// `None` retains reqwest's implicit proxy defaults. An explicit proxy
    /// replaces those defaults, with no direct fallback if it fails.
    pub fn new_with_proxy(options: Options, proxy: Option<&str>) -> Result<Self, Error> {
        Self::with_settings(options, proxy, None)
    }

    pub fn with_settings(
        options: Options,
        proxy: Option<&str>,
        trakt_client_id: Option<&str>,
    ) -> Result<Self, Error> {
        let mut http = reqwest::Client::builder()
            .user_agent("kadr/0.1 (desktop catalog; explicit user requests)")
            .connect_timeout(Duration::from_secs(5))
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none());
        if let Some(endpoint) = proxy {
            http = http.no_proxy().proxy(explicit_proxy(endpoint)?);
        }
        let http = http.build().map_err(|_| Error::Network)?;
        Ok(Self {
            http,
            options,
            client_id: trakt_client_id.and_then(client_id),
            #[cfg(test)]
            fixture_origin: None,
        })
    }

    fn ready(&self, cancel: &CancellationToken) -> Result<(), Error> {
        if !self.options.enabled {
            return Err(Error::Disabled);
        }
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if self.client_id.is_none() {
            return Err(Error::MissingClientId);
        }
        Ok(())
    }

    /// Search the first movie and show pages, preferring exact titles without
    /// issuing extra requests. Trakt's primary title is retained as supplied.
    /// A failed endpoint may leave nonempty results from the other endpoint.
    pub async fn search(
        &self,
        query: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<Media>, Error> {
        self.refresh_search(query, Vec::new(), cancel).await
    }

    pub async fn refresh_search(
        &self,
        query: &str,
        previous: Vec<Media>,
        cancel: &CancellationToken,
    ) -> Result<Vec<Media>, Error> {
        self.ready(cancel)?;
        let query = query.trim();
        if query.is_empty() || query.chars().count() > 200 || query.chars().any(char::is_control) {
            return Err(Error::InvalidQuery);
        }
        let (movies, shows) = previous
            .into_iter()
            .partition(|media| media.kind == MediaKind::Movie);
        let previous = BrowseCatalog { movies, shows };
        let (movies, shows) = self.lists("search", Some(query), previous, cancel).await?;
        let mut media: Vec<_> = movies.into_iter().chain(shows).collect();
        let exact = trakt::matching_title(query);
        media.sort_by_key(|media| trakt::matching_title(&media.title) != exact);
        Ok(media)
    }

    /// Complete numbered episodes, including specials (season 0), or an error.
    /// At most 100 seasons, 1,000 episodes per season and 20,000 total, using
    /// one bounded seasons-with-episodes request. Oversized or inconsistent collections
    /// fail rather than silently returning an incomplete successful episode list.
    pub async fn details(&self, id: &str, cancel: &CancellationToken) -> Result<Media, Error> {
        self.refresh_details(id, Vec::new(), cancel).await
    }

    pub async fn refresh_details(
        &self,
        id: &str,
        previous_ratings: Vec<ExternalRating>,
        cancel: &CancellationToken,
    ) -> Result<Media, Error> {
        self.refresh_details_with_airings(id, previous_ratings, cancel)
            .await
            .map(|details| details.media)
    }

    pub async fn refresh_details_with_airings(
        &self,
        id: &str,
        previous_ratings: Vec<ExternalRating>,
        cancel: &CancellationToken,
    ) -> Result<MediaDetails, Error> {
        self.ready(cancel)?;
        let (kind, number) = trakt::provider_id(id)?;
        let data = self
            .json(
                trakt::endpoint(&[trakt::kind_path(kind), &number.to_string()])?,
                cancel,
            )
            .await?;
        if data["ids"]["trakt"].as_u64() != Some(number) {
            return Err(Error::InvalidResponse);
        }
        let mut media = trakt::media(&data, kind).ok_or(Error::NotFound)?;
        let mut episode_airings = None;
        if kind == MediaKind::Series {
            let (episodes, airings) = self.episode_details(id, cancel).await?;
            media.episodes = episodes;
            episode_airings = Some(airings);
        }
        // Ratings are optional enrichment, not a prerequisite for keeping the
        // successfully loaded card. Cancellation still terminates the request.
        let mut ratings_url =
            trakt::endpoint(&[trakt::kind_path(kind), &number.to_string(), "ratings"])?;
        ratings_url.set_query(Some("extended=all"));
        media.external_ratings = match self.json(ratings_url, cancel).await {
            Ok(ratings) => trakt::external_ratings(&ratings, kind),
            Err(_) => previous_ratings,
        };
        self.ready(cancel)?;
        Ok(MediaDetails {
            media,
            episode_airings,
        })
    }

    /// Fetch only episode metadata when an opened local snapshot predates the
    /// release dates or the details cache has been evicted.
    pub async fn episode_details(
        &self,
        id: &str,
        cancel: &CancellationToken,
    ) -> Result<(Vec<Episode>, Vec<EpisodeAiring>), Error> {
        self.ready(cancel)?;
        let (kind, number) = trakt::provider_id(id)?;
        if kind != MediaKind::Series {
            return Err(Error::InvalidId);
        }
        let mut url = trakt::endpoint(&["shows", &number.to_string(), "seasons"])?;
        url.set_query(Some("extended=episodes,full"));
        trakt::episodes_with_airings(&self.json(url, cancel).await?)
    }

    async fn json(&self, url: Url, cancel: &CancellationToken) -> Result<Value, Error> {
        Ok(self.json_response(url, cancel).await?.data)
    }

    async fn json_response(
        &self,
        url: Url,
        cancel: &CancellationToken,
    ) -> Result<JsonResponse, Error> {
        self.ready(cancel)?;
        if !trakt::api_url(&url) {
            return Err(Error::InvalidResponse);
        }
        // Test-only loopback transport. The production destination is never configurable.
        #[cfg(test)]
        let url = if let Some(origin) = &self.fixture_origin {
            let mut local = origin.clone();
            local.set_path(url.path());
            local.set_query(url.query());
            local
        } else {
            url
        };
        let request = self
            .http
            .get(url)
            .header("content-type", "application/json")
            .header("trakt-api-version", "2")
            .header(
                "trakt-api-key",
                self.client_id.clone().ok_or(Error::MissingClientId)?,
            );
        self.transport_response(request, cancel).await
    }

    #[cfg(test)]
    async fn transport(
        &self,
        request: reqwest::RequestBuilder,
        cancel: &CancellationToken,
    ) -> Result<Value, Error> {
        Ok(self.transport_response(request, cancel).await?.data)
    }

    async fn transport_response(
        &self,
        request: reqwest::RequestBuilder,
        cancel: &CancellationToken,
    ) -> Result<JsonResponse, Error> {
        self.ready(cancel)?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = tokio::time::timeout(REQUEST_TIMEOUT, read_json(request)) => {
                self.ready(cancel)?;
                result.map_err(|_| Error::Timeout)?
            }
        }
    }
}

fn explicit_proxy(endpoint: &str) -> Result<reqwest::Proxy, Error> {
    if !kadr_core::proxy::is_valid_endpoint(endpoint) {
        return Err(Error::Network);
    }
    reqwest::Proxy::all(endpoint).map_err(|_| Error::Network)
}

fn client_id(raw: &str) -> Option<HeaderValue> {
    if !kadr_core::catalog::valid_trakt_client_id(raw) {
        return None;
    }
    let mut header = HeaderValue::from_str(raw).ok()?;
    header.set_sensitive(true);
    Some(header)
}

struct JsonResponse {
    data: Value,
    headers: reqwest::header::HeaderMap,
}

async fn read_json(request: reqwest::RequestBuilder) -> Result<JsonResponse, Error> {
    let mut response = request.send().await.map_err(network_error)?;
    match response.status().as_u16() {
        200 => {}
        404 => return Err(Error::NotFound),
        429 => return Err(Error::RateLimited),
        status => return Err(Error::Http(status)),
    }
    if response
        .content_length()
        .is_some_and(|size| size > BODY_LIMIT as u64)
    {
        return Err(Error::TooLarge);
    }
    let headers = response.headers().clone();
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        if chunk.len() > BODY_LIMIT - body.len() {
            return Err(Error::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(JsonResponse {
        data: serde_json::from_slice(&body).map_err(|_| Error::InvalidResponse)?,
        headers,
    })
}

fn network_error(error: reqwest::Error) -> Error {
    if error.is_timeout() {
        Error::Timeout
    } else {
        Error::Network
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod proxy_tests;
