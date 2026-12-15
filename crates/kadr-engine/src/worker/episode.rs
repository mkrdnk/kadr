use super::*;
use crate::{
    NextEpisode, NextEpisodeState,
    dto::library_target_id,
    playback::{cache_coverage, preferred_audio_language, preferred_height, selected_coverage},
};
use kadr_cache::CacheLease;
use kadr_core::{
    sources::{SourcePreferences, rank_and_dedup},
    torrent::EpisodeNumber,
};
use kadr_media::players::PlayerSnapshot;
use kadr_torrent::{
    TorrentFile,
    engine::{EngineOptions, PlaybackTorrent, RateLimit},
};

pub(super) const MAX_REMAINING_SECONDS: f64 = 5.0 * 60.0;
const PREPARATION_TIMEOUT: Duration = Duration::from_secs(90);
const MAGNET_TIMEOUT: Duration = Duration::from_secs(20);
const PREFETCH_DOWNLOAD_BPS: u32 = 2 * 1024 * 1024;
const PREFETCH_UPLOAD_BPS: u32 = 128 * 1024;

pub(super) fn remaining(snapshot: &PlayerSnapshot) -> Option<f64> {
    match (snapshot.position, snapshot.duration) {
        (Telemetry::Seconds(position), Telemetry::Seconds(duration))
            if position.is_finite()
                && duration.is_finite()
                && position > 0.0
                && duration >= position =>
        {
            Some(duration - position)
        }
        _ => None,
    }
}

pub(super) struct Next {
    target: PlaybackTarget,
    preferences: PlaybackPreferences,
    player: PlayerChoice,
    attempted: bool,
    job: Option<Job>,
    candidate: Option<Candidate>,
    retained: Option<PinnedTorrent>,
}

struct Job {
    cancel: CancellationToken,
    task: JoinHandle<Option<Candidate>>,
}

pub(super) async fn wait(next: &mut Option<Next>) -> Option<Candidate> {
    match next.as_mut().and_then(|next| next.job.as_mut()) {
        Some(job) => (&mut job.task).await.ok().flatten(),
        None => std::future::pending().await,
    }
}

pub(super) struct Candidate {
    selection: Selection,
    source: Input,
    ready: bool,
}

impl Candidate {
    async fn discard(self) {
        if let Input::Buffered(buffer) = self.source {
            buffer.stop().await;
        }
    }

    fn has_playable_input(&self) -> bool {
        self.ready
            || match &self.source {
                Input::Direct => true,
                Input::Buffered(buffer) => buffer.torrent.stats().selected_file_bytes > 0,
                Input::SameTorrent => false,
            }
    }
}

enum Input {
    SameTorrent,
    Buffered(PinnedTorrent),
    Direct,
}

struct PinnedTorrent {
    torrent: Arc<PlaybackTorrent>,
    lease: CacheLease,
}

impl PinnedTorrent {
    async fn stop(self) {
        self.torrent.stop().await;
    }
}

impl Next {
    fn state(&self) -> NextEpisodeState {
        if self.job.is_some() {
            NextEpisodeState::Preparing
        } else if self
            .candidate
            .as_ref()
            .is_some_and(|candidate| candidate.ready)
        {
            NextEpisodeState::Ready
        } else {
            NextEpisodeState::Available
        }
    }

    fn event(&self) -> Event {
        Event::NextEpisode(Some(NextEpisode {
            id: library_target_id(&self.target),
            episode: self
                .target
                .episode
                .expect("next target is an episode")
                .into(),
            state: self.state(),
        }))
    }

    fn needs_current_torrent(&self) -> bool {
        self.job.is_some()
            || self
                .candidate
                .as_ref()
                .is_some_and(|candidate| matches!(candidate.source, Input::SameTorrent))
    }

    async fn cancel_job(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.cancel();
            self.candidate = job.task.await.ok().flatten();
        }
    }

    async fn discard(&mut self) {
        self.cancel_job().await;
        if let Some(candidate) = self.candidate.take() {
            candidate.discard().await;
        }
        if let Some(retained) = self.retained.take() {
            retained.stop().await;
        }
    }
}

