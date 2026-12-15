//! Durable copies of the artwork in managed Trakt title snapshots.
#![forbid(unsafe_code)]

use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use futures_util::future::BoxFuture;
use gpui::http_client::Url;
use kadr_engine::catalog::{Media, MediaKind, is_public_catalog_image};
use tokio::sync::{Notify, Semaphore};

use crate::posters::{
    PosterImages, Posters,
    cache::{Image, MAX_IMAGE_BYTES, PrivateDirectory, checksum},
};

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct ArtworkPaths {
    pub poster: Option<PathBuf>,
    pub backdrop: Option<PathBuf>,
}

pub(crate) struct ArtworkSource {
    id: String,
    kind: MediaKind,
    poster: Option<String>,
    backdrop: Option<String>,
}

impl ArtworkSource {
    pub(crate) fn from_media(media: &Media) -> Self {
        Self {
            id: media.id.clone(),
            kind: media.kind,
            poster: media.poster_url.clone(),
            backdrop: media.backdrop_url.clone(),
        }
    }

    pub(crate) fn matches(&self, media: &Media) -> bool {
        self.id == media.id
            && self.kind == media.kind
            && self.poster == media.poster_url
            && self.backdrop == media.backdrop_url
    }

    pub(crate) fn has_missing(&self, paths: &ArtworkPaths) -> bool {
        (self.poster.is_some() && paths.poster.is_none())
            || (self.backdrop.is_some() && paths.backdrop.is_none())
    }
}

/// One instance per desktop controller. Clones share pending refreshes.
#[derive(Clone)]
pub(crate) struct OfflineArtwork(Arc<Store>);

/// Identity of one period during which a title has managed jobs or copies.
/// A retry must reuse this handle so a removed title cannot be restored by it.
#[derive(Clone)]
pub(crate) struct ManagedArtworkTitle {
    title: Title,
    generation: Arc<()>,
}

struct Store {
    directory: PrivateDirectory,
    titles: Mutex<HashMap<Title, ManagedTitleState>>,
    downloads: Semaphore,
}

#[derive(Default)]
struct ManagedTitleState {
    generation: Arc<()>,
    refresh: Option<Arc<Notify>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Title {
    Movie(u64),
    Show(u64),
}

impl Title {
    fn parse(media_id: &str) -> Option<Self> {
        let (kind, id) = media_id.strip_prefix("trakt:")?.split_once(':')?;
        Self::from_parts(kind, id)
    }

    fn from_parts(kind: &str, id: &str) -> Option<Self> {
        if id.starts_with('0') || !id.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let id = id.parse().ok()?;
        match kind {
            "movie" => Some(Self::Movie(id)),
            "show" => Some(Self::Show(id)),
            _ => None,
        }
    }

    fn from_asset_name(name: &str) -> Option<Self> {
        let (kind, rest) = name.strip_prefix("trakt-")?.split_once('-')?;
        let (id, asset) = rest.split_once('-')?;
        if !matches!(
            asset,
            "poster.image" | "poster.sum" | "backdrop.image" | "backdrop.sum"
        ) {
            return None;
        }
        Self::from_parts(kind, id)
    }

    fn for_source(source: &ArtworkSource) -> Option<Self> {
        let title = Self::parse(&source.id)?;
        matches!(
            (title, source.kind),
            (Self::Movie(_), MediaKind::Movie) | (Self::Show(_), MediaKind::Series)
        )
        .then_some(title)
    }
}

#[derive(Clone, Copy)]
enum Asset {
    Poster,
    Backdrop,
}

impl Asset {
    fn names(self, title: Title) -> (String, String) {
        let (kind, id) = match title {
            Title::Movie(id) => ("movie", id),
            Title::Show(id) => ("show", id),
        };
        let role = match self {
            Self::Poster => "poster",
            Self::Backdrop => "backdrop",
        };
        let name = format!("trakt-{kind}-{id}-{role}");
        (format!("{name}.image"), format!("{name}.sum"))
    }
}

impl OfflineArtwork {
    pub(crate) fn open(data_directory: &Path) -> io::Result<Self> {
        PrivateDirectory::open(&data_directory.join("managed-artwork-v1")).map(Self::with_directory)
    }

