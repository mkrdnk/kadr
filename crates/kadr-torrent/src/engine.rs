//! Consent-gated production torrent preparation and selected-file playback.
//!
//! Metadata preparation never creates payload files. Reserve the piece
//! coverage for each selection or buffer before opening its cache directory.

use std::{
    collections::HashSet,
    net::{Ipv4Addr, SocketAddr},
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Result, anyhow, bail};
use bytes::Bytes;
use caseless::Caseless;
use kadr_core::torrent::TorrentRelativePath;
use kadr_media::ByteSource;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, Api, DhtSessionConfig, ListenerMode,
    ListenerOptions, ManagedTorrent, Session, SessionOptions, TorrentStatsState,
    limits::LimitsConfig,
};
use tokio::io::AsyncReadExt;
pub use tokio_util::sync::CancellationToken;
use unicode_normalization::UnicodeNormalization;

use crate::{TorrentByteSource, TorrentFile, reject_symlink};

mod coverage;
mod output;

pub use coverage::{CoveredFile, PieceCoverage};
use coverage::{Layout, LayoutFile, STARTUP_BYTES};
use output::OutputLease;

const STATUS_INTERVAL: Duration = Duration::from_millis(100);

/// `Paused` is not a zero-valued rate: zero in upstream means unlimited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateLimit {
    Paused,
    Unlimited,
    Bps(u32),
}

impl RateLimit {
    fn bps(self) -> Result<Option<NonZeroU32>> {
        match self {
            Self::Bps(1..16_384) => {
                bail!("torrent rate limit must be at least 16384 bytes per second");
            }
            Self::Bps(bps) => NonZeroU32::new(bps)
                .map(Some)
                .ok_or_else(|| anyhow!("rate limit must be positive")),
            _ => Ok(None),
        }
    }
}

#[derive(Clone, Debug)]
pub struct EngineOptions {
    pub download_limit: RateLimit,
    pub upload_limit: RateLimit,
    pub peer_limit: usize,
    /// Explicit permission for all BitTorrent networking, including metadata.
    pub network_enabled: bool,
    /// DHT and trackers. False also binds sockets to the loopback interface and
    /// accepts only explicit loopback peers; intended for deterministic tests.
    pub discovery_enabled: bool,
    pub initial_peers: Vec<SocketAddr>,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            download_limit: RateLimit::Unlimited,
            upload_limit: RateLimit::Paused,
            peer_limit: 40,
            network_enabled: false,
            discovery_enabled: true,
            initial_peers: Vec::new(),
        }
    }
}

impl EngineOptions {
    fn validate(&self) -> Result<()> {
        if !self.network_enabled {
            bail!("BitTorrent networking requires consent");
        }
        if self.peer_limit == 0 {
            bail!("peer limit must be positive");
        }
        self.download_limit.bps()?;
        self.upload_limit.bps()?;
        if self.initial_peers.iter().any(|peer| {
            peer.port() == 0
                || (!self.discovery_enabled && (!peer.is_ipv4() || !peer.ip().is_loopback()))
        }) {
            bail!("invalid initial peer");
        }
        Ok(())
    }

    fn limits(&self) -> Result<LimitsConfig> {
        Ok(LimitsConfig {
            download_bps: self.download_limit.bps()?,
            upload_bps: self.upload_limit.bps()?,
        })
    }
}

/// Validated metadata. Names are sensitive and deliberately redacted by Debug.
/// No live session or file handles survive preparation.
#[derive(Clone)]
pub struct PreparedTorrent {
    pub info_hash: String,
    pub files: Vec<TorrentFile>,
    pub total_bytes: u64,
    layout: Arc<Layout>,
    metainfo: Bytes,
    resolved_peers: Vec<SocketAddr>,
}

impl std::fmt::Debug for PreparedTorrent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedTorrent")
            .field("info_hash", &self.info_hash)
            .field("files", &self.files)
            .field("total_bytes", &self.total_bytes)
            .finish_non_exhaustive()
    }
}

