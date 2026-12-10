use std::cmp::Reverse;

use futures_util::stream;
use kadr_core::torrent::EpisodeNumber;
use kadr_torrent::engine::EngineOptions;

use super::*;
use crate::SourceCandidate;

fn no_file(language: Language) -> &'static str {
    language.text(
        "В раздаче нет единственного подходящего видеофайла. Выберите другую раздачу.",
        "This release doesn’t contain a single matching video file. Choose another release.",
    )
}
fn no_replay(language: Language) -> &'static str {
    language.text("Некоторые источники нельзя возобновить после перезапуска, поэтому они недоступны для загрузки.", "Some sources can’t resume after a restart and are unavailable to download.")
}

#[derive(Clone)]
pub(super) struct Offer {
    source: MediaSource,
    provider_name: String,
    tracker_magnet: Option<String>,
}

pub(super) struct TargetQuery {
    pub(super) target: PlaybackTarget,
    pub(super) query: MediaQuery,
    pub(super) providers: Vec<Arc<dyn SourceProvider>>,
    pub(super) torrents_enabled: bool,
}

impl Offer {
    pub(super) fn row(&self, handle: usize) -> SourceCandidate {
        SourceCandidate::from_source(handle, &self.source, self.provider_name.clone())
    }
}

pub(super) async fn discover(
    queries: Vec<TargetQuery>,
    preferences: &RankPreferences,
    resolver: &ResolveOffer,
    cancel: &CancellationToken,
) -> Found {
    let results = stream::iter(queries)
        .map(|query| search_target(resolver.language, query, preferences, cancel))
        .buffered(3)
        .collect::<Vec<_>>()
        .await;
    let mut found = Found::default();
    for (target, offers, issues) in results {
        found.targets.push((target, offers));
        found.issues.extend(issues);
    }
    if found.targets.len() > 1 {
        found.common = find_common(&found.targets, resolver, cancel).await;
    }
    found
}

async fn search_target(
    language: Language,
    input: TargetQuery,
    preferences: &RankPreferences,
    cancel: &CancellationToken,
) -> (PlaybackTarget, Vec<Offer>, Vec<DownloadSourceIssue>) {
    let TargetQuery {
        target,
        query,
        providers,
        torrents_enabled,
    } = input;
    let mut rows = Vec::new();
    let mut names = HashMap::new();
    let mut magnets = BTreeMap::new();
    let mut failures = Vec::new();
    let mut unsupported = false;
    let mut torrents_disabled = false;
    SourceResolver::search(
        query.clone(),
        providers,
        cancel.clone(),
        |answer| match answer.result {
            Ok(batch) => {
                names.insert(answer.id.clone(), answer.name);
                let mut sources = matched(&query, &answer.id, batch.rows);
                sources.retain(|source| {
                    if !torrents_enabled && !matches!(source.locator, Locator::Http(_)) {
                        torrents_disabled = true;
                        return false;
                    }
                    let supported = replayable_offer(source);
                    unsupported |= !supported;
                    supported
                });
                if answer.id == "rutracker" {
                    magnets.extend(batch.tracker_magnets);
                }
                rows.extend(sources);
            }
            Err(error) => failures.push((
                matches!(error, ProviderError::Login(_)),
                format!("{} · {}", answer.name, error.message(language)),
            )),
        },
    )
    .await;
    let rows = rank_renditions(rows, preferences)
        .into_iter()
        .map(|source| {
            let tracker_magnet = match source.locator {
                Locator::RuTracker(topic) => magnets.get(&topic).cloned(),
                _ => None,
            };
            let provider_name = names.get(&source.provider).cloned().unwrap_or_default();
            Offer {
                source,
                tracker_magnet,
                provider_name,
            }
        })
        .collect::<Vec<_>>();

    let mut issues = Vec::new();
    if unsupported {
        issues.push(issue(target.episode, no_replay(language)));
    }
    if torrents_disabled {
        issues.push(issue(
            target.episode,
            language.text(
                "Для загрузки раздачи включите BitTorrent в настройках.",
                "Enable BitTorrent in Settings to download releases.",
            ),
        ));
    }
    failures.sort();
    issues.extend(
        failures
            .into_iter()
            .filter(|(login_required, _)| rows.is_empty() || *login_required)
            .map(|(_, message)| issue(target.episode, message)),
    );
    if rows.is_empty() {
        issues.push(issue(
            target.episode,
            language.text(
                "Не найдены доступные источники для загрузки.",
                "No sources are available to download.",
            ),
        ));
    }
    (target, rows, issues)
}