    pub(crate) fn open_existing(data_directory: &Path) -> io::Result<Self> {
        PrivateDirectory::open_existing(&data_directory.join("managed-artwork-v1"))
            .map(Self::with_directory)
    }

    fn with_directory(directory: PrivateDirectory) -> Self {
        Self(Arc::new(Store {
            directory,
            titles: Mutex::default(),
            downloads: Semaphore::new(2),
        }))
    }

    /// Validated local paths, even with no catalog client or disposable cache.
    /// Run off the UI thread and pass PathBuf to the UI as a local image source.
    pub(crate) fn paths(&self, media_id: &str) -> ArtworkPaths {
        Title::parse(media_id).map_or_else(ArtworkPaths::default, |title| self.0.paths(title))
    }

    /// Reconcile the private namespace before loading or refreshing any titles.
    /// The caller must keep authoritative membership stable for the whole sweep.
    pub(crate) fn remove_orphans<'a>(
        &self,
        managed: impl IntoIterator<Item = &'a str>,
    ) -> io::Result<()> {
        let managed: HashSet<_> = managed.into_iter().filter_map(Title::parse).collect();
        self.0.directory.write(|writer| {
            for entry in writer.entries()? {
                let name = entry?.file_name();
                if let Some(name) = name.to_str()
                    && let Some(title) = Title::from_asset_name(name)
                    && !managed.contains(&title)
                {
                    let _ = writer.remove(name);
                }
            }
            Ok(())
        })
    }

    /// Call from the authoritative set of managed titles. Tracking performs
    /// no disk or network I/O and returns the same identity until removal.
    pub(crate) fn track(&self, media_id: &str) -> Option<ManagedArtworkTitle> {
        let title = Title::parse(media_id)?;
        let mut titles = self.0.titles.lock().unwrap();
        let state = titles.entry(title).or_default();
        Some(ManagedArtworkTitle {
            title,
            generation: state.generation.clone(),
        })
    }

    /// Start a best-effort refresh from an already available managed snapshot.
    /// This performs no metadata lookup. Call again after settings or
    /// connectivity changes. At most one refresh is in flight per title.
    pub(crate) fn refresh(
        &self,
        posters: &Posters,
        tracked: &ManagedArtworkTitle,
        source: &ArtworkSource,
    ) -> Option<BoxFuture<'static, ArtworkPaths>> {
        let title = Title::for_source(source)?;
        if title != tracked.title {
            return None;
        }
        let images = posters.images();
        if !images.enabled() {
            return None;
        }
        let urls = [
            source.poster.as_deref().and_then(public_url),
            source.backdrop.as_deref().and_then(public_url),
        ];
        if urls.iter().all(Option::is_none) {
            return None;
        }
        let refresh = self.0.begin(tracked)?;
        let task = posters.spawn(async move {
            tokio::select! {
                biased;
                _ = refresh.stop.notified() => ArtworkPaths::default(),
                paths = refresh.download_missing(images, urls) => paths,
            }
        });
        Some(Box::pin(async move { task.await.unwrap_or_default() }))
    }

    /// Call on authoritative removal of the last managed job or copy.
    /// A later refresh must come from a newly managed snapshot.
    pub(crate) fn remove(&self, media_id: &str) {
        let Some(title) = Title::parse(media_id) else {
            return;
        };
        let mut titles = self.0.titles.lock().unwrap();
        if let Some(stop) = titles.remove(&title).and_then(|state| state.refresh) {
            // notify_one also wakes the refresh if it has not started yet.
            stop.notify_one();
        }
        let _ = self.0.directory.write(|writer| {
            for asset in [Asset::Poster, Asset::Backdrop] {
                let (data, sum) = asset.names(title);
                let _ = writer.remove(&sum);
                let _ = writer.remove(&data);
            }
            Ok(())
        });
    }
}

