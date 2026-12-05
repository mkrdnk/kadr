//! External-player spike. No UI or persistent history; the caller owns snapshots.
//!
//! All commands use argv, never a shell. Source URLs are private capabilities:
//! do not log requests. Child stdout/stderr are discarded for the same reason.
//! Use `stop().await` before shutting down the Tokio runtime. Drop kills the
//! direct child (Tokio reaps it while the runtime lives), but cannot join it.
//! In Flatpak the direct child is flatpak-spawn: --watch-bus requests host
//! SIGINT on bridge exit, not guaranteed SIGKILL of a hostile host executable.

use std::{
    ffi::{OsStr, OsString},
    io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::Duration,
};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    process::{Child, Command},
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

const MAX_REPLY: usize = 64 * 1024;
const IPC_SOCKET_NAME: &str = "ipc";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerKind {
    Mpv,
    Vlc,
}

/// A local path or a playable HTTP(S) URL, passed as exactly one argv element.
/// This type deliberately has no Debug implementation to avoid leaking URLs.
pub struct PlayRequest {
    pub media: OsString,
    pub resume: Option<Duration>,
}

/// Direct-player startup preferences, not a guarantee of a particular track.
/// Defaults leave track selection to the player's built-in defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlayerPlaybackOptions {
    /// Disable subtitle rendering at startup.
    pub subtitles_off: bool,
    /// One ISO 639-style language code: exactly two or three ASCII letters,
    /// case-insensitive. Unsupported/missing track languages fall back according
    /// to the player; language names, lists, and regional tags are not accepted.
    pub audio_language: Option<String>,
}

pub struct PlayerOptions {
    /// Explicit binary path, or a name resolved by the OS using PATH.
    pub executable: PathBuf,
    /// Null audio/video output for automated smoke tests, not ordinary viewing.
    pub headless: bool,
    /// The HTTP range probe returned a whole response. Read the origin sequentially.
    pub sequential_http: bool,
    pub connect_timeout: Duration,
    pub command_timeout: Duration,
    /// Grace period before kill, and maximum wait for reaping after kill.
    pub stop_timeout: Duration,
}

impl PlayerOptions {
    pub fn for_player(kind: PlayerKind) -> Self {
        let name = match kind {
            PlayerKind::Mpv => "mpv",
            PlayerKind::Vlc => "vlc",
        };
        #[cfg(target_os = "macos")]
        let executable = macos_executable(kind).unwrap_or_else(|| name.into());
        #[cfg(not(target_os = "macos"))]
        let executable = name.into();
        Self {
            executable,
            headless: false,
            sequential_http: false,
            connect_timeout: Duration::from_secs(5),
            command_timeout: Duration::from_secs(1),
            stop_timeout: Duration::from_secs(2),
        }
    }

    /// Select VLC only when mpv is absent. A broken or inaccessible player
    /// remains a startup error for that player.
    pub async fn discover(cancel: &CancellationToken) -> io::Result<PlayerKind> {
        let path = std::env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
        Self::discover_with_path(&path, is_flatpak(), cancel).await
    }

    async fn discover_with_path(
        path: &OsStr,
        flatpak: bool,
        cancel: &CancellationToken,
    ) -> io::Result<PlayerKind> {
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        for kind in [PlayerKind::Mpv, PlayerKind::Vlc] {
            let options = Self::for_player(kind);
            let found = if flatpak {
                host_player_exists(&options.executable, cancel).await?
            } else if options.executable.is_absolute() {
                player_file_exists(&options.executable)?
            } else {
                let mut found = false;
                for dir in std::env::split_paths(path) {
                    if player_file_exists(&dir.join(&options.executable))? {
                        found = true;
                        break;
                    }
                }
                found
            };
            if found {
                return Ok(kind);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no native player found",
        ))
    }
}

#[cfg(target_os = "macos")]
fn macos_executable(kind: PlayerKind) -> Option<PathBuf> {
    let candidates = match kind {
        PlayerKind::Mpv => [
            "/opt/homebrew/bin/mpv",
            "/usr/local/bin/mpv",
            "/Applications/mpv.app/Contents/MacOS/mpv",
        ],
        PlayerKind::Vlc => [
            "/Applications/VLC.app/Contents/MacOS/VLC",
            "/opt/homebrew/bin/vlc",
            "/usr/local/bin/vlc",
        ],
    };
    candidates
        .into_iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
}

