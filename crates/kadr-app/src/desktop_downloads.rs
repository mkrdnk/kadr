//! Managed title artwork scoped to the engine's download snapshots.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};

use gpui::{App, Context};
use kadr_engine::{DownloadTitle, Downloads};
use kadr_ui::{KadrView, LocalArtwork};

use crate::{
    offline_artwork::{ArtworkPaths, ArtworkSource, ManagedArtworkTitle, OfflineArtwork},
    posters::{Posters, SharedPosters},
};

const LOCAL_BATCH: usize = 8;
const NETWORK_LIMIT: usize = 2;

#[derive(Clone)]
pub(crate) struct DesktopDownloads {
    posters: Option<Arc<Posters>>,
    artwork: Rc<RefCell<Artwork>>,
}

impl DesktopDownloads {
    pub(crate) fn new(cx: &App) -> Self {
        Self {
            posters: cx
                .try_global::<SharedPosters>()
                .map(|client| client.0.clone()),
            artwork: Rc::default(),
        }
    }

    /// Call before moving the same snapshot into the queue's display conversion.
    pub(crate) fn update_artwork(
        &self,
        snapshot: &Downloads,
        queue_owner: bool,
        view: &mut KadrView,
        cx: &mut Context<KadrView>,
    ) {
        let changed = self.artwork.borrow_mut().update(snapshot, queue_owner);
        if let Some(cleared) = changed {
            clear_artwork(cleared, view, cx);
            self.pump(cx);
        }
    }

    /// Process the engine's last-job-or-copy removal immediately, before its next snapshot.
    pub(crate) fn remove_artwork(
        &self,
        ids: Vec<String>,
        view: &mut KadrView,
        cx: &mut Context<KadrView>,
    ) {
        if ids.is_empty() {
            return;
        }
        {
            let mut artwork = self.artwork.borrow_mut();
            artwork.remove(ids.iter().cloned());
            artwork.disk_failed = false;
        }
        clear_artwork(ids, view, cx);
        self.pump(cx);
    }

    /// Retry after a confirmed poster policy change or a user-requested queue refresh.
    pub(crate) fn retry_artwork(&self, cx: &mut Context<KadrView>) {
        let mut artwork = self.artwork.borrow_mut();
        artwork.disk_failed = false;
        for title in artwork.titles.values_mut() {
            title.needs_refresh = true;
        }
        drop(artwork);
        self.pump(cx);
    }

    fn pump(&self, cx: &mut Context<KadrView>) {
        if let Some(work) = self.artwork.borrow_mut().disk_work() {
            let controller = self.clone();
            let task = cx.background_executor().spawn(async move { work.run() });
            cx.spawn(async move |view, cx| {
                let result = task.await;
                let _ = view.update(cx, |view, cx| {
                    let updates = controller.artwork.borrow_mut().finish_disk(result);
                    for (id, paths) in updates {
                        publish_artwork(id, paths, view, cx);
                    }
                    controller.pump(cx);
                });
            })
            .detach();
        }

        let Some(posters) = self.posters.as_ref().filter(|posters| posters.enabled()) else {
            return;
        };
        while let Some(work) = self.artwork.borrow_mut().network_work() {
            let controller = self.clone();
            let posters = posters.clone();
            let task = cx.background_executor().spawn(work.run(posters));
            cx.spawn(async move |view, cx| {
                let (work, paths) = task.await;
                let _ = view.update(cx, |view, cx| {
                    let updated = controller.artwork.borrow_mut().finish_network(&work, paths);
                    if let Some(paths) = updated {
                        publish_artwork(work.id, paths, view, cx);
                    }
                    controller.pump(cx);
                });
            })
            .detach();
        }
    }
}

fn clear_artwork(ids: Vec<String>, view: &mut KadrView, cx: &mut Context<KadrView>) {
    for id in ids {
        view.set_local_artwork(id, LocalArtwork::default(), cx);
    }
}

fn publish_artwork(
    id: String,
    paths: ArtworkPaths,
    view: &mut KadrView,
    cx: &mut Context<KadrView>,
) {
    view.set_local_artwork(
        id,
        LocalArtwork {
            poster: paths.poster,
            backdrop: paths.backdrop,
        },
        cx,
    );
}

#[derive(Default)]
struct Artwork {
    root: Option<PathBuf>,
    root_generation: Arc<()>,
    store: Option<OfflineArtwork>,
    titles: HashMap<String, TitleArtwork>,
    removals: HashSet<String>,
    queue_owner: bool,
    reconcile: bool,
    disk_failed: bool,
    disk_busy: bool,
    network_busy: usize,
}

