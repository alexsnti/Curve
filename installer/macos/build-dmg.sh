#!/usr/bin/env bash
# Builds Curve.app (universal binary, Apple silicon + Intel), then dist/Curve-<version>.dmg.
# Run on a Mac: installer/macos/build-dmg.sh 0.1.0
#
# Signing (all optional, used by the release workflow):
#   APPLE_SIGNING_IDENTITY  "Developer ID Application: Name (TEAMID)": signs with the hardened runtime.
#                           Without it the app only gets an ad-hoc signature (it runs, Gatekeeper warns).
#   APPLE_API_KEY_PATH, APPLE_API_KEY_ID, APPLE_API_ISSUER
#                           App Store Connect API key: when all three are set (and the identity too),
#                           the .dmg is notarized by Apple and the ticket is stapled to it.
set -euo pipefail

VERSION="${1:-0.0.0}"
cd "$(dirname "$0")/../.."

TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)
rustup target add "${TARGETS[@]}"
for t in "${TARGETS[@]}"; do
  cargo build --release --locked -p curve-gui -p curve-cli --target "$t"
done

APP="dist/Curve.app"
rm -rf "$APP" dist/dmg-root
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" dist/dmg-root

# two binaries in the app: the GUI, and curve (RAW decoding in an isolated process)
for bin in curve-gui curve; do
  lipo -create -output "$APP/Contents/MacOS/$bin" \
    "target/aarch64-apple-darwin/release/$bin" \
    "target/x86_64-apple-darwin/release/$bin"
done
sed "s/__VERSION__/$VERSION/g" installer/macos/Info.plist > "$APP/Contents/Info.plist"
cp assets/icon/curve.icns "$APP/Contents/Resources/curve.icns"
# built-in paper data derived from spektrafilm (CC BY-SA 4.0): license and changes
mkdir -p "$APP/Contents/Resources/papers"
cp crates/curve-core/papers/SPEKTRAFILM_LICENSE.txt crates/curve-core/papers/CHANGELOG.txt "$APP/Contents/Resources/papers/"

IDENTITY="${APPLE_SIGNING_IDENTITY:-}"
if [ -n "$IDENTITY" ]; then
  # Developer ID signature, hardened runtime + secure timestamp (required for notarization).
  # Inner binaries first, then the bundle (no --deep: each piece is signed on purpose).
  for bin in curve curve-gui; do
    codesign --force --options runtime --timestamp --sign "$IDENTITY" "$APP/Contents/MacOS/$bin"
  done
  codesign --force --options runtime --timestamp --sign "$IDENTITY" "$APP"
  codesign --verify --strict --verbose=2 "$APP"
else
  # ad-hoc signature: required to run an arm64 binary (lipo invalidates the original signature)
  codesign --force --deep --sign - "$APP"
fi

cp -R "$APP" dist/dmg-root/
ln -s /Applications dist/dmg-root/Applications
hdiutil create -volname "Curve" -srcfolder dist/dmg-root -ov -format UDZO "dist/Curve-$VERSION.dmg"
rm -rf dist/dmg-root

DMG="dist/Curve-$VERSION.dmg"
if [ -n "$IDENTITY" ]; then
  codesign --force --timestamp --sign "$IDENTITY" "$DMG"
  if [ -n "${APPLE_API_KEY_PATH:-}" ] && [ -n "${APPLE_API_KEY_ID:-}" ] && [ -n "${APPLE_API_ISSUER:-}" ]; then
    xcrun notarytool submit "$DMG" \
      --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER" --wait
    xcrun stapler staple "$DMG"
    xcrun stapler validate "$DMG"
  else
    echo "Signed but NOT notarized: APPLE_API_* not set" >&2
  fi
fi
echo "$DMG"