fn rank_renditions(rows: Vec<MediaSource>, preferences: &RankPreferences) -> Vec<MediaSource> {
    // Swarm identity alone can be shared by multiple provider-pinned files
    // and audio variants. Deduplicate only compatible choices.
    let mut variants = BTreeMap::<_, Vec<_>>::new();
    for source in rows {
        let rendition = (
            source.resolution,
            source.quality.clone(),
            source.languages.clone(),
            source.audio_codec.clone(),
            source.video_codec.clone(),
            source.episode_file_hint.clone(),
        );
        variants.entry(rendition).or_default().push(source);
    }
    let mut ranked = variants
        .into_values()
        .flat_map(|group| rank_and_dedup(group, preferences))
        .collect::<Vec<_>>();
    let resolution = preferences.resolutions.first().copied();
    let language = preferences.languages.first().map(String::as_str);
    ranked.sort_by_cached_key(|source| {
        let movie = source.is_discovered_movie_torrent();
        (
            source.possible_match,
            Reverse(movie),
            Reverse(source.seeds.filter(|_| movie)),
            playback_preference_rank(resolution, language, source),
            Reverse(source.match_score),
            Reverse(source.resolution),
            source.provider.clone(),
            source.id.clone(),
        )
    });
    ranked
}

fn replayable_offer(offer: &MediaSource) -> bool {
    match &offer.locator {
        Locator::TorrentUrl(_) => false,
        Locator::Http(url) => http_filename(url).is_some(),
        Locator::Magnet(_) | Locator::TorrentFile(_) | Locator::RuTracker(_) => true,
    }
}

fn http_filename(raw: &str) -> Option<String> {
    let source = ManualSource::parse_link(raw).ok()?;
    let url = source.http_url()?;
    if raw.len() > 16 * 1024 || url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    let filename = url.path_segments()?.next_back()?;
    let relative = TorrentRelativePath::new(filename.to_owned()).ok()?;
    VideoCandidate::from_file(FileIndex(0), relative, 1)?;
    Some(filename.to_owned())
}

async fn find_common(
    targets: &[(PlaybackTarget, Vec<Offer>)],
    resolver: &ResolveOffer,
    cancel: &CancellationToken,
) -> Vec<(Offer, Vec<ResolvedDownload>)> {
    let Some((_, first)) = targets.first() else {
        return Vec::new();
    };
    let candidates = first
        .iter()
        .filter_map(|offer: &Offer| {
            if matches!(offer.source.locator, Locator::Http(_)) {
                return None;
            }
            targets
                .iter()
                .map(|(_, offers)| offers.iter().position(|other| same_release(offer, other)))
                .collect::<Option<Vec<_>>>()
        })
        .collect::<Vec<_>>();
    let inspected = stream::iter(candidates.into_iter().enumerate())
        .map(|(rank, indices): (usize, Vec<usize>)| async move {
            let group = targets
                .iter()
                .zip(indices)
                .map(|((target, offers), index)| (target, &offers[index]))
                .collect::<Vec<_>>();
            let (_, representative) = *group.first()?;
            let origin = resolver.origin(representative, cancel).await.ok()?;
            let entries = resolve_common(resolver.language, origin, group)?;
            Some((rank, representative.clone(), entries))
        })
        .buffer_unordered(3);
    tokio::pin!(inspected);
    let mut common = Vec::new();
    // Bound automatic metadata inspection. An unverified pack remains available
    // as an individual choice, where its exact target is verified on request.
    let budget = tokio::time::sleep(Duration::from_secs(20));
    tokio::pin!(budget);
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            () = &mut budget => break,
            result = inspected.next() => match result {
                Some(Some(offer)) => common.push(offer),
                Some(None) => {}
                None => break,
            }
        }
    }
    common.sort_by_key(|(rank, _, _)| *rank);
    common
        .into_iter()
        .map(|(_, offer, entries)| (offer, entries))
        .collect()
}

