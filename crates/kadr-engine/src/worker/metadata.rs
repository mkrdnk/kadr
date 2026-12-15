use std::{
    fs::{self, DirBuilder, File},
    io::{Read, Write},
};

use serde::{Serialize, de::DeserializeOwned};

use super::*;

// Fixed slots bound the number of records without a database or startup scan.
// The Home shelves have their own slot so later browsing cannot evict them.
const SLOTS: u8 = 128;
const MAX_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const HOME: &str = "trakt:home";

#[derive(Clone)]
pub(super) struct Cache(PathBuf);

impl Cache {
    pub(super) fn new(paths: &AppPaths) -> Self {
        Self(paths.app_cache_dir().join("metadata-v1"))
    }

    fn slot(&self, key: &str, digest: &[u8]) -> PathBuf {
        if key == HOME {
            self.0.join("home")
        } else {
            self.0.join(format!("slot-{:03}", digest[0] % SLOTS))
        }
    }

    fn directory(&self, create: bool) -> Option<()> {
        for path in [self.0.parent()?, self.0.as_path()] {
            if create {
                let mut builder = DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                match builder.create(path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(_) => return None,
                }
            }
            let metadata = fs::symlink_metadata(path).ok()?;
            if !metadata.is_dir() {
                return None;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o077 != 0 {
                    return None;
                }
            }
        }
        Some(())
    }

    pub(super) fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.directory(false)?;
        let digest = Sha256::digest(key);
        let path = self.slot(key, &digest);
        if !fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        File::open(path)
            .ok()?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX_BYTES {
            return None;
        }
        serde_json::from_slice(bytes.strip_prefix(&digest[..])?).ok()
    }

    pub(super) fn put(&self, key: &str, value: &impl Serialize) -> Option<()> {
        let digest = Sha256::digest(key);
        let bytes = serde_json::to_vec(value).ok()?;
        if (digest.len() + bytes.len()) as u64 > MAX_BYTES {
            return None;
        }
        self.directory(true)?;
        let slot = self.slot(key, &digest);
        let mut staging = tempfile::NamedTempFile::new_in(&self.0).ok()?;
        staging.write_all(&digest).ok()?;
        staging.write_all(&bytes).ok()?;
        staging.persist(slot).ok()?;
        Some(())
    }

    fn fresh(&self, key: &str) -> bool {
        fs::metadata(self.slot(key, &Sha256::digest(key)))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(3600))
    }

    async fn read<T: DeserializeOwned + Send + 'static>(&self, key: String) -> Option<T> {
        let cache = self.clone();
        tokio::task::spawn_blocking(move || cache.get(&key))
            .await
            .ok()
            .flatten()
    }

    async fn write<T: Serialize + Send + 'static>(&self, key: String, value: T) {
        let cache = self.clone();
        let _ = tokio::task::spawn_blocking(move || cache.put(&key, &value)).await;
    }

    pub(super) async fn store_details(&self, details: &MediaDetails) {
        self.write(
            format!("trakt:details:{}", details.media.id),
            details.clone(),
        )
        .await;
    }

    async fn refresh<T, F>(
        &self,
        language: Language,
        key: String,
        allow_cache: bool,
        cancel: &CancellationToken,
        fetch: impl FnOnce(Option<T>) -> F,
        mut deliver: impl FnMut(Update<T>),
    ) where
        T: Clone + PartialEq + Serialize + DeserializeOwned + Send + 'static,
        F: Future<Output = Result<T, kadr_catalog::Error>>,
    {
        let cached: Option<T> = if allow_cache {
            self.read(key.clone()).await
        } else {
            None
        };
        if cancel.is_cancelled() {
            return;
        }
        if let Some(value) = &cached {
            deliver(Update::Cached(value.clone()));
        }
        let result = fetch(cached.clone()).await;
        if cancel.is_cancelled() {
            return;
        }
        let update = match result {
            Ok(fresh) if cached.as_ref() == Some(&fresh) => Update::Unchanged(fresh),
            Ok(fresh) => {
                if allow_cache {
                    self.write(key, fresh.clone()).await;
                }
                Update::Finished(Ok(fresh))
            }
            Err(error) => match cached {
                Some(value) => Update::Unchanged(value),
                None => Update::Finished(Err(settings::catalog_error(language, error))),
            },
        };
        deliver(update);
    }
}

pub(super) enum Update<T> {
    Cached(T),
    Finished(Result<T, String>),
    Unchanged(T),
}

