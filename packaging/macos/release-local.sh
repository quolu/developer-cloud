#!/bin/sh
# Build, Developer ID sign, notarize, staple, Gatekeeper-verify, and zip the universal macOS release locally on a maintainer Mac.
# No signing private key or notary credential is exported to GitHub.
# usage: SIGN_IDENTITY=<sha1-or-identity> [NOTARY_PROFILE=devcloud-notary] sh packaging/macos/release-local.sh
set -eu
cd "$(dirname "$0")/../.."
SIGN_IDENTITY="${SIGN_IDENTITY:?set SIGN_IDENTITY to your Developer ID Application certificate SHA-1 or name}"
NOTARY_PROFILE="${NOTARY_PROFILE:-devcloud-notary}"
security find-identity -v -p codesigning | grep -q "$SIGN_IDENTITY" || { echo "signing identity not found in keychain" >&2; exit 1; }
xcrun notarytool history --keychain-profile "$NOTARY_PROFILE" >/dev/null || { echo "notarytool profile $NOTARY_PROFILE not found" >&2; exit 1; }
sh packaging/macos/build-app.sh --universal --sign "$SIGN_IDENTITY"
sh packaging/macos/zip.sh dist/notarize.zip
xcrun notarytool submit dist/notarize.zip --keychain-profile "$NOTARY_PROFILE" --wait | tee dist/notary.log
grep -q "status: Accepted" dist/notary.log || { echo "notarization was not accepted" >&2; exit 1; }
rm -f dist/notarize.zip dist/notary.log
xcrun stapler staple "dist/Developer Cloud.app"
xcrun stapler validate "dist/Developer Cloud.app"
spctl -a -vv -t exec "dist/Developer Cloud.app"
lipo -archs "dist/Developer Cloud.app/Contents/MacOS/devcloud-app"
lipo -archs dist/devcloud
ZIP="dist/DeveloperCloud-$(cargo pkgid -p devcloud-app | sed 's/.*[#@]//')-macos-universal.zip"
sh packaging/macos/zip.sh "$ZIP"
shasum -a 256 "$ZIP"