impl PreparedTorrent {
    /// Pure offline parse: no sockets, directories or payload files.
    pub fn from_bytes(bytes: Bytes) -> Result<Self> {
        let meta = librqbit::torrent_from_bytes(&bytes)
            .map_err(|_| anyhow!("cannot parse torrent metadata"))?;
        let info_hash = meta.info_hash.as_string();
        let info = meta.info.data;
        let piece_bytes = u64::from(info.piece_length);
        let total_bytes = match (&info.files, info.length) {
            (Some(files), None) => files
                .iter()
                .try_fold(0u64, |sum, file| sum.checked_add(file.length)),
            (None, length) => length,
            (Some(_), Some(_)) => None,
        }
        .filter(|&len| len > 0 && len <= i64::MAX as u64)
        .ok_or_else(|| anyhow!("invalid torrent length"))?;
        // Check before handing arithmetic to upstream's length constructor,
        // which assumes nonzero pieces and u32-sized piece/chunk indices.
        if piece_bytes == 0 {
            bail!("invalid torrent piece length");
        }
        let pieces = total_bytes.div_ceil(piece_bytes);
        let chunk_bytes = 16 * 1024;
        let last_piece_bytes = total_bytes - (pieces - 1) * piece_bytes;
        let chunks = (pieces - 1) * piece_bytes.div_ceil(chunk_bytes)
            + last_piece_bytes.div_ceil(chunk_bytes);
        if pieces > u64::from(u32::MAX)
            || chunks > u64::from(u32::MAX)
            || info.pieces.as_ref().len() as u64 != pieces * 20
        {
            bail!("invalid torrent piece hashes or count");
        }
        let info = info
            .validate()
            .map_err(|_| anyhow!("invalid torrent metadata"))?;
        let mut files = Vec::new();
        let mut paths = HashSet::new();
        let mut offset = 0;
        for (id, file) in info.iter_file_details().enumerate() {
            // Validate components separately too: a literal '/' in a bencoded
            // component must not change the on-disk tree after joining.
            let components = file.filename.to_vec();
            let mut canonical_components = Vec::with_capacity(components.len());
            for component in &components {
                if component.contains('/') {
                    bail!("invalid torrent file path");
                }
                TorrentRelativePath::new(component.clone())
                    .map_err(|_| anyhow!("invalid torrent file path"))?;
                canonical_components.push(path_component_collision_key(component)?);
            }
            let path = TorrentRelativePath::new(components.join("/"))
                .map_err(|_| anyhow!("invalid torrent file path"))?;
            let attrs = file.attrs();
            if attrs.symlink || (!attrs.padding && !paths.insert(canonical_components.join("/"))) {
                bail!("conflicting or unsupported torrent file paths");
            }
            files.push(LayoutFile {
                file: TorrentFile {
                    id,
                    relative_filename: path.as_path().to_owned(),
                    len: file.len,
                },
                offset,
                padding: attrs.padding,
            });
            offset += file.len;
        }
        // Apply the same Unicode collision rule to file/directory prefixes.
        // Distinct metadata files must never alias one physical file: later
        // writes could otherwise invalidate bytes already marked verified.
        for path in &paths {
            for (index, _) in path.match_indices('/') {
                if paths.contains(&path[..index]) {
                    bail!("conflicting torrent file paths");
                }
            }
        }
        let display_files = files.iter().map(|file| file.file.clone()).collect();
        Ok(Self {
            layout: Arc::new(Layout {
                info_hash: info_hash.clone(),
                files,
                total_bytes,
                piece_bytes,
            }),
            info_hash,
            files: display_files,
            total_bytes,
            metainfo: bytes,
            resolved_peers: Vec::new(),
        })
    }

    /// Cache identity from the same immutable metainfo used for piece coverage.
    pub fn validated_info_hash(&self) -> &str {
        &self.layout.info_hash
    }

    pub fn selected_file_coverage(&self, file_id: usize) -> Result<PieceCoverage> {
        self.layout.coverage(file_id, u64::MAX)
    }

    /// Reserve this coverage before starting either kind of startup buffer.
    pub fn startup_coverage(&self, file_id: usize) -> Result<PieceCoverage> {
        self.layout.coverage(file_id, STARTUP_BYTES)
    }