struct TitleArtwork {
    generation: Arc<()>,
    source: Arc<ArtworkSource>,
    local: Option<LocalTitle>,
    needs_refresh: bool,
    refreshing: bool,
}

impl TitleArtwork {
    fn new(title: &DownloadTitle) -> Self {
        Self {
            generation: Arc::new(()),
            source: Arc::new(ArtworkSource::from_media(&title.media)),
            local: None,
            needs_refresh: true,
            refreshing: false,
        }
    }
}

struct LocalTitle {
    paths: ArtworkPaths,
    tracked: Option<ManagedArtworkTitle>,
}

impl Artwork {
    /// Queue bytes, order, and job status do not affect title artwork.
    fn update(&mut self, snapshot: &Downloads, queue_owner: bool) -> Option<Vec<String>> {
        let mut cleared = Vec::new();
        let root_changed = self.root.as_ref() != Some(&snapshot.data_directory);
        let mut changed = root_changed || self.queue_owner != queue_owner;
        if changed {
            self.queue_owner = queue_owner;
            self.reconcile = queue_owner;
            if self.root.replace(snapshot.data_directory.clone()).is_some() {
                cleared.extend(self.titles.drain().map(|(id, _)| id));
                self.removals.clear();
            }
            self.root_generation = Arc::new(());
            self.store = None;
        }
        let managed: HashSet<_> = snapshot
            .titles
            .iter()
            .map(|title| &title.media.id)
            .collect();
        let removed: Vec<_> = self
            .titles
            .keys()
            .filter(|id| !managed.contains(id))
            .cloned()
            .collect();
        changed |= !removed.is_empty();
        for id in &removed {
            self.titles.remove(id);
        }
        cleared.extend(removed);

        for title in &snapshot.titles {
            let id = &title.media.id;
            if let Some(current) = self.titles.get_mut(id) {
                if !current.source.matches(&title.media) {
                    current.source = Arc::new(ArtworkSource::from_media(&title.media));
                    current.needs_refresh = true;
                    changed = true;
                }
            } else {
                self.titles.insert(id.clone(), TitleArtwork::new(title));
                changed = true;
            }
        }
        if changed {
            self.disk_failed = false;
        }
        changed.then_some(cleared)
    }

    fn remove(&mut self, ids: impl IntoIterator<Item = String>) {
        for id in ids {
            self.titles.remove(&id);
            if self.queue_owner {
                self.removals.insert(id);
            }
        }
    }

    fn disk_work(&mut self) -> Option<DiskWork> {
        if self.disk_busy || self.disk_failed {
            return None;
        }
        let root = self.root.as_ref()?;
        let reads: Vec<_> = self
            .titles
            .iter()
            .filter(|(_, title)| title.local.is_none())
            .take(LOCAL_BATCH)
            .map(|(id, title)| (id.clone(), title.generation.clone()))
            .collect();
        if !self.reconcile && self.removals.is_empty() && reads.is_empty() {
            return None;
        }
        self.disk_busy = true;
        Some(DiskWork {
            root: root.clone(),
            generation: self.root_generation.clone(),
            store: self.store.clone(),
            queue_owner: self.queue_owner,
            managed: self
                .reconcile
                .then(|| self.titles.keys().cloned().collect()),
            removals: std::mem::take(&mut self.removals),
            reads,
        })
    }

    fn finish_disk(&mut self, result: DiskResult) -> Vec<(String, ArtworkPaths)> {
        self.disk_busy = false;
        let mut updates = Vec::new();
        if !Arc::ptr_eq(&self.root_generation, &result.generation) {
            return updates;
        }
        let Some(store) = result.store else {
            self.disk_failed = true;
            self.removals.extend(result.removals);
            return updates;
        };
        self.store = Some(store);
        if let Some(reconciled) = result.reconciled {
            self.reconcile = !reconciled;
            self.disk_failed = !reconciled;
        }
        for (id, generation, local) in result.reads {
            if let Some(title) = self.titles.get_mut(&id)
                && Arc::ptr_eq(&title.generation, &generation)
            {
                if local.paths != ArtworkPaths::default() {
                    updates.push((id, local.paths.clone()));
                }
                title.local = Some(local);
            }
        }
        updates
    }