fn is_flatpak() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("FLATPAK_ID").is_some()
}

fn player_file_exists(path: &Path) -> io::Result<bool> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(redacted(error, "cannot inspect player executable")),
    }
}

async fn host_player_exists(name: &Path, cancel: &CancellationToken) -> io::Result<bool> {
    // The sandbox PATH is unrelated to the host PATH. env uses status 127
    // for a missing program and 126 when it exists but cannot be executed.
    let mut command = Command::new("flatpak-spawn");
    command
        .args(["--host", "--watch-bus", "/usr/bin/env", "--"])
        .arg(name)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let status = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(cancelled()),
        result = timeout(Duration::from_secs(2), command.status()) => result
            .map_err(|_| timed_out("host player discovery timed out"))?
            .map_err(|error| redacted(error, "cannot inspect host player executable"))?,
    };
    Ok(status.code() != Some(127))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Telemetry {
    /// A finite, nonnegative value reported by the player, not a local clock.
    Seconds(f64),
    /// Supported property currently unavailable (e.g. loading or live stream).
    Unavailable,
    /// VLC RC telemetry is not trusted by this prototype. No fake progress.
    Unsupported,
}

#[derive(Debug)]
pub struct PlayerSnapshot {
    pub position: Telemetry,
    pub duration: Telemetry,
    /// Process exit, not proof of media completion (the user may close a window).
    pub exit: Option<ExitStatus>,
    /// True only after an observed mpv `end-file` event with `reason: eof`.
    /// VLC and unobserved/lost EOF events remain false, even on exit code zero.
    pub completed: bool,
}

/// A single managed direct child and its private IPC endpoint.
///
/// No background polling or detached per-session tasks. A timed-out, cancelled,
/// malformed, or disconnected command invalidates IPC to prevent reply mixing.
/// A deadline before any reply bytes allows one fresh connection on the next
/// snapshot. A failed recovery is terminal for IPC.
/// `stop` remains usable after any IPC failure. Dropping launch/snapshot/stop
/// futures is safe; dropping the session requests immediate child termination.
pub struct PlayerSession {
    kind: PlayerKind,
    child: Child,
    socket: Option<UnixStream>,
    reconnect_after_timeout: bool,
    directory: TempDir,
    command_timeout: Duration,
    stop_timeout: Duration,
    request_id: u64,
    completed: bool,
}

impl PlayerSession {
    pub async fn launch(
        kind: PlayerKind,
        request: PlayRequest,
        options: PlayerOptions,
        cancel: &CancellationToken,
    ) -> io::Result<Self> {
        Self::launch_with_preferences(
            kind,
            request,
            options,
            PlayerPlaybackOptions::default(),
            cancel,
        )
        .await
    }