    /// BEP 9 metadata exchange only. `list_only` stops before storage creation.
    /// Callers should bound this future with their metadata deadline.
    pub async fn from_magnet(
        magnet: &str,
        options: EngineOptions,
        cancel: CancellationToken,
    ) -> Result<Self> {
        options.validate()?;
        if !magnet.starts_with("magnet:?") {
            bail!("invalid magnet link");
        }
        // No caller-controlled URL is passed to the upstream HTTP fetch branch.
        let token = cancel.child_token();
        let _cancel_on_drop = token.clone().drop_guard();
        let session = create_session(PathBuf::new(), &options, token.clone()).await?;
        let lease = SessionLease::new(session.clone(), None);
        let listed = tokio::select! {
            biased;
            () = token.cancelled() => bail!("torrent metadata resolution cancelled"),
            result = session.add_torrent(
                AddTorrent::from_url(magnet),
                Some(AddTorrentOptions {
                    list_only: true,
                    sub_folder: Some("payload".into()),
                    disable_trackers: !options.discovery_enabled,
                    initial_peers: Some(options.initial_peers.clone()),
                    peer_limit: Some(options.peer_limit),
                    ..Default::default()
                }),
            ) => result.map_err(|_| anyhow!("cannot resolve torrent metadata"))?,
        };
        let AddTorrentResponse::ListOnly(listed) = listed else {
            bail!("unexpected torrent metadata response");
        };
        let mut prepared = Self::from_bytes(listed.torrent_bytes)?;
        prepared.resolved_peers = listed.seen_peers;
        lease.stop().await;
        Ok(prepared)
    }

    /// Downloads pieces for one selected file and exposes its verified bytes
    /// through [`PlaybackTorrent::source`], independently of any player.
    /// Reserve `selected_file_coverage` before calling this method. Its coverage
    /// includes any neighboring bytes needed to verify shared boundary pieces.
    ///
    /// To resume, retain this private cache directory and use the same validated
    /// info hash, file ID and path. Opening rehashes cached pieces before use.
    /// The token cancels active reads and peer activity. Call `stop().await` or
    /// drop the handle before reopening or removing the directory. Copy bytes
    /// from `source`, as raw payload files can contain unverified data.
    pub async fn start(
        &self,
        selected_file: usize,
        cache_output: PathBuf,
        options: EngineOptions,
        cancel: CancellationToken,
    ) -> Result<PlaybackTorrent> {
        self.open(selected_file, cache_output, options, cancel, false)
            .await
    }

    /// Verify a bounded startup buffer in an independent torrent. On success
    /// the torrent is paused and can be promoted with `select_file` after
    /// reserving full coverage. When playing another torrent, finish its
    /// selected file and pause its networking first to share the configured
    /// aggregate rate and peer limits without competing for the player.
    pub async fn buffer_startup(
        &self,
        selected_file: usize,
        cache_output: PathBuf,
        options: EngineOptions,
        cancel: CancellationToken,
    ) -> Result<PlaybackTorrent> {
        let playback = self
            .open_startup(selected_file, cache_output, options, cancel.clone())
            .await?;
        playback.buffer_file(selected_file, cancel).await?;
        Ok(playback)
    }

    /// Open an independent startup handle with no payload selection and
    /// networking paused. Reserve `startup_coverage` first. The caller can
    /// retain this handle while running `buffer_next_file` for its selected
    /// file, cancel and await that operation, then promote the partial buffer
    /// directly with `select_file` after reserving full coverage. Promotion
    /// enables verified reads through the replacement playback source.
    pub async fn open_startup(
        &self,
        selected_file: usize,
        cache_output: PathBuf,
        options: EngineOptions,
        cancel: CancellationToken,
    ) -> Result<PlaybackTorrent> {
        // The returned handle outlives the preparation job's token. Its
        // owner controls the subsequent playback through stop or Drop.
        self.open(selected_file, cache_output, options, cancel, true)
            .await
    }

