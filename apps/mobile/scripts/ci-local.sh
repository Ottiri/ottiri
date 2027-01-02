#!/usr/bin/env bash
# The checks of the phone app. There is no hosted CI: run this before pushing.
#
#   scripts/ci-local.sh                 # ffi, app (what every change needs)
#   scripts/ci-local.sh --android       # plus the Android debug build and its JNI symbol check
#   scripts/ci-local.sh --ios           # plus the iOS checks on the Mac (OTTIRI_MAC)
#   scripts/ci-local.sh --only app      # one part: ffi, app, android, ios
#
# The Rust core's tests run services/relay locally with workerd. Set OTTIRI_RELAY_DIR to
# override that directory. Host tests use the Daemon's libghostty-vt (see README.md).
#
# --ios copies the sources to ottiri-ci/ in the home directory of the Mac that OTTIRI_MAC names
# for ssh, runs the Secure Enclave vault's tests on the booted simulator OTTIRI_SIM_UDID and
# makes an unsigned simulator build. The Mac needs Xcode, Node, Rust with the iOS targets and
# CocoaPods; ottiri-ci/env.sh is sourced when it exists.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
parts=(ffi app)
only=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --android) parts+=(android) ;;
    --ios) parts+=(ios) ;;
    --only) only=$2; shift ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
  shift
done
[[ -n $only ]] && parts=("$only")

step() { printf '\n== %s\n' "$*"; }
failed=()
run() { # run <name> <command...>: record a failure and go on, so one run shows everything
  local name=$1; shift
  step "$name"
  if ! "$@"; then failed+=("$name"); fi
}

ffi() {
  # Some tests (tests/computers) run the Relay on local workerd: build it first.
  local relay=${OTTIRI_RELAY_DIR:-$root/../../services/relay}
  [[ -f $relay/package.json ]] || { echo "no Relay at $relay: set OTTIRI_RELAY_DIR"; return 1; }
  relay=$(cd "$relay" && pwd) || return 1
  (cd "$relay" && npm ci --no-audit --no-fund >/dev/null && WRANGLER_SEND_METRICS=false npm run build >/dev/null) || return 1
  cd "$root/crates/ffi"
  cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings \
    && OTTIRI_RELAY_DIR="$relay" cargo test --locked
}

app() {
  cd "$root/app"
  npm ci --no-audit --no-fund >/dev/null && npm run typecheck && npm test \
    && node scripts/build-terminal-html.mjs --check
}

android() {
  cd "$root/app"
  npm ci --no-audit --no-fund >/dev/null && npm run ffi:android || return 1
  # The generated bindings are committed: the build must not change them (C++ excepted, which
  # ubrn reformats with whatever clang-format is installed).
  local changed
  changed=$(git status --porcelain -- modules/ottiri-ffi ':!modules/ottiri-ffi/cpp')
  [[ -z $changed ]] || { echo "generated bindings differ from the committed ones:"; echo "$changed"; return 1; }
  npx expo prebuild -p android --clean --no-install >/dev/null || return 1
  (cd android && ./gradlew -q :app:assembleDebug -PreactNativeArchitectures=arm64-v8a,x86_64) || return 1
  local nm d syms
  nm=$(ls "$ANDROID_HOME"/ndk/*/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-nm | tail -1)
  d=$(mktemp -d)
  unzip -q android/app/build/outputs/apk/debug/app-debug.apk 'lib/*/libottiri-ffi.so' -d "$d"
  for abi in arm64-v8a x86_64; do
    syms=$("$nm" -D --defined-only "$d/lib/$abi/libottiri-ffi.so")
    for f in Java_com_ottiri_app_vault_VaultBridge_install \
             Java_com_ottiri_app_vault_VaultBridge_installSeal \
             Java_com_ottiri_app_push_PushBridge_open \
             Java_com_ottiri_app_push_PushBridge_current \
             Java_com_ottiri_app_push_PushBridge_postIfCurrent; do
      grep -q "$f\$" <<<"$syms" || { echo "missing $f ($abi)"; rm -rf "$d"; return 1; }
    done
    # android/sdallocx.cpp: never React Native's variable of that name.
    if "$nm" -D "$d/lib/$abi/libottiri-ffi.so" | grep -q ' sdallocx$'; then
      echo "sdallocx is not our own ($abi)"; rm -rf "$d"; return 1
    fi
  done
  rm -rf "$d"
  echo "APK: $root/app/android/app/build/outputs/apk/debug/app-debug.apk"
}

ios() {
  : "${OTTIRI_MAC:?the ssh name of a Mac with Xcode}" "${OTTIRI_SIM_UDID:?the UDID of a booted simulator there}"
  # Keep the paths that crates/ffi/Cargo.toml uses.
  ssh "$OTTIRI_MAC" 'mkdir -p ~/ottiri-ci' || return 1
  (cd "$root/../.." && rsync -azR --delete --exclude node_modules --exclude target --exclude build \
    --exclude /apps/mobile/app/ios --exclude /apps/mobile/app/android \
    Cargo.toml Cargo.lock crates apps "$OTTIRI_MAC:ottiri-ci/") || return 1
  # shellcheck disable=SC2016
  ssh "$OTTIRI_MAC" "udid=$OTTIRI_SIM_UDID; "'set -e; if [ -f ~/ottiri-ci/env.sh ]; then . ~/ottiri-ci/env.sh; fi
    cd ~/ottiri-ci/apps/mobile/crates/ffi
    CARGO_TARGET_AARCH64_APPLE_IOS_SIM_RUNNER="xcrun simctl spawn $udid" \
      cargo test --locked --lib --target aarch64-apple-ios-sim
    cd ~/ottiri-ci/apps/mobile/app
    npm ci --no-audit --no-fund >/dev/null
    npm run ffi:ios >/dev/null
    npx expo prebuild -p ios --clean --no-install >/dev/null
    (cd ios && pod install >/dev/null)
    cd ios && ws=$(ls -d *.xcworkspace | head -1)
    xcodebuild -workspace "$ws" -scheme "${ws%.xcworkspace}" -configuration Debug \
      -sdk iphonesimulator -destination "generic/platform=iOS Simulator" \
      -derivedDataPath ~/ottiri-ci/derived -jobs 4 ARCHS=arm64 CODE_SIGNING_ALLOWED=NO build | tail -n 5'
}

for p in "${parts[@]}"; do
  case "$p" in
    ffi) run ffi ffi ;;
    app) run app app ;;
    android) run android android ;;
    ios) run ios ios ;;
    *) echo "unknown part $p" >&2; exit 2 ;;
  esac
done

echo
if [[ ${#failed[@]} -gt 0 ]]; then
  echo "FAILED: ${failed[*]}"
  exit 1
fi
echo "ok: ${parts[*]}"