    /// Apply validated preferences through startup argv before opening media.
    /// Invalid language syntax fails before creating resources or spawning a
    /// child. Players retain responsibility for matching available tracks.
    pub async fn launch_with_preferences(
        kind: PlayerKind,
        request: PlayRequest,
        options: PlayerOptions,
        preferences: PlayerPlaybackOptions,
        cancel: &CancellationToken,
    ) -> io::Result<Self> {
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let audio_language = match preferences.audio_language.as_deref() {
            Some(language)
                if matches!(language.len(), 2 | 3)
                    && language.bytes().all(|byte| byte.is_ascii_alphabetic()) =>
            {
                Some(language.to_ascii_lowercase())
            }
            Some(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "audio language must contain two or three ASCII letters",
                ));
            }
            None => None,
        };
        if options.connect_timeout.is_zero()
            || options.command_timeout.is_zero()
            || options.stop_timeout.is_zero()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "player timeouts must be positive",
            ));
        }
        // Flatpak's /tmp is private; the host player must see the same endpoint.
        // Native builds retain the short base needed by macOS sockaddr_un.
        let flatpak = is_flatpak();
        let base = if flatpak {
            shared_player_directory()?
        } else {
            PathBuf::from("/tmp")
        };
        let directory = tempfile::Builder::new()
            .prefix("kadr-player-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(base)
            .map_err(|e| redacted(e, "cannot create private player directory"))?;
        let socket_path = directory.path().join(IPC_SOCKET_NAME);
        // Do not silently truncate a Unix socket path or fall back to /tmp.
        if socket_path.as_os_str().len() >= 104 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "player IPC path is too long",
            ));
        }
        let mut command = if flatpak {
            let mut host = Command::new("flatpak-spawn");
            host.args(["--host", "--watch-bus"])
                .arg(&options.executable);
            host
        } else {
            Command::new(&options.executable)
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let start = request
            .resume
            .map(|time| format!("{:.6}", time.as_secs_f64()));
        let mut media = request.media;
        match kind {
            PlayerKind::Mpv => {
                command.args([
                    "--no-config",
                    "--load-scripts=no",
                    "--ytdl=no",
                    "--input-terminal=no",
                    "--idle=no",
                    "--keep-open=no",
                    "--really-quiet",
                ]);
                if options.sequential_http
                    && let Some(url) = media.to_str()
                    && (url.starts_with("http://") || url.starts_with("https://"))
                {
                    // New mpv versions prefer libcurl for ordinary HTTP URLs.
                    // Select libavformat so the no-range option reaches the
                    // backend that actually opens this range-ignoring origin.
                    media = format!("ffmpeg://{url}").into();
                    command.args(["--stream-lavf-o=seekable=0", "--tls-verify=yes"]);
                }
                command.arg(format!("--input-ipc-server={}", socket_path.display()));
                if let Some(start) = start {
                    command.arg(format!("--start={start}"));
                }
                if preferences.subtitles_off {
                    command.arg("--sid=no");
                }
                if let Some(language) = &audio_language {
                    command.arg(format!("--alang={language}"));
                }
                if options.headless {
                    command.args(["--vo=null", "--ao=null"]);
                }
            }
            PlayerKind::Vlc => {
                command.args([
                    "--ignore-config",
                    "--no-media-library",
                    "--no-metadata-network-access",
                    "--extraintf=oldrc",
                    "--rc-fake-tty",
                    "--quiet",
                    "--play-and-exit",
                ]);
                // VLC 3.0.24 registers both options only for _WIN32,
                // HAVE_DBUS, or __OS2__ (src/libvlc-module.c). The native
                // macOS bundle has no DBus support and rejects these flags.
                // Darwin's direct CLI entrypoint still creates its own
                // libvlc instance; never replace this child with `open -a`.
                #[cfg(not(target_os = "macos"))]
                command.args(["--no-one-instance", "--no-playlist-enqueue"]);
                command.arg(format!("--rc-unix={}", socket_path.display()));
                if let Some(start) = start {
                    command.arg(format!("--start-time={start}"));
                }
                if preferences.subtitles_off {
                    command.arg("--no-spu");
                }
                if let Some(language) = &audio_language {
                    command.arg(format!("--audio-language={language}"));
                }
                if options.headless {
                    command.args(["--intf=dummy", "--vout=dummy", "--aout=dummy"]);
                }
            }
        }
        command.arg("--").arg(media);
        let child = command.spawn().map_err(|e| {
            redacted(
                e,
                "cannot launch player executable (check installation and permissions)",
            )
        })?;
        // Session is the RAII guard even while launch is pending/cancelled.
        let mut session = Self {
            kind,
            child,
            socket: None,
            reconnect_after_timeout: false,
            directory,
            command_timeout: options.command_timeout,
            stop_timeout: options.stop_timeout,
            request_id: 0,
            completed: false,
        };
        let connect = async {
            loop {
                if session.child.try_wait()?.is_some() {
                    return Err(io::Error::other("player exited before IPC became ready"));
                }
                match UnixStream::connect(&socket_path).await {
                    Ok(socket) => return Ok(socket),
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                        ) => {}
                    Err(e) => return Err(redacted(e, "cannot connect to player IPC")),
                }
                sleep(Duration::from_millis(20)).await;
            }
        };
        let connected = tokio::select! {
            biased;
            () = cancel.cancelled() => Err(cancelled()),
            result = timeout(options.connect_timeout, connect) => result
                .unwrap_or_else(|_| Err(timed_out("player IPC startup timed out"))),
        };
        match connected {
            Ok(socket) => {
                session.socket = Some(socket);
                Ok(session)
            }
            Err(error) => {
                // Explicit failure joins the child; dropping this future still
                // leaves kill_on_drop enabled.
                let _ = session.kill_and_wait().await;
                Err(error)
            }
        }
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child
            .try_wait()
            .map_err(|e| redacted(e, "cannot inspect player exit"))
    }

    pub async fn snapshot(&mut self, cancel: &CancellationToken) -> io::Result<PlayerSnapshot> {
        let exit = self.try_wait()?;
        if self.kind == PlayerKind::Vlc {
            return Ok(PlayerSnapshot {
                position: Telemetry::Unsupported,
                duration: Telemetry::Unsupported,
                exit,
                completed: false,
            });
        }
        if exit.is_some() {
            self.drain_exit_events(cancel).await;
            return Ok(PlayerSnapshot {
                position: Telemetry::Unavailable,
                duration: Telemetry::Unavailable,
                exit,
                completed: self.completed,
            });
        }
        let [position, duration] = match self.mpv_properties(cancel).await {
            Ok(values) => values,
            Err(error) => {
                if matches!(
                    error.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::ConnectionReset
                ) {
                    // IPC can close just before the process exits at EOF.
                    // Resolve that race without assuming that IPC EOF means
                    // process exit, or waiting indefinitely on a live child.
                    let socket = self.socket.take();
                    let exited = tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(cancelled()),
                        result = timeout(self.command_timeout, self.child.wait()) => result,
                    };
                    if let Ok(Ok(status)) = exited {
                        self.socket = socket;
                        self.drain_exit_events(cancel).await;
                        return Ok(PlayerSnapshot {
                            position: Telemetry::Unavailable,
                            duration: Telemetry::Unavailable,
                            exit: Some(status),
                            completed: self.completed,
                        });
                    }
                }
                return Err(error);
            }
        };
        let exit = self.try_wait()?;
        if exit.is_some() {
            self.drain_exit_events(cancel).await;
        }
        Ok(PlayerSnapshot {
            position,
            duration,
            exit,
            completed: self.completed,
        })
    }

    /// Called only after process exit. Consume queued events, not new replies
    /// to commands: a slow poll must not lose EOF merely because the child has
    /// already exited. Always close this stream, including on future drop.
    async fn drain_exit_events(&mut self, cancel: &CancellationToken) {
        let Some(mut socket) = self.socket.take() else {
            return;
        };
        let deadline = self.command_timeout.min(Duration::from_millis(100));
        let drain = drain_mpv_events(&mut socket, &mut self.completed);
        tokio::select! {
            biased;
            () = cancel.cancelled() => {}
            _ = timeout(deadline, drain) => {}
        }
    }

    async fn mpv_properties(&mut self, cancel: &CancellationToken) -> io::Result<[Telemetry; 2]> {
        let recovering = std::mem::take(&mut self.reconnect_after_timeout);
        if recovering {
            let path = self.directory.path().join(IPC_SOCKET_NAME);
            self.socket = Some(tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(cancelled()),
                result = timeout(self.command_timeout, UnixStream::connect(path)) => result
                    .map_err(|_| timed_out("player IPC reconnect timed out"))?
                    .map_err(|error| redacted(error, "cannot reconnect to player IPC"))?,
            });
        }
        let mut sample = [Telemetry::Unavailable; 2];
        for (property, value) in ["time-pos", "duration"].into_iter().zip(&mut sample) {
            let Some(measured) = self.mpv_property(property, !recovering, cancel).await? else {
                self.reconnect_after_timeout = true;
                return Ok([Telemetry::Unavailable; 2]);
            };
            *value = measured;
        }
        Ok(sample)
    }

    async fn mpv_property(
        &mut self,
        property: &str,
        allow_reconnect: bool,
        cancel: &CancellationToken,
    ) -> io::Result<Option<Telemetry>> {
        // Take before any await. Cancellation by dropping the future closes
        // the stream rather than leaving a partial reply for the next caller.
        let mut socket = self.socket.take().ok_or_else(ipc_unavailable)?;
        self.request_id = self.request_id.wrapping_add(1);
        let id = self.request_id;
        let request = json!({"command": ["get_property", property], "request_id": id});
        let command_timeout = self.command_timeout;
        let mut awaiting_first_reply = false;
        let mut remaining = MAX_REPLY;
        let exchange = async {
            socket.write_all(request.to_string().as_bytes()).await?;
            socket.write_all(b"\n").await?;
            awaiting_first_reply = true;
            loop {
                let reply = read_json_line(&mut socket, &mut remaining).await?;
                awaiting_first_reply = false;
                remaining = MAX_REPLY;
                // Events are independent of command replies, including EOF
                // between samples. Classify them before looking at request ID.
                if reply.get("event").and_then(Value::as_str).is_some() {
                    self.completed |= is_mpv_eof(&reply);
                    continue;
                }
                // Delayed replies may not masquerade as the requested property.
                if reply.get("request_id").and_then(Value::as_u64) != Some(id) {
                    continue;
                }
                match reply.get("error").and_then(Value::as_str) {
                    Some("success") => {
                        return match reply.get("data") {
                            Some(Value::Null) => Ok(Telemetry::Unavailable),
                            Some(data) => data
                                .as_f64()
                                .filter(|value| value.is_finite() && *value >= 0.0)
                                .map(Telemetry::Seconds)
                                .ok_or_else(|| invalid_reply("invalid mpv numeric telemetry")),
                            None => Err(invalid_reply("mpv reply has no data")),
                        };
                    }
                    Some("property unavailable") => return Ok(Telemetry::Unavailable),
                    _ => return Err(invalid_reply("mpv rejected telemetry request")),
                }
            }
        };
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(cancelled()),
            result = timeout(command_timeout, exchange) => result,
        };
        match result {
            Ok(Ok(value)) => {
                self.socket = Some(socket);
                Ok(Some(value))
            }
            Ok(Err(error)) => {
                if error.kind() == io::ErrorKind::BrokenPipe {
                    // A failed write can leave a complete end-file event
                    // queued on the read half. Snapshot drains it on exit.
                    self.socket = Some(socket);
                }
                Err(redacted(error, "player IPC telemetry failed"))
            }
            // The request was fully sent and the connection went silent. Drop
            // the old socket so a late reply cannot reach the next sample.
            Err(_) if allow_reconnect && awaiting_first_reply && remaining == MAX_REPLY => Ok(None),
            Err(_) => Err(timed_out("player IPC telemetry failed")),
        }
    }

    /// Send graceful quit, then force-kill after the grace period. Always use
    /// process exit, never IPC EOF, as evidence that the player has terminated.
    /// Idempotent. If cancelled by dropping the future, it can be called again.
    pub async fn stop(&mut self) -> io::Result<ExitStatus> {
        self.reconnect_after_timeout = false;
        if let Some(status) = self.try_wait()? {
            self.socket = None;
            return Ok(status);
        }
        if let Some(mut socket) = self.socket.take() {
            let quit: &[u8] = match self.kind {
                PlayerKind::Mpv => b"{\"command\":[\"quit\"]}\n",
                PlayerKind::Vlc => b"quit\n",
            };
            let _ = timeout(self.command_timeout, socket.write_all(quit)).await;
        }
        match timeout(self.stop_timeout, self.child.wait()).await {
            Ok(result) => result.map_err(|e| redacted(e, "cannot wait for player exit")),
            Err(_) => self.kill_and_wait().await,
        }
    }

    async fn kill_and_wait(&mut self) -> io::Result<ExitStatus> {
        self.child
            .start_kill()
            .map_err(|e| redacted(e, "cannot terminate player"))?;
        timeout(self.stop_timeout, self.child.wait())
            .await
            .map_err(|_| timed_out("player did not exit after kill"))?
            .map_err(|e| redacted(e, "cannot reap player"))
    }
}