impl Worker {
    pub(super) fn consider_next_episode(&mut self, allow_preparation: bool) {
        let Some(active) = self.active.as_ref().filter(|active| {
            matches!(active.origin, ProgressOrigin::Mpv | ProgressOrigin::Kadr)
                && active.stream.torrent.is_some()
        }) else {
            return;
        };
        let Some(current) = active.target.episode.filter(|episode| episode.season > 0) else {
            return;
        };
        if self.next_episode.is_none() {
            let Ok(mut episodes) = self.storage.media_episodes(&active.target.media_id) else {
                return;
            };
            if let Some((id, airings)) = &self.media_airings
                && id == active.target.media_id.as_str()
            {
                let time = now();
                let aired = airings
                    .iter()
                    .filter(|a| a.first_aired_at <= time)
                    .map(|a| (a.season, a.number))
                    .collect::<std::collections::HashSet<_>>();
                episodes.retain(|ep| *ep == current || aired.contains(&(ep.season, ep.episode)));
            }
            let Some(episode) = next_in_order(&episodes, current) else {
                return;
            };
            let target = PlaybackTarget {
                media_id: active.target.media_id.clone(),
                episode: Some(episode),
            };
            let next = Next {
                target,
                preferences: active.preferences.clone(),
                player: PlayerChoice::Explicit(if active.origin == ProgressOrigin::Kadr {
                    PlayerPreference::Kadr
                } else {
                    PlayerPreference::Mpv
                }),
                attempted: false,
                job: None,
                candidate: None,
                retained: None,
            };
            self.send(next.event());
            self.next_episode = Some(next);
        }
        let next = self.next_episode.as_ref().expect("next episode offer");
        let torrent = active.stream.torrent.as_ref().expect("torrent playback");
        if !allow_preparation
            || next.attempted
            || !self.settings.prefetch_next_episode
            || !self.settings.network.torrents_enabled
            || active.settings.network != self.settings.network
            || self.pending_cache.is_some()
            || self.save.is_some()
            || !torrent.selected_file_ready()
        {
            return;
        }
        let (Some(cache), Ok(options)) = (self.cache.clone(), self.torrent_options()) else {
            return;
        };
        if options.download_limit == RateLimit::Paused {
            return;
        }
        let target = next.target.clone();
        let stored = self
            .storage
            .library_target(&target)
            .ok()
            .flatten()
            .and_then(|item| item.source)
            .or_else(|| self.storage.source_for_target(&target).ok().flatten());
        let saved = self
            .storage
            .saved_file(&target)
            .ok()
            .flatten()
            .map(|saved| {
                let source_id = stored
                    .as_ref()
                    .and_then(|descriptor| descriptor.source_id().ok())
                    .unwrap_or_else(|| SourceId::new("saved").expect("constant ID"));
                (saved.path, source_id)
            });
        let desktop_catalog = !self.headless && self.trakt_id.is_some();
        let popcorn = (self.settings.catalog_enabled
            && (desktop_catalog || self.popcorn_only || self.source_preferences.popcorn_enabled))
            .then(|| Popcorn {
                media: self
                    .media
                    .clone()
                    .filter(|media| media.id == target.media_id.as_str()),
                catalog: self.catalog.clone(),
                proxy: self.settings.catalog_proxy.clone(),
                preferences: next.preferences.clone(),
            });
        let preparation = Preparation {
            language: self.settings.language,
            current: active.selection.clone(),
            foreground: torrent.clone(),
            cache,
            target,
            stored,
            saved,
            tracker: self.tracker_allowed().then(|| self.tracker.clone()),
            options,
            popcorn,
        };
        let cancel = active.stop.child_token();
        let task = tokio::spawn(preparation.run(cancel.clone(), active.stop.clone()));
        let next = self.next_episode.as_mut().expect("next episode offer");
        next.attempted = true;
        next.job = Some(Job { cancel, task });
        let event = next.event();
        self.send(event);
    }

    pub(super) async fn episode_prepared(&mut self, candidate: Option<Candidate>) {
        let Some(next) = &mut self.next_episode else {
            return;
        };
        next.job = None;
        next.candidate = candidate;
        if let Some(retained) = &next.retained {
            if next.needs_current_torrent() {
                let _ = retained.torrent.pause().await;
            } else if let Some(retained) = next.retained.take() {
                retained.stop().await;
            }
        }
        let event = next.event();
        self.send(event);
        if let Some(usage) = self.cache_usage() {
            self.send(Event::CacheUsage(usage));
        }
    }

