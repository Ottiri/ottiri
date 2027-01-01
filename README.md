<div align="center">

<img src="docs/images/ottiri.svg" width="128" height="128" alt="Otti, the otter of Ottiri">

# Ottiri

**Your coding agents, close at hand.**

All your terminals and coding agents, on all your machines, in one window and in your pocket.

**[ottiri.com](https://ottiri.com)** · [Install](#install) · [How it works](#how-it-works) · [Contribute](#contribute) · [Support on Ko-fi](https://ko-fi.com/lesani)

</div>

![The Board of Ottiri: sessions sorted into Attention, In progress, Ready and Open](docs/images/board.webp)

Claude Code asks something in one terminal, Codex finished in another, and a third runs on the server. Ottiri shows what each of them is doing and lets you answer the one that waits.

- **See who needs you.** The Board sorts every session by its state. The Inbox puts questions first, and you answer them right there.
- **Close the window, keep the work.** Sessions run in the background on their own machine. Open them again later, or from another computer.
- **Take it with you.** The phone app reads, replies and approves, and notifies you when an agent asks or finishes.
- **Bring your own agent.** Claude Code, Codex, Pi and others run in ordinary terminals, with your own accounts. So does your shell.
- **Let agents work together.** With rights that you give per terminal, they read and message each other, also across machines.
- **Private by design.** Everything between your devices is encrypted end to end. No account, no tracking.

![The Inbox of Ottiri: the sessions on the left, the chosen one on the right](docs/images/inbox.webp)

![The Terminals page of Ottiri: all sessions on the left, Claude Code in its real terminal on the right](docs/images/terminals.webp)

## Install

On 64-bit Linux (Intel or AMD) with glibc 2.39 or later, such as Ubuntu 24.04 or Debian 13:

```sh
curl -fsSL https://ottiri.com/install.sh | sh
```

It asks what you want and needs no root. To skip the question, name it:

| For | Command |
|---|---|
| A computer with a screen | `curl -fsSL https://ottiri.com/install.sh \| sh -s -- --desktop` |
| A server, reached over SSH | `curl -fsSL https://ottiri.com/install.sh \| sh -s -- --host` |
| A server, reached through the Relay | `curl -fsSL https://ottiri.com/install.sh \| sh -s -- --host --ring` |

Then:

1. **Start Ottiri** from your app menu and choose **New session**.
2. **Add another computer.** Install Ottiri there first. Then click the Host count in the top bar and add its SSH alias, or open **Ring** and enter the eight words that it shows.
3. **Add your phone** under **Ring**, **Pair a phone**.

New versions appear in **Settings**, **Computers**. More help is on [ottiri.com/support](https://ottiri.com/support).

> [!NOTE]
> Ottiri is young, and protocols and stored data can still change between versions. The phone apps for iOS and Android are in private testing. The hosted Relay needs an access code for now; one computer, several over SSH, or [your own Relay](services/relay/README.md) need none.

## How it works

- The **Host** is a small program on every machine. It owns the sessions there and keeps them running.
- The **Ring** is the group of your machines and phones. They prove to each other who they are.
- The **Relay** connects devices that cannot reach each other directly. It cannot read what it carries.

The [glossary](docs/CONTEXT.md) explains the other words, and the [decision records](docs/adr) explain why things are as they are. [Adding an agent](docs/adding-an-agent.md) says how another agent gets a Conversation.

## What is where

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

## Build it yourself

The desktop pair, on Linux ([what you need](apps/desktop/README.md#build)):

```sh
tools/ottiri build ottirid
tools/ottiri build ottiri
```

`tools/ottiri build mobile`, `relay` and `push` check and build the other parts. The [phone app](apps/mobile/README.md) and the [services](services/README.md) have their own instructions. The apps use the hosted Relay `relay.ottiri.com` unless you name your own when you create a Ring. A build that you make yourself takes no updates until you build in your own [update key](apps/desktop/README.md#updates).

## Contribute

Ideas, bug reports and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) says how. Report a vulnerability [privately](SECURITY.md), not in an issue.

## Support Ottiri

If Ottiri saves you time, you can [buy me a coffee on Ko-fi](https://ko-fi.com/lesani). Thank you!

## Licence

Copyright © 2026 the Ottiri contributors. [GNU AGPL, version 3 only](LICENSE). What Ottiri builds on is in [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt).
