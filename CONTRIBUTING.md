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

### Properties

Tests follow guarantees, not bugs. A fixed bug shows that a guarantee needs a look: put the bug back, and add or strengthen a test only when the tests that exist stay green. Take the simplest form that catches it. A property test is one form: it fits a rule over many inputs, where different inputs find different mistakes. Rust uses `proptest`, TypeScript uses `fast-check`.

- The properties of `foo.rs` are in `foo_properties.rs` beside it, included as `mod properties`. `cargo test properties::` runs all of a crate. In TypeScript they are in `foo.property.test.ts`.
- A comment says in one sentence what is guaranteed, and for whom.
- Break the guarantee in the code for a moment and see the property fail. A property that stays green proves nothing.
- Generate what the fault needs. Input that hardly ever reaches the faulty branch proves nothing either.
- No network, no sleeping and no real agent. One property takes less than two seconds in a debug build.
- When a property fails, keep the seed that `proptest` writes to `proptest-regressions/`.

## Security-sensitive parts

Take extra care in `crates/protocol/src/ring` and the rights checks in `crates/host/src/server`. Say in the pull request what an attacker could try and which test covers it.

## Licence

Ottiri is under the [GNU AGPL, version 3 only](LICENSE), and so is what you contribute.

You keep the copyright. By opening a pull request you also agree to this:

> I wrote this contribution, or I have the right to submit it. I give the maintainer of Ottiri
> (the owner of this repository) a perpetual, worldwide, non-exclusive, royalty-free, irrevocable
> licence to use, change, distribute and sublicense it, under the AGPL and under any other
> licence, including commercial ones. This covers copyright and the patents that I hold and that
> my contribution needs.

This lets Ottiri change its licence later, or give a company other terms. The version published here stays under the AGPL. If your employer may own what you write, get its permission first. Confirm in your first pull request: "I agree to the contribution terms in CONTRIBUTING.md."
