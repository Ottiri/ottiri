# The Mobile is an Expo app over the shared Rust core

The Mobile is a React Native app built with Expo. What it needs most, remote push through APNs and FCM, store purchases and phone ergonomics, is where Expo's ecosystem is mature. The protocol codec, Pairing, Roster verification and end-to-end crypto stay in Rust and are shared with the Desktop and the Daemon through `uniffi-bindgen-react-native`, so the security layer has one implementation. The Terminal View is xterm.js in a WebView.

The shared code is one dependency-light crate, `ottiri-protocol`. It builds without PTY or SQLite. The Mobile does not link `ottiri-core`, which needs both.

## Considered Options

- **A Rust UI framework with a webview on the phone.** Rejected: push, purchases and mobile polish would all be hand-written Swift and Kotlin plugins.
- **Native Swift and Kotlin over the Rust core.** Rejected: two UIs for one maintainer.