    pub(super) async fn cancel_episode_preparation(&mut self, clear: bool) {
        let Some(mut next) = self.next_episode.take() else {
            return;
        };
        let previous = next.state();
        next.discard().await;
        if clear {
            self.send(Event::NextEpisode(None));
        } else {
            if previous != next.state() {
                self.send(next.event());
            }
            self.next_episode = Some(next);
        }
        if let Some(usage) = self.cache_usage() {
            self.send(Event::CacheUsage(usage));
        }
    }

    pub(super) async fn cancel_distant_episode(&mut self) {
        if self
            .next_episode
            .as_ref()
            .is_some_and(|next| next.job.is_some())
        {
            self.cancel_episode_preparation(false).await;
        }
    }

    pub(super) async fn retain_episode_torrent(&mut self, stream: &mut Stream) -> bool {
        let Some(next) = self
            .next_episode
            .as_mut()
            .filter(|next| next.needs_current_torrent())
        else {
            return false;
        };
        stream.close_reader().await;
        let Some((torrent, lease)) = stream.take_torrent() else {
            return false;
        };
        if next.job.is_none() {
            let _ = torrent.pause().await;
        }
        next.retained = Some(PinnedTorrent { torrent, lease });
        true
    }

    pub(super) async fn play_next_episode(&mut self, id: String, cancel: CancellationToken) {
        let language = self.settings.language;
        if self.next_episode.as_ref().is_none_or(|next| {
            library_target_id(&next.target) != id
                || (next.player == PlayerChoice::Explicit(PlayerPreference::Kadr)
                    && next.state() != NextEpisodeState::Ready)
        }) {
            self.send(Event::NextEpisodeTransition {
                id,
                accepted: false,
            });
            return;
        }
        if self.save.is_some() {
            self.send(Event::NextEpisodeTransition {
                id,
                accepted: false,
            });
            self.status(
                Level::Warning,
                language.text(
                    "Дождитесь завершения сохранения файла.",
                    "Wait for the file to finish saving.",
                ),
            );
            return;
        }
        let mut next = self.next_episode.take().expect("next episode offer");
        self.send(Event::NextEpisodeTransition {
            id: id.clone(),
            accepted: true,
        });
        self.send(Event::NextEpisode(None));
        next.cancel_job().await;
        let candidate = next.candidate.take();
        self.stop_embedded(false).await;
        if candidate
            .as_ref()
            .is_some_and(|candidate| matches!(candidate.source, Input::SameTorrent))
            && let Some(active) = &mut self.active
        {
            if let Some(mut player) = active.player.take() {
                let _ = player.stop().await;
            }
            active.stream.close_reader().await;
            if let Some((torrent, lease)) = active.stream.take_torrent() {
                next.retained = Some(PinnedTorrent { torrent, lease });
            }
        }
        self.close_active("").await;
        if let Some(candidate) = candidate {
            let direct = matches!(candidate.source, Input::Direct);
            let pinned = match candidate.source {
                Input::SameTorrent => next.retained.take(),
                Input::Buffered(buffer) => Some(buffer),
                Input::Direct => None,
            };
            if let Some(retained) = next.retained.take() {
                retained.stop().await;
            }
            let result = if let Some(pinned) = pinned {
                match self.torrent_options() {
                    Ok(options) if options.network_enabled && !cancel.is_cancelled() => {
                        promote(
                            language,
                            pinned,
                            &candidate.selection,
                            options,
                            cancel.child_token(),
                        )
                        .await
                    }
                    _ => {
                        pinned.stop().await;
                        None
                    }
                }
            } else {
                None
            };
            if (result.is_some() || direct) && !cancel.is_cancelled() {
                self.show_next_selection(candidate.selection, &next.target);
                if self
                    .start_playback(
                        true,
                        next.player,
                        next.preferences.clone(),
                        cancel.clone(),
                        result,
                    )
                    .await
                {
                    next.discard().await;
                    return;
                }
            } else if let Some(mut stream) = result {
                stream.stop().await;
            }
        }
        let player = next.player;
        let preferences = next.preferences.clone();
        next.discard().await;
        if !cancel.is_cancelled() {
            self.open_library(&id, cancel.clone(), LibraryOpen::PlaybackNext)
                .await;
            if !cancel.is_cancelled()
                && self.selection.as_ref().is_some_and(|selection| {
                    selection.is_playable(self.settings.network.torrents_enabled)
                })
                && self
                    .start_playback(true, player, preferences, cancel.clone(), None)
                    .await
            {
                return;
            }
            self.send(Event::LibraryPreparationFinished(crate::DiscoveryStamp(
                cancel,
            )));
        }
    }