    fn network_work(&mut self) -> Option<NetworkWork> {
        if !self.queue_owner || self.reconcile || self.network_busy == NETWORK_LIMIT {
            return None;
        }
        let store = self.store.as_ref()?;
        let (id, title, tracked) = self.titles.iter_mut().find_map(|(id, title)| {
            let local = title.local.as_ref()?;
            if title.refreshing || !title.needs_refresh || !title.source.has_missing(&local.paths) {
                return None;
            }
            let tracked = local.tracked.clone()?;
            Some((id, title, tracked))
        })?;
        title.needs_refresh = false;
        title.refreshing = true;
        self.network_busy += 1;
        Some(NetworkWork {
            id: id.clone(),
            generation: title.generation.clone(),
            source: title.source.clone(),
            tracked,
            store: store.clone(),
        })
    }

    fn finish_network(&mut self, work: &NetworkWork, result: ArtworkPaths) -> Option<ArtworkPaths> {
        self.network_busy -= 1;
        let title = self.titles.get_mut(&work.id)?;
        if !Arc::ptr_eq(&title.generation, &work.generation) {
            return None;
        }
        title.refreshing = false;
        if !Arc::ptr_eq(&title.source, &work.source) {
            return None;
        }
        let paths = &mut title.local.as_mut()?.paths;
        // A cancelled or failed request must not clear an already validated asset.
        let updated = ArtworkPaths {
            poster: result.poster.or_else(|| paths.poster.clone()),
            backdrop: result.backdrop.or_else(|| paths.backdrop.clone()),
        };
        if *paths == updated {
            return None;
        }
        *paths = updated.clone();
        Some(updated)
    }
}

struct DiskWork {
    root: PathBuf,
    generation: Arc<()>,
    store: Option<OfflineArtwork>,
    queue_owner: bool,
    managed: Option<Vec<String>>,
    removals: HashSet<String>,
    reads: Vec<(String, Arc<()>)>,
}

struct DiskResult {
    generation: Arc<()>,
    store: Option<OfflineArtwork>,
    reconciled: Option<bool>,
    removals: HashSet<String>,
    reads: Vec<(String, Arc<()>, LocalTitle)>,
}

impl DiskWork {
    fn run(self) -> DiskResult {
        let mut result = DiskResult {
            generation: self.generation,
            store: self.store.or_else(|| {
                if self.queue_owner {
                    OfflineArtwork::open(&self.root).ok()
                } else {
                    OfflineArtwork::open_existing(&self.root).ok()
                }
            }),
            reconciled: None,
            removals: self.removals,
            reads: Vec::new(),
        };
        if let Some(store) = &result.store {
            if let Some(managed) = self.managed {
                // Only the engine holding the queue lock grants this pass. It runs before
                // this controller starts writing artwork based on any newer snapshot.
                result.reconciled = Some(
                    store
                        .remove_orphans(managed.iter().map(String::as_str))
                        .is_ok(),
                );
            }
            // Invalidate queued writes and delete old files before tracking a re-added title.
            for id in result.removals.drain() {
                store.remove(&id);
            }
            for (id, generation) in self.reads {
                let local = LocalTitle {
                    tracked: self.queue_owner.then(|| store.track(&id)).flatten(),
                    paths: store.paths(&id),
                };
                result.reads.push((id, generation, local));
            }
        }
        result
    }
}

struct NetworkWork {
    id: String,
    generation: Arc<()>,
    source: Arc<ArtworkSource>,
    tracked: ManagedArtworkTitle,
    store: OfflineArtwork,
}

