//! Popcorn and YTS are independent indexes, not metainfo servers.
//! Only a user-initiated source search may send the card's IMDb ID.
use super::*;
use kadr_catalog::popcorn as api;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
struct CachedRelease {
    source: MediaSource,
    file_hint: Option<String>,
    possible_match: bool,
}

fn cache_key(query: &MediaQuery) -> String {
    format!(
        "popcorn:{}:{}",
        query_key(query),
        query.external.imdb_id.as_deref().unwrap_or_default()
    )
}

fn cache_magnet(source: &MediaSource) -> Option<String> {
    let Locator::Magnet(uri) = &source.locator else {
        return None;
    };
    api::resume_magnet(uri, source.info_hash.as_deref()?)
}

pub(super) fn save_releases(cache: &metadata::Cache, query: &MediaQuery, releases: &[MediaSource]) {
    let records = releases
        .iter()
        .take(100)
        .map(|release| {
            let mut source = release.clone();
            source.locator = Locator::Magnet(cache_magnet(release)?);
            source = source.normalize().ok()?;
            Some(CachedRelease {
                file_hint: source.episode_file_hint.take(),
                possible_match: source.possible_match,
                source,
            })
        })
        .collect::<Option<Vec<_>>>();
    if let Some(records) = records {
        cache.put(&cache_key(query), &records);
    }
}

pub(super) fn cached_releases(
    cache: &metadata::Cache,
    query: &MediaQuery,
) -> Option<Vec<MediaSource>> {
    let records = cache.get::<Vec<CachedRelease>>(&cache_key(query))?;
    let empty = records.is_empty();
    let releases = records
        .into_iter()
        .take(100)
        .filter_map(|record| {
            let mut source = record.source;
            source.episode_file_hint = record.file_hint;
            source.possible_match = record.possible_match;
            (source.external.imdb_id == query.external.imdb_id
                && source.episode == query.episode
                && cache_magnet(&source).is_some_and(|uri| source.locator == Locator::Magnet(uri))
                && api::accepts(&source))
            .then_some(source)
        })
        .collect();
    let rows = matched(query, api::ID, releases);
    (empty || !rows.is_empty()).then_some(rows)
}

#[cfg(test)]
#[test]
fn cached_release_discards_provider_magnet_parameters_and_is_scoped_to_imdb() {
    let root = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_roots(root.path(), root.path(), root.path()).unwrap();
    let query = MediaQuery {
        media_id: "trakt:movie:1".into(),
        kind: MediaKind::Movie,
        title: "Big Buck Bunny".into(),
        original_title: None,
        year: Some(2008),
        external: kadr_core::catalog::ExternalMetadata {
            imdb_id: Some("tt1254207".into()),
            ..Default::default()
        },
        episode: None,
    };
    let hash = "0123456789012345678901234567890123456789";
    let uri = format!("magnet:?xt=urn:btih:{hash}&dn=test-release");
    let mut source = MediaSource::new(
        api::ID,
        Locator::Magnet(uri),
        query.title.clone(),
        query.kind,
    )
    .unwrap();
    source.release_title = Some("Big Buck Bunny [2008, 1080p]".into());
    source.year = query.year;
    source.external = query.external.clone();
    source.seeds = Some(12);
    let source = match_source(&query, source).unwrap();
    assert!(api::accepts(&source));
    save_releases(&metadata::Cache::new(&paths), &query, &[source]);
    let cache = metadata::Cache::new(&paths);
    let cached = cached_releases(&cache, &query).unwrap();
    assert_eq!(cached[0].seeds, Some(12));
    assert_eq!(
        cached[0].locator,
        Locator::Magnet(format!("magnet:?xt=urn:btih:{hash}"))
    );
    let mut different_title = query;
    different_title.external.imdb_id = Some("tt0000001".into());
    assert!(cached_releases(&cache, &different_title).is_none());
}

pub(super) struct Provider {
    pub index: api::Index,
    pub proxy: Option<String>,
    pub language: Language,
}

impl SourceProvider for Provider {
    fn id(&self) -> &str {
        self.index.id()
    }
    fn name(&self) -> &str {
        self.index.name()
    }
    fn supports(&self, query: &MediaQuery) -> bool {
        self.index.supports(query)
    }
    fn validate(&self) -> Result<(), ProviderError> {
        if self
            .proxy
            .as_deref()
            .is_none_or(kadr_core::proxy::is_valid_endpoint)
        {
            Ok(())
        } else {
            Err(ProviderError::Failed(
                self.language
                    .text(
                        "Проверьте адрес прокси каталога.",
                        "Check the catalog proxy address.",
                    )
                    .into(),
            ))
        }
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(21)
    }
    fn accepts(&self, offer: &MediaSource) -> bool {
        self.index.accepts(offer)
    }
    fn search<'a>(&'a self, query: &'a MediaQuery, cancel: &'a CancellationToken) -> Search<'a> {
        Box::pin(async move {
            api::Client::new(self.proxy.as_deref())
                .map_err(|error| provider_error(self.language, error))?
                .search_index(self.index, query, now(), cancel)
                .await
                .map(Into::into)
                .map_err(|error| provider_error(self.language, error))
        })
    }
}

