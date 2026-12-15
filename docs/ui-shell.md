# GPUI presentation layer

`kadr-ui` implements the MVP screens on GPUI `=0.2.2`. `KadrView` owns display
state. The separate `settings_window::SettingsWindow` owns its editable drafts.
The application controller owns validation of actual
sources, persistence, asynchronous tasks, native dialogs and player lifecycle.
The UI never performs filesystem, SQL, process or application-network IO in
render. Public poster images use GPUI's asynchronous image loader and require
the application to configure a GPUI HTTP client.

## Screens

- **Home** (initial screen): a measured-resume hero or a catalog spotlight,
  with movie and show shelves. The **Movies/Shows** catalog uses server-side
  popular/trending feeds, genre/year filters and incremental pages. Cards
  share hover and keyboard styling with search and library. On startup the
  desktop can request shelves when Trakt is available and the catalog is
  enabled. The sidebar can collapse to icons with tooltips.
- **Search** (`Ctrl+K` / `⌘K`) opens quick search or focuses the existing
  results field. Suggestions update as you type. Down selects a suggestion
  and Up from the first one returns to the query. Enter opens the selection
  or shows all results. Escape closes the overlay or returns from a title
  to the results. Detail view shows
  available title, year, rating, description, attribution, favorite control
  and series season/episode selection.
- **Details**: shared film/show metadata, labelled ratings and source
  preferences. Per-title quality, audio and subtitles can inherit the global
  settings or override them. Only the selected season's episodes are shown.
  Discovery presents choices and Watch explicitly requests playback.
- **Source picker**: a modal with quality, codec, language, size, seeds and
  provider when available. Details and provider diagnostics are expandable.
  Partial failures leave successful rows selectable. Refresh bypasses the
  discovery cache. RuTracker sign-in is masked and shown only when requested.
- **Open source** (`Ctrl+O` / `⌘O`) accepts clipboard HTTP(S) or magnet
  links via `Ctrl+V` / `⌘V` and offers the native `.torrent` picker.
  In a text field, Paste edits only that field. Private URLs and stream
  tokens are not shown. There is no standalone Sources page.
- **Torrent files**, within Sources: video-file names, byte sizes, recognized
  season/episode and ambiguity indication; file selection and editable numeric
  season/episode correction. The controller decides which files are videos.
- **Library and History**: all/favorites/resume/history filters, favorite controls,
  measured position and duration, and open/resume actions. Playback progress comes
  from player telemetry.
- **Downloads and preparation overlay**: stage/player summary, downloaded/total bytes and percentage,
  buffered bytes, download/upload rates, peers, save summary; Save, Open in and
  Stop controls. Every unknown statistic is explicitly unknown, not zero.
- **Next episode**: during torrent playback in mpv, the panel can display the
  exact season and episode with «Готовится» or «Готова». After confirmed EOF it
  offers «Следующая серия». The controller can promote the prepared source, or
  open the source picker for that episode. Manual Stop cancels the offer.
- **Settings**: one separate GPUI window, opened from the sidebar, a settings
  link or `Ctrl+,` / `⌘,`. Its sections are «Воспроизведение», «Каталог и
  источники», «Сеть», «Кэш и данные» and «О приложении». Fields apply individually
  after controller acknowledgement. The window shows settings deferred to the
  next session, catalog availability and cache occupancy, limit and free space.
  BitTorrent consent, destructive clear/reset actions and disabling an active
  torrent session are confirmed. `Esc` or native close returns to the main
  window and leaves playback running. When the user selects a different cache
  folder, confirmation shows the old and new paths. Keeping the old cache is
  the default. The other actions clear its inactive entries or cancel the change.

Sections support `SectionState::{Unavailable,Loading,Empty,Error}`.
Source/search work is cancellable; retry repeats the corresponding request.
Real DTOs represent success,
so the default Empty card is hidden when there is data. Errors and Loading remain
visible alongside previous data. Controllers should set an Empty state after
successful completion (including a legitimate empty result), replacing any prior
Loading/Error state. No fake rows or progress values are generated.

## Controller API

Instantiate the main view with `cx.new(|_| KadrView::new())` and retain its
`UiEvent` subscription. Presentation types for the main view are exported at
crate root. The settings models, fields, actions and intents are exported in
`kadr_ui::settings_window`.