    async fn open(
        &self,
        selected_file: usize,
        cache_output: PathBuf,
        options: EngineOptions,
        cancel: CancellationToken,
        startup_only: bool,
    ) -> Result<PlaybackTorrent> {
        options.validate()?;
        let selected = self.layout.selected(selected_file)?;
        let token = if startup_only {
            CancellationToken::new()
        } else {
            cancel.child_token()
        };
        let cancel_guard = token.clone().drop_guard();
        if cancel.is_cancelled() {
            bail!("torrent start cancelled");
        }
        check_output(&cache_output, &self.layout).await?;
        let output = OutputLease::acquire(&cache_output).await?;
        let storage_factory = output.factory();
        let session = tokio::select! {
            biased;
            () = cancel.cancelled() => bail!("torrent start cancelled"),
            result = create_session(cache_output, &options, token.clone()) => result?,
        };
        let lease = Arc::new(SessionLease::new(session.clone(), Some(output)));
        let mut initial_peers = options.initial_peers.clone();
        initial_peers.extend(self.resolved_peers.iter().copied().filter(|peer| {
            options.discovery_enabled || (peer.is_ipv4() && peer.ip().is_loopback())
        }));
        let added = tokio::select! {
            biased;
            () = cancel.cancelled() => bail!("torrent start cancelled"),
            result = session.add_torrent(
                AddTorrent::from_bytes(self.metainfo.clone()),
                Some(AddTorrentOptions {
                    sub_folder: Some("payload".into()),
                    only_files: Some(if startup_only { vec![] } else { vec![selected_file] }),
                    storage_factory: Some(storage_factory),
                    overwrite: true,
                    // Install streaming priorities before peers can queue the
                    // ordinary first/last/middle piece order.
                    paused: true,
                    initial_peers: Some(initial_peers),
                    disable_trackers: !options.discovery_enabled,
                    peer_limit: Some(options.peer_limit),
                    ..Default::default()
                }),
            ) => result.map_err(|_| anyhow!("cannot start torrent files"))?,
        };
        let handle = added
            .into_handle()
            .ok_or_else(|| anyhow!("torrent handle unavailable"))?;
        tokio::select! {
            biased;
            () = cancel.cancelled() => bail!("torrent start cancelled"),
            result = handle.wait_until_initialized() => {
                result.map_err(|_| anyhow!("cannot initialize torrent files"))?;
            }
        }
        let source = make_source(&lease, &handle, &selected.file, !startup_only, &cancel).await?;
        if !startup_only && options.download_limit != RateLimit::Paused {
            tokio::select! {
                biased;
                () = cancel.cancelled() => bail!("torrent start cancelled"),
                result = session.unpause(&handle) => {
                    result.map_err(|_| anyhow!("cannot start torrent download"))?;
                }
            }
        }
        cancel_guard.disarm();
        Ok(PlaybackTorrent {
            source,
            lease,
            handle,
            selected_file,
            layout: self.layout.clone(),
            upload_disabled: options.upload_limit == RateLimit::Paused,
            control: Arc::new(tokio::sync::Mutex::new(Control {
                download: options.download_limit,
                upload: options.upload_limit,
                user_paused: false,
                startup_only,
                buffering: None,
            })),
        })
    }
}

fn path_component_collision_key(component: &str) -> Result<String> {
    // Conservative, deterministic on every host: compatibility normalization,
    // full non-Turkic case folding, then canonical decomposition. This key is
    // for validation only; actual display/storage filenames remain unchanged.
    let key: String = component.nfkc().default_case_fold().nfd().collect();
    // Compatibility forms can introduce path syntax (e.g. FULLWIDTH SOLIDUS)
    // or reserved names; validate as ONE component, not an already joined path.
    if key.contains('/') {
        bail!("invalid torrent file path");
    }
    TorrentRelativePath::new(key.clone()).map_err(|_| anyhow!("invalid torrent file path"))?;
    Ok(key)
}

/// Safe UI state, never upstream error strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineState {
    Initializing,
    Downloading,
    Ready,
    Paused,
    Stopped,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineStats {
    pub state: EngineState,
    pub progress_bytes: u64,
    pub total_bytes: u64,
    pub uploaded_bytes: u64,
    pub download_bps: u64,
    pub upload_bps: u64,
    pub peers: usize,
    pub selected_file_bytes: u64,
    pub selected_file_ready: bool,
}

struct Control {
    download: RateLimit,
    upload: RateLimit,
    user_paused: bool,
    startup_only: bool,
    buffering: Option<CancellationToken>,
}

impl Control {
    fn network_allowed(&self, upload_disabled: bool) -> bool {
        !self.user_paused
            && self.download != RateLimit::Paused
            && (self.upload != RateLimit::Paused || upload_disabled)
    }

    fn cancel_buffer(&self) {
        if let Some(token) = &self.buffering {
            token.cancel();
        }
    }
}

pub struct PlaybackTorrent {
    pub source: Arc<dyn ByteSource>,
    lease: Arc<SessionLease>,
    handle: Arc<ManagedTorrent>,
    selected_file: usize,
    layout: Arc<Layout>,
    upload_disabled: bool,
    control: Arc<tokio::sync::Mutex<Control>>,
}

impl PlaybackTorrent {
    pub fn info_hash(&self) -> &str {
        &self.layout.info_hash
    }

    pub fn selected_file_id(&self) -> usize {
        self.selected_file
    }