    fn show_next_selection(&mut self, selection: Selection, target: &PlaybackTarget) {
        if self
            .media
            .as_ref()
            .is_none_or(|media| media.id != target.media_id.as_str())
        {
            self.media = self.managed_media(target.media_id.as_str());
            self.media_airings = None;
        }
        self.reset_tracker_prompt();
        self.discovery.clear();
        let key = target.episode.expect("next target is an episode");
        self.episode = Some(
            self.media
                .as_ref()
                .and_then(|media| {
                    media
                        .episodes
                        .iter()
                        .find(|episode| {
                            (episode.season, episode.number) == (key.season, key.episode)
                        })
                        .cloned()
                })
                .unwrap_or_else(|| snapshot_episode(key)),
        );
        self.episode_explicit = true;
        let favorite = self
            .storage
            .library_entry(&target.media_id)
            .ok()
            .flatten()
            .is_some_and(|entry| entry.favorite);
        self.send(Event::MediaSelected {
            media: self.media.clone().map(Box::new),
            favorite,
            episode: Some((key.season, key.episode)),
        });
        self.finish_selection(selection);
    }
}

fn next_in_order(episodes: &[EpisodeKey], current: EpisodeKey) -> Option<EpisodeKey> {
    let index = episodes
        .binary_search_by_key(&(current.season, current.episode), |episode| {
            (episode.season, episode.episode)
        })
        .ok()?;
    episodes.get(index + 1).copied()
}

async fn promote(
    language: Language,
    pinned: PinnedTorrent,
    selection: &Selection,
    options: EngineOptions,
    cancel: CancellationToken,
) -> Option<Stream> {
    let (Some(prepared), Some(id)) = (selection.origin.prepared(), selection.file_id) else {
        pinned.stop().await;
        return None;
    };
    let result = selected_coverage(language, prepared, id).and_then(|coverage| {
        pinned
            .lease
            .grow(&coverage)
            .map_err(|error| crate::playback::torrent_cache_error(language, error))
    });
    if result.is_err() || cancel.is_cancelled() {
        pinned.stop().await;
        return None;
    }
    let PinnedTorrent { torrent, lease } = pinned;
    let mut torrent = match Arc::try_unwrap(torrent) {
        Ok(torrent) => torrent,
        Err(torrent) => {
            torrent.stop().await;
            return None;
        }
    };
    if torrent
        .set_limits(options.download_limit, options.upload_limit)
        .await
        .is_err()
        || torrent.select_file(id).await.is_err()
        || (options.download_limit != RateLimit::Paused && torrent.resume().await.is_err())
        || cancel.is_cancelled()
    {
        torrent.stop().await;
        return None;
    }
    Stream::serve_torrent(prepared, id, torrent, lease, cancel)
        .await
        .ok()
}

struct Preparation {
    language: Language,
    current: Selection,
    foreground: Arc<PlaybackTorrent>,
    cache: Arc<CacheManager>,
    target: PlaybackTarget,
    stored: Option<StoredSource>,
    saved: Option<(PathBuf, SourceId)>,
    tracker: Option<tracker::Account>,
    options: EngineOptions,
    popcorn: Option<Popcorn>,
}

impl Preparation {
    async fn run(
        self,
        cancel: CancellationToken,
        playback_stop: CancellationToken,
    ) -> Option<Candidate> {
        let bounded = cancel.child_token();
        let deadline = bounded.clone();
        let work = self.prepare(&bounded, &playback_stop);
        tokio::pin!(work);
        let candidate = tokio::select! {
            result = &mut work => result,
            () = tokio::time::sleep(PREPARATION_TIMEOUT) => {
                deadline.cancel();
                work.await
            }
        }?;
        // A click can interrupt a running buffer so it can be promoted. A
        // completed attempt without usable bytes falls back to source selection.
        if cancel.is_cancelled() || candidate.has_playable_input() {
            Some(candidate)
        } else {
            candidate.discard().await;
            None
        }
    }

