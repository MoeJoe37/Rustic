#!/usr/bin/env bash
set -euo pipefail

# Build a self-contained Linux AppImage for Rustic.
VERSION="${1:-0.1.0-alpha.1}"
ARCH="${2:-x86_64}"
BIN_PATH="${3:-target/release/rustic}"
OUT_DIR="${4:-dist}"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

APPDIR="$STAGE/Rustic.AppDir"
mkdir -p \
  "$APPDIR/usr/bin" \
  "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/icons/hicolor/256x256/apps" \
  "$APPDIR/usr/share/metainfo"

install -m755 "$BIN_PATH" "$APPDIR/usr/bin/rustic"
install -m644 assets/desktop/rustic.desktop "$APPDIR/rustic.desktop"
install -m644 assets/desktop/rustic.desktop "$APPDIR/usr/share/applications/rustic.desktop"
python3 tools/ico_to_png.py assets/icons/rustic.ico "$APPDIR/rustic.png"
install -m644 "$APPDIR/rustic.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/rustic.png"
ln -sf rustic.png "$APPDIR/.DirIcon"
install -m644 packaging/linux/org.rusticbrowser.Rustic.metainfo.xml \
  "$APPDIR/usr/share/metainfo/org.rusticbrowser.Rustic.metainfo.xml"

cat > "$APPDIR/AppRun" <<'EOF'
#!/usr/bin/env sh
set -eu
HERE="$(dirname "$(readlink -f "$0")")"
if [ "$#" -eq 0 ]; then
  exec "${HERE}/usr/bin/rustic" view
fi
case "$1" in
  info|dump-*|render|print|reftest|hit-test|view|drive|automate|--help|-h|--version|-V|--rustic-*)
    exec "${HERE}/usr/bin/rustic" "$@"
    ;;
  *)
    exec "${HERE}/usr/bin/rustic" view "$@"
    ;;
esac
EOF
chmod 755 "$APPDIR/AppRun"

APPIMAGETOOL="${APPIMAGETOOL:-$STAGE/appimagetool}"
if [ ! -x "$APPIMAGETOOL" ]; then
  case "$ARCH" in
    x86_64|aarch64)
      TOOL_URL="https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-${ARCH}.AppImage"
      ;;
    *)
      echo "Unsupported AppImage architecture: $ARCH" >&2
      exit 1
      ;;
  esac
  curl --proto '=https' --tlsv1.2 -sSfLo "$APPIMAGETOOL" "$TOOL_URL"
  chmod +x "$APPIMAGETOOL"
fi

mkdir -p "$OUT_DIR"
OUT_FILE="$OUT_DIR/rustic-${VERSION}-linux-${ARCH}.AppImage"
ARCH="$ARCH" APPIMAGE_EXTRACT_AND_RUN=1 "$APPIMAGETOOL" --no-appstream "$APPDIR" "$OUT_FILE"
chmod +x "$OUT_FILE"
