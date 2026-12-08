#!/usr/bin/env bash
set -euo pipefail

# Assemble, sign (Hardened Runtime), notarize, and staple Rustic.app on macOS.
BIN_PATH="${1:-target/release/rustic}"
OUT_DIR="${2:-dist}"
SIGN_IDENTITY="${MACOS_SIGN_IDENTITY:-}"
NOTARY_PROFILE="${MACOS_NOTARY_PROFILE:-}"

APP_DIR="$OUT_DIR/Rustic.app"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

install -m755 "$BIN_PATH" "$APP_DIR/Contents/MacOS/rustic-bin"
cat > "$APP_DIR/Contents/MacOS/rustic" <<'EOF'
#!/usr/bin/env sh
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
if [ "$#" -eq 0 ]; then
  exec "${HERE}/rustic-bin" view
fi
case "$1" in
  -psn_*)
    shift
    exec "${HERE}/rustic-bin" view "$@"
    ;;
  info|dump-*|render|print|reftest|hit-test|view|drive|automate|--help|-h|--version|-V|--rustic-*)
    exec "${HERE}/rustic-bin" "$@"
    ;;
  *)
    exec "${HERE}/rustic-bin" view "$@"
    ;;
esac
EOF
chmod 755 "$APP_DIR/Contents/MacOS/rustic"
install -m644 packaging/macos/Info.plist "$APP_DIR/Contents/Info.plist"
install -m644 assets/icons/rustic.ico "$APP_DIR/Contents/Resources/rustic.ico"

if command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
  ICON_STAGE="$(mktemp -d)"
  python3 tools/ico_to_png.py assets/icons/rustic.ico "$ICON_STAGE/base.png"
  ICONSET="$ICON_STAGE/Rustic.iconset"
  mkdir -p "$ICONSET"
  for sz in 16 32 128 256; do
    sips -z "$sz" "$sz" "$ICON_STAGE/base.png" --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
    sz2=$((sz * 2))
    sips -z "$sz2" "$sz2" "$ICON_STAGE/base.png" --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
  done
  iconutil -c icns "$ICONSET" -o "$APP_DIR/Contents/Resources/Rustic.icns"
  rm -rf "$ICON_STAGE"
fi

if [[ -n "$SIGN_IDENTITY" ]]; then
  codesign --force --options runtime --timestamp \
    --entitlements packaging/macos/entitlements.plist \
    --sign "$SIGN_IDENTITY" "$APP_DIR"
  codesign --verify --deep --strict "$APP_DIR"
fi

if [[ -n "$NOTARY_PROFILE" ]]; then
  ZIP_PATH="$OUT_DIR/Rustic-macos.zip"
  ditto -c -k --keepParent "$APP_DIR" "$ZIP_PATH"
  xcrun notarytool submit "$ZIP_PATH" --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple "$APP_DIR"
  xcrun stapler validate "$APP_DIR"
fi
