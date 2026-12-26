#!/usr/bin/env bash
# Builds the release-signed Android App Bundle for Google Play and, from the same Gradle build,
# a release-signed universal APK for devices; checks both and writes a receipt. It uploads
# nothing.
#
#   scripts/android-release.sh [--version-code N] [--out DIR] [--test-relay ws://127.0.0.1:PORT]
#   scripts/android-release.sh --verify-only --version-code N [--out DIR] [--test-relay …]
#
# - The versionCode must be higher than every earlier upload. It defaults to the UTC time as
#   yyMMddHHm: the iOS build number (yyMMddHHmm) without its last digit, because Play allows at
#   most 2100000000. Two builds within the same ten minutes need --version-code.
# - It reads ~/.config/ottiri/ottiri-signing.properties (storeFile, storePassword,
#   keyAlias, keyPassword; the keystore beside it) and ~/.config/ottiri/google-services.json.
#   OTTIRI_ANDROID_SIGNING_PROPERTIES and OTTIRI_GOOGLE_SERVICES_JSON name other paths. They stay
#   outside the repository and are never printed. The owner makes them; this script never does.
#   Without google-services.json only an app that offers no notifications is built
#   (PUSH_OFFERED in src/gateway/config.ts).
# - scripts/release-checks.js refuses a placeholder gateway key and every test override.
# - --test-relay builds a TEST build whose app treats that local Relay as the hosted one
#   (EXPO_PUBLIC_HOSTED_RELAY_URL) for end-to-end runs, and allows a local gateway
#   (EXPO_PUBLIC_GATEWAY_URL, EXPO_PUBLIC_GATEWAY_KEYS). It is marked NOT FOR PLAY and gets
#   no bundle.
# - --verify-only builds nothing: it checks the artifacts already in the output directory again
#   and rewrites the receipt (commit and time are then those of the check).
# - The artifacts must carry the certificate of that keystore. OTTIRI_UPLOAD_CERT_SHA256 pins it
#   (AA:BB:…), once the owner has registered it with Play.
#
# Needs: JAVA_HOME (JDK 17 or 21), ANDROID_HOME (build-tools 35 or later, NDK 27.1.12297006),
# Rust with the Android targets and cargo-ndk (README, Toolchain). Output: build/android-release/
# <versionCode>/ unless --out names another directory.
set -euo pipefail
umask 0022

package=com.ottiri.app
abis=(arm64-v8a x86_64)
# The Rust core's JNI entry points (the same list as scripts/ci-local.sh).
jni=(Java_com_ottiri_app_vault_VaultBridge_install
     Java_com_ottiri_app_vault_VaultBridge_installSeal
     Java_com_ottiri_app_push_PushBridge_open
     Java_com_ottiri_app_push_PushBridge_current
     Java_com_ottiri_app_push_PushBridge_postIfCurrent)
# The only Relay URLs in the JavaScript: the fake Ring's own (src/ring/fake.ts).
preview_relay=ws://127.0.0.1:47821
fake_relay=wss://relay.example.com
# Play: new apps and updates must target API 35 since 2025-08-31 (API 36 is announced next).
min_target_sdk=35
gateway=${EXPO_PUBLIC_GATEWAY_URL:-https://push.ottiri.com}

version_code=""; out=""; test_relay=""; verify_only=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --version-code) version_code=$2; shift ;;
    --out) out=$2; shift ;;
    --test-relay) test_relay=$2; shift ;;
    --verify-only) verify_only=1 ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
  shift
done

