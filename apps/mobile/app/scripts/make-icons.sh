#!/usr/bin/env bash
# Draws the app's icons and splash from assets/art/otti.svg (the otter of the native app) with a
# headless Chromium. Run it only when the artwork changes; the PNGs are committed.
# Usage: CHROMIUM=/path/to/chrome-headless-shell scripts/make-icons.sh
set -euo pipefail
cd "$(dirname "$0")/.."
: "${CHROMIUM:?set CHROMIUM to a chrome-headless-shell}"
work="$(mktemp -d)"; trap 'rm -rf "$work"' EXIT
# The otter without its background: everything inside the first <g>.
otter="$(sed -E 's/.*<rect [^>]*\/>(<g .*)<\/svg>.*/\1/' assets/art/otti.svg)"
svg() { printf '<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 256 256" stroke-linejoin="round" stroke-linecap="round">%s</svg>' "$1"; }
shot() { # <name> <svg body>
  printf '<!doctype html><style>html,body{margin:0;background:transparent}svg{display:block}</style>%s' "$(svg "$2")" > "$work/$1.html"
  "$CHROMIUM" --no-sandbox --hide-scrollbars --force-device-scale-factor=1 --window-size=1024,1024 \
    --default-background-color=00000000 --screenshot="$work/$1.png" "file://$work/$1.html" >/dev/null 2>&1
}
shot icon "<rect width='256' height='256' fill='#8de6ca'/>$otter"
# Android draws the inner 66 of 108 units at least: the otter stays inside that circle.
shot android-icon-foreground "<g transform='translate(128 128) scale(.62) translate(-128 -130)'>$otter</g>"
# One colour: the head with the face cut out.
shot android-icon-monochrome "<defs><mask id='m'><rect width='256' height='256' fill='white'/><g transform='translate(128 130) scale(1.02)' fill='black'>
<circle cx='-46' cy='-4' r='11'/><circle cx='46' cy='-4' r='11'/><path d='M-16 14Q-16 7 0 7T16 14Q16 24 0 27Q-16 24 -16 14'/>
<path d='M0 27v5q-11 13 -22 1M0 32q11 13 22 1M77 26l24 -4M78 36l22 5M-77 26l-24 -4M-78 36l-22 5' fill='none' stroke='black' stroke-width='6'/></g></mask></defs>
<g transform='translate(128 128) scale(.62) translate(-128 -130)'><g mask='url(#m)' fill='white'><g transform='translate(128 130) scale(1.02)'>
<circle cx='-72' cy='-44' r='22'/><circle cx='72' cy='-44' r='22'/><path d='M-108 10C-108 -42 -61 -79 0 -79S108 -42 108 10C108 57 60 79 0 79S-108 57 -108 10'/></g></g></g>"
shot splash-icon "<circle cx='128' cy='128' r='128' fill='#8de6ca'/><g transform='translate(128 128) scale(.8) translate(-128 -130)'>$otter</g>"
WORK="$work" node -e '
const { PNG } = require("pngjs"); const fs = require("fs"); const w = process.env.WORK;
for (const n of ["icon", "android-icon-foreground", "android-icon-monochrome", "splash-icon"]) {
  const png = PNG.sync.read(fs.readFileSync(`${w}/${n}.png`));
  if (png.width !== 1024 || png.height !== 1024) throw new Error(`${n}: ${png.width}x${png.height}`);
  // The App Store refuses an icon with an alpha channel.
  fs.writeFileSync(`assets/images/${n}.png`, PNG.sync.write(png, n === "icon" ? { colorType: 2 } : {}));
}'
rm -f assets/images/android-icon-background.png
