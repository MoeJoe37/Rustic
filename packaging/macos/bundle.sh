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

install -m755 "$BIN_PATH" "$APP_DIR/Contents/MacOS/rustic"
install -m644 packaging/macos/Info.plist "$APP_DIR/Contents/Info.plist"
install -m644 assets/icons/rustic.svg "$APP_DIR/Contents/Resources/rustic.svg"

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