fn same_release(first: &Offer, second: &Offer) -> bool {
    let left = &first.source;
    let right = &second.source;
    let magnet_agrees = first
        .tracker_magnet
        .as_ref()
        .zip(second.tracker_magnet.as_ref())
        .is_none_or(|(left, right)| left == right);
    let same_locator = match (&left.locator, &right.locator) {
        (Locator::Magnet(_), Locator::Magnet(_)) => {
            left.info_hash.is_some() && left.info_hash == right.info_hash
        }
        (left, right) => left == right,
    };
    same_locator
        && magnet_agrees
        && left.provider == right.provider
        && left.quality == right.quality
        && left.resolution == right.resolution
        && left.languages == right.languages
        && left.audio_codec == right.audio_codec
        && left.video_codec == right.video_codec
}

fn resolve_common(
    language: Language,
    origin: Origin,
    group: Vec<(&PlaybackTarget, &Offer)>,
) -> Option<Vec<ResolvedDownload>> {
    let mut files = HashSet::new();
    group
        .into_iter()
        .map(|(target, offer)| {
            let entry = resolve_entry(language, origin.clone(), target.clone(), offer).ok()?;
            files.insert(entry.selection.file_id?).then_some(entry)
        })
        .collect()
}

pub(super) async fn prepare_choices(
    choices: Vec<Choice>,
    targets: Vec<PlaybackTarget>,
    mut issues: Vec<DownloadSourceIssue>,
    resolver: &ResolveOffer,
    cancel: &CancellationToken,
) -> Prepared {
    let language = resolver.language;
    if let [Choice::Common(entries)] = choices.as_slice() {
        return Prepared {
            entries: entries.as_ref().clone(),
            issues,
        };
    }
    let mut single: HashMap<_, _> = choices
        .into_iter()
        .filter_map(|choice| match choice {
            Choice::Single(target, offer) => Some((target, offer)),
            Choice::Common(_) => None,
        })
        .collect();
    let choices = targets
        .into_iter()
        .map(|target| {
            let offer = single.remove(&target);
            (target, offer)
        })
        .collect::<Vec<_>>();
    let results = stream::iter(choices)
        .map(
            |(target, offer): (PlaybackTarget, Option<Box<Offer>>)| async move {
                let Some(offer) = offer else {
                    return Err(issue(
                        target.episode,
                        language.text(
                            "Источник для загрузки не выбран.",
                            "Select a download source.",
                        ),
                    ));
                };
                let result = async {
                    let origin = resolver.origin(&offer, cancel).await?;
                    resolve_entry(language, origin, target.clone(), &offer)
                }
                .await;
                result.map_err(|message| issue(target.episode, message))
            },
        )
        .buffered(3)
        .collect::<Vec<_>>()
        .await;
    let mut entries = Vec::new();
    for result in results {
        match result {
            Ok(entry) => entries.push(entry),
            Err(issue) => issues.push(issue),
        }
    }
    Prepared { entries, issues }
}

pub(super) struct ResolveOffer {
    language: Language,
    options: Option<EngineOptions>,
    tracker: Option<(tracker::Account, tracker::Vault)>,
}

impl ResolveOffer {
    pub(super) fn new(worker: &Worker, account: tracker::Account) -> Self {
        Self {
            language: worker.settings.language,
            options: worker
                .torrent_options()
                .ok()
                .filter(|options| options.network_enabled),
            tracker: worker
                .tracker_allowed()
                .then(|| (account, worker.tracker_vault.clone())),
        }
    }

