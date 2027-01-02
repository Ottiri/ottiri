# The phone app

An Expo (React Native) app over a Rust core that it shares with the desktop ([ADR-0011](../../../docs/adr/0011-mobile-on-expo-with-shared-rust-core.md)). The bundle ID and Android package is `com.ottiri.app`.

| Path | What |
|---|---|
| `src/app/` | The screens and their routes (expo-router) |
| `src/screens/`, `src/ui/` | Views, and the rules behind them as plain functions |
| `src/ring/` | `RingClient`, the app's only way to the Rust core: `native.ts` for real, `fake.ts` for tests |
| `src/gateway/` | The servers and keys (`config.ts`) and the registration at the Push Gateway |
| `src/push/` | Push enrollment, notification texts and taps |
| `src/security/` | The App lock and the owner's confirmation (Face ID, fingerprint or PIN) |
| `src/photo/` | Picking and shrinking a photo for a reply |
| `src/terminal/` | The Terminal View: a page with xterm.js in a WebView |
| `src/strings.ts` | Every text that a user can see |
| `modules/ottiri-ffi/` | The Rust core as a native module. The bindings are generated and committed |
| `modules/ottiri-vault/` | The Android Keystore key that wraps the device keys |
| `modules/ottiri-push/` | Push services of both systems, and the iOS Notification Service Extension |
| `modules/ottiri-snapshot-guard/`, `modules/ottiri-terminal-input/` | Hides the app in the app switcher; native keyboard events |
| `plugins/` | Changes to the generated `android/` and `ios/` projects |
| `../crates/ffi/` | The Rust core |

## Toolchain

The app has native modules, so Expo Go cannot run it. You need a development build.

| Tool | Version |
|---|---|
| Node | 22 |
| JDK | 17 or 21 |
| Android SDK | platform 36, build-tools 36, CMake 3.22.1 |
| Android NDK | 27.1.12297006 |
| Rust | 1.89 or later |
| cargo-ndk | 4.1.2: `cargo install cargo-ndk --version 4.1.2 --locked` |

```sh
rustup target add aarch64-linux-android x86_64-linux-android      # Android
rustup target add aarch64-apple-ios aarch64-apple-ios-sim         # iOS, on a Mac with Xcode and CocoaPods
export ANDROID_HOME=/path/to/android-sdk
export ANDROID_NDK_HOME=$ANDROID_HOME/ndk/27.1.12297006
```

## Build

Android:

```sh
npm ci
npm run ffi:android      # the Rust core and its bindings
npx expo prebuild -p android --clean --no-install
(cd android && ./gradlew :app:assembleDebug -PreactNativeArchitectures=x86_64,arm64-v8a)
```

The APK is `android/app/build/outputs/apk/debug/app-debug.apk`.

iOS, on a Mac:

```sh
npm ci
npm run ffi:ios
npx expo prebuild -p ios
(cd ios && pod install)
```

Then build the workspace in `ios/` with Xcode. For a real phone, set `OTTIRI_APPLE_TEAM_ID` to your Apple team before `prebuild`.

`npx expo start --dev-client` serves the JavaScript to either build. `EXPO_PUBLIC_FAKE_RING=1 npx expo start` shows the screens with made-up data, without the Rust core.

## Test

```sh
npm test                 # Jest, against the fake RingClient
npm run typecheck
../scripts/ci-local.sh   # both, and the Rust core
```

The flows in `test/maestro/` run with Maestro on an emulator with the harness below. The head of each file says what to prepare.

## Try it on an emulator

You need no server and no agent for this. `../crates/ffi/examples/dev_desktop.rs` runs a [Relay](../../../services/relay/README.md) on local workerd, a desktop and Hosts with fake agents on your machine. The example uses the emulator `emulator-5554`:

```sh
(cd ../../../services/relay && npm ci && npm run build)   # once
cargo run --manifest-path ../crates/ffi/Cargo.toml --example dev_desktop -- --port 47821 --hosts 2
```

In a second terminal:

```sh
adb -s emulator-5554 reverse tcp:47821 tcp:47821   # the Relay
adb -s emulator-5554 reverse tcp:8081 tcp:8081     # the JavaScript
adb -s emulator-5554 install -r android/app/build/outputs/apk/debug/app-debug.apk
npx expo start --dev-client --port 8081
```

Open the app and enter the pairing code from `/tmp/ottiri-offer.txt`. When you type it with `adb shell input text`, send about 40 characters at a time.

The harness reads commands from its standard input. The head of `dev_desktop.rs` lists all commands and options. The most useful ones, where `h` is the number of a Host:

| Command | What it does |
|---|---|
| `o [h]`, `oc [h]` | Opens a session with a fake Claude Code or Codex |
| `w [h]`, `n [h]`, `f [h]` | The newest agent works, needs you, or finished |
| `l TEXT`, `u TEXT` | Adds a message of the agent or the user to the conversation |
| `v [h]` | Opens a live session for the Terminal View |
| `y [h] claude` | Shows a permission prompt in that live session |
| `R [h]` | Opens a session that takes replies and photos |
| `N H I JSON`, `NS H I K [done]` | With `--notices`: what session `I` of Host `H` tells the user, and that its notice `K` was seen |
| `E H I SECS` | A person is at the Desktop, in session `I`: a question of another session waits before it is pushed |
| `d [h]`, `s [h]` | Stops a Host, starts it again |
| `p` | Makes a new pairing code |
| `q` | Quits |

An emulator has no StrongBox and only a virtual camera. Test QR scanning and hardware keys on a real phone.

### Notifications without Firebase

A debug build without Firebase has a fake push token, and the harness has a fake Push Gateway that delivers through `adb`:

```sh
cargo run --manifest-path ../crates/ffi/Cargo.toml --example dev_desktop -- \
  --port 47821 --hosts 2 --push --push-port 47821 --adb emulator-5554
adb -s emulator-5554 shell pm grant com.ottiri.app android.permission.POST_NOTIFICATIONS
EXPO_PUBLIC_GATEWAY_URL=http://127.0.0.1:47821 npx expo start --dev-client --port 8081
```

Send the app to the background, wait a moment, then type `n 1` in the harness.

For the iOS simulator, use `--apns-dir DIR` instead of `--adb`. Each push becomes a file for `xcrun simctl push UDID com.ottiri.app FILE`. The simulator then shows the gateway's placeholder text, because `simctl push` does not run the Notification Service Extension.

## Release builds

`scripts/release-checks.js` refuses a production build that has a test override (`EXPO_PUBLIC_*`) or no key of a Push Gateway in `src/gateway/config.ts`. `app.config.js` runs this check for every production build. `OTTIRI_TEST_BUILD=1` marks a build for local tests and skips it.

If you run your own Push Gateway, change its address and key in `src/gateway/config.ts`. After a change of dependencies, run `node scripts/licences.mjs`. It writes the list under **About**, **Licences**.

### Android

```sh
scripts/android-release.sh [--version-code N] [--out DIR] [--test-relay ws://127.0.0.1:PORT]
```

The script builds a signed App Bundle and a signed APK, checks both and writes `receipt.txt` beside them, in `build/android-release/N/`. It uploads nothing.

- **Signing.** `OTTIRI_ANDROID_SIGNING_PROPERTIES` names a file with `storeFile`, `storePassword`, `keyAlias` and `keyPassword`. The default is `~/.config/ottiri/ottiri-signing.properties`. The file and the keystore must be outside the repository. A release is never signed with the debug key.
- **Firebase.** `OTTIRI_GOOGLE_SERVICES_JSON` names your `google-services.json`. The default is `~/.config/ottiri/google-services.json`. The script needs it while `PUSH_OFFERED` in `src/gateway/config.ts` is true for Android.
- **Version.** The versionCode defaults to the UTC time as `yyMMddHHm`. The versionName is `version` in `app.json`.
- **Test build.** `--test-relay` makes an APK that takes a local Relay for the hosted one. It is marked `TEST-NOT-FOR-PLAY` and has no bundle.

A debug build and a release build cannot replace each other on a phone. Uninstall the old one first, which deletes its data.

### iOS

Build and sign with Xcode or your own scripts. `OTTIRI_BUILD_NUMBER` sets the build number, `OTTIRI_APS_ENVIRONMENT=production` the push environment of a store build.

## How it works

**Keys.** The Rust core makes the private keys, and JavaScript never sees them. A hardware key (Android Keystore, iOS Secure Enclave) wraps them. Only the wrapped form is stored, and it is excluded from backups.

**App lock.** A paired app locks on a cold start and after some time in the background (5 minutes by default). It is a gate in the app: the Host cannot see it ([ADR-0004](../../../docs/adr/0004-untrusted-relay-end-to-end-encrypted.md)). The connection stays up under the lock, and nothing is shown or sent. Rules for new screens:

- Anything with a window of its own, such as a `Modal` or an `Alert`, closes when `useAppLock().locked` turns true.
- Every handler that sends checks `useAppLock().isLocked()`. The screens' `RingClient` (`lockedClient.ts`) refuses to send while locked as well.

**Confirmations.** Adding or removing a device, skipping permission prompts and giving an agent more [access](../../../docs/adr/0012-agents-act-through-the-daemon-with-rights-per-terminal.md) ask for Face ID, a fingerprint or the PIN every time. The confirmation counts for exactly that one change. If the app locks, goes to the background or loses its session first, nothing is sent. Taking access away needs no confirmation.

