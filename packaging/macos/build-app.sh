#!/bin/sh
# Builds "Developer Cloud.app" (menu bar app, no Dock icon) and the headless CLI next to it.
# usage: packaging/macos/build-app.sh [--universal] [--sign <codesign identity or certificate SHA-1>] [--out dist]
# --universal builds arm64 + x86_64 and joins them with lipo (the release does this). --sign signs with the hardened runtime (the release then notarizes).
# Without --sign the bundle is ad-hoc signed: fine for your own machine, but macOS asks for network-volume access again after every rebuild.
set -eu
SIGN=-; OUT=dist; UNIVERSAL=0
while [ $# -gt 0 ]; do case "$1" in --sign) SIGN=$2; shift 2;; --universal) UNIVERSAL=1; shift;; --out) OUT=$2; shift 2;; *) echo "unknown $1" >&2; exit 2;; esac; done
cd "$(dirname "$0")/../.."
if [ "$UNIVERSAL" = 1 ]; then
  BIN=target/universal; mkdir -p "$BIN"
  for T in aarch64-apple-darwin x86_64-apple-darwin; do cargo build --release --locked --target $T -p devcloud-app -p devcloud; done
  for B in devcloud-app devcloud; do lipo -create target/aarch64-apple-darwin/release/$B target/x86_64-apple-darwin/release/$B -output "$BIN/$B"; done
else
  cargo build --release --locked -p devcloud-app -p devcloud; BIN=target/release
fi
APP="$OUT/Developer Cloud.app"; rm -rf "$APP"; mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN/devcloud-app" "$APP/Contents/MacOS/devcloud-app"
cp LICENSE packaging/notices/* "$APP/Contents/Resources/" # MIT licence + font licence texts and notices
VERSION=$(cargo pkgid -p devcloud-app | sed 's/.*[#@]//')
cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>dev.devcloud.app</string>
  <key>CFBundleName</key><string>Developer Cloud</string>
  <key>CFBundleDisplayName</key><string>Developer Cloud</string>
  <key>CFBundleExecutable</key><string>devcloud-app</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSUIElement</key><true/>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSLocalNetworkUsageDescription</key><string>Developer Cloud connects to your network share to archive idle project folders, and to its own local mount to bring them back when you open them.</string>
</dict></plist>
EOF
ICONS=$(mktemp -d)/AppIcon.iconset; mkdir -p "$ICONS"
for s in 16 32 128 256 512; do
  "$BIN/devcloud-app" --write-icon $s "$ICONS/icon_${s}x${s}.png"
  "$BIN/devcloud-app" --write-icon $((s*2)) "$ICONS/icon_${s}x${s}@2x.png"
done
iconutil -c icns "$ICONS" -o "$APP/Contents/Resources/AppIcon.icns"
xattr -cr "$APP" # no resource forks / AppleDouble before signing
if [ "$SIGN" = "-" ]; then codesign --force --deep --sign - "$APP"; else codesign --force --options runtime --timestamp --sign "$SIGN" "$APP"; fi
codesign --verify --strict "$APP" && echo "built $APP"
cp "$BIN/devcloud" "$OUT/devcloud"; xattr -cr "$OUT/devcloud"
[ "$SIGN" = "-" ] || codesign --force --options runtime --timestamp --sign "$SIGN" "$OUT/devcloud"