impl<T> Update<T> {
    pub(super) fn result(self) -> Option<Result<T, String>> {
        match self {
            Self::Cached(value) => Some(Ok(value)),
            Self::Finished(result) => Some(result),
            Self::Unchanged(_) => None,
        }
    }
}

impl Worker {
    pub(super) fn refresh_catalog<T, F>(
        &mut self,
        key: String,
        cancel: CancellationToken,
        fetch: impl FnOnce(Arc<Client>, CancellationToken, Option<T>) -> F + Send + 'static,
        answer: impl Fn(Update<T>) -> Option<CatalogAnswer> + Send + 'static,
    ) where
        T: Clone + PartialEq + Serialize + DeserializeOwned + Send + 'static,
        F: Future<Output = Result<T, kadr_catalog::Error>> + Send,
    {
        let cache = self.metadata.clone();
        let client = self.catalog.clone();
        let revision = self.catalog_revision;
        let language = self.settings.language;
        let output = self.catalog_results.clone();
        let allow_cache = self.settings.catalog_enabled && self.trakt_id.is_some();
        self.catalog_jobs.spawn(async move {
            let publish_cancel = cancel.clone();
            let deliver = move |update| {
                if let Some(answer) = answer(update) {
                    let _ = output.send(CatalogResult {
                        revision,
                        cancel: publish_cancel.clone(),
                        answer,
                    });
                }
            };
            cache
                .refresh(
                    language,
                    key,
                    allow_cache,
                    &cancel,
                    |cached| fetch(client, cancel.clone(), cached),
                    deliver,
                )
                .await;
        });
    }

    pub(super) fn refresh_details(
        &mut self,
        id: String,
        request: Option<u64>,
        cancel: CancellationToken,
    ) {
        self.detail_refresh.cancel();
        self.detail_refresh = self.shutdown.child_token();
        let refresh = self.detail_refresh.clone();
        let catalog = self.catalog.clone();
        let cache = self.metadata.clone();
        let allow_cache = self.settings.catalog_enabled && self.trakt_id.is_some();
        let revision = self.catalog_revision;
        let language = self.settings.language;
        let output = self.catalog_results.clone();
        self.catalog_jobs.spawn(async move {
            let key = format!("trakt:details:{id}");
            let cached = if allow_cache {
                cache
                    .read::<MediaDetails>(key.clone())
                    .await
                    .filter(|details| details.media.id == id)
            } else {
                None
            };
            if cancel.is_cancelled() {
                return;
            }
            let token = if let Some(media) = &cached {
                let _ = output.send(CatalogResult {
                    revision,
                    cancel: cancel.clone(),
                    answer: CatalogAnswer::Details(request, Ok(Box::new(media.clone()))),
                });
                if cache.fresh(&key) {
                    return;
                }
                // Choosing an episode or a source cancels the initial open but
                // can leave this same card visible while its metadata refreshes.
                refresh
            } else {
                cancel
            };
            let ratings = cached
                .as_ref()
                .map(|details| details.media.external_ratings.clone())
                .unwrap_or_default();
            let result = catalog
                .refresh_details_with_airings(&id, ratings, &token)
                .await;
            if token.is_cancelled() {
                return;
            }
            let answer = match (result, cached) {
                (Ok(fresh), previous) if previous.as_ref() != Some(&fresh) => {
                    cache.store_details(&fresh).await;
                    if previous.is_some() {
                        CatalogAnswer::LibraryDetails(Box::new(fresh))
                    } else {
                        CatalogAnswer::Details(request, Ok(Box::new(fresh)))
                    }
                }
                (Err(error), None) => {
                    CatalogAnswer::Details(request, Err(settings::catalog_error(language, error)))
                }
                (Ok(fresh), Some(_)) => {
                    cache.store_details(&fresh).await;
                    return;
                }
                _ => return,
            };
            let _ = output.send(CatalogResult {
                revision,
                cancel: token,
                answer,
            });
        });
    }

    pub(super) fn cached_details(&self, id: &str) -> Option<MediaDetails> {
        self.metadata
            .get::<MediaDetails>(&format!("trakt:details:{id}"))
            .filter(|details| details.media.id == id)
    }
}

#[derive(Clone, Default, Serialize, serde::Deserialize)]
struct Extras {
    fetched: i64,
    related: Vec<Media>,
    cast: Vec<String>,
}

fn related_titles(id: &str, kind: MediaKind, data: &serde_json::Value) -> Vec<Media> {
    let mut seen = std::collections::HashSet::new();
    data.as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| kadr_catalog::account::media(row, kind))
        .filter(|m| m.id != id && seen.insert(m.id.clone()))
        .take(6)
        .collect()
}

