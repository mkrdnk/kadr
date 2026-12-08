# Distribution and release candidates

Package identity is **`dev.kadr.Kadr`** on Linux and macOS. The executable inside
packages is `kadr`; Cargo's executable is `kadr-app`. Packaging reads the version
from the local workspace, never clones/uploads source, and writes only to ignored
`target/packaging/` and `target/dist/`. Do not commit generated packages or icons.
Project code, desktop assets and icon are GPL-3.0-only; AppStream metadata is
CC0-1.0. Rust dependency notices and GPUI provenance accompany every format;
the AppImage also carries the bundled native-library notices.

The reusable/manual `release.yml` workflow builds unsigned packages.
Workflow artifact retention is off by default for manual runs.
Dispatching **Build and test** with
`retain_artifacts=true` first requires both platform test jobs to pass, then
builds five optimized Linux packages and an arm64 DMG and retains them for
seven days. Artifact names include the exact Git SHA; package filenames contain
the workspace version, target and unsigned status. Checksums and dependency/
notice requirements accompany each package. The same authorized run retains
only the smoke harnesses' own empty application-window screenshots for visual
review, never a desktop capture or a real user's browsing/player session.

```sh
gh workflow run ci.yml --ref <branch> -f retain_artifacts=true
```

This works on a feature branch without merging it into the default branch.
Branch pushes and pull requests run validation without uploading candidates.

## Publishing packages to GitHub Releases

1. On the release commit, create and push a tag matching the Cargo workspace
   version with a `v` prefix. For example:

   ```sh
   git tag -a v0.1.0-beta01 -m "Kadr 0.1.0-beta01"
   git push origin refs/tags/v0.1.0-beta01
   ```

2. Wait for **Prepare release draft** to succeed. It validates the tag, runs
   the Linux and macOS packaging checks, and creates a GitHub Release draft
   with generated release notes, six unsigned packages, and their SHA-256 and
   `.requirements.txt` files. Versions such as `0.1.0-beta01` are marked as
   prereleases automatically.
3. Open the draft from the workflow summary, review the notes and attachments,
   then click **Publish release**. The assets are already in place, including
   when GitHub's immutable releases setting is enabled.

If the attachment job fails, rerun the failed job to reuse the previously built
packages. It reuses the draft and skips files with matching hashes. If a draft
already has a file with the same name and different contents, the job stops.

## Build commands

Run these commands from the workspace root with stable Rust, GNU Make and
Python 3.11 or later. Platform prerequisites are listed below.

| Command | Output |
| --- | --- |
| `make` or `make build` | Development executable in `target/debug/kadr-app` |
| `make run` | Build and run the development executable |
| `make release` | Optimized executable in `target/release/kadr-app` |
| `make rpm`, `make deb` | Native packages with system-installed desktop entry, icon and AppStream metadata |
| `make appimage`, `make flatpak` | AppImage and Flatpak bundles |
| `make bin` | `tar.gz` with `bin/kadr`, desktop files, notices and manual install instructions |
| `make macos` | Apple Silicon DMG containing `kadr.app` compiled for macOS 13.0 |
| `make packages` | All five Linux packages on x86_64 or the DMG on Apple Silicon |

Linux packaging targets in the same Make invocation share one optimized
executable. Each artifact in `target/dist/` has a SHA-256 checksum and a
`.requirements.txt` sidecar. Every package embeds Rust license notices.
`make release` and the package scripts default to `target/build-tmp/` for
temporary files so the compiler and packaging tools can build on systems
with a small `/tmp` quota. Set `TMPDIR` to use a different directory.
DEB uses `dpkg-shlibdeps` and RPM uses `rpmbuild` to generate ELF dependencies.
Both also declare GPUI's runtime-loaded graphics and input libraries. The
archive uses host libraries and lists its ELF dependencies in the sidecar.