    pub fn stats(&self) -> EngineStats {
        let stats = self.handle.stats();
        let stopped = self.lease.session.cancellation_token().is_cancelled();
        let selected = &self.layout.files[self.selected_file];
        let verified = if stopped
            || matches!(
                stats.state,
                TorrentStatsState::Initializing { .. } | TorrentStatsState::Error
            ) {
            None
        } else {
            verified_file_bytes(&self.lease, &self.handle, &self.layout, selected, u64::MAX).ok()
        };
        let ready = verified == Some(selected.file.len);
        let state = if stopped {
            EngineState::Stopped
        } else {
            match stats.state {
                TorrentStatsState::Initializing { .. } => EngineState::Initializing,
                TorrentStatsState::Paused => EngineState::Paused,
                TorrentStatsState::Error => EngineState::Error,
                TorrentStatsState::Live if ready => EngineState::Ready,
                TorrentStatsState::Live => EngineState::Downloading,
            }
        };
        let (download_bps, upload_bps, peers) = stats.live.as_ref().map_or((0, 0, 0), |live| {
            (
                live.download_speed.as_bytes(),
                live.upload_speed.as_bytes(),
                live.snapshot.peer_stats.live as usize,
            )
        });
        EngineStats {
            state,
            progress_bytes: stats.progress_bytes,
            total_bytes: self.layout.total_bytes,
            uploaded_bytes: stats.uploaded_bytes,
            download_bps,
            upload_bps,
            peers,
            selected_file_bytes: verified.unwrap_or_default(),
            selected_file_ready: ready,
        }
    }

    pub fn selected_file_ready(&self) -> bool {
        self.stats().selected_file_ready
    }

    /// State of the verified startup window for any selectable file in this
    /// handle, including pieces shared with a neighboring episode.
    pub fn startup_ready(&self, file_id: usize) -> Result<bool> {
        self.ensure_running()?;
        let file = self.layout.selected(file_id)?;
        Ok(
            verified_file_bytes(&self.lease, &self.handle, &self.layout, file, STARTUP_BYTES)?
                == file.file.len.min(STARTUP_BYTES),
        )
    }

    /// Prepare a startup window through this handle. During playback the
    /// current file must be fully verified first, and its source keeps serving
    /// verified data. On a handle from `open_startup`, use its own selected
    /// file. Reserve `startup_coverage(file_id)` before calling. Returning ends
    /// the buffer's network activity, including in-flight requests on cancel.
    pub async fn buffer_next_file(&self, file_id: usize, cancel: CancellationToken) -> Result<()> {
        self.buffer_file(file_id, cancel).await
    }

    async fn buffer_file(&self, file_id: usize, cancel: CancellationToken) -> Result<()> {
        let file = self.layout.selected(file_id)?;
        let mut control = self.control.lock().await;
        self.ensure_running()?;
        if cancel.is_cancelled() {
            bail!("torrent startup buffering cancelled");
        }
        if control.startup_only && file_id != self.selected_file {
            bail!("independent startup buffering is limited to its selected file");
        }
        if !control.startup_only && !self.selected_file_ready() {
            bail!("wait for the foreground torrent file to finish before buffering");
        }
        if control.buffering.is_some() {
            bail!("torrent startup buffering is already running");
        }
        if self.startup_ready(file_id)? {
            return Ok(());
        }
        if !control.network_allowed(self.upload_disabled) {
            bail!("torrent networking is paused");
        }

        let token = cancel.child_token();
        let _cancel_on_drop = token.clone().drop_guard();
        control.buffering = Some(token.clone());
        drop(control);
        let buffer = StartupBuffer {
            handle: self.handle.clone(),
            lease: self.lease.clone(),
            control: self.control.clone(),
            layout: self.layout.clone(),
            file_id: file.file.id,
            upload_disabled: self.upload_disabled,
            token,
        };
        // The small owned task also pauses/reconfigures the handle when the
        // caller drops this future, so queued requests never escape cleanup.
        tokio::spawn(buffer.run())
            .await
            .map_err(|_| anyhow!("torrent startup buffering task failed"))?
    }

