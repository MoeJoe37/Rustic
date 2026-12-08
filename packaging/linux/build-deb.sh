#!/usr/bin/env bash
set -euo pipefail

# Build a Debian (.deb) package for Rustic including desktop entry and icon.
VERSION="${1:-0.1.0}"
ARCH="${2:-amd64}"
BIN_PATH="${3:-target/release/rustic}"
OUT_DIR="${4:-dist}"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

mkdir -p "$STAGE/DEBIAN" \
  "$STAGE/usr/bin" \
  "$STAGE/usr/share/applications" \
  "$STAGE/usr/share/icons/hicolor/256x256/apps" \
  "$STAGE/usr/share/metainfo"

cat > "$STAGE/DEBIAN/control" <<EOF
Package: rustic-browser
Version: ${VERSION}
Section: web
Priority: optional
Architecture: ${ARCH}
Maintainer: Rustic Contributors <maintainers@rusticbrowser.org>
Description: Original, safe-Rust web browser
 Rustic is a standalone web browser written from scratch in safe Rust.
EOF

install -m755 "$BIN_PATH" "$STAGE/usr/bin/rustic"
install -m644 assets/desktop/rustic.desktop "$STAGE/usr/share/applications/rustic.desktop"
install -m644 assets/icons/rustic.ico "$STAGE/usr/share/icons/hicolor/256x256/apps/rustic.ico"
python3 tools/ico_to_png.py assets/icons/rustic.ico "$STAGE/usr/share/icons/hicolor/256x256/apps/rustic.png"
install -m644 packaging/linux/org.rusticbrowser.Rustic.metainfo.xml \
  "$STAGE/usr/share/metainfo/org.rusticbrowser.Rustic.metainfo.xml"

mkdir -p "$OUT_DIR"
dpkg-deb --build --root-owner-group "$STAGE" "$OUT_DIR/rustic-browser_${VERSION}_${ARCH}.deb"
