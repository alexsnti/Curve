#!/usr/bin/env bash
# Fabrique Curve.app (binaire universel Apple silicon + Intel) puis dist/Curve-<version>.dmg.
# À lancer sur un Mac : installer/macos/build-dmg.sh 0.1.0
set -euo pipefail

VERSION="${1:-0.0.0}"
cd "$(dirname "$0")/../.."

TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)
rustup target add "${TARGETS[@]}"
for t in "${TARGETS[@]}"; do
  cargo build --release -p curve-gui -p curve-cli --target "$t"
done

APP="dist/Curve.app"
rm -rf "$APP" dist/dmg-root
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" dist/dmg-root

# deux binaires dans l'app : l'interface, et curve (décodage RAW dans un processus isolé)
for bin in curve-gui curve; do
  lipo -create -output "$APP/Contents/MacOS/$bin" \
    "target/aarch64-apple-darwin/release/$bin" \
    "target/x86_64-apple-darwin/release/$bin"
done
sed "s/__VERSION__/$VERSION/g" installer/macos/Info.plist > "$APP/Contents/Info.plist"

# signature ad hoc : obligatoire pour lancer un binaire arm64 (lipo invalide la signature d'origine)
codesign --force --deep --sign - "$APP"

cp -R "$APP" dist/dmg-root/
ln -s /Applications dist/dmg-root/Applications
hdiutil create -volname "Curve" -srcfolder dist/dmg-root -ov -format UDZO "dist/Curve-$VERSION.dmg"
rm -rf dist/dmg-root
echo "dist/Curve-$VERSION.dmg"