    async fn origin(&self, offer: &Offer, cancel: &CancellationToken) -> Result<Origin, String> {
        let language = self.language;
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(language.text("Выбор источника отменён.", "Source selection cancelled.").into()),
            result = tokio::time::timeout(Duration::from_secs(45), self.load_origin(offer, cancel)) =>
                result.unwrap_or_else(|_| Err(language.text("Не удалось вовремя получить список файлов раздачи.", "Timed out while getting the release’s file list.").into())),
        }
    }

    async fn load_origin(
        &self,
        offer: &Offer,
        cancel: &CancellationToken,
    ) -> Result<Origin, String> {
        let language = self.language;
        let source = &offer.source;
        let parse = |uri| {
            ManualSource::parse_link(uri).map_err(|_| {
                language
                    .text("Некорректная ссылка источника.", "Invalid source link.")
                    .to_owned()
            })
        };
        if let Locator::Http(url) = &source.locator {
            return Ok(Origin::Manual {
                imported: false,
                source: parse(url)?,
                prepared: None,
            });
        }
        let options = self.options.clone().ok_or(language.text(
            "Для загрузки раздачи включите BitTorrent в настройках.",
            "Enable BitTorrent in Settings to download releases.",
        ))?;
        let origin = match &source.locator {
            Locator::RuTracker(topic_id) => {
                let (account, vault) = self.tracker.as_ref().ok_or(language.text(
                    "Для загрузки из RuTracker включите каталог и BitTorrent.",
                    "Enable the catalog and BitTorrent to download from RuTracker.",
                ))?;
                let request = offer.tracker_magnet.as_ref().map_or_else(
                    || tracker::SelectionRequest::new(*topic_id),
                    |magnet| tracker::SelectionRequest::with_magnet(*topic_id, magnet.clone()),
                );
                let (kind, prepared) = account
                    .prepare_saved_source(&request, options, Some(vault), cancel)
                    .await
                    .map_err(|error| tracker_error(error).message(language).to_owned())?;
                Origin::RuTracker {
                    topic_id: *topic_id,
                    kind,
                    prepared: Arc::new(prepared),
                }
            }
            Locator::Magnet(uri) => {
                let prepared = PreparedTorrent::from_magnet(uri, options, cancel.clone())
                    .await
                    .map_err(|_| {
                        language.text(
                            "Не удалось получить список файлов от пиров.",
                            "Couldn’t retrieve the file list from peers.",
                        )
                    })?;
                let manual = if matches!(
                    source.provider.as_str(),
                    kadr_catalog::popcorn::ID | kadr_catalog::popcorn::YTS_ID
                ) {
                    let uri =
                        kadr_catalog::popcorn::resume_magnet(uri, prepared.validated_info_hash())
                            .ok_or(language.text(
                            "Некорректный идентификатор раздачи.",
                            "Invalid release identifier.",
                        ))?;
                    parse(&uri)?
                } else {
                    parse(uri)?
                };
                Origin::Manual {
                    imported: false,
                    source: manual,
                    prepared: Some(Arc::new(prepared)),
                }
            }
            Locator::TorrentFile(path) => {
                let manual = ManualSource::torrent_file(path.clone()).map_err(|_| {
                    language.text(
                        "Недопустимый путь к файлу .torrent.",
                        "Invalid path to the .torrent file.",
                    )
                })?;
                let bytes = read_metainfo(language, path)
                    .await
                    .map_err(|error| error.to_string())?;
                let prepared = PreparedTorrent::from_bytes(bytes.into()).map_err(|_| {
                    language.text(
                        "Некорректные метаданные .torrent.",
                        "Invalid .torrent metadata.",
                    )
                })?;
                Origin::Manual {
                    imported: false,
                    source: manual,
                    prepared: Some(Arc::new(prepared)),
                }
            }
            Locator::TorrentUrl(_) => return Err(no_replay(language).into()),
            Locator::Http(_) => unreachable!("HTTP handled above"),
        };
        Ok(origin)
    }
}