fn provider_error(language: Language, error: api::Error) -> ProviderError {
    let message = match error {
        api::Error::Timeout => return ProviderError::Timeout,
        api::Error::Http(401 | 403) => language.text(
            "Сервер запретил доступ к индексу.",
            "The server denied access to the index.",
        ),
        api::Error::Http(300..=399) => language.text(
            "Индекс перенаправил запрос на неподдерживаемый адрес.",
            "The index redirected to an unsupported address.",
        ),
        api::Error::RateLimited => language.text(
            "Сервер ограничил частоту запросов. Повторите позже.",
            "The server rate-limited the request. Try again later.",
        ),
        api::Error::Network => language.text(
            "Нет соединения с индексом. Проверьте сеть и прокси каталога.",
            "Couldn’t connect to the index. Check the network and catalog proxy.",
        ),
        api::Error::Http(status) => {
            return ProviderError::Failed(crate::localized_format!(
                language,
                "Индекс вернул HTTP {status}.",
                "The index returned HTTP {status}."
            ));
        }
        api::Error::InvalidResponse | api::Error::TooLarge => language.text(
            "Не удалось прочитать список раздач.",
            "Couldn’t read the release list.",
        ),
        _ => return ProviderError::Failed(error.to_string()),
    };
    ProviderError::Failed(message.into())
}

impl Worker {
    pub(super) async fn select_popcorn(&mut self, offer: &MediaSource, cancel: CancellationToken) {
        let language = self.settings.language;
        self.selection = None;
        self.send(Event::TorrentFiles(Vec::new()));
        self.send(Event::SourceSelected {
            manual_torrent: false,
            kind: None,
            title: String::new(),
            playable: false,
            suggested_filename: String::new(),
        });
        if !self.settings.catalog_enabled
            || !self.settings.network.torrents_enabled
            || (!self.popcorn_only && !self.source_preferences.popcorn_enabled)
        {
            self.source_error(
                Level::Error,
                language.text(
                    "Доступ к индексу выключен. Проверьте настройки и обновите источники.",
                    "Index access is disabled. Check Settings and refresh sources.",
                ),
            );
            return;
        }
        let index = if offer.provider == api::YTS_ID {
            api::Index::Yts
        } else {
            api::Index::Popcorn
        };
        let uri = match &offer.locator {
            Locator::Magnet(uri) if index.accepts(offer) => uri,
            _ => {
                self.source_error(
                    Level::Error,
                    language.text(
                        "Некорректная ссылка на выбранную раздачу.",
                        "Invalid link for the selected release.",
                    ),
                );
                return;
            }
        };
        let options = match self.torrent_options() {
            Ok(options) => options,
            Err(error) => {
                self.source_error(Level::Error, &error.to_string());
                return;
            }
        };
        self.send(Event::SourcesState(AsyncState::Loading));
        self.status(
            Level::Info,
            language.text(
                "Получаем список файлов раздачи от пиров…",
                "Getting the release’s file list from peers…",
            ),
        );
        let result = tokio::time::timeout(
            Duration::from_secs(45),
            PreparedTorrent::from_magnet(uri, options, cancel.clone()),
        )
        .await;
        if cancel.is_cancelled() {
            return;
        }
        let message = match result {
            Ok(Ok(prepared)) if offer.info_hash.as_deref() == Some(prepared.info_hash.as_str()) => {
                let file_id = match offer.episode_file_hint.as_deref() {
                    Some(hint) => match unique_video_hint(&prepared.files, hint, offer.episode) {
                        Some(id) => Some(id),
                        None if self.popcorn_only => None,
                        None => {
                            self.source_error(
                                Level::Error,
                                language.text(
                                    "Выберите другую раздачу для этого эпизода.",
                                    "Choose another release for this episode.",
                                ),
                            );
                            return;
                        }
                    },
                    None => None,
                };
                // Reopen the same verified swarm and file after restart. Persist
                // only the content hash and approved public announce endpoints.
                let origin = if self.popcorn_only {
                    let Some(source) = api::resume_magnet(uri, &prepared.info_hash)
                        .and_then(|magnet| ManualSource::parse_link(&magnet).ok())
                    else {
                        self.source_error(
                            Level::Error,
                            language.text(
                                "Некорректный идентификатор раздачи.",
                                "Invalid release identifier.",
                            ),
                        );
                        return;
                    };
                    Origin::Manual {
                        imported: false,
                        source,
                        prepared: Some(Arc::new(prepared)),
                    }
                } else {
                    Origin::RemoteTorrent {
                        prepared: Arc::new(prepared),
                        kind: SourceKind::Magnet,
                    }
                };
                self.finish_selection(Selection {
                    origin,
                    file_id,
                    indexed_seeds: offer.seeds,
                    title: format!("{} · BitTorrent", index.name()),
                    filename: "video.mp4".into(),
                    target: None,
                });
                return;
            }
            Ok(Ok(_)) => language.text(
                "Метаданные не соответствуют выбранной раздаче.",
                "The metadata doesn’t match the selected release.",
            ),
            Ok(Err(_)) => language.text(
                "Не удалось получить список файлов. Выберите другую раздачу.",
                "Couldn’t retrieve the file list. Choose another release.",
            ),
            Err(_) => language.text(
                "За 45 секунд не удалось получить список файлов от пиров. Выберите другую раздачу.",
                "Peers didn’t provide the file list within 45 seconds. Choose another release.",
            ),
        };
        self.source_error(Level::Error, message);
    }
}