die() { echo "android-release: $*" >&2; exit 1; }
secrets=$HOME/.config/ottiri
export OTTIRI_ANDROID_SIGNING_PROPERTIES=${OTTIRI_ANDROID_SIGNING_PROPERTIES:-$secrets/ottiri-signing.properties}
export OTTIRI_GOOGLE_SERVICES_JSON=${OTTIRI_GOOGLE_SERVICES_JSON:-$secrets/google-services.json}
: "${ANDROID_HOME:?}" "${JAVA_HOME:?}"
missing=()
[[ -f $OTTIRI_ANDROID_SIGNING_PROPERTIES ]] || missing+=("the upload key's properties file: $OTTIRI_ANDROID_SIGNING_PROPERTIES")
push=$(sed -n 's/^export const PUSH_OFFERED.*android: \(true\|false\).*/\1/p' "$(dirname "$0")/../src/gateway/config.ts")
[[ -f $OTTIRI_GOOGLE_SERVICES_JSON || $push == false ]] || missing+=("the Firebase config of com.ottiri.app: $OTTIRI_GOOGLE_SERVICES_JSON")
if [[ ${#missing[@]} -gt 0 ]]; then
  printf 'android-release: missing\n' >&2; printf '  %s\n' "${missing[@]}" >&2
  die "ask the owner for them; nothing was built"
fi
prop() { sed -n "s/^[[:space:]]*$1[[:space:]]*=[[:space:]]*//p" "$OTTIRI_ANDROID_SIGNING_PROPERTIES" | head -1; }
[[ -f $(prop storeFile) ]] || die "the signing properties file names no existing storeFile"
expected_cert=${OTTIRI_UPLOAD_CERT_SHA256:-$(OTTIRI_STOREPASS=$(prop storePassword) keytool -list -v -keystore "$(prop storeFile)" \
  -alias "$(prop keyAlias)" -storepass:env OTTIRI_STOREPASS 2>/dev/null | sed -n 's/^[[:space:]]*SHA256: //p' | head -1)}
[[ $expected_cert =~ ^([0-9A-F]{2}:){31}[0-9A-F]{2}$ ]] || die "cannot read the certificate of the upload key"
if [[ -n $test_relay ]]; then
  [[ $test_relay =~ ^ws://127\.0\.0\.1:[0-9]+$ ]] || die "--test-relay must be ws://127.0.0.1:<port>"
  [[ $test_relay != "$preview_relay" ]] || die "--test-relay must not be $preview_relay (the bundle check could not tell it apart)"
  export EXPO_PUBLIC_HOSTED_RELAY_URL=$test_relay
  export OTTIRI_TEST_BUILD=1
else
  unset OTTIRI_TEST_BUILD
fi
[[ -n $version_code ]] || { version_code=$(date -u +%y%m%d%H%M); version_code=${version_code%?}; }
[[ $version_code =~ ^[1-9][0-9]{0,9}$ ]] && (( version_code <= 2100000000 )) || die "the versionCode must be an integer from 1 to 2100000000"

app=$(cd "$(dirname "$0")/.." && pwd)
root=$(cd "$app/.." && pwd)
[[ -n $test_relay ]] || node "$app/scripts/release-checks.js" config || die "nothing was built"
node "$app/scripts/release-checks.js" source || die "nothing was built"
out=${out:-$app/build/android-release/$version_code}
commit=$(git -C "$root" rev-parse HEAD)
dirty=$(git -C "$root" status --porcelain)
export ANDROID_NDK_HOME=${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/27.1.12297006}
bt=$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)
ndkbin=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin
work=$(mktemp -d "${TMPDIR:-/tmp}/android-release.XXXXXX")
trap 'rm -rf "$work"' EXIT
# A fresh Metro cache: EXPO_PUBLIC_* values are compiled into the JavaScript.
export TMPDIR=$work/tmp; mkdir -p "$TMPDIR" "$out"
export NODE_ENV=production OTTIRI_VERSION_CODE=$version_code

step() { printf '\n== %s\n' "$*"; }
step "build $version_code of $commit${dirty:+ (uncommitted changes)}${test_relay:+ TEST build, Relay $test_relay}"
cd "$app"
name=ottiri-$version_code${test_relay:+-TEST-NOT-FOR-PLAY}
apk=$out/$name.apk
aab=""
[[ -n $test_relay ]] || aab=$out/$name.aab
if [[ -z $verify_only ]]; then
NODE_ENV=development npm ci --no-audit --no-fund >/dev/null
npm run ffi:android >"$out/ffi.log" 2>&1 || { tail -n 30 "$out/ffi.log"; die "the Rust core did not build"; }
changed=$(git status --porcelain -- modules/ottiri-ffi ':!modules/ottiri-ffi/cpp')
[[ -z $changed ]] || die "generated bindings differ from the committed ones: $changed"
npx expo prebuild -p android --clean --no-install >"$out/prebuild.log" 2>&1 || { tail -n 30 "$out/prebuild.log"; die "prebuild failed"; }
tasks=(:app:assembleRelease)
[[ -n $test_relay ]] || tasks+=(:app:bundleRelease)
(cd android && ./gradlew --no-daemon "${tasks[@]}" -PreactNativeArchitectures="$(IFS=,; echo "${abis[*]}")") >"$out/gradle.log" 2>&1 \
  || { grep -B2 -A12 'What went wrong' "$out/gradle.log" || tail -n 40 "$out/gradle.log"; die "the Gradle build failed ($out/gradle.log)"; }

cp android/app/build/outputs/apk/release/app-release.apk "$apk"
[[ -z $aab ]] || cp android/app/build/outputs/bundle/release/app-release.aab "$aab"
fi
[[ -f $apk ]] || die "no $apk"
[[ -z $aab || -f $aab ]] || die "no $aab"

# ---- checks -----------------------------------------------------------------------------
failed=0
receipt=$out/receipt.txt
: >"$receipt"
say() { echo "$*" | tee -a "$receipt"; }
ok() { say "ok    $*"; }
bad() { say "FAIL  $*"; failed=1; }
check() { local what=$1; shift; if "$@"; then ok "$what"; else bad "$what"; fi; }

# The artifact as aapt2 reads it: the APK itself, or the bundle's base module as a proto APK.
proto_apk() { # proto_apk <aab> <dest>
  local d=$work/base
  rm -rf "$d"; mkdir -p "$d"
  unzip -q "$1" 'base/manifest/AndroidManifest.xml' 'base/resources.pb' -d "$d"
  (cd "$d/base" && mv manifest/AndroidManifest.xml . && zip -q0 "$2" AndroidManifest.xml resources.pb)
}
fingerprint() { # the SHA-256 of the one signing certificate, AA:BB:…
  local got
  if [[ $1 == *.apk ]]; then
    got=$("$bt/apksigner" verify --print-certs "$1" | sed -n 's/^Signer #1 certificate SHA-256 digest: //p')
    [[ $("$bt/apksigner" verify --print-certs "$1" | grep -c 'certificate SHA-256 digest') == 1 ]] || return 1
    echo "$got" | tr a-f A-F | sed 's/../&:/g; s/:$//'
  else
    jarsigner -verify "$1" >/dev/null 2>&1 || return 1
    got=$(keytool -printcert -jarfile "$1" | sed -n 's/^\s*SHA256: //p')
    [[ $(wc -l <<<"$got") == 1 ]] || return 1
    echo "$got"
  fi
}

verify() { # verify <artifact>
  local file=$1 kind=${1##*.} view lib js badging perms res d=$work/x-${1##*.}
  say ""
  say "## $(basename "$file")"
  say "sha256      $(sha256sum "$file" | cut -d' ' -f1)"
  say "size        $(stat -c %s "$file") bytes"
  rm -rf "$d"; mkdir -p "$d"
  if [[ $kind == aab ]]; then
    view=$work/base.apk; rm -f "$view"; proto_apk "$file" "$view"
    unzip -q "$file" 'base/lib/*' 'base/assets/index.android.bundle' -d "$d"
    lib=$d/base/lib; js=$d/base/assets/index.android.bundle
  else
    view=$file
    unzip -q "$file" 'lib/*' 'assets/index.android.bundle' -d "$d"
    lib=$d/lib; js=$d/assets/index.android.bundle
  fi

  local cert; cert=$(fingerprint "$file" || true)
  say "certificate $cert"
  check "signed by the upload key ($expected_cert)" test "$cert" = "$expected_cert"

  badging=$("$bt/aapt2" dump badging "$view")
  local version; version=$(node -p "require('$app/app.json').expo.version")
  check "package $package, versionCode $version_code, versionName $version" \
    grep -q "^package: name='$package' versionCode='$version_code' versionName='$version' " <<<"$badging"
  local target min; target=$(sed -n "s/^targetSdkVersion:'\([0-9]*\)'/\1/p" <<<"$badging"); min=$(sed -n "s/^minSdkVersion:'\([0-9]*\)'/\1/p" <<<"$badging")
  say "targetSdk   $target (minSdk $min)"
  check "targetSdk $target meets Play's minimum $min_target_sdk" test "${target:-0}" -ge "$min_target_sdk"
  check "not debuggable" bash -c '! grep -q "^application-debuggable" <<<"$1"' _ "$badging"

  # Firebase: the values of google-services.json are resources.
  if [[ -f $OTTIRI_GOOGLE_SERVICES_JSON ]]; then
  res=$("$bt/aapt2" dump resources "$view")
  local sender project appid
  sender=$(node -p "require('$OTTIRI_GOOGLE_SERVICES_JSON').project_info.project_number")
  project=$(node -p "require('$OTTIRI_GOOGLE_SERVICES_JSON').project_info.project_id")
  appid=$(node -p "require('$OTTIRI_GOOGLE_SERVICES_JSON').client.find(c => c.client_info.android_client_info.package_name === '$package').client_info.mobilesdk_app_id")
  resource() { grep -A1 "string/$1\$" <<<"$res" | sed -n 's/^ *() "\(.*\)"$/\1/p'; }
  check "Firebase: gcm_defaultSenderId $sender, project_id $project, google_app_id of $package" \
    test "$(resource gcm_defaultSenderId)|$(resource project_id)|$(resource google_app_id)" = "$sender|$project|$appid"
  check "Firebase: google_api_key present" test -n "$(resource google_api_key)"
  else say "Firebase: none; the app offers no notifications (PUSH_OFFERED)"; fi

  # The JavaScript (Hermes bytecode: its strings are stored back to back, so match prefixes).
  check "gateway URL $gateway in the JavaScript" grep -aqF "$gateway" "$js"
  if node "$app/scripts/release-checks.js" built "$file" >"$work/scan" 2>&1; then ok "no development server in it"
  else bad "a development server in it:"; tee -a "$receipt" <"$work/scan"; fi
  [[ -n $test_relay ]] || check "the gateway's public key in the JavaScript" grep -aqF "$(node -p "require('$app/scripts/release-checks.js').gatewayKey().key")" "$js"
  local urls extra
  urls=$(grep -aoE 'wss?://[A-Za-z0-9.:-]{0,40}' "$js" | sort -u)
  extra=$(grep -vE "^(${preview_relay//./\\.}|${fake_relay//./\\.}${test_relay:+|${test_relay//./\\.}})" <<<"$urls" || true)
  say "relay URLs  $(tr '\n' ' ' <<<"$urls")(strings run together in Hermes bytecode)"
  check "no Relay URL in the JavaScript but the fake Ring's ($preview_relay, $fake_relay)${test_relay:+ and the test Relay}" test -z "$extra"
  if [[ -n $test_relay ]]; then
    check "TEST build: hosted Relay override $test_relay present" grep -aqF "$test_relay" "$js"
  else
    check "no hosted Relay override: one ws:// string" test "$(grep -aoE 'ws://' "$js" | wc -l)" = 1
  fi

  # Native libraries: both ABIs, the Rust core's JNI symbols, 16 KB pages.
  check "ABIs: ${abis[*]} and no other" test "$(ls "$lib" | sort | tr '\n' ' ')" = "$(printf '%s\n' "${abis[@]}" | sort | tr '\n' ' ')"
  local abi f a syms missing small=() n=0
  for abi in "${abis[@]}"; do
    missing=""
    syms=$("$ndkbin/llvm-nm" -D --defined-only "$lib/$abi/libottiri-ffi.so" 2>/dev/null || true)
    for f in "${jni[@]}"; do grep -q " T $f\$" <<<"$syms" || missing+=" $f"; done
    check "libottiri-ffi.so ($abi) has the Rust core's ${#jni[@]} JNI symbols$missing" test -z "$missing"
  done
  while IFS= read -r f; do
    n=$((n + 1))
    # Every LOAD segment aligned to at least 16384.
    for a in $("$ndkbin/llvm-readelf" -lW "$f" | awk '$1 == "LOAD" { print $NF }'); do
      (( a >= 16384 )) || { small+=("${f#"$lib"/}"); break; }
    done
  done < <(find "$lib" -name '*.so' | sort)
  check "16 KB page size: all $n native libraries have LOAD segments aligned to 16384 or more${small:+ (not: ${small[*]})}" test "${#small[@]}" = 0
  if [[ $kind == apk ]]; then
    check "16 KB page size: zipalign -c -P 16 (uncompressed libraries page-aligned in the APK)" "$bt/zipalign" -c -P 16 4 "$file"
  fi

  perms=$("$bt/aapt2" dump xmltree --file AndroidManifest.xml "$view" \
    | awk '/E: uses-permission/ { p = 1; name = ""; max = ""; next }
           p && /android:name/ { match($0, /"[^"]*"/); name = substr($0, RSTART + 1, RLENGTH - 2) }
           p && /android:maxSdkVersion/ { match($0, /=[0-9]+|\)[0-9]+/); max = " (maxSdk " substr($0, RSTART + 1, RLENGTH - 1) ")" }
           p && /E: / && !/uses-permission/ { p = 0 }
           p && name != "" && !seen[name]++ { names[++k] = name }
           { if (name != "") maxes[name] = max }
           END { for (i = 1; i <= k; i++) print names[i] maxes[names[i]] }')
  say "permissions (merged manifest):"
  sed 's/^/  /' <<<"$perms" | tee -a "$receipt"
  local p blocked=""
  for p in $(node -p "require('$app/app.json').expo.android.blockedPermissions.join(' ')"); do
    grep -q "^$p\( \|\$\)" <<<"$perms" && blocked+=" $p"
  done
  check "blocked permissions of app.json absent$blocked" test -z "$blocked"
  say "foreground service types: $("$bt/aapt2" dump xmltree --file AndroidManifest.xml "$view" | grep -c foregroundServiceType || true)"
}

say "Ottiri (Android) $version_code${test_relay:+  TEST BUILD, NOT FOR PLAY: hosted Relay override $test_relay}"
say "commit      $commit${dirty:+ with uncommitted changes}"
say "versionCode $version_code"
say "built       $(date -u +%Y-%m-%dT%H:%M:%SZ)"
say "gateway     $gateway"
[[ -z $aab ]] || verify "$aab"
verify "$apk"
if [[ -n $aab ]]; then
  say ""
  say "libraries (from the bundle's dependency list):"
  unzip -p "$aab" 'BUNDLE-METADATA/com.android.tools.build.libraries/dependencies.pb' | strings -n 3 \
    | grep -A2 -E '^.?(com\.google\.firebase$)' | paste -s -d' ' \
    | grep -oE 'firebase-messaging\*? [0-9.]+' | sed 's/^/  /' | tee -a "$receipt" || true
fi

echo
if [[ $failed != 0 ]]; then
  say "RESULT: FAILED"
  exit 1
fi
say "RESULT: all checks passed${test_relay:+ (TEST build, not for Play)}"
echo "receipt: $receipt"
[[ -z $aab ]] || echo "bundle:  $aab"
echo "apk:     $apk"