    async fn prepare(
        &self,
        cancel: &CancellationToken,
        playback_stop: &CancellationToken,
    ) -> Option<Candidate> {
        if cancel.is_cancelled() {
            return None;
        }
        let current = self.current.origin.prepared()?;
        let key = self.target.episode?;
        let episode = EpisodeNumber::new(key.season, key.episode)?;
        let limited = background_options(self.options.clone());
        if let Some(id) = unique_episode_file(&current.files, episode)
            .filter(|id| Some(*id) != self.current.file_id)
        {
            let selection = torrent_selection(
                self.current.origin.clone(),
                id,
                self.current.indexed_seeds,
                self.target.clone(),
            )?;
            return self
                .prepare_same(selection, &limited, cancel, playback_stop)
                .await;
        }
        if let Some((path, source_id)) = &self.saved
            && LocalFile::open(path).await.is_ok_and(|file| file.len() > 0)
        {
            let filename = path.file_name()?.to_string_lossy().into_owned();
            return Some(Candidate {
                selection: Selection {
                    origin: Origin::Saved {
                        path: path.clone(),
                        source_id: source_id.clone(),
                    },
                    file_id: None,
                    indexed_seeds: None,
                    title: filename.clone(),
                    filename,
                    target: Some(self.target.clone()),
                },
                source: Input::Direct,
                ready: true,
            });
        }
        if cancel.is_cancelled() || (self.stored.is_none() && self.popcorn.is_none()) {
            return None;
        }
        // Only one torrent can perform peer IO at a time, including resolving
        // magnets. The verified foreground remains readable while paused.
        self.foreground.pause().await.ok()?;
        let candidate = self
            .prepare_separate(episode, &limited, cancel, playback_stop)
            .await;
        if !playback_stop.is_cancelled() {
            let _ = self.foreground.resume().await;
        }
        candidate
    }

    async fn prepare_separate(
        &self,
        episode: EpisodeNumber,
        limited: &EngineOptions,
        cancel: &CancellationToken,
        playback_stop: &CancellationToken,
    ) -> Option<Candidate> {
        let selection = match self.stored_selection(episode, limited, cancel).await {
            Some(selection) => selection,
            None if !cancel.is_cancelled() => {
                self.popcorn
                    .as_ref()?
                    .selection(&self.target, episode, limited, cancel)
                    .await?
            }
            None => return None,
        };
        if matches!(&selection.origin, Origin::Manual { source, .. } if source.http_url().is_some())
        {
            return Some(Candidate {
                selection,
                source: Input::Direct,
                ready: false,
            });
        }
        let prepared = selection.origin.prepared()?;
        let id = selection.file_id?;
        if prepared.validated_info_hash() == self.foreground.info_hash() {
            if id == self.foreground.selected_file_id() {
                return None;
            }
            self.foreground.resume().await.ok()?;
            return self
                .prepare_same(selection, limited, cancel, playback_stop)
                .await;
        }
        if cancel.is_cancelled() {
            return None;
        }
        let lease = reserve_startup(&self.cache, prepared, id)?;
        if cancel.is_cancelled() {
            return None;
        }
        let torrent = prepared
            .open_startup(id, lease.path().to_owned(), limited.clone(), cancel.clone())
            .await
            .ok()?;
        let _ = torrent.buffer_next_file(id, cancel.clone()).await;
        let ready = torrent.startup_ready(id).unwrap_or_default();
        Some(Candidate {
            selection,
            source: Input::Buffered(PinnedTorrent {
                torrent: Arc::new(torrent),
                lease,
            }),
            ready,
        })
    }

    async fn prepare_same(
        &self,
        selection: Selection,
        limited: &EngineOptions,
        cancel: &CancellationToken,
        playback_stop: &CancellationToken,
    ) -> Option<Candidate> {
        if cancel.is_cancelled() {
            return None;
        }
        let id = selection.file_id?;
        reserve_startup(&self.cache, selection.origin.prepared()?, id)?;
        if !cancel.is_cancelled() && !self.foreground.startup_ready(id).unwrap_or_default() {
            self.foreground
                .set_limits(limited.download_limit, limited.upload_limit)
                .await
                .ok()?;
            let _ = self.foreground.buffer_next_file(id, cancel.clone()).await;
            if !playback_stop.is_cancelled() {
                let _ = self
                    .foreground
                    .set_limits(self.options.download_limit, self.options.upload_limit)
                    .await;
            }
        }
        Some(Candidate {
            selection,
            source: Input::SameTorrent,
            ready: self.foreground.startup_ready(id).unwrap_or_default(),
        })
    }