impl NetworkWork {
    async fn run(self, posters: Arc<Posters>) -> (Self, ArtworkPaths) {
        let paths = match self.store.refresh(&posters, &self.tracked, &self.source) {
            Some(task) => task.await,
            None => ArtworkPaths::default(),
        };
        (self, paths)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;

    use kadr_engine::{
        Event, Settings,
        catalog::{Media, MediaKind},
    };

    use super::*;
    use crate::posters::{
        PosterPolicy,
        cache::{Cache, Image, TestDirectory},
    };

    const ID: &str = "trakt:movie:12";
    const POSTER: &str = "https://media.trakt.tv/movies/12/medium/poster.png";
    const BACKDROP: &str = "https://media.trakt.tv/movies/12/medium/fanart.png";
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\
        \x08\x02\x00\x00\x00\x90wS\xde\x00\x00\x00\x0cIDATx\x9cc\x90\xd0\x0b\x07\x00\x00\xff\
        \x00\x9e\xfb\x82\x17+\x00\x00\x00\x00IEND\xaeB\x60\x82";

    pub(crate) fn snapshot(root: PathBuf) -> Downloads {
        Downloads {
            titles: vec![DownloadTitle {
                media: Media {
                    id: ID.into(),
                    title: "Тестовый фильм".into(),
                    original_title: None,
                    year: None,
                    external: Default::default(),
                    aired_episodes: None,
                    rating_tenths: None,
                    runtime_minutes: None,
                    genres: Vec::new(),
                    certification: None,
                    external_ratings: Vec::new(),
                    description: String::new(),
                    poster_url: Some(POSTER.into()),
                    backdrop_url: Some(BACKDROP.into()),
                    kind: MediaKind::Movie,
                    episodes: Vec::new(),
                    attribution: "Trakt · Metadata provided by Trakt.".into(),
                    license: None,
                    source_page: "https://trakt.tv/movies/12".into(),
                },
                items: Vec::new(),
            }],
            directory: root.join("selected-download-destination"),
            default_directory: root.join("default-download-destination"),
            data_directory: root,
            queue_owner: true,
            used_bytes: 256,
            free_bytes: Some(8192),
        }
    }

    fn apply_disk(artwork: &mut Artwork) -> Vec<(String, ArtworkPaths)> {
        let result = artwork.disk_work().unwrap().run();
        artwork.finish_disk(result)
    }

    fn cached_posters(path: &std::path::Path) -> Arc<Posters> {
        let policy = PosterPolicy::default();
        policy.apply_event(&Event::PreferencesSaved(Settings {
            // Every cache miss fails closed without contacting the public origin.
            catalog_proxy: Some("http://[".into()),
            ..Settings::default()
        }));
        let client = Posters::with_cache_directory(policy, path).unwrap();
        Cache::open(path)
            .unwrap()
            .put(POSTER, &Image::new("image/png", PNG.to_vec()).unwrap())
            .unwrap();
        Arc::new(client)
    }

    fn run_network(work: NetworkWork, posters: Arc<Posters>) -> (NetworkWork, ArtworkPaths) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(work.run(posters.clone()))
    }

    #[test]
    fn cold_start_uses_validated_artwork_under_snapshot_data_directory_without_transport() {
        let temp = TestDirectory::new();
        let snapshot = snapshot(temp.0.join("engine-data"));
        let disposable = temp.0.join("disposable-cache");
        let mut online = Artwork::default();
        assert!(online.update(&snapshot, true).is_some());
        assert!(apply_disk(&mut online).is_empty());
        let (initial, paths) =
            run_network(online.network_work().unwrap(), cached_posters(&disposable));
        let saved = online.finish_network(&initial, paths).unwrap();
        assert!(saved.backdrop.is_none());
        drop(online);
        fs::remove_dir_all(&disposable).unwrap();

        // A corrupt second asset leaves only the validated poster visible offline.
        let poster = saved.poster.unwrap();
        assert!(poster.starts_with(snapshot.data_directory.join("managed-artwork-v1")));
        assert!(!snapshot.directory.exists());
        assert!(!snapshot.default_directory.exists());
        fs::write(poster.with_file_name("trakt-movie-12-backdrop.image"), PNG).unwrap();
        fs::write(poster.with_file_name("trakt-movie-12-backdrop.sum"), [0; 8]).unwrap();

        let mut offline = Artwork::default();
        offline.update(&snapshot, false);
        let [(id, artwork)] = apply_disk(&mut offline).try_into().ok().unwrap();
        assert_eq!(id, ID);
        assert_eq!(artwork.poster, Some(poster));
        assert!(artwork.backdrop.is_none());
        assert!(!disposable.exists());
    }

    #[test]
    fn only_a_queue_owner_reconciles_artwork_after_an_interrupted_final_removal() {
        let temp = TestDirectory::new();
        let mut snapshot = snapshot(temp.0.join("engine-data"));
        let mut owner = Artwork::default();
        owner.update(&snapshot, true);
        apply_disk(&mut owner);
        let (work, paths) = run_network(
            owner.network_work().unwrap(),
            cached_posters(&temp.0.join("disposable-cache")),
        );
        let poster = owner.finish_network(&work, paths).unwrap().poster.unwrap();
        assert!(poster.exists());

        // Model a process exit after the final row was removed, before its artwork event ran.
        snapshot.titles.clear();
        drop(work);
        drop(owner);
        let mut observer = Artwork::default();
        observer.update(&snapshot, false);
        assert!(observer.disk_work().is_none());
        assert!(poster.exists());

        let mut reopened = Artwork::default();
        reopened.update(&snapshot, true);
        assert!(apply_disk(&mut reopened).is_empty());
        assert!(!poster.exists());
        assert!(!poster.with_extension("sum").exists());
        assert!(reopened.disk_work().is_none());
    }

