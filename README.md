# Ottiri

Ottiri keeps the terminals and coding agents of all your machines in one window, and in your pocket.

A small program, the **Host**, runs on every machine and owns its sessions. Close the window, restart it or open it somewhere else: the sessions keep running. Your machines and phones form a **Ring**. They prove to each other who they are, and everything between them is encrypted end to end. A **Relay** connects machines that cannot reach each other directly, and it cannot read what it carries.

- **Desktop**: a native window for Linux, with terminals, agent conversations, search and an overview of what waits for you.
- **Phone**: an app for iOS and Android to read, answer and approve on the go, with notifications whose content only the phone can open.
- **Agents**: Claude Code, Codex, Pi and others run in ordinary terminals. With rights that you give per terminal, they can read and message each other, also across machines.

Ottiri is young. Protocols and stored data can still change between versions.

## Layout

| Folder | What |
|---|---|
| [`apps/desktop`](apps/desktop/README.md) | The desktop window (Rust, Slint) |
| [`apps/mobile`](apps/mobile/README.md) | The phone app (Expo, with a Rust core) |
| [`crates/host`](crates/host) | The Host: `ottirid` |
| [`crates/hostlink`](crates/hostlink) | Connections to other Hosts, over SSH and the Ring |
| [`crates/protocol`](crates/protocol) | The wire protocol, the Ring and its cryptography |
| [`crates/core`](crates/core) | Agents, sessions, files and git |
| [`services`](services/README.md) | The Relay and the push gateway (Cloudflare Workers, or your own server) |
| [`docs`](docs/CONTEXT.md) | Glossary and [decisions](docs/adr) |

## Build

The desktop pair, on Linux ([what you need](apps/desktop/README.md#build)):

```sh
tools/ottiri build ottirid
tools/ottiri build ottiri
```

`tools/ottiri build mobile`, `relay` and `push` check and build the other parts. The [phone app](apps/mobile/README.md) and the [services](services/README.md) have their own instructions. The apps use the hosted Relay `relay.ottiri.com` unless you name your own when you create a Ring. A build that you make yourself takes no updates until you build in your own [update key](apps/desktop/README.md#updates).

## Contribute

See [CONTRIBUTING.md](CONTRIBUTING.md). Report a vulnerability as [SECURITY.md](SECURITY.md) says, not in an issue.

## Licence

Copyright © 2026 the Ottiri contributors. [GNU AGPL, version 3 only](LICENSE). What Ottiri builds on is in [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt).