pub(in crate::worker) fn unique_video_hint(
    files: &[kadr_torrent::TorrentFile],
    hint: &str,
    target: Option<kadr_core::torrent::EpisodeNumber>,
) -> Option<usize> {
    let target = target?;
    let hint = TorrentRelativePath::new(hint).ok()?;
    let mut matches = files.iter().filter_map(|file| {
        if !file.relative_filename.ends_with(hint.as_path()) {
            return None;
        }
        let path = TorrentRelativePath::new(
            file.relative_filename
                .to_str()?
                .replace(std::path::MAIN_SEPARATOR, "/"),
        )
        .ok()?;
        let video = kadr_core::torrent::VideoCandidate::from_file(
            kadr_core::torrent::FileIndex(file.id.try_into().ok()?),
            path,
            file.len,
        )?;
        Some(video)
    });
    let video = matches.next()?;
    if matches.next().is_some() || video.size() == 0 {
        return None;
    }
    match video.episode() {
        EpisodeRecognition::Ambiguous(_) => None,
        EpisodeRecognition::Recognized(number) if *number != target => None,
        _ => Some(video.index().0.try_into().ok()?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episode_file_mapping_never_uses_pack_order_or_an_ambiguous_basename() {
        let ep = kadr_core::torrent::EpisodeNumber::new(1, 2);
        let files = [
            "A/01.mkv",
            "A/02.mkv",
            "B/02.mkv",
            "A/S01E03.mkv",
            "A/02.txt",
        ]
        .into_iter()
        .enumerate()
        .map(|(id, path)| kadr_torrent::TorrentFile {
            id,
            relative_filename: PathBuf::from(path),
            len: 4096,
        })
        .collect::<Vec<_>>();
        assert_eq!(unique_video_hint(&files, "A/02.mkv", ep), Some(1));
        assert_eq!(unique_video_hint(&files, "02.mkv", ep), None);
        assert_eq!(unique_video_hint(&files, "S01E03.mkv", ep), None);
        assert_eq!(unique_video_hint(&files, "../02.mkv", ep), None);
        assert_eq!(unique_video_hint(&files, "A/02.txt", ep), None);
        assert_eq!(unique_video_hint(&files, "missing.mkv", ep), None);
    }

    #[test]
    fn episode_hint_rejects_duplicate_videos_before_using_episode_markers() {
        let files = ["A/S01E02.mkv", "B/S01E02.mkv"]
            .into_iter()
            .enumerate()
            .map(|(id, path)| kadr_torrent::TorrentFile {
                id,
                relative_filename: PathBuf::from(path),
                len: 4096,
            })
            .collect::<Vec<_>>();
        let ep = kadr_core::torrent::EpisodeNumber::new(1, 2);
        assert_eq!(unique_video_hint(&files, "S01E02.mkv", ep), None);
        assert_eq!(unique_video_hint(&files, "A/S01E02.mkv", ep), Some(0));
        let mut empty = files[0].clone();
        empty.len = 0;
        assert_eq!(unique_video_hint(&[empty], "A/S01E02.mkv", ep), None);
    }
}
