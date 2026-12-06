use std::collections::{HashMap, HashSet};

use super::*;
use crate::{
    DiscoveryStamp, DownloadId, DownloadSelection, DownloadSourceIssue, DownloadSourceOptions,
    DownloadSourceReview, DownloadSourceTarget, LibraryEpisode,
    worker::downloads::ResolvedDownload,
};

mod resolve;
use resolve::{
    Offer, ResolveOffer, TargetQuery, discover, prepare_choices, verified_copy_identity,
};

#[derive(Default)]
pub(in crate::worker) struct DownloadSourcePicker {
    current: Option<RequestState>,
    next_handle: usize,
    next_confirmation: u64,
}

impl DownloadSourcePicker {
    pub(in crate::worker) fn cancel(&mut self) {
        if let Some(state) = self.current.take() {
            state.cancel.cancel();
        }
    }

    pub(in crate::worker) fn cancel_request(&mut self, request: u64) {
        if self
            .current
            .as_ref()
            .is_some_and(|state| state.request == request)
        {
            self.cancel();
        }
    }

    fn current(&mut self, request: u64) -> Option<&mut RequestState> {
        self.current
            .as_mut()
            .filter(|state| state.request == request && !state.cancel.is_cancelled())
    }

    fn handle(&mut self) -> usize {
        self.next_handle = self
            .next_handle
            .checked_add(1)
            .expect("download offer handle exhausted");
        self.next_handle
    }

    fn confirmation(&mut self) -> u64 {
        self.next_confirmation = self
            .next_confirmation
            .checked_add(1)
            .expect("download confirmation handle exhausted");
        self.next_confirmation
    }
}

struct RequestState {
    request: u64,
    media: Media,
    cancel: CancellationToken,
    tracker: tracker::Account,
    targets: Vec<PlaybackTarget>,
    issues: Vec<DownloadSourceIssue>,
    offers: HashMap<usize, Choice>,
    review: Option<Review>,
}

#[derive(Clone)]
enum Choice {
    Single(PlaybackTarget, Box<Offer>),
    Common(Arc<Vec<ResolvedDownload>>),
}

#[derive(Default)]
pub(in crate::worker) struct Found {
    targets: Vec<(PlaybackTarget, Vec<Offer>)>,
    common: Vec<(Offer, Vec<ResolvedDownload>)>,
    issues: Vec<DownloadSourceIssue>,
}

pub(in crate::worker) enum DownloadSourceAnswer {
    Airings(
        DownloadSelection,
        Result<(Vec<Episode>, Vec<EpisodeAiring>), String>,
    ),
    Found(Found),
    Prepared(Prepared),
}

pub(in crate::worker) struct Prepared {
    entries: Vec<ResolvedDownload>,
    issues: Vec<DownloadSourceIssue>,
}