    /// Reuse this handle for another file, or promote an independent startup
    /// buffer. Reserve full coverage first. Obtain the new source after this
    /// call and retire any previous player's source when switching episodes.
    pub async fn select_file(&mut self, file_id: usize) -> Result<()> {
        let file = &self.layout.selected(file_id)?.file;
        let control_mutex = self.control.clone();
        let mut control = control_mutex.lock().await;
        self.ensure_running()?;
        if control.buffering.is_some() {
            bail!("wait for startup buffering to finish before selecting a torrent file");
        }
        if control.startup_only && file_id != self.selected_file {
            bail!("promote the independently buffered file first");
        }
        if !control.startup_only && self.selected_file == file_id {
            return Ok(());
        }
        if !control.startup_only && !self.selected_file_ready() {
            bail!("wait for the foreground torrent file to finish before switching");
        }
        pause_handle(&self.lease, &self.handle).await?;
        let source = make_source(
            &self.lease,
            &self.handle,
            file,
            true,
            self.lease.session.cancellation_token(),
        )
        .await?;
        self.lease
            .session
            .update_only_files(&self.handle, &HashSet::from([file_id]))
            .await
            .map_err(|_| anyhow!("cannot select torrent file"))?;
        self.source = source;
        self.selected_file = file_id;
        control.startup_only = false;
        if control.network_allowed(self.upload_disabled) {
            unpause_handle(&self.lease, &self.handle).await?;
        }
        Ok(())
    }

    /// Read a small ancillary file through the same verified piece store.
    /// The caller reserves all writable piece coverage before opening this stream.
    pub async fn read_sidecar(&self, file_id: usize, max_bytes: u64) -> Result<Vec<u8>> {
        self.ensure_running()?;
        let file = &self.layout.selected(file_id)?.file;
        if file_id == self.selected_file || file.len == 0 || file.len > max_bytes {
            bail!("invalid ancillary file selection");
        }
        let read = async {
            let stream = self
                .handle
                .clone()
                .stream(file_id)
                .await
                .map_err(|_| anyhow!("cannot initialize ancillary stream"))?;
            let mut bytes = Vec::with_capacity(file.len as usize);
            stream
                .take(file.len)
                .read_to_end(&mut bytes)
                .await
                .map_err(|_| anyhow!("cannot read ancillary stream"))?;
            if bytes.len() as u64 != file.len {
                bail!("incomplete ancillary file");
            }
            Ok(bytes)
        };
        let stopped = self.lease.session.cancellation_token();
        tokio::select! {
            biased;
            () = stopped.cancelled() => bail!("torrent stopped"),
            result = read => result,
        }
    }

    /// Full selected file readiness, suitable for copying to permanent storage.
    /// `source` remains the only supported verified-byte access capability.
    pub async fn wait_until_ready(&self, cancel: CancellationToken) -> Result<()> {
        loop {
            let stats = self.stats();
            if stats.selected_file_ready {
                return Ok(());
            }
            if matches!(stats.state, EngineState::Error | EngineState::Stopped) {
                bail!("torrent file unavailable");
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => bail!("torrent file wait cancelled"),
                () = self.lease.session.cancellation_token().cancelled() => bail!("torrent stopped"),
                () = tokio::time::sleep(STATUS_INTERVAL) => {}
            }
        }
    }

    pub async fn pause(&self) -> Result<()> {
        let mut control = self.control.lock().await;
        self.ensure_running()?;
        control.cancel_buffer();
        pause_handle(&self.lease, &self.handle).await?;
        control.user_paused = true;
        Ok(())
    }

    pub async fn resume(&self) -> Result<()> {
        let mut control = self.control.lock().await;
        self.ensure_running()?;
        if control.startup_only {
            bail!("select the buffered torrent file before resuming");
        }
        if control.download == RateLimit::Paused
            || (control.upload == RateLimit::Paused && !self.upload_disabled)
        {
            bail!("change paused network limits before resuming");
        }
        if control.buffering.is_none() {
            unpause_handle(&self.lease, &self.handle).await?;
        }
        control.user_paused = false;
        Ok(())
    }

    /// Live numeric rate changes. Pausing uploads on a session originally
    /// allowing uploads conservatively pauses both directions. A session
    /// created with uploads disabled must be restarted to enable uploads.
    pub async fn set_limits(&self, download: RateLimit, upload: RateLimit) -> Result<()> {
        let download_bps = download.bps()?;
        let upload_bps = upload.bps()?;
        let mut control = self.control.lock().await;
        self.ensure_running()?;
        if self.upload_disabled && upload != RateLimit::Paused {
            bail!("restart torrent to enable uploads");
        }
        control.download = download;
        control.upload = upload;
        if !control.network_allowed(self.upload_disabled) {
            control.cancel_buffer();
            pause_handle(&self.lease, &self.handle).await?;
        }
        self.lease.session.ratelimits.set_download_bps(download_bps);
        self.lease.session.ratelimits.set_upload_bps(upload_bps);
        if control.network_allowed(self.upload_disabled)
            && !control.startup_only
            && control.buffering.is_none()
        {
            unpause_handle(&self.lease, &self.handle).await?;
        }
        Ok(())
    }