The release version is `0.1.0-beta01` in Cargo, the application and AppStream.
DEB and RPM use `0.1.0~beta01-1` so their version comparators prefer the final
`0.1.0`. The app bundle uses marketing version `0.1.0` and build number `1`.
The DMG filename carries the full Cargo version.
[Debian version ordering](https://www.debian.org/doc/debian-policy/ch-controlfields.html#version),
[RPM spec format](https://rpm.org/docs/latest/manual/spec.html),
[Apple bundle versions](https://developer.apple.com/documentation/bundleresources/information-property-list/cfbundleversion).

For development checks, run `make fmt check clippy test` with the rustfmt and
Clippy components installed. `python3 scripts/check-architecture.py` checks
the engine and presentation boundary. See [desktop](desktop.md) for runtime
scenarios, and [acceptance evidence](acceptance.md) for player and engine tests.

## Trakt в релизных и локальных сборках

В репозитории GitHub откройте **Settings → Secrets and variables → Actions →
Variables**, нажмите **New repository variable** и создайте переменную
`KADR_TRAKT_CLIENT_ID` с публичным Client ID приложения Trakt. Значение должно
содержать от 1 до 256 символов из набора `A–Z`, `a–z`, `0–9`, `-`, `_`.
Релизная сборка проверяет значение до установки зависимостей. GitHub Actions
маскирует его в журналах. ID входит в исполняемый файл Kadr в каждом пакете.
[Переменные GitHub Actions](https://docs.github.com/en/actions/how-tos/write-workflows/choose-what-workflows-do/use-variables#creating-configuration-variables-for-a-repository)

Для локальной сборки с каталогом Trakt задайте `KADR_TRAKT_CLIENT_ID` в
окружении команды `cargo build --locked --release -p kadr-app`. Если вы
запускаете упаковщик без `--binary`, задайте переменную в окружении скрипта.
При запуске с `--binary` пакет сохраняет ID, с которым скомпилирован переданный
файл. Если изменить или удалить переменную и снова запустить сборку, Cargo
пересоберёт зависимый код. Обычная CI и локальная сборка работают без
переменной. В приложении, собранном без ID, каталог Trakt недоступен.

Проверка окна AppImage выполняется в отдельном сетевом пространстве без
доступа к Trakt. Проверка DMG использует `--smoke-ui`, а проверка Flatpak
запускает проигрыватели с локальным HTTP-потоком.

## Supported targets and minimums

| Format | Target | Minimum / evidence |
| --- | --- | --- |
| DEB, RPM and archive | Native Linux x86_64, little-endian ELF64 | CI builds on Ubuntu 22.04. The DEB is installed and removed on Ubuntu 22.04 and the RPM on Fedora 44. The archive uses the host's shared libraries. |
| AppImage | Native Linux x86_64, little-endian ELF64 | Intended baseline glibc 2.35 (Ubuntu 22.04 build runner). Actual candidate's complete GLIBC symbol list and bundled package versions are emitted in `.requirements.txt`; a newer build host can raise this floor. Tested locally on Debian 12/glibc 2.36, not on every glibc 2.35 distribution. |
| Flatpak | Native Linux x86_64 | Flatpak 1.14+ tooling tested; Freedesktop Platform/SDK **25.08**. Runtime supplies userspace ABI and GPU extension; host must support Flatpak, graphics and its required kernel features. No host glibc floor is inferred from the AppImage. |
| DMG | Native macOS arm64 (Apple Silicon) | **macOS 13.0** deployment target and `LSMinimumSystemVersion`. Script verifies Mach-O arm64, `vtool` minos 13.0, and rejects non-system dylibs. This is a declared minimum, **not a macOS 13 runtime test result**; CI uses macOS 15 arm64. Intel/universal DMGs are not supported by these scripts. |

Linux GPUI uses Vulkan, not a bundled browser engine. Blade 0.7.1's adapter
inspection requires Vulkan ≥1.1 **and its required device extensions/features**;
the version number alone does not guarantee compatibility. Install a working
host Vulkan loader/ICD (for example Mesa or the vendor driver), fontconfig
configuration, fonts, and an X11 or Wayland graphical session. Fontconfig,
Wayland client/cursor/EGL, X11/XCB and XKB libraries are bundled into the AppImage;
glibc, Vulkan loader/ICDs and graphics drivers are deliberately not bundled.
Flatpak provides these libraries and driver extensions through its runtime.
Install mpv or VLC on the host for playback in every format.

Do not build with `-C target-cpu=native` when making portable candidates.
The scripts refuse the wrong OS/architecture; they do not cross-compile or
magically lower a binary's ABI floor. `--binary` packages the supplied build
without recompiling it, which is useful for smoke checks but is not proof that a
release-optimized integrated build has passed.

## Linux build prerequisites

Use Rust stable with the checked-in lockfile, Python ≥3.11, and Debian/Ubuntu
build hosts for the AppImage dependency/license collector. Source Rust's
environment when necessary:

```sh
. "$HOME/.cargo/env"
export CARGO_BUILD_JOBS=2 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  build-essential pkg-config clang cmake libssl-dev \
  libfontconfig1-dev libwayland-dev libxcb1-dev libx11-xcb-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libxcb-xkb-dev \
  libxcb-randr0-dev libxcb-xfixes0-dev libxcb-shape0-dev \
  libxcb-sync-dev libxcb-render0-dev libxcb-render-util0-dev \
  libxcb-composite0-dev libxcb-damage0-dev libxcb-present-dev \
  libvulkan1 mesa-vulkan-drivers fonts-dejavu-core \
  libwayland-cursor0 libwayland-egl1 \
  flatpak flatpak-builder ostree elfutils appstream-util desktop-file-utils dpkg-dev rpm \
  squashfs-tools curl file xvfb openbox xdotool wmctrl mpv vlc dbus-x11

flatpak --user remote-add --if-not-exists flathub https://flathub.org/repo/flathub.flatpakrepo
flatpak --user install -y --noninteractive flathub \
  org.freedesktop.Platform//25.08 org.freedesktop.Sdk//25.08

cargo fetch --locked --target x86_64-unknown-linux-gnu
make packages
```

The AppImage and DEB packaging tools use a Debian/Ubuntu build host. The
RPM and archive can also be built on other supported Linux hosts with the
corresponding packaging tools. To package a supplied executable for QA, run
the relevant script from the Makefile with `--binary`. Flatpak packaging
installs an already-built local ELF into the runtime. Use the SDK
matching the manifest runtime. Its modern `appstreamcli compose` is invoked
explicitly, so Debian 12's older flatpak-builder does not require the removed
`appstream-compose` program.

The Flatpak requirements record its input ELF hash, runtime/SDK commits
and final exported permissions; those runtime branches receive signed updates
from the configured remote rather than being silently treated as immutable.

AppImage tooling: appimagetool **1.9.1** and the embedded type-2 runtime are
downloaded from public upstream GitHub assets and checked against SHA-256 pins
in the script **before execution/embedding**. The runtime upstream tag is
mutable: a changed asset fails closed; review and replace its checksum
deliberately, never bypass verification. No FUSE daemon is needed to package.
The tool itself runs in extract-and-run mode.

The AppImage launcher gives the host's glibc loader a library search path
for Kadr. System libraries come first so host Vulkan drivers can use their
matching graphics libraries. Bundled libraries cover missing host libraries.
Host mpv and VLC inherit the normal environment. The AppImage includes
Debian/Ubuntu dependency copyright files and a package/version inventory.
Before public redistribution, review all
third-party notices and fulfill corresponding-source/relinking obligations
(including any LGPL dependencies); generating an unsigned candidate is not a
license-compliance sign-off.

### Rust, vendored GPUI and native notices

All packagers run `scripts/package-licenses.py` against
`cargo metadata --offline --locked --format-version 1`, filtered to the native
Rust target. Cargo and already-cached dependency sources are required even with
`--binary`; declared-standard cases also require their cached `.crate`
archives. Collection never downloads missing sources or executes build scripts.
Use the checkout/lockfile that actually produced the supplied executable.

The collector follows kadr-app's non-dev normal/build dependency closure,
recursively copies local LICENSE/LICENCE/COPYING/NOTICE/COPYRIGHT/AUTHORS/OFL
texts (including license directories), and excludes build/cache directories.
It emits a versioned JSON inventory with SPDX expressions as declared by Cargo,
authors, versions, public source/repository URLs, dependency edges/features,
text hashes, and the input executable, Cargo.lock and manifest hashes. Workspace
crates without their own declaration explicitly refer to the root GPL-3.0-only
project policy; upstream declarations are not rewritten.

When a published crate omits its workspace notices, checked-in overrides under
`packaging/licenses/<crate>-<version>/source.json` preserve actual public upstream
texts. The offline collector checks exact package/version/license expression,
published `.cargo_vcs_info.json` commit/path, pinned-commit URL and SHA-256 before
using one. Shared texts are content-addressed. A few raw notices intentionally
lack a final newline: their `json-utf8` storage encodes the exact UTF-8 text, and
the hash is checked against the decoded bytes embedded in the package.
These source-file supplements never invent copyright attributions.

The original five `declared-spdx` records cover only `convert_case 0.4.0`,
`hexf-parse 0.2.1`, `simd_helpers 0.1.0`, `seahash 4.1.0`, and
`pathfinder_geometry 0.5.1`. Their exact published archives must match the
checked-in record **and Cargo.lock SHA-256**; published normalized/original
manifests and metadata must agree on the recognized grant. The collector
preserves actual published metadata/README/authors and source copyright/license
comment notices, then supplies canonical MIT/CC0/Apache terms from SPDX
license-list-data v3.26.0 commit
`8a04f0303d95c4f932210b118588c662665bd383`, with pinned raw hashes.
Instructional copyright placeholders are omitted from embedded terms and that
transformation is recorded—no year, owner or permission is invented.
Each case is marked **`declared-standard-text`**, not as a recovered upstream
LICENSE or human legal approval. Unknown/custom/NOASSERTION declarations,
conflicts, unreviewed versions and checksum failures still block collection.
The [decision record](../packaging/licenses/POLICY.md) explains this refinement
of the initial overly strict text-file-only rule and is embedded in each format.

GPUI currently comes from crates.io without local modifications, so its notices
are collected through the ordinary cached-crate path. The retained `vendor/gpui`
fallback is not part of the dependency graph or distributed notices. If its
local override is re-enabled, every format additionally includes its
`LICENSE-APACHE`, the complete `docs/adr-gpui-x11.md` provenance, and an explicit
modification notice. AppImage
also includes each bundled Debian/Ubuntu library's package copyright file,
package/version inventory and referenced `/usr/share/common-licenses` texts.
Locations:

- AppImage: `usr/share/licenses/kadr/third-party/`
- Flatpak: `/app/share/licenses/kadr/third-party/`
- macOS: `kadr.app/Contents/Resources/licenses/third-party/`

`manifest.json` and `REVIEW.txt` expose missing text/metadata as **needs-review**,
never as a successful legal audit. All three packagers use `--strict` and fail
closed on unresolved gaps. Collection is offline and requires the complete
locked metadata source graph in Cargo's cache, including workspace development
dependencies needed to resolve metadata even though their notices are excluded.
A release-only build does not necessarily fetch that graph. Prepare it explicitly
for the native target (CI does this before building/collecting):

```sh
cargo fetch --locked --target x86_64-unknown-linux-gnu  # Linux x86_64
# Or on the supported Mac runner:
cargo fetch --locked --target aarch64-apple-darwin
```

To run the same gate separately:

```sh
python3 scripts/package-licenses.py --binary target/release/kadr-app \
  --output target/packaging/license-review --strict
python3 scripts/package-licenses-test.py
```

The original 43 Linux text-file gaps are covered by 38 commit/hash-verified
source-file supplements and five authenticated declared-standard records.
The Mac target adds eight exact-upstream notices with full standard-term
supplements and five additional explicitly reviewed declared-standard cases.
The RuTracker/scraper closure adds four exact-commit upstream MIT notices
(`phf 0.10.1` and `phf_codegen`/`phf_generator`/`phf_shared 0.10.0`) and four
exact-archive standard declarations (`fxhash 0.2.1`, `mac 0.1.1`,
`selectors 0.25.0`, `servo_arc 0.3.0`). The legacy archives lack VCS metadata;
the Servo commits are unavailable, so the locked archive hashes authenticate
their actual declarations and source notices. Canonical MPL-2.0 terms for
`selectors` are pinned to the same SPDX commit, not claimed as a recovered
upstream LICENSE. Source availability/notice obligations, including MPL §3.2,
remain for human review before distribution.
The combined allowlist is exactly fourteen cases, not a generic fallback. Normal strict
commands accept those recognized grants without needing the QA override; the
overall status remains `texts-collected-not-audit`. Package manifests and
requirements explicitly count the declared-standard packages. This is notice
collection, not a representation that upstream shipped otherwise absent files.

For explicitly authorized **unsigned local QA only**, a developer can choose:

```sh
KADR_ALLOW_INCOMPLETE_NOTICES=1 scripts/package-appimage.sh --binary target/debug/kadr-app
KADR_ALLOW_INCOMPLETE_NOTICES=1 scripts/package-flatpak.sh --binary target/debug/kadr-app
# On macOS, for local DMG mount/native UI QA:
KADR_ALLOW_INCOMPLETE_NOTICES=1 scripts/package-dmg.sh --binary target/debug/kadr-app
```

This is never an automatic fallback. It preserves all found notices and emits
prominent `NOTICE_STATUS: needs-review`, missing-package counts and the exact
warnings in the embedded report and `.requirements.txt`. Such package files are
**not license-cleared and must not be distributed or uploaded**. Developer-ID
signing/notarization environment variables are rejected in this QA mode; an
ad-hoc macOS signature still conveys no signing identity. The release workflow
explicitly forces strict mode and independently rejects incomplete notice
statuses before any user-authorized workflow artifact upload, regardless of the
ambient QA flag. A separate native CI smoke job may deliberately use QA mode
without uploading its packages, but must not describe that as legal clearance.
Omit `--strict` on the collector itself only for a local audit inventory.

This is a conservative notice inventory, **not a complete linked-code SBOM**.
Cargo feature unification and build dependencies can overinclude crates; native
vendored sources, generated code, embedded assets and packaging runtimes require
additional review. Hash association is not an attestation that an arbitrary
`--binary` was compiled from this checkout. Resolve all reported gaps and review
license compatibility, corresponding-source offers, relinking and attribution
obligations before public distribution; candidate generation alone proves none
of those conclusions.

## Install and smoke-test Linux candidates

After `make packages`, run `bash scripts/test-linux-packages.sh` on a host with
Docker access to verify checksums, extract the archive, and install and remove
both native candidates in fresh Ubuntu and Fedora containers. The checks
include package-manager version ordering and ELF dependency resolution.
[Ubuntu image](https://hub.docker.com/_/ubuntu), [Fedora image](https://hub.docker.com/_/fedora/).

In a development build, `python3 scripts/smoke-x11.py target/debug/kadr-app
--usage-policy` drives first launch, dismissal, acceptance, restart and retry
after a failed write. The ordinary X11, Wayland and macOS harnesses seed
consent in their temporary profiles. Update tests in `kadr-app` serve fixture
responses on loopback and exercise an unavailable endpoint and a timeout.


In a real desktop session with system/session D-Bus, fonts, graphics, host
mpv/VLC and canonical `XDG_RUNTIME_DIR=/run/user/$(id -u)`:

```sh
(cd target/dist && sha256sum -c kadr-0.1.0-beta01-linux-x86_64-unsigned.AppImage.sha256)
chmod +x target/dist/kadr-0.1.0-beta01-linux-x86_64-unsigned.AppImage
target/dist/kadr-0.1.0-beta01-linux-x86_64-unsigned.AppImage
# On machines without usable FUSE:
APPIMAGE_EXTRACT_AND_RUN=1 target/dist/kadr-0.1.0-beta01-linux-x86_64-unsigned.AppImage

flatpak --user install -y target/dist/kadr-0.1.0-beta01-linux-x86_64-unsigned.flatpak
flatpak run dev.kadr.Kadr
flatpak --user info --show-permissions dev.kadr.Kadr

APPIMAGE_EXTRACT_AND_RUN=1 python3 scripts/smoke-x11.py \
  target/dist/kadr-0.1.0-beta01-linux-x86_64-unsigned.AppImage
cargo test --locked -p kadr-media --test flatpak_player --test players
scripts/package-test-flatpak.sh target/dist/kadr-0.1.0-beta01-linux-x86_64-unsigned.flatpak
```

Substitute the generated version if it changes. The final script installs the
local bundle (or verifies the already-installed commit is identical), builds
only the media smoke-test executable, exposes that executable's directory
read-only for a single test invocation, and runs the existing real mpv/VLC
HTTP/resume/telemetry/stop/EOF checks **inside the installed Flatpak**. The
one-run test filesystem override is not part of the normal manifest.
The helper always creates its **own private session bus**, even when invoked
from a desktop or an outer `dbus-run-session`; it never stops an existing desktop
bus or its services. Activated private-bus services inherit a regular log file,
not the caller's PTY. After the command exits or is interrupted, bounded
TERM/KILL cleanup covers only the helper's newly created process group, including
services whose original launcher already exited. This prevents an orphaned
accessibility/document service from holding the terminal open after the footer.
`python3 scripts/package-private-bus-test.py` exercises real D-Bus activation,
PTY EOF, cancellation and preservation of an existing separate bus without a
Cargo/GPUI build. A working **system bus** must already exist.
Headless CI/cloud containers may also need their normal `/run/user/UID`
directory provisioned; a nonstandard host runtime directory is not a substitute
because the host and sandbox IPC paths must match.

### Flatpak host-player trust boundary

The manifest deliberately grants:

- `--talk-name=org.freedesktop.Flatpak`: `flatpak-spawn --host` executes a
  separately installed player with the user's **host privileges**. This is
  broad host-command trust, not a narrowly sandboxed media permission.
- `--filesystem=xdg-run/kadr:create`: only the `kadr` runtime subdirectory is
  shared for player Unix sockets, not all host `/tmp`. Home access is a separate
  permission below.
- `--filesystem=home`: **read/write access to the user's home directory**, not
  just Videos or Downloads. The native save path needs sibling temporary files
  and a hardlink-based atomic no-clobber commit. A single-file document-portal
  grant does not support that hardlink operation. This permission is deliberate
  additional trust; it is not a narrowly isolated save-file capability.
- `--share=network`: host players can reach the sandbox's loopback HTTP
  endpoint. Bearer URLs remain private capabilities; never log or paste them.
- Wayland/fallback X11, IPC sharing and DRI for GPUI's window and Vulkan renderer.

When `FLATPAK_ID` is present on Linux, the media player path uses
`flatpak-spawn --host --watch-bus <executable> <player argv> -- <media>` with
**argv, never a shell**. The shared runtime parent is created with mode 0700,
opened with `O_NOFOLLOW|O_DIRECTORY`, checked for this UID and no group/world
writes, and tightened to 0700 through that descriptor before creating a
separate 0700 session directory. (Flatpak's `:create` initially creates the
parent as 0755.) Symlinks, untrusted ownership, unsafe permissions, missing
runtime directory and overlong Unix socket paths fail rather than falling
back to sandbox-private `/tmp`. The exact same socket pathname is passed to
the host player. Normal shutdown sends quit over IPC and waits for the bridge.
`--watch-bus` requests host termination with SIGINT when the bridge exits.
**Limitation:** Tokio can force-kill/reap the direct child (the bridge), not the
separately privileged host PID. A custom/broken host player that ignores both
IPC quit and SIGINT can survive forced bridge shutdown; this is not a host
process-group SIGKILL guarantee. Real mpv/VLC normal shutdown and EOF were tested,
but arbitrary hostile executables are outside that guarantee.

RuTracker password storage on Linux uses the session service
`org.freedesktop.secrets`. The Flatpak grants access to that name, not to the
entire session bus. The application uses one entry in the default collection;
if the service is absent or locked and the unlock is cancelled, kadr can keep
the RuTracker session in memory but does not persist the password to a file.

### Flatpak permanent saves

The chooser still uses the normal system portal. For home destinations already
accessible under the installed manifest, the portal can return the original
native URI rather than a single-file document-FUSE grant. This preserves atomic
save/no-clobber semantics; the app does not fall back to a partial final write.
Home-based Videos/Downloads destinations are supported. External/removable
directories are **not** granted by this manifest: grant the specific destination
directory explicitly if needed, otherwise expect a permission error. Do not
assume an individual file chooser grant is enough for an atomic hardlink save.

Source review of xdg-desktop-portal 1.16 confirms that SaveFile's
`AS_NEEDED_BY_APP` export can retain the native URI when the installed app already
has access, and document-FUSE hardlinks require a directory grant. An actual
cache helper inside the installed Flatpak failed for an ungranted home path,
then succeeded with a home permission: exact 200,000-byte content verified on
the host, repeat save rejected as AlreadyExists, cache clear left the permanent
file intact, and no `.part` file remained. After rebuilding/installing the home
manifest, the same check passed **without any one-run filesystem override**;
`flatpak info --file-access` reported read-write under the installed policy.
**The interactive portal chooser was not run in this cloud environment**, which
lacked portal services. The helper proves the filesystem/API boundary, not the
actual graphical chooser; the final manifest also makes home access persistent
for portal access checks.

Native AppImage/macOS builds continue to launch the player directly with
private `/tmp` IPC. Browser playback is the parent's portal/system-browser
integration, **not a bundled browser or `flatpak-spawn` shell**. The browser
receives the local HTTP URL through that launcher; this packaging work does
not assert browser codec support or persist browser playback telemetry.

## macOS DMG and optional external signing

Run on an Apple Silicon Mac with full Xcode selected (GPUI requires `metal`),
Rust stable, Python ≥3.11 and `rsvg-convert` from Homebrew's `librsvg`.
The packaging script renders `packaging/dev.kadr.Kadr.svg` at standard and
Retina sizes and assembles the icon with macOS `iconutil`.

```sh
sudo xcode-select --switch /Applications/Xcode.app/Contents/Developer
xcrun --find metal
brew install librsvg
cargo fetch --locked --target aarch64-apple-darwin
make macos
hdiutil attach target/dist/kadr-0.1.0-beta01-macos-arm64-unsigned.dmg -nobrowse -readonly
open /Volumes/kadr/kadr.app
# After quitting the app:
hdiutil detach /Volumes/kadr
```

The DMG contains `kadr.app`, icon, plist, license and `/Applications` shortcut.
The app has an ad-hoc signature because Apple Silicon needs it, **not** a
Developer ID signature; the artifact remains labeled `unsigned`. Gatekeeper
may block a downloaded unsigned app. Do not disable Gatekeeper globally.
Install mpv or VLC separately; the application must be able to resolve its
executable. Finder's PATH may omit Homebrew paths; launching the app's executable
from a configured terminal avoids that PATH mismatch while native player-path
discovery is being integrated. Packaging does not secretly install a player.

### Native macOS lifecycle and optional pixel smoke

The native smoke harness runs an existing executable, not `open` or a detached
launcher, so the observed window must belong to the actual child PID:

```sh
python3 scripts/smoke-macos.py --binary target/debug/kadr-app \
  --artifacts target/smoke-macos --screenshot
# Or exercise the executable inside a mounted candidate; use a NEW artifact dir:
python3 scripts/smoke-macos.py --binary /Volumes/kadr/kadr.app/Contents/MacOS/kadr \
  --artifacts target/smoke-macos-dmg --screenshot
```

Requires macOS, an active WindowServer session, Python and Xcode's `xcrun swiftc`.
It compiles `macos-window.swift` using only Foundation/CoreGraphics/ImageIO before
launching the application. Compilation is bounded to 30 seconds; the app run has
a separate 30-second maximum (or a smaller `--timeout`). Cleanup has bounded
TERM/KILL waits. `--smoke-ui` opens the initial empty state, emits the exact static
`kadr-ui-smoke: frame` marker on the GPUI frame callback, and uses normal Quit
after approximately five seconds. The harness requires that marker, a visible
layer-zero window owned by the child PID, and exit 0—not merely a live process.

HOME, CF's fixed user home, XDG state and temporary files are isolated in a
private directory and removed afterwards. Only safe initial-state logs,
`window.json`, `result.json` and an optional window screenshot remain in the new
artifact directory. No user source, credentials, certificate or network input
is supplied, and no Cargo build or source upload is performed.

`--screenshot` explicitly opts into `/usr/sbin/screencapture` for that window ID
only, with no other-window or desktop fallback. The helper then decodes the PNG
with ImageIO, checks dimensions and requires more than 16 distinct visible RGB
colors. Its JSON reports dimensions and a color-count **lower bound**, not an
exact count. This rejects a uniform/empty capture; it is not a semantic UI,
video-decoding or audio/video-sync assertion. Omitting `--screenshot` never
captures pixels and proves only the native window/frame-callback lifecycle.

Screen Recording or WindowServer restrictions can prevent a capture on a CI
runner. Requested capture failures fail the smoke honestly rather than turning
into a skip/pass or capturing the desktop. The script does not grant itself
permissions, change TCC settings or disable platform protections. On a local Mac,
use the normal macOS privacy settings if you choose to grant capture permission.
Swift compilation, native execution, backend-ready/frame markers and owned-window
pixel checks passed on macOS 15 arm64 in CI run `43554313461`, both for the
workspace debug binary and its mounted unsigned DMG. The two retained window
captures were visually reviewed and show readable Sources-screen text/controls.
This does not claim macOS 13 testing or native file-dialog/browser acceptance.

For an authorized signed candidate, supply `CODESIGN_IDENTITY` through your
external environment and an already-configured keychain. The script uses
hardened runtime and timestamps and labels the DMG
`developer-signed-unnotarized`. Optionally set `NOTARYTOOL_PROFILE` to an
**existing external keychain profile**; it submits to Apple, waits, staples and
validates, and only then yields a `notarized` candidate. This network submission
is opt-in via that environment, never enabled in the workflow. No certificates,
private keys, passwords, Apple tokens or keychain exports belong in this repo.
No signing/notarization was performed during Linux implementation.

## Recorded implementation evidence and limits

- Debian 12 x86_64: optimized integrated MVP `cargo build --release --locked -p
  kadr-app`, followed by strict AppImage and Flatpak builds, passed. The final
  input ELF SHA-256 recorded by both packages was
  `efe60e657988c3ef95a150771695dff80a278e7dd0fe2ac3eb8a02b65f30a8f7`.
  The AppImage closure's highest required GLIBC version was **2.35**;
  `.requirements.txt` and verified SHA-256 sidecars were generated.
- Optimized AppImage extract-and-run: private **native Xorg** map, resize,
  nonblack/nonuniform client pixels, WM close and Ctrl+Q all passed with exit 0.
  Native Wayland in nested Weston configured, attached/committed a non-null
  buffer and exited through Ctrl+Q with code 0. This is not a FUSE mount or
  hardware-driver matrix test.
- Flatpak bundle installed locally against Platform 25.08: window map, resize,
  WM close and Ctrl+Q exited 0 under isolated X11. Root-window screenshot
  inspection confirmed the rendered Sources screen and `dev.kadr.Kadr` WM_CLASS.
  The per-window capture had transparent alpha despite valid RGB pixels; use a
  root capture or remove alpha when inspecting that screenshot.
  Real media tests inside the installed sandbox passed for **host mpv and VLC**, proving shared IPC,
  sandbox-served loopback HTTP, resume, mpv telemetry, explicit stop and EOF.
- Normal integration tests cover both player argv, shared directory privacy,
  Flatpak's precreated 0755 directory, symlink/writable-parent rejection,
  missing runtime and overlong paths. Existing direct-player tests also pass.
- Actual native GTK open/save dialogs, visible decoded mpv video, Firefox
  local-stream playback/history, and permanent-save survival after GUI cache
  clearing are recorded in [acceptance evidence](acceptance.md).
- **Not claimed:** Apple signing/notarization, hardware GPU matrix,
  package manager/store publication, native macOS dialog/browser acceptance.
- Final [CI run 43561951626](https://github.com/mkrdnk/kadr/actions/runs/43561951626)
  is green for both platform test jobs and both optimized package jobs. It
  retained Linux x86_64 AppImage/Flatpak and macOS arm64 DMG with checksum/
  requirements sidecars for seven days. All three downloaded packages passed
  their SHA-256 checks; the optimized mounted Mac window capture was visually
  reviewed. AppImage's observed GLIBC ceiling is 2.35; the Mac executable reports
  minos 13.0 and SDK 15.5, with runtime smoke on macOS 15, not macOS 13.