/// The manifest exposes only this runtime subdirectory, not all host /tmp.
/// Never accept a symlink, another user's directory, or a writable shared parent.
fn shared_player_directory() -> io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};

    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| io::Error::other("Flatpak requires absolute XDG_RUNTIME_DIR"))?;
    let path = runtime.join("kadr");
    match std::fs::DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(redacted(error, "cannot create shared player directory")),
    }
    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(&path)
        .map_err(|error| redacted(error, "unsafe shared player directory"))?;
    let metadata = directory.metadata()?;
    // SAFETY: geteuid has no preconditions.
    if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "shared player directory must be owned by this user and not group/world writable",
        ));
    }
    // Flatpak's :create permission pre-creates this directory as 0755. Tighten
    // through the no-follow descriptor before placing any private IPC in it.
    directory.set_permissions(std::fs::Permissions::from_mode(0o700))?;
    Ok(path)
}

/// Aggregate cap, not merely a per-line cap: an inherited socket or queued
/// event flood cannot consume unbounded input after exit. The caller also
/// applies its deadline and discards the stream, including on future drop.
async fn drain_mpv_events(socket: &mut UnixStream, completed: &mut bool) {
    let mut remaining = MAX_REPLY;
    while remaining > 0 {
        let Ok(event) = read_json_line(socket, &mut remaining).await else {
            break;
        };
        *completed |= is_mpv_eof(&event);
    }
}

