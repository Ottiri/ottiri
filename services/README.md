# Services

| Path | What | Runs on |
|---|---|---|
| `relay/` | The Relay: one TypeScript Worker, a Durable Object per Ring, also shipped as a workerd Docker image ([ADR-0005](../docs/adr/0005-one-relay-codebase-on-workers-runtime.md)) | Cloudflare, Docker |
| `push/` | The Push Gateway with Workers and Deno Deploy adapters ([ADR-0010](../docs/adr/0010-paid-push-gateway.md)) | Cloudflare, Deno Deploy |

The Relay is what you need to run Ottiri on your own servers: see [relay/README.md](relay/README.md). The apps use `wss://relay.ottiri.com` and `https://push.ottiri.com` by default. You choose another Relay when you create a Ring. Phones get pushes only through a gateway that holds the push credentials of the app they run.

## Local checks

Run `scripts/ci-local.sh` from this directory. Use `--only relay` or `--only push` to run a single suite. `--docker` adds the Relay image smoke test. These checks do not deploy anything.

- The Relay contract runner starts local workerd instances and runs the [protocol crate](../crates/protocol) scenarios, including Hosted mode with a test gateway key.
- The Push Gateway tests use the [Mobile client](../apps/mobile/app/src/gateway/gateway.ts) against local targets. The script reuses the app's `node_modules` if present, otherwise it installs the app dependencies first.

## Design

See the [glossary](../docs/CONTEXT.md) and the [ADRs](../docs/adr/).
