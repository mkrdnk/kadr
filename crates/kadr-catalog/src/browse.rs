use super::*;
use serde::{Deserialize, Serialize};

/// Trakt's first trending movie and show pages, in provider order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct BrowseCatalog {
    pub movies: Vec<Media>,
    pub shows: Vec<Media>,
}

impl Client {
    /// On demand only: no crawling, pagination, recommendations or demo fallback.
    pub async fn browse(&self, cancel: &CancellationToken) -> Result<BrowseCatalog, Error> {
        self.refresh_browse(BrowseCatalog::default(), cancel).await
    }

    /// Keep a previously loaded shelf if only the other endpoint succeeds.
    pub async fn refresh_browse(
        &self,
        previous: BrowseCatalog,
        cancel: &CancellationToken,
    ) -> Result<BrowseCatalog, Error> {
        self.ready(cancel)?;
        let (movies, shows) = self.lists("trending", None, previous, cancel).await?;
        Ok(BrowseCatalog { movies, shows })
    }

    pub(super) async fn lists(
        &self,
        operation: &str,
        query: Option<&str>,
        previous: BrowseCatalog,
        cancel: &CancellationToken,
    ) -> Result<(Vec<Media>, Vec<Media>), Error> {
        let (movies, shows) = tokio::join!(
            self.list(MediaKind::Movie, operation, query, cancel),
            self.list(MediaKind::Series, operation, query, cancel),
        );
        // Cancellation must not become partial success from the completed endpoint.
        self.ready(cancel)?;
        match (movies, shows) {
            (Ok(movies), Ok(shows)) => Ok((movies, shows)),
            (Ok(movies), Err(_)) if !movies.is_empty() || !previous.shows.is_empty() => {
                Ok((movies, previous.shows))
            }
            (Err(_), Ok(shows)) if !shows.is_empty() || !previous.movies.is_empty() => {
                Ok((previous.movies, shows))
            }
            (Err(error), _) | (_, Err(error)) => Err(error),
        }
    }

    async fn list(
        &self,
        kind: MediaKind,
        operation: &str,
        query: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Vec<Media>, Error> {
        let url = trakt::list_url(kind, operation, query)?;
        trakt::list(&self.json(url, cancel).await?, kind)
    }
}
