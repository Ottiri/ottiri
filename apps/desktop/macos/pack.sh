#!/usr/bin/env bash
# Puts the two programs into Ottiri.app, on a Mac.
#
#   apps/desktop/macos/pack.sh FOLDER-OF-THE-PROGRAMS TARGET-FOLDER
#
# OTTIRI_SIGN names the certificate. Without one the app is signed for this computer only.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); from=$1; app=$2/Ottiri.app
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$here/../app/Cargo.toml" | head -1)
rm -rf "$app"; mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$from/ottiri" "$from/ottirid" "$app/Contents/MacOS/"
cp "$here/ottiri.icns" "$app/Contents/Resources/"
sed "s/@VERSION@/$version/" "$here/Info.plist" >"$app/Contents/Info.plist"
plutil -lint -s "$app/Contents/Info.plist"
# macOS asks the user for what a program in a terminal wants, but only if the app may ask for it.
sign=(--force --sign "${OTTIRI_SIGN:--}" --entitlements "$here/ottiri.entitlements")
[[ -z ${OTTIRI_SIGN:-} ]] || sign+=(--options runtime --timestamp)
codesign "${sign[@]}" --identifier com.ottiri.desktop.host "$app/Contents/MacOS/ottirid"
codesign "${sign[@]}" "$app"
codesign --verify --strict "$app"
echo "$app $version"
