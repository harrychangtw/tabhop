#!/bin/sh
# Builds target/Tabhop.app from a release build and signs it.
#
# TABHOP_SIGN_ID names a code-signing certificate in the login keychain. With one, macOS keeps
# the app's permissions across rebuilds. Without it the signature is ad hoc and macOS asks for
# them again after every build.
set -eu
cd "$(dirname "$0")"
cargo build --release --locked
app=target/Tabhop.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp bundle/Info.plist "$app/Contents/Info.plist"
cp bundle/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
cp target/release/tabhop "$app/Contents/MacOS/tabhop"
if [ -z "${TABHOP_SIGN_ID:-}" ]; then
    echo "bundle.sh: TABHOP_SIGN_ID is not set, signing ad hoc" >&2
fi
codesign --force --sign "${TABHOP_SIGN_ID:--}" "$app"
echo "$app"