struct Review {
    prepared: Prepared,
    dispositions: Vec<Disposition>,
    confirmation: u64,
    cancel: CancellationToken,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Disposition {
    New,
    Replacement(DownloadId),
    AlreadyReady(DownloadId),
    Pending(DownloadId),
}

impl Worker {
    pub(in crate::worker) fn find_download_sources(
        &mut self,
        request: u64,
        media_id: &str,
        selection: DownloadSelection,
        cancel: CancellationToken,
    ) {
        self.download_sources.cancel();
        let Some(media) = self.media.clone().filter(|media| media.id == media_id) else {
            self.send(Event::DownloadSourceOptions {
                request,
                stamp: DiscoveryStamp(cancel),
                state: AsyncState::Error("Откройте карточку перед выбором загрузок.".into()),
            });
            return;
        };
        let series = media.kind == MediaKind::Series;
        self.download_sources.current = Some(RequestState {
            request,
            media,
            cancel: cancel.clone(),
            tracker: tracker::Account::new(self.settings.catalog_proxy.clone()),
            targets: Vec::new(),
            issues: Vec::new(),
            offers: HashMap::new(),
            review: None,
        });
        self.send(Event::DownloadSourceOptions {
            request,
            stamp: DiscoveryStamp(cancel.clone()),
            state: AsyncState::Loading,
        });
        let airings = self
            .media_airings
            .as_ref()
            .filter(|(id, _)| id == media_id)
            .map(|(_, airings)| airings.clone());
        if series
            && airings.is_none()
            && self.settings.catalog_enabled
            && !matches!(selection, DownloadSelection::Film)
        {
            let client = self.catalog.clone();
            let media_id = media_id.to_owned();
            let output = self.catalog_results.clone();
            let revision = self.catalog_revision;
            self.catalog_jobs.spawn(async move {
                let result = client
                    .episode_details(&media_id, &cancel)
                    .await
                    .map_err(settings::catalog_error);
                if !cancel.is_cancelled() {
                    let _ = output.send(CatalogResult {
                        revision,
                        cancel,
                        answer: CatalogAnswer::DownloadSources(
                            request,
                            DownloadSourceAnswer::Airings(selection, result),
                        ),
                    });
                }
            });
        } else {
            self.discover_download_choices(
                request,
                selection,
                airings.as_deref().unwrap_or_default(),
                cancel,
            );
        }
    }

    fn discover_download_choices(
        &mut self,
        request: u64,
        selection: DownloadSelection,
        airings: &[EpisodeAiring],
        cancel: CancellationToken,
    ) {
        let Some(state) = self.download_sources.current(request) else {
            return;
        };
        let targets = target_queries(&state.media, airings, selection, now()).and_then(
            |(targets, issues)| {
                state.issues.extend(issues);
                let jobs = self
                    .storage
                    .download_jobs()
                    .map_err(|_| "Не удалось прочитать очередь загрузок.")?;
                let queued: HashSet<_> = jobs.into_iter().map(|job| job.target).collect();
                Ok(targets
                    .into_iter()
                    .filter(|(target, _)| {
                        if queued.contains(target) {
                            state
                                .issues
                                .push(issue(target.episode, "Этот файл уже в очереди загрузок."));
                            false
                        } else {
                            true
                        }
                    })
                    .collect::<Vec<_>>())
            },
        );
        let account = state.tracker.clone();
        let targets = match targets {
            Ok(targets) => targets,
            Err(message) => {
                self.send(Event::DownloadSourceOptions {
                    request,
                    stamp: DiscoveryStamp(cancel),
                    state: AsyncState::Error(message.into()),
                });
                return;
            }
        };
        let queries = targets
            .into_iter()
            .map(|(target, query)| {
                let providers = self
                    .registry(&query, false, Some(&account))
                    .available(&query);
                TargetQuery {
                    target,
                    query,
                    providers,
                    torrents_enabled: self.settings.network.torrents_enabled,
                }
            })
            .collect();

        let preferences = rank_preferences(&self.source_preferences);
        let resolver = ResolveOffer::new(self, account);
        let output = self.catalog_results.clone();
        let revision = self.catalog_revision;
        self.catalog_jobs.spawn(async move {
            let found = discover(queries, &preferences, &resolver, &cancel).await;
            if !cancel.is_cancelled() {
                let _ = output.send(CatalogResult {
                    revision,
                    cancel,
                    answer: CatalogAnswer::DownloadSources(
                        request,
                        DownloadSourceAnswer::Found(found),
                    ),
                });
            }
        });
    }

