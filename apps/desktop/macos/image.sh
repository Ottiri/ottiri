#!/usr/bin/env bash
# Puts Ottiri.app into a disk image, on a Mac: open it and drag the app to Applications.
#
#   apps/desktop/macos/image.sh FOLDER-OF-THE-APP TARGET-FOLDER
#
# OTTIRI_SIGN names the certificate, as for pack.sh. Without one the image is not signed.
set -euo pipefail
app=$1/Ottiri.app; target=$2
version=$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")
codesign --verify --strict "$app"
image=$target/Ottiri-$version.dmg; part=$(mktemp -d); trap 'rm -rf "$part"' EXIT
ditto "$app" "$part/Ottiri.app"; ln -s /Applications "$part/Applications"
hdiutil create -quiet -ov -volname Ottiri -fs HFS+ -format UDZO -srcfolder "$part" "$image"
[[ -z ${OTTIRI_SIGN:-} ]] || codesign --sign "$OTTIRI_SIGN" --timestamp "$image"
hdiutil verify -quiet "$image"
echo "$image"