fn public_url(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw).ok()?;
    (parsed.as_str() == raw && is_public_catalog_image(&parsed)).then(|| raw.to_owned())
}

impl Store {
    fn paths(&self, title: Title) -> ArtworkPaths {
        ArtworkPaths {
            poster: self.path(title, Asset::Poster),
            backdrop: self.path(title, Asset::Backdrop),
        }
    }

    fn path(&self, title: Title, asset: Asset) -> Option<PathBuf> {
        let (data, sum) = asset.names(title);
        let expected = self.directory.read(&sum, 8).ok()??;
        let bytes = self.directory.read(&data, MAX_IMAGE_BYTES).ok()??;
        (!bytes.is_empty() && expected == checksum(&[data.as_bytes(), &bytes]).to_be_bytes())
            .then(|| self.directory.path(&data))
    }

    fn begin(self: &Arc<Self>, tracked: &ManagedArtworkTitle) -> Option<Refresh> {
        let mut titles = self.titles.lock().unwrap();
        let state = titles.get_mut(&tracked.title)?;
        if !Arc::ptr_eq(&state.generation, &tracked.generation) || state.refresh.is_some() {
            return None;
        }
        let stop = Arc::new(Notify::new());
        state.refresh = Some(stop.clone());
        Some(Refresh {
            store: self.clone(),
            title: tracked.title,
            stop,
        })
    }

    fn publish(&self, title: Title, stop: &Arc<Notify>, asset: Asset, image: Image) {
        // Keep publication and removal in the same critical section. A
        // blocking write already queued when the refresh is cancelled must
        // also check its identity before writing.
        let titles = self.titles.lock().unwrap();
        if !titles
            .get(&title)
            .is_some_and(|state| state.is_current(stop))
        {
            return;
        }
        let (data, sum) = asset.names(title);
        let digest = checksum(&[data.as_bytes(), &image.bytes]).to_be_bytes();
        let _ = self.directory.write(|writer| {
            writer.check_file(&sum)?;
            writer.replace(&data, &image.bytes)?;
            writer.replace(&sum, &digest)
        });
    }
}

struct Refresh {
    store: Arc<Store>,
    title: Title,
    stop: Arc<Notify>,
}

impl Refresh {
    async fn download_missing(
        &self,
        images: PosterImages,
        [poster, backdrop]: [Option<String>; 2],
    ) -> ArtworkPaths {
        let Ok(_permit) = self.store.downloads.acquire().await else {
            return ArtworkPaths::default();
        };
        let store = self.store.clone();
        let title = self.title;
        let Ok(mut paths) = tokio::task::spawn_blocking(move || store.paths(title)).await else {
            return ArtworkPaths::default();
        };

        for (path, asset, url) in [
            (&mut paths.poster, Asset::Poster, poster),
            (&mut paths.backdrop, Asset::Backdrop, backdrop),
        ] {
            if path.is_some() {
                continue;
            }
            let Some(url) = url else { continue };
            let Ok(image) = images.image(&url).await else {
                continue;
            };
            let store = self.store.clone();
            let stop = self.stop.clone();
            *path = tokio::task::spawn_blocking(move || {
                store.publish(title, &stop, asset, image);
                store.path(title, asset)
            })
            .await
            .unwrap_or_default();
        }
        paths
    }
}

impl Drop for Refresh {
    fn drop(&mut self) {
        let mut titles = self.store.titles.lock().unwrap();
        if let Some(state) = titles.get_mut(&self.title)
            && state.is_current(&self.stop)
        {
            state.refresh = None;
        }
    }
}

