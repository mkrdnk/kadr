#!/usr/bin/env bash
# Build the embedded runtime on the same host/baseline as Kadr's release build.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
mkdir -p "$ROOT/target"
BUILD=$(mktemp -d "$ROOT/target/media-build.XXXXXXXX")
cleanup() {
  local result=$?
  if [[ $result == 0 ]]; then
    rm -rf -- "$BUILD"
  else
    printf 'Media build logs and objects: %s\n' "$BUILD" >&2
  fi
}
trap cleanup EXIT
PREFIX="$BUILD/prefix"
BUNDLE="$BUILD/bundle"
JOBS=${KADR_MEDIA_JOBS:-2}
mkdir -p "$PREFIX" "$BUNDLE/lib" "$BUNDLE/notices"
export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"

fetch() {
  local name=$1 url=$2 expected=${3:-}
  local archive="$BUILD/$name.tar"
  if [[ -n ${KADR_MEDIA_SOURCES:-} && -f "$KADR_MEDIA_SOURCES/$name.tar" ]]; then
    cp "$KADR_MEDIA_SOURCES/$name.tar" "$archive"
  else
    curl --fail --location --retry 3 --connect-timeout 15 --max-time 120 "$url" -o "$archive"
  fi
  python3 - "$archive" "$name" "$expected" >> "$BUNDLE/notices/SHA256SUMS" <<'PY_HASH'
import hashlib, sys
from pathlib import Path
digest = hashlib.sha256(Path(sys.argv[1]).read_bytes()).hexdigest()
if sys.argv[3] and digest != sys.argv[3]:
    sys.exit(f"Source SHA-256 mismatch: {sys.argv[2]}")
print(digest, sys.argv[2])
PY_HASH
  mkdir -p "$BUILD/$name"
  tar --strip-components=1 -xf "$archive" -C "$BUILD/$name"
  printf '%s\t%s\n' "$name" "$url" >> "$BUNDLE/notices/SOURCES.tsv"
  mkdir -p "$BUNDLE/notices/$name"
  for notice in "$BUILD/$name"/COPYING* "$BUILD/$name"/LICENSE*; do
    if [[ -f "$notice" ]]; then cp "$notice" "$BUNDLE/notices/$name/"; fi
  done
  test -n "$(ls -A "$BUNDLE/notices/$name")"
}

meson_build() {
  local package=$1
  shift
  meson setup "$BUILD/$package/build" "$BUILD/$package" --prefix "$PREFIX" \
    --libdir lib --buildtype release --auto-features disabled "$@"
  meson compile -C "$BUILD/$package/build" -j "$JOBS"
  meson install -C "$BUILD/$package/build"
}

platform=$(uname -s)
case "$platform" in
  Linux)
    TLS=--enable-gnutls
    AUDIO=(-Dpulse=enabled -Dalsa=enabled)
    ;;
  Darwin)
    export MACOSX_DEPLOYMENT_TARGET=13.0
    export CFLAGS="${CFLAGS:-} -mmacosx-version-min=13.0"
    if command -v brew >/dev/null; then
      CFLAGS="$CFLAGS -I$(brew --prefix vulkan-headers)/include"
    fi
    export CXXFLAGS="${CXXFLAGS:-} -mmacosx-version-min=13.0"
    export LDFLAGS="${LDFLAGS:-} -mmacosx-version-min=13.0 -Wl,-headerpad_max_install_names"
    TLS=--enable-securetransport
    AUDIO=(-Dcoreaudio=enabled)
    # Build these below the deployment floor of current Homebrew bottles.
    fetch freetype https://download.savannah.gnu.org/releases/freetype/freetype-2.13.3.tar.xz
    (cd "$BUILD/freetype" && ./configure --prefix="$PREFIX" --without-brotli \
      --without-bzip2 --without-png --without-harfbuzz && make -j "$JOBS" && make install)
    cp "$BUILD/freetype/docs/"{FTL.TXT,GPLv2.TXT} "$BUNDLE/notices/freetype/"
    fetch fribidi https://github.com/fribidi/fribidi/releases/download/v1.0.16/fribidi-1.0.16.tar.xz
    (cd "$BUILD/fribidi" && ./configure --prefix="$PREFIX" --disable-docs && make -j "$JOBS" && make install)
    fetch harfbuzz https://github.com/harfbuzz/harfbuzz/releases/download/11.2.1/harfbuzz-11.2.1.tar.xz
    meson_build harfbuzz -Dfreetype=enabled -Dcoretext=enabled -Dtests=disabled -Ddocs=disabled -Dutilities=disabled
    fetch libass https://github.com/libass/libass/releases/download/0.17.4/libass-0.17.4.tar.xz
    # Keep libass linked only to the bundled libraries and system frameworks.
    (cd "$BUILD/libass" && ./configure --prefix="$PREFIX" \
      --disable-fontconfig --enable-coretext --disable-libunibreak \
      && make -j "$JOBS" && make install)
    ;;
  *) exit 1 ;;
esac

fetch libplacebo https://distfiles.macports.org/libplacebo/libplacebo-7.351.0.tar.gz \
  716954501d9b76e6906fddda66febc5886493d0673dd265ec1e6e52f4e5cd7c6
if [[ $platform == Darwin ]]; then
  # macOS 13 needs the fast_float submodule missing from the libplacebo tarball.
  fetch fast_float https://codeload.github.com/fastfloat/fast_float/tar.gz/1bf70101536d37fa9954cc4f03fd0903d045a9f3 \
    95c7730f3db8bfb8568e26387bed5df5284158c408d2c6411ed8ad4f5a6dc9ae
  rmdir "$BUILD/libplacebo/3rdparty/fast_float"
  mv "$BUILD/fast_float" "$BUILD/libplacebo/3rdparty/fast_float"
fi
fetch mpv https://distfiles.macports.org/mpv/mpv-0.41.0.tar.gz \
  ee21092a5ee427353392360929dc64645c54479aefdb5babc5cfbb5fad626209
meson_build libplacebo -Ddemos=false

fetch ffmpeg https://ffmpeg.org/releases/ffmpeg-7.1.5.tar.xz
(cd "$BUILD/ffmpeg" && ./configure --prefix="$PREFIX" --enable-shared --disable-static \
  --disable-programs --disable-doc --disable-autodetect --disable-encoders --disable-muxers "$TLS" \
  && make -j "$JOBS" && make install)

# Lua is a combo option and would auto-detect a host library despite --auto-features.
meson_build mpv -Dlibmpv=true -Dcplayer=false -Dgl=disabled -Dlua=disabled "${AUDIO[@]}"

python3 scripts/stage-media-libs.py "$PREFIX/lib" "$BUNDLE/lib" "$BUNDLE/notices"
OUTPUT=${KADR_MEDIA_BUNDLE:-"$ROOT/target/media-runtime"}
mkdir -p "$OUTPUT"
cp -R "$BUNDLE/." "$OUTPUT/"