    #[test]
    fn progress_does_not_repeat_misses_and_source_changes_trigger_one_new_attempt() {
        let temp = TestDirectory::new();
        let mut snapshot = snapshot(temp.0.join("engine-data"));
        let mut artwork = Artwork::default();
        artwork.update(&snapshot, true);
        apply_disk(&mut artwork);
        let initial = artwork.network_work().unwrap();
        assert!(artwork.network_work().is_none());
        assert!(
            artwork
                .finish_network(&initial, ArtworkPaths::default())
                .is_none()
        );

        for used_bytes in 300..310 {
            snapshot.used_bytes = used_bytes;
            assert!(artwork.update(&snapshot, true).is_none());
            assert!(artwork.disk_work().is_none());
            assert!(artwork.network_work().is_none());
        }

        snapshot.titles[0].media.backdrop_url = None;
        assert!(artwork.update(&snapshot, true).is_some());
        assert!(artwork.disk_work().is_none());
        let next = artwork.network_work().unwrap();
        assert!(!Arc::ptr_eq(&initial.source, &next.source));
        assert!(artwork.network_work().is_none());
    }

    #[test]
    fn local_reads_are_batched_and_network_refreshes_have_a_shared_limit() {
        let temp = TestDirectory::new();
        let mut snapshot = snapshot(temp.0.join("engine-data"));
        let title = snapshot.titles[0].clone();
        for id in 13..13 + LOCAL_BATCH {
            let mut title = title.clone();
            title.media.id = format!("trakt:movie:{id}");
            snapshot.titles.push(title);
        }
        let mut artwork = Artwork::default();
        artwork.update(&snapshot, true);
        let first = artwork.disk_work().unwrap();
        assert_eq!(first.reads.len(), LOCAL_BATCH);
        assert!(artwork.disk_work().is_none());
        artwork.finish_disk(first.run());
        let second = artwork.disk_work().unwrap();
        assert_eq!(second.reads.len(), 1);
        artwork.finish_disk(second.run());
        assert!(artwork.disk_work().is_none());

        let active: Vec<_> = (0..NETWORK_LIMIT)
            .map(|_| artwork.network_work().unwrap())
            .collect();
        assert!(artwork.network_work().is_none());
        artwork.finish_network(&active[0], ArtworkPaths::default());
        let next = artwork.network_work().unwrap();
        assert!(active.iter().all(|previous| previous.id != next.id));
    }

    #[test]
    fn final_removal_clears_the_files_and_ignores_old_results_after_readd() {
        let temp = TestDirectory::new();
        let snapshot = snapshot(temp.0.join("engine-data"));
        let mut artwork = Artwork::default();
        artwork.update(&snapshot, true);
        // The title is removed and re-added before the first background read returns.
        let old_read = artwork.disk_work().unwrap().run();
        artwork.remove([ID.into()]);
        artwork.update(&snapshot, true);
        assert!(artwork.finish_disk(old_read).is_empty());
        assert!(artwork.network_work().is_none());
        assert!(apply_disk(&mut artwork).is_empty());

        let posters = cached_posters(&temp.0.join("disposable-cache"));
        let (old_work, old_paths) = run_network(artwork.network_work().unwrap(), posters.clone());
        let first = old_paths.poster.as_ref().unwrap().clone();
        assert!(first.is_file());

        artwork.remove([ID.into()]);
        artwork.update(&snapshot, true);
        assert!(apply_disk(&mut artwork).is_empty());
        assert!(!first.exists());
        let new_work = artwork.network_work().unwrap();
        assert!(artwork.finish_network(&old_work, old_paths).is_none());
        assert!(artwork.network_work().is_none());
        let (stale, paths) = run_network(old_work, posters.clone());
        assert!(paths == ArtworkPaths::default());
        assert!(!first.exists());
        drop(stale);
        let (fresh, paths) = run_network(new_work, posters);
        assert_eq!(
            artwork.finish_network(&fresh, paths).unwrap().poster,
            Some(first)
        );
    }
}