    pub(in crate::worker) fn prepare_download_sources(
        &mut self,
        request: u64,
        handles: Vec<usize>,
        cancel: CancellationToken,
    ) {
        let Some(state) = self.download_sources.current(request) else {
            return;
        };
        state.review = None;
        let choices = match selected_choices(state, &handles) {
            Ok(choices) => choices,
            Err(message) => {
                self.send(Event::DownloadSourceReview {
                    request,
                    stamp: DiscoveryStamp(cancel),
                    state: AsyncState::Error(message.into()),
                });
                return;
            }
        };
        let targets = state.targets.clone();
        let issues = state.issues.clone();
        let account = state.tracker.clone();
        self.send(Event::DownloadSourceReview {
            request,
            stamp: DiscoveryStamp(cancel.clone()),
            state: AsyncState::Loading,
        });

        let resolver = ResolveOffer::new(self, account);
        let output = self.catalog_results.clone();
        let revision = self.catalog_revision;
        self.catalog_jobs.spawn(async move {
            let prepared = prepare_choices(choices, targets, issues, &resolver, &cancel).await;
            if !cancel.is_cancelled() {
                let _ = output.send(CatalogResult {
                    revision,
                    cancel,
                    answer: CatalogAnswer::DownloadSources(
                        request,
                        DownloadSourceAnswer::Prepared(prepared),
                    ),
                });
            }
        });
    }

    pub(in crate::worker) fn download_source_answer(
        &mut self,
        request: u64,
        answer: DownloadSourceAnswer,
        cancel: CancellationToken,
    ) {
        let Some(active) = self.download_sources.current(request) else {
            return;
        };
        match answer {
            DownloadSourceAnswer::Airings(selection, result) => {
                let airings = match result {
                    Ok((episodes, airings)) => {
                        active.media.episodes = episodes;
                        airings
                    }
                    Err(message) => {
                        self.send(Event::DownloadSourceOptions {
                            request,
                            stamp: DiscoveryStamp(cancel),
                            state: AsyncState::Error(message),
                        });
                        return;
                    }
                };
                self.discover_download_choices(request, selection, &airings, cancel);
            }
            DownloadSourceAnswer::Found(found) => {
                let mut offers = HashMap::new();
                let mut common = Vec::new();
                for (offer, entries) in found.common {
                    let handle = self.download_sources.handle();
                    common.push(offer.row(handle));
                    offers.insert(handle, Choice::Common(Arc::new(entries)));
                }
                let targets = found
                    .targets
                    .into_iter()
                    .map(|(target, rows)| {
                        let sources = rows
                            .into_iter()
                            .map(|offer| {
                                let handle = self.download_sources.handle();
                                let row = offer.row(handle);
                                offers.insert(
                                    handle,
                                    Choice::Single(target.clone(), Box::new(offer)),
                                );
                                row
                            })
                            .collect();
                        (target, sources)
                    })
                    .collect::<Vec<_>>();
                let state = self
                    .download_sources
                    .current
                    .as_mut()
                    .expect("current search");
                state.offers = offers;
                state.issues.extend(found.issues);
                state.targets = targets.iter().map(|(target, _)| target.clone()).collect();
                let options = DownloadSourceOptions {
                    targets: targets
                        .into_iter()
                        .map(|(target, sources)| DownloadSourceTarget {
                            episode: target.episode.map(Into::into),
                            sources,
                        })
                        .collect(),
                    common,
                    issues: state.issues.clone(),
                };
                self.send(Event::DownloadSourceOptions {
                    request,
                    stamp: DiscoveryStamp(cancel),
                    state: AsyncState::Ready(options),
                });
            }
            DownloadSourceAnswer::Prepared(prepared) => {
                match self.download_dispositions(&prepared.entries) {
                    Ok(dispositions) => {
                        self.publish_download_review(request, prepared, dispositions, cancel)
                    }
                    Err(message) => self.send(Event::DownloadSourceReview {
                        request,
                        stamp: DiscoveryStamp(cancel),
                        state: AsyncState::Error(message),
                    }),
                }
            }
        }
    }