impl ManagedTitleState {
    fn is_current(&self, stop: &Arc<Notify>) -> bool {
        self.refresh
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, stop))
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, time::Duration};

    use kadr_engine::{Event, Settings};

    use super::*;
    use crate::posters::{
        PosterPolicy,
        cache::{Cache, TestDirectory},
    };

    const POSTER: &str = "https://media.trakt.tv/movies/12/medium/poster.png";
    const BACKDROP: &str =
        "https://walter-r2.trakt.tv/images/movies/000/012/601/fanarts/medium/demo.png";
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\
        \x08\x02\x00\x00\x00\x90wS\xde\x00\x00\x00\x0cIDATx\x9cc\x90\xd0\x0b\x07\x00\x00\xff\
        \x00\x9e\xfb\x82\x17+\x00\x00\x00\x00IEND\xaeB\x60\x82";

    fn image() -> Image {
        Image::new("image/png", PNG.to_vec()).unwrap()
    }

    fn media() -> Media {
        Media {
            id: "trakt:movie:12".into(),
            title: "Test movie".into(),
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
        }
    }

    fn enable(policy: &PosterPolicy) {
        // A cache miss fails closed without contacting the public origin.
        policy.apply_event(&Event::PreferencesSaved(Settings {
            catalog_proxy: Some("http://[".into()),
            ..Settings::default()
        }));
    }

    #[test]
    fn retries_missing_assets_and_reads_both_after_offline_reopen() {
        let temp = TestDirectory::new();
        let data = temp.0.join("data");
        let disposable = temp.0.join("cache/catalog-images-v1");
        let store = OfflineArtwork::open(&data).unwrap();
        let media = media();
        let tracked = store.track(&media.id).unwrap();
        let same_title = store.track(&media.id).unwrap();
        assert!(Arc::ptr_eq(&tracked.generation, &same_title.generation));
        let policy = PosterPolicy::default();
        let posters = Posters::with_cache_directory(policy.clone(), &disposable).unwrap();
        let cache = Cache::open(&disposable).unwrap();
        assert!(
            store
                .refresh(&posters, &tracked, &ArtworkSource::from_media(&media))
                .is_none()
        );
        assert!(store.paths(&media.id) == ArtworkPaths::default());

        enable(&policy);
        cache.put(POSTER, &image()).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let paths = runtime.block_on(
            store
                .refresh(&posters, &tracked, &ArtworkSource::from_media(&media))
                .unwrap(),
        );
        assert!(paths.poster.is_some());
        assert!(paths.backdrop.is_none());

        fs::write(paths.poster.unwrap(), b"broken poster").unwrap();
        cache.put(BACKDROP, &image()).unwrap();
        let complete = runtime.block_on(
            store
                .refresh(&posters, &tracked, &ArtworkSource::from_media(&media))
                .unwrap(),
        );
        assert!(complete.poster.is_some());
        assert!(complete.backdrop.is_some());
        drop(cache);
        drop(posters);
        drop(store);
        fs::remove_dir_all(&disposable).unwrap();
        let offline = OfflineArtwork::open(&data).unwrap();
        let persisted = offline.paths(&media.id);
        assert!(persisted == complete);
        let poster = persisted.poster.unwrap();
        assert_eq!(fs::read(&poster).unwrap(), PNG);
        assert_eq!(fs::read(persisted.backdrop.as_ref().unwrap()).unwrap(), PNG);
        assert_eq!(media.attribution, "Trakt · Metadata provided by Trakt.");
        assert!(offline.paths("trakt:show:12") == ArtworkPaths::default());

        let mut corrupt = PNG.to_vec();
        corrupt[40] ^= 0x80;
        fs::write(&poster, &corrupt).unwrap();
        let remaining = offline.paths(&media.id);
        assert!(remaining.poster.is_none());
        assert!(remaining.backdrop == persisted.backdrop);
        fs::remove_file(persisted.backdrop.unwrap()).unwrap();
        assert!(offline.paths(&media.id) == ArtworkPaths::default());
    }

    #[test]
    fn rejects_invalid_titles_private_urls_and_unsafe_local_files() {
        use std::os::unix::fs::symlink;

        let temp = TestDirectory::new();
        let store = OfflineArtwork::open(&temp.0.join("data")).unwrap();
        let title = Title::Movie(12);
        let asset = Asset::Poster;
        let (data, sum) = asset.names(title);
        let tracked = store.track("trakt:movie:12").unwrap();
        let refresh = store.0.begin(&tracked).unwrap();
        let outside = temp.0.join("unrelated");
        fs::write(&outside, b"private").unwrap();
        let path = store.0.directory.path(&data);
        symlink(&outside, &path).unwrap();
        store.0.publish(title, &refresh.stop, asset, image());
        assert!(store.0.path(title, asset).is_none());
        assert!(!store.0.directory.path(&sum).exists());
        store.remove("trakt:movie:12");
        assert_eq!(fs::read(&outside).unwrap(), b"private");
        assert!(fs::symlink_metadata(&path).unwrap().is_symlink());

        for id in [
            "trakt:movie:0",
            "trakt:movie:01",
            "trakt:show:+12",
            "trakt:person:12",
            "trakt:movie:18446744073709551616",
            "trakt:movie:12:1",
            "trakt:movie:../unrelated",
        ] {
            assert!(Title::parse(id).is_none(), "{id}");
            assert!(store.paths(id) == ArtworkPaths::default());
        }
        for url in [
            "file:///private/cover.png",
            "https://media.trakt.tv.example/movies/12/medium/poster.png",
            "https://user:secret@media.trakt.tv/movies/12/medium/poster.png",
            "https://media.trakt.tv/movies/12/medium/poster.png?key=private",
            "https://media.trakt.tv/movies/12/../12/medium/poster.png",
        ] {
            assert!(public_url(url).is_none());
        }

        let policy = PosterPolicy::default();
        enable(&policy);
        let posters = Posters::with_cache_directory(policy, &temp.0.join("cache")).unwrap();
        let mut candidate = media();
        let tracked = store.track(&candidate.id).unwrap();
        candidate.kind = MediaKind::Series;
        assert!(
            store
                .refresh(&posters, &tracked, &ArtworkSource::from_media(&candidate))
                .is_none()
        );
        candidate.kind = MediaKind::Movie;
        candidate.id = "trakt:movie:13".into();
        assert!(
            store
                .refresh(&posters, &tracked, &ArtworkSource::from_media(&candidate))
                .is_none()
        );
    }

    #[test]
    fn removal_rejects_late_disk_writes_and_allows_a_new_refresh() {
        let temp = TestDirectory::new();
        let store = OfflineArtwork::open(&temp.0.join("data")).unwrap();
        let id = "trakt:movie:12";
        let title = Title::Movie(12);
        let tracked = store.track(id).unwrap();
        let old = store.0.begin(&tracked).unwrap();
        assert!(store.0.begin(&tracked).is_none());
        store.0.publish(title, &old.stop, Asset::Poster, image());
        let first = store.paths(id).poster.unwrap();

        store.remove(id);
        assert!(!first.exists());
        assert!(store.0.begin(&tracked).is_none());
        let readded = store.track(id).unwrap();
        assert!(store.0.begin(&tracked).is_none());
        let fresh = store.0.begin(&readded).unwrap();
        store.0.publish(title, &old.stop, Asset::Backdrop, image());
        assert!(store.paths(id) == ArtworkPaths::default());
        drop(old);
        assert!(store.0.begin(&readded).is_none());
        store
            .0
            .publish(title, &fresh.stop, Asset::Backdrop, image());
        assert!(store.paths(id).backdrop.is_some());
    }

    #[test]
    fn reconciliation_after_reopen_removes_only_owned_orphan_assets() {
        use std::os::unix::fs::symlink;

        let temp = TestDirectory::new();
        let data = temp.0.join("data");
        let store = OfflineArtwork::open(&data).unwrap();
        for id in ["trakt:movie:12", "trakt:show:23"] {
            let tracked = store.track(id).unwrap();
            let refresh = store.0.begin(&tracked).unwrap();
            for asset in [Asset::Poster, Asset::Backdrop] {
                store
                    .0
                    .publish(tracked.title, &refresh.stop, asset, image());
            }
        }
        let unrelated = store.0.directory.path("notes.txt");
        let ambiguous = store.0.directory.path("trakt-movie-012-poster.image");
        let symlink_path = store.0.directory.path("trakt-movie-44-poster.image");
        for path in [&unrelated, &ambiguous] {
            fs::write(path, b"unrelated").unwrap();
        }
        symlink(&unrelated, &symlink_path).unwrap();
        let orphan_path = store.paths("trakt:movie:12").poster.unwrap();
        drop(store);

        let reopened = OfflineArtwork::open(&data).unwrap();
        reopened.remove_orphans(["trakt:show:23"]).unwrap();
        assert!(!orphan_path.exists());
        assert!(!orphan_path.with_extension("sum").exists());
        assert!(reopened.paths("trakt:show:23").backdrop.is_some());
        assert_eq!(fs::read(unrelated).unwrap(), b"unrelated");
        assert_eq!(fs::read(ambiguous).unwrap(), b"unrelated");
        assert!(fs::symlink_metadata(symlink_path).unwrap().is_symlink());
    }

    #[test]
    fn removal_cancels_a_queued_refresh_before_it_can_fetch() {
        let temp = TestDirectory::new();
        let store = OfflineArtwork::open(&temp.0.join("data")).unwrap();
        let policy = PosterPolicy::default();
        enable(&policy);
        let posters = Posters::with_cache_directory(policy, &temp.0.join("cache")).unwrap();
        let slots = store.0.downloads.try_acquire_many(2).unwrap();
        let media = media();
        let tracked = store.track(&media.id).unwrap();
        let result = store
            .refresh(&posters, &tracked, &ArtworkSource::from_media(&media))
            .unwrap();
        assert!(
            store
                .refresh(&posters, &tracked, &ArtworkSource::from_media(&media))
                .is_none()
        );
        store.remove(&media.id);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let cancelled = runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), result)
                .await
                .expect("removal cancels a refresh waiting for a download slot")
        });
        assert!(cancelled == ArtworkPaths::default());
        drop(slots);
        assert!(
            store
                .refresh(&posters, &tracked, &ArtworkSource::from_media(&media))
                .is_none()
        );
        assert!(store.paths(&media.id) == ArtworkPaths::default());
    }

    #[test]
    fn removal_cancels_an_active_request_to_the_confirmed_proxy() {
        use std::{
            io::{BufRead, BufReader},
            net::TcpListener,
            time::Instant,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let temp = TestDirectory::new();
        let store = OfflineArtwork::open(&temp.0.join("data")).unwrap();
        let policy = PosterPolicy::default();
        policy.apply_event(&Event::PreferencesSaved(Settings {
            catalog_proxy: Some(format!("http://{}", listener.local_addr().unwrap())),
            ..Settings::default()
        }));
        let posters = Posters::with_cache_directory(policy, &temp.0.join("cache")).unwrap();
        let media = media();
        let tracked = store.track(&media.id).unwrap();
        let refresh = store
            .refresh(&posters, &tracked, &ArtworkSource::from_media(&media))
            .unwrap();

        // Stall the approved route at CONNECT without contacting the CDN.
        let deadline = Instant::now() + Duration::from_secs(5);
        let connection = loop {
            match listener.accept() {
                Ok((connection, _)) => break connection,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "the proxy was not used");
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("proxy accept failed: {error}"),
            }
        };
        // macOS can inherit nonblocking mode from the listener.
        connection.set_nonblocking(false).unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut connection = BufReader::new(connection);
        let mut line = String::new();
        connection.read_line(&mut line).unwrap();
        assert!(line.starts_with("CONNECT media.trakt.tv:443 "));
        loop {
            line.clear();
            assert_ne!(connection.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        store.remove(&media.id);
        connection
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        line.clear();
        assert_eq!(connection.read_line(&mut line).unwrap(), 0);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let cancelled = runtime.block_on(refresh);
        assert!(cancelled == ArtworkPaths::default());
        assert!(
            store
                .refresh(&posters, &tracked, &ArtworkSource::from_media(&media))
                .is_none()
        );
    }
}
