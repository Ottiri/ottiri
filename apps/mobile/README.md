# Ottiri for phones

See and steer the agents that run in Ottiri on your computers, on iOS and Android.

| Path | What |
|---|---|
| [`app/`](app/README.md) | The app: Expo (React Native) over the shared Rust code |
| `crates/ffi/` | The Rust core of the app, with UniFFI bindings over [`ottiri-protocol`](../../crates/protocol/) |
| `scripts/ci-local.sh` | The checks |

The phone reaches your computers through a [Relay](../../services/relay/README.md) and gets notifications through the [Push Gateway](../../services/push/README.md). The words are in the [glossary](../../docs/CONTEXT.md). [ADR-0004 and the ones after it](../../docs/adr/) explain the design.

[How to build and run the app](app/README.md#build).

## Checks

The checks need Node 22, Rust and [libghostty-vt](../../tools/terminal-state/README.md). From this folder:

```sh
scripts/ci-local.sh             # the Rust core and the app
scripts/ci-local.sh --only app  # one part: ffi, app, android or ios
scripts/ci-local.sh --android   # also the Android build
scripts/ci-local.sh --ios       # also the iOS checks, on a Mac
```

- The Rust tests build the Relay from `services/relay` and run it on local workerd. `OTTIRI_RELAY_DIR` names another copy.
- `--android` needs the [Android toolchain](app/README.md#toolchain).
- `--ios` copies the sources to a Mac with Xcode over SSH. Set `OTTIRI_MAC` to its SSH name and `OTTIRI_SIM_UDID` to a booted simulator there.

One more test pairs the core with a real `ottirid`. It is off by default. From the repository root, after `tools/ottiri build ottirid` and a Relay build:

```sh
OTTIRI_TEST_HOST="$PWD/target/release-daemon/ottirid" \
  cargo test --locked --manifest-path apps/mobile/crates/ffi/Cargo.toml --test native_host -- --ignored
```