    fn publish_download_review(
        &mut self,
        request: u64,
        prepared: Prepared,
        dispositions: Vec<Disposition>,
        cancel: CancellationToken,
    ) {
        let confirmation = self.download_sources.confirmation();
        let mut review = DownloadSourceReview {
            confirmation,
            ready: Vec::new(),
            replacements: Vec::new(),
            issues: prepared.issues.clone(),
        };
        for (entry, disposition) in prepared.entries.iter().zip(&dispositions) {
            let episode = entry.target.episode.map(Into::into);
            match disposition {
                Disposition::New => review.ready.push(episode),
                Disposition::Replacement(_) => {
                    review.ready.push(episode);
                    review.replacements.push(episode);
                }
                Disposition::AlreadyReady(_) => review
                    .issues
                    .push(issue(entry.target.episode, "Этот источник уже скачан.")),
                Disposition::Pending(_) => review.issues.push(issue(
                    entry.target.episode,
                    "Этот файл уже в очереди загрузок.",
                )),
            }
        }
        if let Some(state) = self.download_sources.current(request) {
            state.review = Some(Review {
                prepared,
                dispositions,
                confirmation,
                cancel: cancel.clone(),
            });
            self.send(Event::DownloadSourceReview {
                request,
                stamp: DiscoveryStamp(cancel),
                state: AsyncState::Ready(review),
            });
        }
    }

    pub(in crate::worker) fn confirm_download_sources(&mut self, request: u64, confirmation: u64) {
        let Some(state) = self.download_sources.current(request) else {
            return;
        };
        if state.review.as_ref().is_none_or(|review| {
            review.confirmation != confirmation || review.cancel.is_cancelled()
        }) {
            return;
        }
        let review = state.review.take().expect("matching review");
        let media = state.media.clone();
        if self
            .media
            .as_ref()
            .is_none_or(|current| current.id != media.id)
        {
            self.download_sources.cancel();
            return;
        }
        let result = match self.download_dispositions(&review.prepared.entries) {
            Ok(dispositions) if dispositions != review.dispositions => {
                self.publish_download_review(request, review.prepared, dispositions, review.cancel);
                return;
            }
            Ok(dispositions) => {
                let entries = review
                    .prepared
                    .entries
                    .into_iter()
                    .zip(dispositions)
                    .filter(|(_, disposition)| {
                        matches!(disposition, Disposition::New | Disposition::Replacement(_))
                    })
                    .map(|(entry, _)| entry)
                    .collect::<Vec<_>>();
                if entries.is_empty() {
                    Err("Нет проверенных файлов для добавления в очередь.".into())
                } else if review.cancel.is_cancelled() {
                    return;
                } else {
                    self.enqueue_downloads(&media, entries)
                }
            }
            Err(message) => Err(message),
        };
        if result.is_ok() {
            self.download_sources.cancel();
        }
        self.send(Event::DownloadEnqueueResult { request, result });
    }