fn resolve_entry(
    language: Language,
    origin: Origin,
    target: PlaybackTarget,
    offer: &Offer,
) -> Result<ResolvedDownload, String> {
    let selection = if let Some(prepared) = origin.prepared() {
        if offer
            .source
            .info_hash
            .as_deref()
            .is_some_and(|expected| expected != prepared.validated_info_hash())
        {
            return Err(language
                .text(
                    "Содержимое раздачи изменилось. Повторите поиск.",
                    "The release contents have changed. Search again.",
                )
                .into());
        }
        let files = &prepared.files;
        let file_id = if let Some(key) = target.episode {
            let number = EpisodeNumber::new(key.season, key.episode).ok_or(no_file(language))?;
            if matches!(
                offer.source.provider.as_str(),
                kadr_catalog::popcorn::ID | kadr_catalog::popcorn::YTS_ID
            ) {
                episode::popcorn_file(&offer.source, number, prepared.validated_info_hash(), files)
            } else {
                episode::unique_episode_file(files, number)
            }
        } else {
            let mut candidates = files.iter().filter_map(episode::video_candidate);
            let first = candidates.next().ok_or(no_file(language))?;
            let id = usize::try_from(first.index().0).ok();
            (candidates.next().is_none()
                && matches!(first.episode(), EpisodeRecognition::Unrecognized))
            .then_some(id)
            .flatten()
        }
        .ok_or(no_file(language))?;
        prepared
            .selected_file_coverage(file_id)
            .map_err(|_| no_file(language))?;
        episode::torrent_selection(origin, file_id, offer.source.seeds, target.clone())
            .ok_or(no_file(language))?
    } else {
        let Locator::Http(url) = &offer.source.locator else {
            return Err(no_replay(language).into());
        };
        Selection {
            origin,
            file_id: None,
            indexed_seeds: None,
            title: offer.source.title.clone(),
            filename: http_filename(url).ok_or(no_replay(language))?,
            target: Some(target.clone()),
        }
    };
    let row = offer.row(0);
    let label = |value: Option<String>| {
        value.filter(|text| {
            !text.trim().is_empty()
                && text.len() <= 256
                && !text.contains("://")
                && !text.chars().any(char::is_control)
        })
    };
    Ok(ResolvedDownload {
        target,
        selection,
        quality: label(row.quality),
        language: label(row.language),
    })
}

pub(super) fn verified_copy_identity(entry: &ResolvedDownload) -> bool {
    // Completed records retain the release identity. A path can be replaced
    // and a torrent can contain multiple different renditions of an episode.
    if matches!(&entry.selection.origin, Origin::Manual { source, .. } if source.torrent_path().is_some())
    {
        return false;
    }
    let (Some(torrent), Some(episode)) = (entry.selection.origin.prepared(), entry.target.episode)
    else {
        return true;
    };
    let expected = EpisodeNumber::new(episode.season, episode.episode);
    let mut possible = torrent
        .files
        .iter()
        .filter_map(episode::video_candidate)
        .filter(|file| match file.episode() {
            EpisodeRecognition::Recognized(found) => Some(*found) == expected,
            EpisodeRecognition::Unrecognized => true,
            EpisodeRecognition::Ambiguous(_) => false,
        });
    possible
        .next()
        .is_some_and(|file| usize::try_from(file.index().0).ok() == entry.selection.file_id)
        && possible.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_picker_preserves_different_quality_audio_and_file_hints_for_one_swarm() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let mut english = MediaSource::new(
            kadr_catalog::popcorn::ID,
            Locator::Magnet(format!("magnet:?xt=urn:btih:{hash}")),
            "Fixture",
            MediaKind::Series,
        )
        .unwrap();
        english.episode = EpisodeNumber::new(1, 1);
        english.quality = Some("1080p".into());
        english.resolution = Some(1080);
        english.languages = vec!["en".into()];
        english.episode_file_hint = Some("English/S01E01.mkv".into());
        let mut russian = english.clone();
        russian.quality = Some("720p".into());
        russian.resolution = Some(720);
        russian.languages = vec!["ru".into()];
        russian.episode_file_hint = Some("Russian/S01E01.mkv".into());

        let rows = rank_renditions(
            vec![english.clone(), russian, english],
            &RankPreferences {
                resolutions: vec![720],
                languages: vec!["ru".into()],
            },
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].quality.as_deref(), Some("720p"));
        assert_eq!(rows[0].languages, ["ru"]);
        assert_eq!(rows[1].quality.as_deref(), Some("1080p"));
        assert_eq!(rows[1].languages, ["en"]);
        assert_eq!(rows[0].id, rows[1].id);
        assert_ne!(rows[0].episode_file_hint, rows[1].episode_file_hint);
    }

    #[test]
    fn source_picker_rejects_enclosure_urls_and_private_direct_links() {
        let offer =
            |locator| MediaSource::new("example", locator, "Fixture", MediaKind::Movie).unwrap();
        assert!(!replayable_offer(&offer(Locator::TorrentUrl(
            "https://example.test/download".into()
        ))));
        assert!(!replayable_offer(&offer(Locator::Http(
            "https://example.test/movie.mp4?token=private".into()
        ))));
        assert!(replayable_offer(&offer(Locator::Http(
            "https://example.test/movie.mp4".into()
        ))));
    }
}