- `OpenSettings(Option<SettingsSection>)` asks the controller to open or focus
  the single settings window, optionally selecting a section. The controller
  restores the saved section/bounds and routes `SettingsIntent` events to the
  engine or an explicit native action. `SettingsModel` projects acknowledged
  values, usage, catalog availability and the configuration path. Field/action
  status setters show pending, confirmed or error states while preserving
  unrelated edits. Playback, settings-file and cache IO belong to the controller
  and worker. [Desktop persistence contract](desktop.md#изменить-настройки).
- `WatchDetail` requests explicit playback and carries `PlaybackOptions`.
  An outer `None` inherits the configured value. For quality/audio,
  `Some(None)` explicitly chooses Auto. `WatchMovie` can use a ready choice or
  ask the worker for a recommendation. `FindSources` opens the picker. A
  highlighted option is selected for playback only after `WatchSource`; the
  worker controls which results qualify as recommendations.
- Source and file identifiers come from the controller. `AssignEpisode`
  applies to the selected torrent file. The controller rejects stale dialog
  results and source selections after target or session changes.
- `PlayNextEpisode` carries the offered episode ID. The `set_next_episode`
  snapshot drives its status and affordance. The main view presents the action
  after playback finishes; the controller correlates acknowledgement and
  opens `show_next_episode_sources` for a manual fallback. The Continue
  Watching shelf has a separate `OpenNextEpisode` action.
- `set_media_detail` resets the favorite display before the controller calls
  `set_media_favorite`. `set_torrent_files` resets local file selection.
  `set_search_results` leaves the detail and source binding intact.
  `set_settings` applies confirmed settings and catalog availability to the
  main view. Transfer updates use `set_transfer` independently.
- Set playback active before asynchronous launch to suppress duplicate Play
  and source replacement. Stop remains available during preparation. Save
  opens the native destination picker. Controllers retain cancellation tokens
  and invalidate stale results. A view setter alone does not cancel work.
- Network rate fields display MiB/s and the fixed cache field GiB. Input
  validation rejects overflow, invalid values and zero numeric rates. Season
  zero is available for specials, and episode numbers must be positive.

## Text input and privacy

`src/input.rs` is a dedicated single-line GPUI `EntityInputHandler`, adapted from
GPUI's example. It supports typing, mouse caret/drag selection, selection with
Shift, Home/End, grapheme-aware arrows/delete, Select all, Cut/Copy/Paste,
horizontal caret scrolling and native IME marked text. Internal byte offsets
are converted at the platform UTF-16 boundary; surrogate pairs cannot produce
invalid UTF-8 slicing. IME selection is relative to the replacement text.
Double-click selects a word and triple-click selects the whole field.
Enter and Escape stay with the IME during composition. Escape in settings
clears an active search before closing the window.
Clipboard shortcuts are Cmd on macOS, Ctrl on Linux. Source paste remains a
separate controller action, so arbitrary magnet or `.torrent` input can be
validated without echoing a private source URI.

Tab/Shift-Tab traverse inputs and enabled buttons. Enter activates the focused
button. Space does the same outside the expanded player. In the expanded
player, Space always toggles playback, even with focus on a control.
The root only establishes focus once, preserving focused input across renders.
Search text, user-configured cache paths, media titles and public metadata are
intentional display content. Source previews, errors, transfer stage/save
summaries and all controller messages must already be privacy-safe: never pass
raw network errors containing credentials, tokens or private URLs. Public poster
URLs must not be authenticated playback URLs. Only HTTP(S) poster URLs are used.
Poster rendering uses confirmed settings and build availability. The
application HTTP policy also checks the configured catalog permission, proxy
and approved image hosts for loader requests.

## Validation

UI tests exercise honest initial state, playback/source replacement guards,
retry/cancel, identifiers, UTF-16 scalar boundaries, explicit rate states,
invalid/overflow inputs and display units. Run in the integrated workspace:

```sh
cargo test --locked -p kadr-ui
cargo check --locked --workspace --all-targets
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

When parallel implementation owns the root manifest/lock elsewhere, a standalone
scratch Cargo manifest can point its `[lib] path` at this UI's `src/lib.rs`, use
`gpui = "=0.2.2"` and `unicode-segmentation = "=1.13.3"`, and copy the root
lockfile into scratch before running Cargo. This checks and links the **actual**
GPUI UI without editing the workspace lock. Use the existing shared Cargo target
and `CARGO_PROFILE_DEV_DEBUG=0 CARGO_BUILD_JOBS=2` to reuse dependencies.
This is not a substitute for final integrated workspace checks.

Manual acceptance needs the integrated app: type a non-ASCII query, edit it with
selection/clipboard, submit with Enter; open a real card and episode; attach and
unlink sources; choose a torrent video and correct its episode; exercise library
filters/resume/favorite; observe live transfer values and cancellation; open Settings twice to verify
single-window focus, apply a field, close it while playing local video, and
verify the field and the last section after restart. For a known two-episode
local torrent verify that preparation only displays a status during playback
and the explicit action appears after EOF. Repeat at minimum window size and with keyboard
navigation. Test real IME composition and clipboard on Linux/macOS.

For native Wayland lifecycle, the existing `scripts/smoke-wayland.py` runs Xvfb,
Openbox, Weston/X11-backend and the application as a native Wayland client:

```sh
python3 scripts/smoke-wayland.py --binary target/debug/kadr-app --screenshot
```

It asserts configure/buffer/commit and clean Ctrl+Q shutdown with isolated
HOME/XDG directories and bounded waits. Its screenshot is for visual inspection,
not proof of all screens, inputs, backend workflows or macOS behavior.