    async fn stored_selection(
        &self,
        episode: EpisodeNumber,
        options: &EngineOptions,
        cancel: &CancellationToken,
    ) -> Option<Selection> {
        let stored = self.stored.as_ref()?;
        let origin = if let StoredSource::RuTracker {
            topic_id,
            info_hash,
            file_id,
        } = stored
        {
            let request = tracker::SelectionRequest::restore(
                *topic_id,
                info_hash.clone(),
                *file_id,
                self.target.clone(),
            );
            let (kind, prepared) = self
                .tracker
                .as_ref()?
                .prepare_saved_episode(&request, options.clone(), cancel)
                .await
                .ok()?;
            Origin::RuTracker {
                topic_id: *topic_id,
                kind,
                prepared: Arc::new(prepared),
            }
        } else {
            let source = stored.manual_source().ok()?;
            if let Some(url) = source.http_url() {
                let filename = url
                    .path_segments()
                    .and_then(|mut segments| segments.next_back())
                    .filter(|name| !name.is_empty())
                    .unwrap_or("video.mp4")
                    .to_owned();
                return Some(Selection {
                    origin: Origin::Manual {
                        imported: false,
                        source,
                        prepared: None,
                    },
                    file_id: None,
                    indexed_seeds: None,
                    title: self
                        .language
                        .text("Сохранённый HTTP-источник", "Saved HTTP source")
                        .into(),
                    filename,
                    target: Some(self.target.clone()),
                });
            }
            let prepared = if let Some(path) = source.torrent_path() {
                let bytes = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return None,
                    bytes = read_metainfo(self.language, path) => bytes.ok()?,
                };
                PreparedTorrent::from_bytes(bytes.into()).ok()?
            } else {
                magnet_metadata(source.magnet_uri()?, options, cancel).await?
            };
            Origin::Manual {
                source,
                imported: false,
                prepared: Some(Arc::new(prepared)),
            }
        };
        let files = &origin.prepared()?.files;
        let id = if let Some(id) = stored.file_id() {
            let video = video_candidate(files.iter().find(|file| file.id == id)?)?;
            match video.episode() {
                EpisodeRecognition::Recognized(found) if *found == episode => id,
                EpisodeRecognition::Unrecognized => id,
                _ => return None,
            }
        } else {
            unique_episode_file(files, episode)?
        };
        torrent_selection(origin, id, None, self.target.clone())
    }
}

fn reserve_startup(
    cache: &CacheManager,
    prepared: &PreparedTorrent,
    id: usize,
) -> Option<CacheLease> {
    let coverage = cache_coverage(prepared.startup_coverage(id).ok()?);
    cache
        .try_reserve_files(prepared.validated_info_hash(), &coverage)
        .ok()
}

async fn magnet_metadata(
    uri: &str,
    options: &EngineOptions,
    cancel: &CancellationToken,
) -> Option<PreparedTorrent> {
    let bounded = cancel.child_token();
    let pending = PreparedTorrent::from_magnet(uri, options.clone(), bounded.clone());
    tokio::pin!(pending);
    tokio::select! {
        result = &mut pending => result.ok(),
        () = tokio::time::sleep(MAGNET_TIMEOUT) => {
            bounded.cancel();
            let _ = pending.await;
            None
        }
    }
}

fn background_options(mut options: EngineOptions) -> EngineOptions {
    fn cap(limit: RateLimit, maximum: u32) -> RateLimit {
        match limit {
            RateLimit::Paused => RateLimit::Paused,
            RateLimit::Unlimited => RateLimit::Bps(maximum),
            RateLimit::Bps(bytes) => RateLimit::Bps((bytes / 2).max(16_384).min(maximum)),
        }
    }
    options.download_limit = cap(options.download_limit, PREFETCH_DOWNLOAD_BPS);
    options.upload_limit = cap(options.upload_limit, PREFETCH_UPLOAD_BPS);
    options
}

struct Popcorn {
    media: Option<Media>,
    catalog: Arc<Client>,
    proxy: Option<String>,
    preferences: PlaybackPreferences,
}

