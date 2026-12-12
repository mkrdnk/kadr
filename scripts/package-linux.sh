#!/usr/bin/env bash
set -euo pipefail
[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] || {
  echo "Expected a native Linux x86_64 build host" >&2; exit 1;
}
FORMAT=${1:-}
case "$FORMAT" in
  rpm|deb|bin) shift ;;
  *) echo "Usage: $0 {rpm|deb|bin} [--binary path/to/kadr-app]" >&2; exit 2 ;;
esac
# shellcheck source=scripts/package-common.sh
source "$(dirname -- "$0")/package-common.sh"

APP_ID=dev.kadr.Kadr
NAME="kadr-$VERSION-linux-x86_64"
PAYLOAD="$STAGE/$NAME"
PREFIX="$PAYLOAD/usr"
LICENSE_DIR="$PREFIX/share/licenses/kadr"
if [[ "$FORMAT" == bin ]]; then
  PREFIX="$PAYLOAD"
  LICENSE_DIR="$PREFIX/share/licenses/kadr"
elif [[ "$FORMAT" == deb ]]; then
  LICENSE_DIR="$PREFIX/share/doc/kadr"
fi

install -Dm755 "$BINARY" "$PREFIX/bin/kadr"
install -Dm644 "packaging/$APP_ID.desktop" "$PREFIX/share/applications/$APP_ID.desktop"
install -Dm644 "packaging/$APP_ID.svg" "$PREFIX/share/icons/hicolor/scalable/apps/$APP_ID.svg"
install -Dm644 "packaging/$APP_ID.metainfo.xml" "$PREFIX/share/metainfo/$APP_ID.metainfo.xml"
install -Dm644 LICENSE "$LICENSE_DIR/LICENSE"
cp -R "$LICENSES/." "$LICENSE_DIR/"
bundle_media "$PREFIX/lib/kadr" "$LICENSE_DIR"

# Debian and RPM sort a tilde before the corresponding final release.
PACKAGE_VERSION=${VERSION/-/\~}
case "$FORMAT" in
  bin)
    ARTIFACT="$NAME-unsigned.tar.gz"
    install -m644 packaging/bin/README.md "$PAYLOAD/README.md"
    tar -C "$STAGE" --owner=0 --group=0 -czf "$STAGE/$ARTIFACT" "$NAME"
    ;;
  deb)
    ARTIFACT="$NAME-unsigned.deb"
    install -m644 packaging/debian/copyright "$LICENSE_DIR/copyright"
    mkdir -p "$PAYLOAD/DEBIAN" "$STAGE/debian"
    cp packaging/debian/control "$STAGE/debian/control"
    cat > "$STAGE/debian/changelog" <<EOF
kadr ($PACKAGE_VERSION-1) unstable; urgency=medium

  * Build the Kadr $VERSION candidate.

 -- Kadr contributors <mkrdnk@users.noreply.github.com>  $(date -R)
EOF
    (
      cd "$STAGE"
      dpkg-shlibdeps -O -e"$PAYLOAD/usr/bin/kadr" > debian/substvars
      dpkg-gencontrol -pkadr -P"$PAYLOAD"
    )
    dpkg-deb --root-owner-group --build "$PAYLOAD" "$STAGE/$ARTIFACT"
    dpkg-deb --field "$STAGE/$ARTIFACT" Depends > "$STAGE/package-dependencies"
    ;;
  rpm)
    ARTIFACT="$NAME-unsigned.rpm"
    rpmbuild -bb --target x86_64 \
      --define "_topdir $STAGE/rpmbuild" \
      --define "_rpmdir $STAGE/rpms" \
      --define "_tmppath $STAGE" \
      --define "kadr_version $PACKAGE_VERSION" \
      --define "kadr_payload $PAYLOAD" packaging/rpm/kadr.spec
    mv "$STAGE/rpms/x86_64/kadr-$PACKAGE_VERSION-1.x86_64.rpm" "$STAGE/$ARTIFACT"
    rpm -qp --requires "$STAGE/$ARTIFACT" > "$STAGE/package-dependencies"
    ;;
esac

{
  notice_requirements
  echo "Unsigned Linux x86_64; host Vulkan driver and graphical session required."
  echo "Input ELF SHA-256:"
  sha256sum < "$BINARY"
  echo "ELF shared libraries:"
  readelf --dynamic "$BINARY" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p'
  echo "Required GLIBC symbols:"
  readelf --version-info "$BINARY" | grep -oE 'GLIBC_[0-9.]+' | sort -Vu
  echo "Runtime-loaded graphics and input libraries: fontconfig, X11/XCB, XKB, Wayland and Vulkan."
  if [[ -f "$STAGE/package-dependencies" ]]; then
    echo "Package dependencies:"
    cat "$STAGE/package-dependencies"
  fi
  echo "Rust notice inventory SHA-256 (not a legal audit/SBOM):"
  sha256sum < "$LICENSES/third-party/manifest.json"
} > "$STAGE/$ARTIFACT.requirements.txt"
(cd "$STAGE"; sha256sum "$ARTIFACT" > "$ARTIFACT.sha256")
mv "$STAGE/$ARTIFACT" "$STAGE/$ARTIFACT.sha256" "$STAGE/$ARTIFACT.requirements.txt" "$OUT/"
echo "$OUT/$ARTIFACT"
