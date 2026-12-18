//! In-process libmpv player. The native handle, render context and callbacks
//! stay on one owner thread. The UI can take the most recent owned BGRA frame.

mod ffi;

use std::{
    ffi::{CStr, CString, c_int},
    io,
    path::PathBuf,
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use crate::players::PlayerPlaybackOptions;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub seekable: bool,
    pub paused: bool,
    pub buffering: bool,
    pub muted: bool,
    pub volume: f64,
    pub tracks: Vec<Track>,
    pub completed: bool,
    pub failed: bool,
    pub subtitle_error: bool,
    pub loaded: bool,
    pub seeking: bool,
    pub buffered: Vec<(f64, f64)>,
    pub chapters: Vec<(f64, String)>,
    pub speed: Option<f64>,
    pub caption_scale: Option<f64>,
    pub video_size: Option<(i64, i64)>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub fps: Option<f64>,
    pub dropped_frames: Option<i64>,
    pub buffer_seconds: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    pub id: i64,
    pub subtitle: bool,
    pub selected: bool,
    pub title: Option<String>,
    pub language: Option<String>,
    pub codec: Option<String>,
    pub channels: Option<i64>,
    pub forced: bool,
    pub hearing_impaired: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    TogglePause,
    Seek(f64),
    SeekRelative(f64),
    Volume(f64),
    ToggleMute,
    Audio(i64),
    Subtitle(Option<i64>),
    Speed(f64),
    CaptionScale(f64),
    CaptionPosition(u8),
}

enum Request {
    Control(Control),
    SubtitleFile(PathBuf, String),
}

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Clone)]
pub struct Surface(Arc<Shared>);

struct Shared {
    state: Mutex<State>,
    frame: Mutex<Option<Frame>>,
    visible: AtomicBool,
    stop: AtomicBool,
}

impl Surface {
    pub fn take_frame(&self) -> Option<Frame> {
        self.0.frame.lock().unwrap().take()
    }

    pub fn set_visible(&self, visible: bool) {
        self.0.visible.store(visible, Ordering::Relaxed);
        if !visible {
            self.0.frame.lock().unwrap().take();
        }
    }
}

pub struct InitialControls {
    pub volume: u8,
    pub muted: bool,
    pub speed: u16,
    pub caption_scale: u16,
}

impl Default for InitialControls {
    fn default() -> Self {
        Self {
            volume: 100,
            muted: false,
            speed: 100,
            caption_scale: 100,
        }
    }
}