    fn download_dispositions(
        &self,
        entries: &[ResolvedDownload],
    ) -> Result<Vec<Disposition>, String> {
        let jobs = self
            .storage
            .download_jobs()
            .map_err(|_| "Не удалось прочитать очередь загрузок.")?;
        let copies = self
            .storage
            .download_copies()
            .map_err(|_| "Не удалось прочитать скачанные копии.")?;
        let jobs: HashMap<_, _> = jobs.iter().map(|job| (&job.target, job.id)).collect();
        let copies: HashMap<_, _> = copies.iter().map(|copy| (&copy.target, copy)).collect();
        entries
            .iter()
            .map(|entry| {
                if let Some(id) = jobs.get(&entry.target) {
                    return Ok(Disposition::Pending(*id));
                }
                let Some(copy) = copies.get(&entry.target) else {
                    return Ok(Disposition::New);
                };
                let id = entry
                    .selection
                    .source_id()
                    .map_err(|_| "Не удалось проверить источник загрузки.")?;
                if id == copy.source_id
                    && verified_copy_identity(entry)
                    && downloads::download_copy_present(copy)
                {
                    Ok(Disposition::AlreadyReady(copy.id))
                } else {
                    Ok(Disposition::Replacement(copy.id))
                }
            })
            .collect()
    }
}

fn issue(episode: Option<EpisodeKey>, message: impl Into<String>) -> DownloadSourceIssue {
    DownloadSourceIssue {
        episode: episode.map(Into::into),
        message: message.into(),
    }
}

type TargetQueries = Vec<(PlaybackTarget, MediaQuery)>;

fn target_queries(
    media: &Media,
    airings: &[EpisodeAiring],
    selection: DownloadSelection,
    now: i64,
) -> Result<(TargetQueries, Vec<DownloadSourceIssue>), &'static str> {
    let media_id = MediaId::new(&media.id).map_err(|_| "Карточка недействительна.")?;
    let requested = match (media.kind, selection) {
        (MediaKind::Movie, DownloadSelection::Film) => {
            let query =
                MediaQuery::from_media(media, None).ok_or("Карточка фильма недействительна.")?;
            return Ok((
                vec![(
                    PlaybackTarget {
                        media_id,
                        episode: None,
                    },
                    query,
                )],
                Vec::new(),
            ));
        }
        (MediaKind::Series, DownloadSelection::Season { season }) => media
            .episodes
            .iter()
            .filter(|episode| episode.season == season)
            .map(|episode| EpisodeKey {
                season,
                episode: episode.number,
            })
            .collect::<Vec<_>>(),
        (MediaKind::Series, DownloadSelection::Episodes(episodes)) => episodes
            .into_iter()
            .map(|LibraryEpisode { season, number }| EpisodeKey {
                season,
                episode: number,
            })
            .collect(),
        _ => return Err("Выбор загрузок не соответствует карточке."),
    };
    if requested.is_empty() {
        return Err("Выберите эпизоды из открытой карточки.");
    }
    let airings: HashMap<_, _> = airings
        .iter()
        .map(|airing| ((airing.season, airing.number), airing.first_aired_at))
        .collect();
    let episodes: HashMap<_, _> = media
        .episodes
        .iter()
        .map(|episode| ((episode.season, episode.number), episode))
        .collect();
    let mut unique = HashSet::new();
    let mut targets = Vec::new();
    let mut issues = Vec::new();
    for key in requested {
        if !unique.insert(key) {
            continue;
        }
        let coordinate = (key.season, key.episode);
        let Some(episode) = episodes.get(&coordinate) else {
            issues.push(issue(Some(key), "Эпизод отсутствует в открытой карточке."));
            continue;
        };
        match airings.get(&coordinate) {
            None => {
                issues.push(issue(Some(key), "Trakt не указал дату выхода эпизода."));
                continue;
            }
            Some(first_aired) if *first_aired > now => {
                issues.push(issue(Some(key), "Эпизод ещё не вышел."));
                continue;
            }
            _ => {}
        }
        let query = MediaQuery::from_media(media, Some(episode))
            .ok_or("Карточка сериала недействительна.")?;
        targets.push((
            PlaybackTarget {
                media_id: media_id.clone(),
                episode: Some(key),
            },
            query,
        ));
    }
    Ok((targets, issues))
}

fn selected_choices(state: &RequestState, handles: &[usize]) -> Result<Vec<Choice>, &'static str> {
    if handles.is_empty() {
        return Err("Выберите хотя бы один источник для загрузки.");
    }
    let mut targets = HashSet::new();
    let mut choices = Vec::new();
    for handle in handles {
        let choice = state
            .offers
            .get(handle)
            .ok_or("Источник больше недоступен. Повторите поиск.")?;
        match choice {
            Choice::Common(_) if handles.len() == 1 => {}
            Choice::Single(target, _) if targets.insert(target) => {}
            _ => return Err("Выберите одну общую раздачу или по одному источнику на эпизод."),
        }
        choices.push(choice.clone());
    }
    Ok(choices)
}