impl Popcorn {
    async fn selection(
        &self,
        target: &PlaybackTarget,
        episode: EpisodeNumber,
        options: &EngineOptions,
        cancel: &CancellationToken,
    ) -> Option<Selection> {
        use kadr_catalog::popcorn as api;
        let snapshot = snapshot_episode(target.episode?);
        let mut query = self
            .media
            .as_ref()
            .and_then(|media| MediaQuery::from_media(media, Some(&snapshot)));
        if query.as_ref().is_none_or(|query| !api::supports(query)) {
            let media = self
                .catalog
                .details(target.media_id.as_str(), cancel)
                .await
                .ok()?;
            query = MediaQuery::from_media(&media, Some(&snapshot));
        }
        let query = query?;
        let rows = api::Client::new(self.proxy.as_deref())
            .ok()?
            .search(&query, now(), cancel)
            .await
            .ok()?;
        let resolution = self
            .preferences
            .preferred_resolution
            .as_deref()
            .and_then(preferred_height);
        let language = self.preferences.preferred_language.as_deref();
        let preferences = SourcePreferences {
            resolutions: resolution.into_iter().collect(),
            languages: language
                .and_then(preferred_audio_language)
                .into_iter()
                .collect(),
        };
        let mut offers = rank_and_dedup(
            rows.into_iter()
                .filter(|offer| {
                    offer.episode == Some(episode)
                        && !offer.possible_match
                        && kadr_core::sources::matches_query(&query, offer)
                        && api::Index::Popcorn.accepts(offer)
                })
                .collect(),
            &preferences,
        );
        offers
            .sort_by_key(|offer| discovery::playback_preference_rank(resolution, language, offer));
        for offer in offers.into_iter().take(3) {
            if cancel.is_cancelled() {
                return None;
            }
            let Locator::Magnet(uri) = &offer.locator else {
                continue;
            };
            let Some(prepared) = magnet_metadata(uri, options, cancel).await else {
                continue;
            };
            let Some(id) = popcorn_file(
                &offer,
                episode,
                prepared.validated_info_hash(),
                &prepared.files,
            ) else {
                continue;
            };
            let uri = api::resume_magnet(uri, prepared.validated_info_hash())?;
            let source = ManualSource::parse_link(&uri).ok()?;
            return torrent_selection(
                Origin::Manual {
                    source,
                    imported: false,
                    prepared: Some(Arc::new(prepared)),
                },
                id,
                offer.seeds,
                target.clone(),
            );
        }
        None
    }
}

pub(super) fn popcorn_file(
    offer: &MediaSource,
    episode: EpisodeNumber,
    verified_hash: &str,
    files: &[TorrentFile],
) -> Option<usize> {
    if offer.episode != Some(episode) || offer.info_hash.as_deref() != Some(verified_hash) {
        return None;
    }
    match offer.episode_file_hint.as_deref() {
        Some(hint) => discovery::unique_video_hint(files, hint, Some(episode)),
        None => unique_episode_file(files, episode),
    }
}

pub(super) fn video_candidate(file: &TorrentFile) -> Option<VideoCandidate> {
    if file.len == 0 {
        return None;
    }
    let path = TorrentRelativePath::new(
        file.relative_filename
            .to_str()?
            .replace(std::path::MAIN_SEPARATOR, "/"),
    )
    .ok()?;
    VideoCandidate::from_file(FileIndex(file.id.try_into().ok()?), path, file.len)
}

pub(super) fn unique_episode_file(files: &[TorrentFile], episode: EpisodeNumber) -> Option<usize> {
    let mut matches = files.iter().filter(|file| {
        video_candidate(file).is_some_and(|video| {
            matches!(video.episode(), EpisodeRecognition::Recognized(found) if *found == episode)
        })
    });
    let matched = matches.next()?;
    matches.next().is_none().then_some(matched.id)
}