    fn ensure_running(&self) -> Result<()> {
        if self.lease.session.cancellation_token().is_cancelled() {
            bail!("torrent stopped");
        }
        Ok(())
    }

    /// Quiesce storage before releasing the cache lease. Concurrent calls
    /// await the same upstream shutdown. Drop also closes the I/O fence.
    pub async fn stop(&self) {
        self.lease.stop().await;
    }
}

impl Drop for PlaybackTorrent {
    fn drop(&mut self) {
        self.lease.close();
    }
}

struct StartupBuffer {
    handle: Arc<ManagedTorrent>,
    lease: Arc<SessionLease>,
    control: Arc<tokio::sync::Mutex<Control>>,
    layout: Arc<Layout>,
    file_id: usize,
    upload_disabled: bool,
    token: CancellationToken,
}

impl StartupBuffer {
    async fn run(self) -> Result<()> {
        let result = self.download().await;
        let mut control = self.control.lock().await;
        control.buffering = None;
        if self.lease.session.cancellation_token().is_cancelled() {
            bail!("torrent stopped");
        }
        // The stream is gone. Pausing discards in-flight reservations and
        // takes the backing descriptors from the old peer tasks before reuse.
        pause_handle(&self.lease, &self.handle).await?;
        if !control.startup_only && control.network_allowed(self.upload_disabled) {
            unpause_handle(&self.lease, &self.handle).await?;
        }
        result
    }

    async fn download(&self) -> Result<()> {
        let wait = async {
            let control = self.control.lock().await;
            pause_handle(&self.lease, &self.handle).await?;
            // Register while paused so even the first request is restricted
            // to the fixed, piece-aligned startup window. Keep it stationary.
            let _priority = self
                .handle
                .clone()
                .stream(self.file_id)
                .await
                .map_err(|_| anyhow!("cannot initialize torrent startup buffer"))?;
            unpause_handle(&self.lease, &self.handle).await?;
            drop(control);
            let file = &self.layout.files[self.file_id];
            loop {
                if verified_file_bytes(
                    &self.lease,
                    &self.handle,
                    &self.layout,
                    file,
                    STARTUP_BYTES,
                )? == file.file.len.min(STARTUP_BYTES)
                {
                    return Ok(());
                }
                tokio::time::sleep(STATUS_INTERVAL).await;
            }
        };
        tokio::select! {
            biased;
            () = self.token.cancelled() => bail!("torrent startup buffering cancelled"),
            () = self.lease.session.cancellation_token().cancelled() => bail!("torrent stopped"),
            result = wait => result,
        }
    }
}

fn verified_file_bytes(
    lease: &SessionLease,
    handle: &ManagedTorrent,
    layout: &Layout,
    file: &LayoutFile,
    prefix_limit: u64,
) -> Result<u64> {
    let indices = layout.piece_indices(layout.piece_aligned_range(file, prefix_limit));
    // This is the same verified bitfield consulted by FileStream. File
    // progress counters are maintained separately and may temporarily lag it.
    let (haves, _) = Api::new(lease.session.clone(), None)
        .api_dump_haves(handle.id().into())
        .map_err(|_| anyhow!("torrent file verification unavailable"))?;
    let first = indices.start as u64;
    let verified = haves
        .get(indices)
        .ok_or_else(|| anyhow!("invalid torrent piece range"))?;
    let file_end = file.offset + file.file.len.min(prefix_limit);
    Ok(verified
        .iter_ones()
        .map(|index| {
            let piece_start = (first + index as u64) * layout.piece_bytes;
            let piece_end = piece_start + layout.piece_bytes;
            file_end.min(piece_end) - file.offset.max(piece_start)
        })
        .sum())
}