fn actors(data: &serde_json::Value) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    data["cast"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let person = &row["person"];
            let name = person["name"].as_str()?.trim();
            (!name.is_empty() && seen.insert(person["ids"]["trakt"].as_u64()?))
                .then(|| name.to_owned())
        })
        .take(8)
        .collect()
}

impl Worker {
    pub(super) fn load_extras(&mut self, id: &str) {
        if !self.settings.catalog_enabled || self.trakt_id.is_none() {
            return;
        }
        let Some((kind, number)) = kadr_catalog::account::identity(id) else {
            return;
        };
        let collection = if kind == MediaKind::Movie {
            "movies"
        } else {
            "shows"
        };
        let id = id.to_owned();
        let cache = self.metadata.clone();
        let catalog = self.catalog.clone();
        let events = self.events.clone();
        let cancel = self.detail_refresh.clone();
        self.catalog_jobs.spawn(async move {
            let key = format!("trakt:extras:{id}");
            let mut extras = cache.read::<Extras>(key.clone()).await.unwrap_or_default();
            if now() - extras.fetched > 86400 {
                let base = format!("{collection}/{number}");
                let related = format!("{base}/related?extended=full,images&limit=6");
                let people = format!("{base}/people");
                let (titles, credits) = tokio::select! {
                    _ = cancel.cancelled() => return,
                    result = async {
                        tokio::join!(
                            catalog.account(&related, None, None),
                            catalog.account(&people, None, None)
                        )
                    } => result,
                };
                if titles.is_ok() && credits.is_ok() {
                    extras.fetched = now();
                }
                if let Ok(reply) = titles {
                    extras.related = related_titles(&id, kind, &reply.data);
                }
                if let Ok(reply) = credits {
                    extras.cast = actors(&reply.data);
                }
                if extras.fetched > 0 {
                    cache.write(key, extras.clone()).await;
                }
            }
            if !cancel.is_cancelled() {
                let _ = events.unbounded_send(Event::Extras {
                    id,
                    related: extras.related,
                    cast: extras.cast,
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn related_titles_and_people_are_unique_and_exclude_the_current_title() {
        let data = serde_json::json!([{"title":"Same","ids":{"trakt":1}},{"title":"Same","ids":{"trakt":2}},{"title":"Same","ids":{"trakt":2}}]);
        let titles = related_titles("trakt:movie:1", MediaKind::Movie, &data);
        assert_eq!(titles.len(), 1);
        assert_eq!(titles[0].id, "trakt:movie:2");
        let actor = serde_json::json!({"person":{"name":" Actor ","ids":{"trakt":4}}});
        assert_eq!(
            actors(&serde_json::json!({"cast":[actor,actor,{}]})),
            ["Actor"]
        );
        assert!(actors(&serde_json::Value::Null).is_empty());
    }

    #[tokio::test]
    async fn reopened_cache_is_published_before_refresh_and_survives_network_failure() {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_roots(root.path(), root.path(), root.path()).unwrap();
        let cache = Cache::new(&paths);
        cache.put(HOME, &vec!["saved"]).unwrap();
        drop(cache);

        let cache = Cache::new(&paths);
        let (updates, mut events) = mpsc::unbounded_channel();
        let (finish, wait) = tokio::sync::oneshot::channel();
        let refresh = tokio::spawn(async move {
            cache
                .refresh(
                    Language::Russian,
                    HOME.into(),
                    true,
                    &CancellationToken::new(),
                    |_| async move {
                        wait.await.unwrap();
                        Ok(vec![String::from("updated")])
                    },
                    |update| updates.send(update).ok().unwrap(),
                )
                .await;
        });
        let first = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap();
        assert!(matches!(first, Some(Update::Cached(rows)) if rows == ["saved"]));
        finish.send(()).unwrap();
        assert!(
            matches!(events.recv().await, Some(Update::Finished(Ok(rows))) if rows == ["updated"])
        );
        refresh.await.unwrap();

        let cache = Cache::new(&paths);
        let mut events = Vec::new();
        cache
            .refresh(
                Language::Russian,
                HOME.into(),
                true,
                &CancellationToken::new(),
                |_| async { Err::<Vec<String>, _>(kadr_catalog::Error::Network) },
                |update| events.push(update),
            )
            .await;
        assert!(matches!(
            events.as_slice(),
            [Update::Cached(before), Update::Unchanged(after)]
                if before == &["updated"] && after == before
        ));
        assert_eq!(cache.get(HOME), Some(vec![String::from("updated")]));
    }
}
