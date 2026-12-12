#!/usr/bin/env bash
# Validate artifacts from make packages without installing anything on the host.
set -euo pipefail
ROOT=$(cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
VERSION=$(python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml","rb"))["workspace"]["package"]["version"])')
NAME="kadr-$VERSION-linux-x86_64"
DIST="$ROOT/target/dist"
for extension in deb rpm tar.gz AppImage; do
  artifact="$NAME-unsigned.$extension"
  (cd "$DIST"; sha256sum -c "$artifact.sha256")
  test -s "$DIST/$artifact.requirements.txt"
done

STAGE=$(mktemp -d "$ROOT/target/packaging/check.XXXXXXXX")
trap 'rm -rf -- "$STAGE"' EXIT
tar -xf "$DIST/$NAME-unsigned.tar.gz" -C "$STAGE"
test -x "$STAGE/$NAME/bin/kadr"
test -s "$STAGE/$NAME/lib/kadr/libmpv.so.2"
test -s "$STAGE/$NAME/share/licenses/kadr/third-party/media/SOURCES.tsv"
for file in README.md share/licenses/kadr/{LICENSE,third-party/manifest.json}; do
  test -s "$STAGE/$NAME/$file"
done
for file in applications/dev.kadr.Kadr.desktop metainfo/dev.kadr.Kadr.metainfo.xml icons/hicolor/scalable/apps/dev.kadr.Kadr.svg; do
  cmp "packaging/${file##*/}" "$STAGE/$NAME/share/$file"
done
cmp "${CARGO_TARGET_DIR:-target}/release/kadr-app" "$STAGE/$NAME/bin/kadr"

PACKAGE_VERSION="${VERSION/-/\~}-1"
STABLE_VERSION="${VERSION%%-*}-1"
DEB_VERSION_ORDER=eq
RPM_VERSION_ORDER=0
if [[ "$PACKAGE_VERSION" != "$STABLE_VERSION" ]]; then
  DEB_VERSION_ORDER=lt
  RPM_VERSION_ORDER=-1
fi
export PACKAGE_VERSION STABLE_VERSION DEB_VERSION_ORDER RPM_VERSION_ORDER

docker run --rm -i -e PACKAGE_VERSION -e STABLE_VERSION -e DEB_VERSION_ORDER \
  -v "$DIST/$NAME-unsigned.deb:/candidate.deb:ro" ubuntu:22.04 bash -se <<'UBUNTU'
set -o pipefail
test "$(dpkg-deb --field /candidate.deb Package)" = kadr
test "$(dpkg-deb --field /candidate.deb Architecture)" = amd64
version=$(dpkg-deb --field /candidate.deb Version)
test "$version" = "$PACKAGE_VERSION"
dpkg --compare-versions "$version" "$DEB_VERSION_ORDER" "$STABLE_VERSION"
deps=$(dpkg-deb --field /candidate.deb Depends)
echo "$deps"
grep -Fq 'libc6 (>= ' <<< "$deps"
for library in libfontconfig1 libx11-6 libx11-xcb1 libxcb1 libxkbcommon0 libxkbcommon-x11-0 libwayland-client0 libwayland-cursor0 libwayland-egl1 libvulkan1; do
  grep -qw "$library" <<< "$deps"
done
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
# The Ubuntu base image excludes most documentation through dpkg path filters.
apt-get install -y --no-install-recommends \
  -o 'Dpkg::Options::=--path-include=/usr/share/doc/kadr' \
  -o 'Dpkg::Options::=--path-include=/usr/share/doc/kadr/*' \
  /candidate.deb
test "$(dpkg-query -W -f='${Version}' kadr)" = "$version"
test -x /usr/bin/kadr
test -s /usr/lib/kadr/libmpv.so.2
! ldd /usr/lib/kadr/libmpv.so.2 | grep -F 'not found'
paths=(
  /usr/share/applications/dev.kadr.Kadr.desktop
  /usr/share/icons/hicolor/scalable/apps/dev.kadr.Kadr.svg
  /usr/share/metainfo/dev.kadr.Kadr.metainfo.xml
  /usr/share/doc/kadr/LICENSE
  /usr/share/doc/kadr/copyright
  /usr/share/doc/kadr/third-party/manifest.json
)
for file in "${paths[@]}"; do test -s "$file"; done
resolved=$(ldd /usr/bin/kadr)
if grep -F 'not found' <<< "$resolved"; then exit 1; fi
apt-get purge -y kadr
for file in /usr/bin/kadr /usr/lib/kadr/libmpv.so.2 "${paths[@]}"; do test ! -e "$file"; done
UBUNTU

docker run --rm -i -e PACKAGE_VERSION -e STABLE_VERSION -e RPM_VERSION_ORDER \
  -v "$DIST/$NAME-unsigned.rpm:/candidate.rpm:ro" fedora:44 bash -se <<'FEDORA'
set -o pipefail
test "$(rpm -qp --qf '%{NAME} %{ARCH}' /candidate.rpm)" = 'kadr x86_64'
version=$(rpm -qp --qf '%{VERSION}-%{RELEASE}' /candidate.rpm)
test "$version" = "$PACKAGE_VERSION"
test "$(rpm --eval "%{lua:print(rpm.vercmp('$version', '$STABLE_VERSION'))}")" = "$RPM_VERSION_ORDER"
deps=$(rpm -qp --requires /candidate.rpm)
echo "$deps"
grep -Fq 'libc.so.6(GLIBC_' <<< "$deps"
for library in libfontconfig.so.1 libX11.so.6 libX11-xcb.so.1 libxcb.so.1 libxkbcommon.so.0 libxkbcommon-x11.so.0 libwayland-client.so.0 libwayland-cursor.so.0 libwayland-egl.so.1 libvulkan.so.1; do
  grep -Fxq "$library()(64bit)" <<< "$deps"
done
dnf -y install /candidate.rpm
test "$(rpm -q --qf '%{VERSION}-%{RELEASE}' kadr)" = "$version"
test -x /usr/bin/kadr
test -s /usr/lib/kadr/libmpv.so.2
! ldd /usr/lib/kadr/libmpv.so.2 | grep -F 'not found'
paths=(
  /usr/share/applications/dev.kadr.Kadr.desktop
  /usr/share/icons/hicolor/scalable/apps/dev.kadr.Kadr.svg
  /usr/share/metainfo/dev.kadr.Kadr.metainfo.xml
  /usr/share/licenses/kadr/LICENSE
  /usr/share/licenses/kadr/third-party/manifest.json
)
for file in "${paths[@]}"; do test -s "$file"; done
resolved=$(ldd /usr/bin/kadr)
if grep -F 'not found' <<< "$resolved"; then exit 1; fi
dnf -y remove kadr
for file in /usr/bin/kadr /usr/lib/kadr/libmpv.so.2 "${paths[@]}"; do test ! -e "$file"; done
FEDORA