async fn make_source(
    lease: &SessionLease,
    handle: &Arc<ManagedTorrent>,
    file: &TorrentFile,
    streaming_enabled: bool,
    cancel: &CancellationToken,
) -> Result<Arc<dyn ByteSource>> {
    let mut startup_stream: Option<Box<dyn Send>> = None;
    if streaming_enabled && file.len != 0 {
        let stream = tokio::select! {
            biased;
            () = cancel.cancelled() => bail!("torrent stream cancelled"),
            result = handle.clone().stream(file.id) => {
                result.map_err(|_| anyhow!("cannot initialize torrent stream"))?
            }
        };
        startup_stream = Some(Box::new(stream));
    }
    Ok(Arc::new(TorrentByteSource {
        session: lease.session.clone(),
        handle: handle.clone(),
        file_id: file.id,
        length: file.len,
        streaming_enabled,
        startup_stream: std::sync::Mutex::new(startup_stream),
    }))
}

async fn pause_handle(lease: &SessionLease, handle: &Arc<ManagedTorrent>) -> Result<()> {
    if !handle.is_paused() {
        lease
            .session
            .pause(handle)
            .await
            .map_err(|_| anyhow!("cannot pause torrent"))?;
    }
    Ok(())
}

async fn unpause_handle(lease: &SessionLease, handle: &Arc<ManagedTorrent>) -> Result<()> {
    if handle.is_paused() {
        lease
            .session
            .unpause(handle)
            .await
            .map_err(|_| anyhow!("cannot resume torrent"))?;
    }
    Ok(())
}

/// Cancellation and storage retirement also happen if a caller drops a
/// preparation future while upstream still owns initialization work.
struct SessionLease {
    session: Arc<Session>,
    output: Option<OutputLease>,
    stopped: tokio::sync::Mutex<bool>,
}

impl SessionLease {
    fn new(session: Arc<Session>, output: Option<OutputLease>) -> Self {
        Self {
            session,
            output,
            stopped: tokio::sync::Mutex::new(false),
        }
    }

    fn close(&self) {
        self.session.cancellation_token().cancel();
        if let Some(output) = &self.output {
            output.close();
        }
    }

    async fn stop(&self) {
        self.close();
        let mut stopped = self.stopped.lock().await;
        if !*stopped {
            self.session.stop().await;
            *stopped = true;
        }
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        self.close();
        if !*self.stopped.get_mut()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let session = self.session.clone();
            runtime.spawn(async move { session.stop().await });
        }
    }
}

async fn create_session(
    output: PathBuf,
    options: &EngineOptions,
    token: CancellationToken,
) -> Result<Arc<Session>> {
    let loopback_device = if options.discovery_enabled {
        None
    } else {
        Some(match std::env::consts::OS {
            "linux" => "lo".to_owned(),
            "macos" => "lo0".to_owned(),
            _ => bail!("local tests require loopback interface binding"),
        })
    };
    let new_session = Session::new_with_opts(
        output,
        SessionOptions {
            dht: options.discovery_enabled.then_some(DhtSessionConfig {
                persistence: None,
                ..Default::default()
            }),
            bind_device_name: loopback_device,
            disable_trackers: !options.discovery_enabled,
            disable_local_service_discovery: true,
            persistence: None,
            fastresume: false,
            cancellation_token: Some(token.clone()),
            peer_limit: Some(options.peer_limit),
            ratelimits: options.limits()?,
            disable_upload: options.upload_limit == RateLimit::Paused,
            ipv4_only: !options.discovery_enabled,
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: (
                    if options.discovery_enabled {
                        Ipv4Addr::UNSPECIFIED
                    } else {
                        Ipv4Addr::LOCALHOST
                    },
                    0,
                )
                    .into(),
                enable_upnp_port_forwarding: false,
                ipv4_only: !options.discovery_enabled,
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    tokio::select! {
        biased;
        () = token.cancelled() => bail!("torrent session cancelled"),
        result = new_session => result.map_err(|_| anyhow!("cannot create torrent session")),
    }
}

async fn check_output(root: &Path, layout: &Layout) -> Result<()> {
    // Validate every existing ancestor, not just the final cache directory.
    // The cache manager must keep this tree private to avoid TOCTOU races.
    let mut path = PathBuf::new();
    for component in root.components() {
        path.push(component);
        if !matches!(component, std::path::Component::Prefix(_)) {
            reject_symlink(&path).await?;
        }
    }
    reject_symlink(&root.join("payload")).await?;
    for file in layout.files.iter().filter(|file| !file.padding) {
        let mut path = root.join("payload");
        for component in file.file.relative_filename.components() {
            path.push(component);
            reject_symlink(&path).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