**Replies.** The Host types a reply into the agent's input. A reply that the agent cannot take yet waits on the Host and can be taken back. A reply with an unknown outcome is shown as such and never sent again by itself. Drafts are kept in memory only.

**Photos.** The app sends a JPEG of at most 2048 pixels and 2 MiB, without metadata. The Host keeps it in a private folder outside the project.

**Typing without a connection.** What is typed in the Terminal View while the connection is away is kept for 5 seconds and sent once, in order, when it is back (`crates/protocol/src/typing.rs`, the same rules as on the Desktop). After that, or when the session was started again or asks something new, it is dropped and the screen says so.

**The terminal page.** `src/terminal/html.generated.ts` holds the whole page: xterm.js, its styles and `src/terminal/page/page.js`. It may not load anything from the network, and it can never send input itself. After a change to `page.js` or `@xterm/*`, run `node scripts/build-terminal-html.mjs` and commit the result.

## Push notifications

A Host sends a push when an agent needs you or finishes and no phone of the Ring is in front. The push is sealed to one phone. It goes through the Relay and the [Push Gateway](../../../services/push/README.md) to Google or Apple, who cannot read it ([PUSH.md](../../../crates/protocol/PUSH.md), [ADR-0009](../../../docs/adr/0009-pushes-sealed-with-noise-x.md)). The Rust core opens it on the phone: from the push service on Android, from the Notification Service Extension on iOS. JavaScript is not involved.

`PUSH_OFFERED` in `src/gateway/config.ts` says for each system whether your gateway can send. Where it is false, the app asks for no permission.

For your own build you need:

- **Android:** a Firebase project with the app's package. Give its `google-services.json` to the build as `OTTIRI_GOOGLE_SERVICES_JSON`, and a service account to the gateway.
- **iOS:** Push Notifications on the App ID, a second App ID `com.ottiri.app.NotificationService`, the App Group `group.com.ottiri.app` and the keychain group `com.ottiri.app.shared` on both, and an APNs key for the gateway.

These names belong to the published app. A build under another Apple team needs its own, in `app.json`, `plugins/withOttiriPush.js` and the native modules.

## Access

A Ring on Ottiri's own Relay needs a pass, which a computer gets with an [access code](../../../services/push/ACCESS.md). The phone takes no code. It only renews the pass of its Ring. A Ring on your own Relay needs no pass.

To test this locally, run `npm run --silent dev:access -- --port 47831` in `services/push`. It prints the address and public key of a local gateway. Give the key to a local Relay as `GATEWAY_PUBLIC_KEYS`, and both to the app as `EXPO_PUBLIC_GATEWAY_URL` and `EXPO_PUBLIC_GATEWAY_KEYS`.

## Phones and computers with different versions

A Host names its capabilities when the phone connects. `HostFeatures` in `../crates/ffi/src/caps.rs` turns them into features, and it is the only place that reads their names. The app asks `host.features`.

| Capability | Feature | Without it |
|---|---|---|
| `session.stream` | Chat View | The Terminal View |
| `term.mobile` | Terminal View | A note to update Ottiri |
| `term.first-message` | New chat | The Host is not offered |
| `term.relaunch` | Restart with other options | Not offered |
| `agent.prompt` | Buttons for permission prompts | The Terminal View |
| `term.submit` | Replies in the Chat View | No reply box |
| `term.submit-files` | A photo with a reply | No photo button |
| `project.sessions` | Past sessions | A note to update Ottiri |
| `term.open-existing` | The Host prevents a second agent on one session | Only the phone checks its list |
| `term.completion-attention` | Exact read marks for finished turns | Read marks by time |
| `term.custom-title.mobile` | Renaming | Not offered |
| `agent.control`, `term.rights.mobile` | Seeing and changing agent access | A note to update Ottiri |
| `projects` | Projects across Hosts, moving a session | Sessions by folder, a note to update Ottiri |
| `roles` | The role of an agent, and choosing one | No roles |
| `push` | Notifications from that Host | Settings names the Host |

Missing fields, such as a status, are simply not shown. If the phone and a Host share no protocol version, the app says which side to update.

For a new feature, add its capability to `MOBILE_CAPABILITIES`, a field to `HostFeatures` and a row here. In the harness, `K 1 session.stream` hides a capability of Host 1, and `P 1 2 2` gives it a newer protocol.

## Changing the shared Rust code

The core uses the crates in [`../../../crates`](../../../crates/) by path. After a change there, run the Rust tests and `npm run ffi:android`, and commit the generated bindings. A new `ClientMsg` variant stops the build at `mobile_sends` in `../crates/ffi/src/channel.rs`, where you decide whether a phone may send it.