pub(super) fn torrent_selection(
    origin: Origin,
    file_id: usize,
    indexed_seeds: Option<u32>,
    target: PlaybackTarget,
) -> Option<Selection> {
    let file = origin
        .prepared()?
        .files
        .iter()
        .find(|file| file.id == file_id)?;
    let title = file.relative_filename.to_str()?.to_owned();
    let filename = file
        .relative_filename
        .file_name()?
        .to_string_lossy()
        .into_owned();
    Some(Selection {
        origin,
        file_id: Some(file_id),
        indexed_seeds,
        title,
        filename,
        target: Some(target),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefetch_threshold_uses_only_valid_player_observations() {
        let snapshot = |position, duration| PlayerSnapshot {
            position,
            duration,
            exit: None,
            completed: false,
        };
        let observed = |position, duration| {
            remaining(&snapshot(
                Telemetry::Seconds(position),
                Telemetry::Seconds(duration),
            ))
            .is_some_and(|seconds| seconds <= MAX_REMAINING_SECONDS)
        };
        assert!(!observed(299.9, 600.0));
        assert!(observed(300.0, 600.0));
        assert!(observed(300.1, 600.0));
        assert!(!observed(0.0, 24.0));
        assert!(!observed(25.0, 24.0));
        assert!(!observed(2.0, f64::INFINITY));
        assert!(!observed(f64::NAN, 4.0));
        assert_eq!(
            remaining(&snapshot(Telemetry::Unsupported, Telemetry::Seconds(1.0))),
            None
        );
        assert_eq!(
            remaining(&snapshot(Telemetry::Seconds(1.0), Telemetry::Unavailable)),
            None
        );
    }

    #[test]
    fn picks_exact_episode_independently_of_torrent_order_and_rejects_duplicate_or_ambiguous_names()
    {
        let first = EpisodeKey::new(1, 3).unwrap();
        let second = EpisodeKey::new(2, 1).unwrap();
        let third = EpisodeKey::new(2, 2).unwrap();
        assert_eq!(next_in_order(&[first, second, third], first), Some(second));
        assert_eq!(next_in_order(&[first, second, third], third), None);
        assert_eq!(
            next_in_order(&[first, second, third], EpisodeKey::new(1, 2).unwrap()),
            None
        );

        let files = [
            "Own.S02E02.mp4",
            "Other.S02E01-S02E02.mkv",
            "Own.S02E01.txt",
            "Own.S01E03.mkv",
            "Own.S02E01.mp4",
            "Alt.S02E01.mkv",
        ]
        .into_iter()
        .enumerate()
        .map(|(id, name)| TorrentFile {
            id,
            relative_filename: name.into(),
            len: 4096,
        })
        .collect::<Vec<_>>();
        let target = EpisodeNumber::new(second.season, second.episode).unwrap();
        assert_eq!(unique_episode_file(&files[..4], target), None);
        assert_eq!(unique_episode_file(&files[..5], target), Some(4));
        assert_eq!(unique_episode_file(&files, target), None);
    }

    #[test]
    fn preparation_caps_unlimited_network_and_preserves_stricter_settings() {
        let options = EngineOptions {
            download_limit: RateLimit::Unlimited,
            upload_limit: RateLimit::Unlimited,
            peer_limit: 2,
            ..EngineOptions::default()
        };
        let capped = background_options(options.clone());
        assert_eq!(capped.download_limit, RateLimit::Bps(PREFETCH_DOWNLOAD_BPS));
        assert_eq!(capped.upload_limit, RateLimit::Bps(PREFETCH_UPLOAD_BPS));
        assert_eq!(capped.peer_limit, 2);
        let capped = background_options(EngineOptions {
            download_limit: RateLimit::Bps(16_384),
            upload_limit: RateLimit::Paused,
            ..options
        });
        assert_eq!(capped.download_limit, RateLimit::Bps(16_384));
        assert_eq!(capped.upload_limit, RateLimit::Paused);
    }

    #[test]
    fn popcorn_metadata_must_match_the_exact_offer_hash_and_episode() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let requested = EpisodeNumber::new(1, 2).unwrap();
        let mut offer = MediaSource::new(
            kadr_catalog::popcorn::ID,
            Locator::Magnet(format!("magnet:?xt=urn:btih:{hash}")),
            "Own series",
            MediaKind::Series,
        )
        .unwrap();
        offer.episode = Some(requested);
        offer.info_hash = Some(hash.into());
        let files = ["Root/01.mkv", "Root/02.mkv", "Root/S01E03.mkv"]
            .into_iter()
            .enumerate()
            .map(|(id, name)| TorrentFile {
                id,
                relative_filename: name.into(),
                len: 4096,
            })
            .collect::<Vec<_>>();
        assert_eq!(popcorn_file(&offer, requested, hash, &files), None);
        offer.episode_file_hint = Some("Root/02.mkv".into());
        assert_eq!(popcorn_file(&offer, requested, hash, &files), Some(1));
        assert_eq!(
            popcorn_file(&offer, requested, &"1".repeat(40), &files),
            None
        );
        offer.episode_file_hint = Some("Root/S01E03.mkv".into());
        assert_eq!(popcorn_file(&offer, requested, hash, &files), None);
        offer.episode_file_hint = Some("Root/02.mkv".into());
        offer.episode = EpisodeNumber::new(1, 3);
        assert_eq!(popcorn_file(&offer, requested, hash, &files), None);
    }
}
