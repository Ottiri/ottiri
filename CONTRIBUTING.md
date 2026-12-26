# Contributing

Open an issue before you start on something large, so that we can agree on the direction first. The [glossary](docs/CONTEXT.md) explains the words that the code uses, and the [ADRs](docs/adr) explain the decisions behind it.

## Checks

There is no hosted CI. Run the checks of what you changed:

| Changed | Run |
|---|---|
| `crates/` | `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo test -p ottiri-protocol --all-features` |
| `apps/desktop/` | The same in the crate that you changed, and the [window tests](apps/desktop/README.md) |
| `apps/mobile/` | `apps/mobile/scripts/ci-local.sh` |
| `services/` | `services/scripts/ci-local.sh` |

A change to `crates/protocol` affects all four. The test vectors in `crates/protocol/testdata` have copies in `services/relay/test/vectors`; keep them the same.

Tests must never reach a hosted service. Use the variables in [Local servers only](apps/desktop/README.md#local-servers-only), and give each test its own `HOME`.

## Security-sensitive parts

Take extra care in `crates/protocol/src/ring` and the rights checks in `crates/host/src/server`. Say in the pull request what an attacker could try and which test covers it.

## Licence

Your contribution is under the [licence of Ottiri](LICENSE).
