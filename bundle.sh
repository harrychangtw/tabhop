#!/bin/sh
# Builds target/Flit.app from a release build and signs it.
#
# Signs with the "Flit Local Dev" certificate when the login keychain has it, so the
# Accessibility grant survives rebuilds. Without it the signature is ad hoc and macOS asks
# for the grant again after every build.
set -eu
cd "$(dirname "$0")"
cargo build --release
app=target/Flit.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp bundle/Info.plist "$app/Contents/Info.plist"
cp target/release/flit "$app/Contents/MacOS/flit"
identity="Flit Local Dev"
if security find-identity -p codesigning | grep -q "\"$identity\""; then
    codesign --force --sign "$identity" "$app"
else
    echo "bundle.sh: no \"$identity\" certificate, signing ad hoc" >&2
    codesign --force --sign - "$app"
fi
echo "$app"