pub struct Session {
    surface: Surface,
    requests: SyncSender<Request>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Session {
    pub async fn launch(
        url: String,
        resume: Option<Duration>,
        preferences: PlayerPlaybackOptions,
        sequential: bool,
        headless: bool,
        controls: InitialControls,
    ) -> io::Result<Self> {
        let surface = Surface(Arc::new(Shared {
            state: Mutex::new(State {
                volume: f64::from(controls.volume),
                muted: controls.muted,
                buffering: true,
                ..State::default()
            }),
            frame: Mutex::new(None),
            visible: AtomicBool::new(true),
            stop: AtomicBool::new(false),
        }));
        let (ready, launched) = tokio::sync::oneshot::channel();
        let (requests, receiver) = mpsc::sync_channel(32);
        let shared = surface.0.clone();
        let thread = thread::Builder::new()
            .name("kadr-libmpv".into())
            .spawn(move || {
                let result = Native::open(&preferences, resume, sequential, headless, controls)
                    .and_then(|native| {
                        native.command(1, &[b"loadfile", url.as_bytes()])?;
                        Ok(native)
                    });
                match result {
                    Ok(mut native) if !ready.is_closed() => {
                        let _ = ready.send(Ok(()));
                        native.run(&shared, receiver);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
            })?;
        let session = Self {
            surface,
            requests,
            thread: Some(thread),
        };
        launched
            .await
            .map_err(|_| io::Error::other("Kadr player thread ended"))??;
        Ok(session)
    }

    pub fn surface(&self) -> Surface {
        self.surface.clone()
    }

    pub fn snapshot(&self) -> State {
        self.surface.0.state.lock().unwrap().clone()
    }

    pub fn control(&self, command: Control) {
        let _ = self.requests.try_send(Request::Control(command));
    }

    pub fn subtitle(&self, path: PathBuf, title: String) -> io::Result<()> {
        self.requests
            .try_send(Request::SubtitleFile(path, title))
            .map_err(|error| {
                let kind = match error {
                    TrySendError::Full(_) => io::ErrorKind::WouldBlock,
                    TrySendError::Disconnected(_) => io::ErrorKind::BrokenPipe,
                };
                io::Error::new(kind, "Kadr player could not accept subtitle")
            })
    }

    pub async fn stop(mut self) {
        self.surface.0.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = tokio::task::spawn_blocking(move || thread.join()).await;
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.surface.0.stop.store(true, Ordering::Relaxed);
    }
}

struct Native {
    api: ffi::Api,
    handle: ffi::Handle,
    render: ffi::Render,
    pixels: Vec<u32>,
}

fn library_path() -> io::Result<PathBuf> {
    let executable = std::env::current_exe()?;
    let directory = executable
        .parent()
        .ok_or_else(|| io::Error::other("missing executable directory"))?;
    #[cfg(target_os = "macos")]
    let packaged = directory.join("../Frameworks/kadr/libmpv.2.dylib");
    #[cfg(windows)]
    let packaged = directory.join("libmpv-2.dll");
    #[cfg(target_os = "linux")]
    let packaged = {
        // AppRun invokes ld-linux directly so the host driver retains its
        // normal search order. In that case /proc/self/exe names the loader.
        let appimage = executable
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| name.starts_with("ld-linux"))
            .and_then(|_| std::env::var_os("APPDIR"))
            .map(PathBuf::from);
        appimage.map_or_else(
            || directory.join("../lib/kadr/libmpv.so.2"),
            |appdir| appdir.join("usr/lib/kadr/libmpv.so.2"),
        )
    };
    // A development binary can use an explicit build of the same API.
    if cfg!(debug_assertions)
        && let Some(path) = std::env::var_os("KADR_LIBMPV")
    {
        return Ok(path.into());
    }
    Ok(packaged)
}

impl Native {
    fn open(
        preferences: &PlayerPlaybackOptions,
        resume: Option<Duration>,
        sequential: bool,
        headless: bool,
        controls: InitialControls,
    ) -> io::Result<Self> {
        let api = ffi::Api::open(&library_path()?)?;
        // SAFETY: libmpv owns the handle and initializes it after options
        // are set. No other thread accesses the handle or render context.
        let handle = unsafe { (api.create)() };
        if handle.is_null() {
            return Err(io::Error::other("could not create Kadr player"));
        }
        let mut native = Self {
            api,
            handle,
            render: ptr::null_mut(),
            pixels: Vec::new(),
        };
        for (name, value) in [
            (c"config", c"no"),
            (c"profile", c"sw-fast"),
            (c"input-default-bindings", c"no"),
            (c"terminal", c"no"),
            (c"osd-level", c"0"),
            (c"sub-auto", c"no"),
            (c"audio-file-auto", c"no"),
            (c"audio-client-name", c"Kadr"),
            (c"network-timeout", c"20"),
            (c"vo", c"libmpv"),
        ] {
            native.option(name, value).map_err(|error| {
                io::Error::other(format!("{}: {error}", name.to_string_lossy()))
            })?;
        }
        for name in [c"load-scripts", c"ytdl", c"osc"] {
            // A build without the corresponding scripting backend has
            // neither the functionality nor its option.
            let result =
                unsafe { (native.api.option)(native.handle, name.as_ptr(), c"no".as_ptr()) };
            if result != ffi::ERROR_OPTION_NOT_FOUND {
                ffi::check(result)?;
            }
        }
        native.option(
            c"volume",
            &cstring(controls.volume.min(100).to_string().as_bytes())?,
        )?;
        native.option(c"mute", if controls.muted { c"yes" } else { c"no" })?;
        let speed = f64::from(controls.speed.clamp(25, 400)) / 100.;
        native.option(c"speed", &cstring(speed.to_string().as_bytes())?)?;
        let scale = f64::from(controls.caption_scale.clamp(50, 200)) / 100.;
        native.option(c"sub-scale", &cstring(scale.to_string().as_bytes())?)?;
        if headless {
            native.option(c"ao", c"null")?;
        }
        if preferences.subtitles_off {
            native.option(c"sid", c"no")?;
        }
        if let Some(language) = &preferences.audio_language {
            native.option(c"alang", &cstring(language.as_bytes())?)?;
        }
        if let Some(resume) = resume.filter(|_| !sequential) {
            native.option(
                c"start",
                &cstring(resume.as_secs_f64().to_string().as_bytes())?,
            )?;
        }
        if sequential {
            native.option(c"demuxer-lavf-o", c"seekable=0")?;
        }
        // SAFETY: the initialized handle lives longer than the render context.
        unsafe {
            ffi::check((native.api.initialize)(native.handle))?;
            let mut params = [
                ffi::Parameter::string(ffi::API_TYPE, c"sw"),
                ffi::Parameter::end(),
            ];
            ffi::check((native.api.render_create)(
                &mut native.render,
                native.handle,
                params.as_mut_ptr(),
            ))?;
        }
        Ok(native)
    }

    fn option(&self, name: &CStr, value: &CStr) -> io::Result<()> {
        unsafe {
            ffi::check((self.api.option)(
                self.handle,
                name.as_ptr(),
                value.as_ptr(),
            ))
        }
    }

    fn command(&self, reply: u64, args: &[&[u8]]) -> io::Result<()> {
        let args = args
            .iter()
            .map(|arg| cstring(arg))
            .collect::<io::Result<Vec<_>>>()?;
        let mut pointers = args.iter().map(|arg| arg.as_ptr()).collect::<Vec<_>>();
        pointers.push(ptr::null());
        // The asynchronous API copies the arguments before returning.
        unsafe { ffi::check((self.api.command)(self.handle, reply, pointers.as_ptr())) }
    }

    fn property<T: Default>(&self, name: &CStr, format: c_int) -> Option<T> {
        let mut value = T::default();
        // Each caller supplies the Rust equivalent of the selected C format.
        let result = unsafe {
            (self.api.property)(
                self.handle,
                name.as_ptr(),
                format,
                ptr::from_mut(&mut value).cast(),
            )
        };
        (result >= 0).then_some(value)
    }

    fn string(&self, name: &CStr) -> Option<String> {
        unsafe {
            let value = (self.api.property_string)(self.handle, name.as_ptr());
            if value.is_null() {
                return None;
            }
            let text = CStr::from_ptr(value).to_string_lossy().into_owned();
            (self.api.free)(value.cast());
            Some(text)
        }
    }

    fn tracks(&self) -> Vec<Track> {
        let count = self
            .property::<i64>(c"track-list/count", ffi::INT64)
            .unwrap_or_default();
        (0..count.clamp(0, 512))
            .filter_map(|index| {
                let key = |name| CString::new(format!("track-list/{index}/{name}")).unwrap();
                let subtitle = match self.string(&key("type"))?.as_str() {
                    "sub" => true,
                    "audio" => false,
                    _ => return None,
                };
                Some(Track {
                    id: self.property(&key("id"), ffi::INT64)?,
                    subtitle,
                    selected: self.property::<c_int>(&key("selected"), ffi::FLAG) == Some(1),
                    title: self.string(&key("title")),
                    language: self.string(&key("lang")),
                    codec: self.string(&key("codec")),
                    channels: self.property(&key("demux-channel-count"), ffi::INT64),
                    forced: self.property::<c_int>(&key("forced"), ffi::FLAG) == Some(1),
                    hearing_impaired: self.property::<c_int>(&key("hearing-impaired"), ffi::FLAG)
                        == Some(1),
                })
            })
            .collect()
    }

    fn buffered_ranges(&self) -> Vec<(f64, f64)> {
        let Some(mut cache) = self.property::<ffi::Node>(c"demuxer-cache-state", ffi::NODE) else {
            return Vec::new();
        };
        // The property succeeded, so the node tree is valid until free_node.
        unsafe {
            let ranges = cache
                .field(c"seekable-ranges")
                .and_then(|ranges| ranges.list(ffi::NODE_ARRAY))
                .map_or_else(Vec::new, |(_, entries)| {
                    entries
                        .iter()
                        .filter_map(|entry| {
                            let start = entry.field(c"start")?.number()?;
                            let end = entry.field(c"end")?.number()?;
                            (end > start).then_some((start, end))
                        })
                        .collect()
                });
            (self.api.free_node)(&mut cache);
            ranges
        }
    }

    fn chapters(&self) -> Vec<(f64, String)> {
        let count = self
            .property::<i64>(c"chapters", ffi::INT64)
            .unwrap_or_default();
        (0..count.clamp(0, 2048))
            .filter_map(|index| {
                let key = |name| CString::new(format!("chapter-list/{index}/{name}")).unwrap();
                let start = self.property::<f64>(&key("time"), ffi::DOUBLE)?;
                (start.is_finite() && start >= 0.)
                    .then(|| (start, self.string(&key("title")).unwrap_or_default()))
            })
            .collect()
    }

    fn apply(&self, command: Control) -> io::Result<()> {
        let value =
            |property: &[u8], value: String| self.command(0, &[b"set", property, value.as_bytes()]);
        match command {
            Control::TogglePause => self.command(0, &[b"cycle", b"pause"]),
            Control::Seek(time) if time.is_finite() && time >= 0.0 => {
                self.command(0, &[b"seek", time.to_string().as_bytes(), b"absolute"])
            }
            Control::SeekRelative(delta) if delta.is_finite() => {
                self.command(0, &[b"seek", delta.to_string().as_bytes(), b"relative"])
            }
            Control::Volume(volume) if volume.is_finite() => {
                value(b"volume", volume.clamp(0.0, 100.0).to_string())
            }
            Control::ToggleMute => self.command(0, &[b"cycle", b"mute"]),
            Control::Audio(id) => value(b"aid", id.to_string()),
            Control::Subtitle(id) => {
                value(b"sid", id.map_or_else(|| "no".into(), |id| id.to_string()))
            }
            Control::Speed(speed) if (0.25..=4.).contains(&speed) => {
                value(b"speed", speed.to_string())
            }
            Control::CaptionScale(scale) if (0.5..=2.).contains(&scale) => {
                value(b"sub-scale", scale.to_string())
            }
            Control::CaptionPosition(position) => value(b"sub-pos", position.min(100).to_string()),
            _ => Ok(()),
        }
    }

    fn frame(
        &mut self,
        shared: &Shared,
        size: [c_int; 2],
        visible: bool,
        redraw: bool,
        held: &mut bool,
    ) {
        // SAFETY: render is valid on this owner thread. The parameter data and
        // the entire writable pixel allocation outlive the native render call.
        unsafe {
            let update = (self.api.render_update)(self.render);
            if update & ffi::UPDATE_FRAME == 0 && !redraw && !*held {
                return;
            }
            let mut block = 0;
            // The software renderer can clear its output while mpv is replacing
            // the video frame. Retain the published image until a seek completes.
            let seeking = self.property::<c_int>(c"seeking", ffi::FLAG) == Some(1);
            if seeking || !visible {
                *held = seeking && visible;
                if update & ffi::UPDATE_FRAME == 0 && !redraw {
                    return;
                }
                let mut skip = 1;
                let mut params = [
                    ffi::Parameter::new(ffi::BLOCK_FOR_TARGET_TIME, &mut block),
                    ffi::Parameter::new(ffi::SKIP_RENDERING, &mut skip),
                    ffi::Parameter::end(),
                ];
                let _ = (self.api.render)(self.render, params.as_mut_ptr());
                return;
            }
            *held = false;
            let [width, height] = size;
            let mut stride = (width as usize * 4).next_multiple_of(64);
            let mut size = size;
            self.pixels.resize(stride * height as usize / 4 + 16, 0);
            let align = self.pixels.as_ptr().align_offset(64);
            let pixels = self.pixels.as_mut_ptr().add(align);
            let mut params = [
                ffi::Parameter::new(ffi::BLOCK_FOR_TARGET_TIME, &mut block),
                ffi::Parameter::new(ffi::SW_SIZE, &mut size),
                ffi::Parameter::new(ffi::SW_STRIDE, &mut stride),
                ffi::Parameter::string(ffi::SW_FORMAT, c"bgr0"),
                ffi::Parameter::pointer(ffi::SW_POINTER, pixels.cast()),
                ffi::Parameter::end(),
            ];
            if (self.api.render)(self.render, params.as_mut_ptr()) < 0 {
                return;
            }
            if self.property::<c_int>(c"seeking", ffi::FLAG) == Some(1) {
                *held = true;
                return;
            }
            let mut bgra = Vec::with_capacity(width as usize * height as usize * 4);
            for row in 0..height as usize {
                let start = pixels.add(row * stride / 4);
                let bytes = std::slice::from_raw_parts(start.cast::<u8>(), width as usize * 4);
                bgra.extend_from_slice(bytes);
            }
            for pixel in bgra.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
            let mut pending = shared.frame.lock().unwrap();
            if shared.visible.load(Ordering::Relaxed) {
                *pending = Some(Frame {
                    width: width as u32,
                    height: height as u32,
                    bgra,
                });
            }
        }
    }

    fn run(&mut self, shared: &Shared, requests: Receiver<Request>) {
        let mut state = State {
            volume: 100.0,
            buffering: true,
            ..State::default()
        };
        let mut sample = Instant::now();
        let mut chapters_read = false;
        let mut track_sample = sample;
        let mut loaded = false;
        let mut was_visible = false;
        let mut held = false;
        let mut size = [640, 360];
        while !shared.stop.load(Ordering::Relaxed) {
            let mut absolute_seek = None;
            while let Ok(request) = requests.try_recv() {
                if let Request::Control(Control::Seek(target)) = request {
                    if target.is_finite() && target >= 0. {
                        absolute_seek = Some(target);
                    }
                    continue;
                }
                // Keep the newest queued scrub target, without reordering it
                // across relative seeks or other controls.
                if let Some(target) = absolute_seek.take() {
                    let _ = self.apply(Control::Seek(target));
                }
                match request {
                    Request::Control(control) => {
                        if matches!(control, Control::Subtitle(_)) {
                            state.subtitle_error = false;
                        }
                        let _ = self.apply(control);
                    }
                    Request::SubtitleFile(path, title) => {
                        #[cfg(windows)]
                        let Some(path) = path.to_str().map(std::ffi::OsStr::new) else {
                            state.subtitle_error = true;
                            continue;
                        };
                        #[cfg(unix)]
                        let path = path.as_os_str();
                        state.subtitle_error = self
                            .command(
                                2,
                                &[
                                    b"sub-add",
                                    path.as_encoded_bytes(),
                                    b"cached",
                                    title.as_bytes(),
                                ],
                            )
                            .is_err();
                    }
                }
            }
            if let Some(target) = absolute_seek {
                let _ = self.apply(Control::Seek(target));
            }
            // Event payloads are valid only until the next wait call.
            loop {
                let event = unsafe { &*(self.api.event)(self.handle, 0.0) };
                match event.id {
                    ffi::EVENT_NONE => break,
                    ffi::EVENT_FILE_LOADED => {
                        loaded = true;
                    }
                    ffi::EVENT_COMMAND_REPLY if event.reply == 2 => {
                        state.subtitle_error = event.error < 0;
                    }
                    ffi::EVENT_COMMAND_REPLY if event.reply == 1 => {
                        state.failed |= event.error < 0;
                    }
                    ffi::EVENT_SHUTDOWN => {
                        state.failed = true;
                        break;
                    }
                    ffi::EVENT_END_FILE => {
                        // mpv_event_end_file starts with its reason enum.
                        state.completed = !event.data.is_null()
                            && unsafe { *event.data.cast::<c_int>() == ffi::END_FILE_EOF };
                        state.failed = !state.completed;
                        break;
                    }
                    _ => {}
                }
            }
            let terminal = state.completed || state.failed;
            if sample.elapsed() >= Duration::from_millis(100) || terminal {
                let flag = |name| self.property::<c_int>(name, ffi::FLAG) == Some(1);
                let seconds = |name| {
                    self.property::<f64>(name, ffi::DOUBLE)
                        .filter(|value| value.is_finite() && *value >= 0.0)
                };
                state.position = seconds(c"time-pos").or(state.position);
                state.duration = seconds(c"duration").or(state.duration);
                state.seekable = flag(c"seekable");
                state.paused = flag(c"pause");
                state.muted = flag(c"mute");
                state.volume = self
                    .property(c"volume", ffi::DOUBLE)
                    .unwrap_or(state.volume);
                state.loaded = loaded;
                state.seeking = flag(c"seeking");
                state.buffering = !loaded || flag(c"paused-for-cache");
                if track_sample.elapsed() >= Duration::from_millis(250) && loaded && !terminal {
                    if !chapters_read {
                        chapters_read = true;
                        state.chapters = self.chapters();
                    }
                    state.tracks = self.tracks();
                    state.buffered = self.buffered_ranges();
                    state.speed = seconds(c"speed");
                    state.caption_scale = seconds(c"sub-scale");
                    state.video_size = self
                        .property(c"width", ffi::INT64)
                        .zip(self.property(c"height", ffi::INT64));
                    state.video_codec = self.string(c"video-codec");
                    state.audio_codec = self.string(c"audio-codec-name");
                    state.fps = seconds(c"estimated-vf-fps").or_else(|| seconds(c"container-fps"));
                    state.dropped_frames = self.property(c"drop-frame-count", ffi::INT64);
                    state.buffer_seconds = seconds(c"demuxer-cache-duration");
                    if let (Some(width), Some(height)) = (
                        self.property::<i64>(c"dwidth", ffi::INT64),
                        self.property::<i64>(c"dheight", ffi::INT64),
                    ) && width > 0
                        && height > 0
                    {
                        let scale = (1920.0 / width as f64).min(1080.0 / height as f64).min(1.0);
                        size = [
                            (width as f64 * scale).max(1.0) as c_int,
                            (height as f64 * scale).max(1.0) as c_int,
                        ];
                    }
                    track_sample = Instant::now();
                }
                *shared.state.lock().unwrap() = state.clone();
                sample = Instant::now();
            }
            if terminal {
                break;
            }
            let visible = shared.visible.load(Ordering::Relaxed);
            self.frame(shared, size, visible, visible && !was_visible, &mut held);
            was_visible = visible;
            thread::sleep(Duration::from_millis(2));
        }
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        // Free the video output before destroying its core and unloading libmpv.
        unsafe {
            if !self.render.is_null() {
                (self.api.render_free)(self.render);
            }
            (self.api.destroy)(self.handle);
        }
    }
}

fn cstring(value: &[u8]) -> io::Result<CString> {
    CString::new(value)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid player argument"))
}