// Deliberately do not buffer beyond a reply's newline. This keeps future-drop
// semantics simple, and caps a single event/reply independently of peer input.
async fn read_json_line(socket: &mut UnixStream, remaining: &mut usize) -> io::Result<Value> {
    let mut bytes = Vec::new();
    while *remaining > 0 {
        let byte = socket.read_u8().await?;
        *remaining -= 1;
        if byte == b'\n' {
            return serde_json::from_slice(&bytes).map_err(|_| invalid_reply("malformed mpv JSON"));
        }
        bytes.push(byte);
    }
    Err(invalid_reply("mpv reply exceeds size limit"))
}

fn is_mpv_eof(event: &Value) -> bool {
    event.get("event").and_then(Value::as_str) == Some("end-file")
        && event.get("reason").and_then(Value::as_str) == Some("eof")
}

fn redacted(error: io::Error, message: &'static str) -> io::Error {
    io::Error::new(error.kind(), message)
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "player operation cancelled")
}

fn timed_out(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, message)
}

fn invalid_reply(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn ipc_unavailable() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        "player IPC is no longer usable",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn automatic_selection_uses_vlc_only_when_mpv_is_missing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().as_os_str();
        let cancel = CancellationToken::new();
        let discover = || PlayerOptions::discover_with_path(path, false, &cancel);

        assert_eq!(
            discover().await.unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        std::fs::write(directory.path().join("vlc"), b"fixture").unwrap();
        assert_eq!(discover().await.unwrap(), PlayerKind::Vlc);
        // Even a broken installation is reported by launch as an mpv error.
        std::fs::write(directory.path().join("mpv"), b"fixture").unwrap();
        assert_eq!(discover().await.unwrap(), PlayerKind::Mpv);
    }

    #[tokio::test]
    async fn exit_drain_consumes_exactly_its_budget_and_leaves_later_eof_unobserved() {
        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        let mut payload = b"{\"event\":\"tick\"}\n".repeat(5000);
        payload.extend_from_slice(b"{\"event\":\"end-file\",\"reason\":\"eof\"}\n");
        assert!(payload.len() > MAX_REPLY);
        let expected_remainder = payload[MAX_REPLY..].to_vec();

        // Writer and reader must progress concurrently. Waiting for a producer
        // to exit first assumes its whole flood fits in the kernel socket
        // buffer, which is not true on Darwin (or for smaller Linux buffers).
        let send = async move {
            writer.write_all(&payload).await.unwrap();
            writer.shutdown().await.unwrap();
        };
        let receive = async move {
            let mut completed = false;
            drain_mpv_events(&mut reader, &mut completed).await;
            assert!(!completed, "EOF beyond the aggregate budget was not read");

            // This checks the byte budget directly, not merely a timeout or
            // the false flag: neither early return nor over-read can pass.
            // Production discards this stream rather than reusing the suffix.
            let mut remainder = Vec::new();
            reader.read_to_end(&mut remainder).await.unwrap();
            assert_eq!(remainder, expected_remainder);
        };
        timeout(Duration::from_secs(2), async {
            tokio::join!(send, receive);
        })
        .await
        .expect("concurrent socket producer and consumer must finish");
    }
}
