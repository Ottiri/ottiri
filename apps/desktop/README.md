# Ottiri for Linux

The desktop is two programs that belong together:

- `ottiri` is the window: Board, Inbox and Terminals over the sessions of all your computers. It is written in Rust with Slint.
- `ottirid` is the Host. It runs the sessions, keeps them alive and serves windows and phones.

Closing the window detaches; the sessions go on. **End** ends a session for everybody. A restart of the Host ends the programs in its sessions and starts them again.

| Path | What |
|---|---|
| `app/` | The window, `ottiri` |
| `terminal/` | The [terminal view](terminal/README.md), on libghostty-vt |
| `client/` | The [client](client/README.md) for the Host's local socket |
| `pair/` | Starting the Host, updates and the way back |
| `profile/` | The folders of a profile |
| `tests/` | End-to-end tests that drive the real window |
| [`../../crates/host/`](../../crates/host/) | The Host, `ottirid` |
| [`../../crates/hostlink/`](../../crates/hostlink/) | Connections to other Hosts, over SSH and the Ring |

The words used here are in the [glossary](../../docs/CONTEXT.md), the decisions in the [ADRs](../../docs/adr/).

## Build

You need Linux, Rust 1.95 or later, Python 3.11 or later, a C compiler, `pkg-config`, and the development libraries for fontconfig, XKB, Wayland and X11. Prepare [libghostty-vt](../../tools/terminal-state/README.md) once; it needs Zig. If you keep it in another folder than the default, set both `OTTIRI_GHOSTTY_PREFIX` (Host) and `OTTIRI_VT_DIR` (window) to it.

From the repository root:

```sh
tools/ottiri build ottirid
tools/ottiri build ottiri
```

The programs are `target/release-daemon/ottirid` and `target/release/ottiri`. `CARGO_TARGET_DIR` moves `target`.

## Run

Put both programs in one folder and give the window a profile:

```sh
pair=$(mktemp -d)
cp target/release/ottiri target/release-daemon/ottirid "$pair/"
profile=$(mktemp -d /tmp/ottiri.XXXXXX)
"$pair/ottiri" --profile "$profile"
```

Without `--profile` the window takes `~/.ottiri-local` and gives its sessions your real environment, as an app that you open from the Dock or the start menu. `ottiri --host` does the same without a window: it only starts the Host.

The window starts the Host when it does not run yet. The profile must be a short absolute path without symlinks, and a new or empty folder that only you can open.

A profile belongs to the build that first started it. Another build is refused until you [update](#updates) the profile, so keep the pair in its folder, or use a new profile for each build you try.

A profile separates state, not rights: sessions run as your user. By default a shell in a session also gets the profile's own empty home. With `--user-shell-env` before `--profile` it gets your real `HOME` and XDG folders, and agents find their usual configuration. The choice is fixed when the profile is first used, and every later command needs the same flag.

### Packages

Windows and macOS packages are not released yet. To make your own:

```sh
iscc /DPair=FOLDER /DVersion=VERSION /DCommit=BUILD /O"TARGET" apps/desktop/windows/ottiri.iss   # Windows, with Inno Setup
apps/desktop/macos/pack.sh FOLDER TARGET && apps/desktop/macos/image.sh TARGET TARGET             # Mac
```

`FOLDER` has both programs, on Windows also the console of Microsoft that `apps/desktop/windows/console.py` fetches. The installer needs no administrator rights. Both packages start the Host when you sign in; you can switch that off in the settings of the system. An update never replaces the installed build. It puts the new one beside it, on a Mac in `~/Library/Application Support/Ottiri/builds`, and the installed one opens it.

### Commands

```sh
"$pair/ottirid" --profile "$profile" serve             # the Host in the foreground
"$pair/ottiri" --profile "$profile" list
"$pair/ottiri" --profile "$profile" new "$PWD" /bin/bash
"$pair/ottiri" --profile "$profile" attach UUID
"$pair/ottiri" --profile "$profile" end UUID      # --persistent: also one that is marked as persistent
```

These commands never start a Host. If `new` is interrupted, look for its UUID in `list` before you open another session. `dismiss UUID` removes the note about an interrupted `new`.

The shortcuts of the window are under **Settings**, **Keys**.

## Where state lives

| In the profile | What |
|---|---|
| `.ottiri-profile-v2` | Marks the folder as a profile |
| `home/.ottiri` | The Host's state: sessions, rights, Ring keys |
| `xdg/config` | The window's state: `window.json`, `hosts.json` (SSH Hosts), `conversations.json` (drafts), `cross-host.json` |
| `xdg/data/ring` | The window's Ring membership |
| `xdg/state` | The Host's log `ottirid.log`, and the build that the profile belongs to (`host.build`) |
| `xdg/cache/opened` | Copies of files that you opened from another computer |
| `xdg/runtime` | The Host's socket |

## Other computers

**Ring.** Click the Host count in the top bar, then **Ring**. **Create Ring** starts one, **Show words** joins an existing one, and **Pair a phone** shows a code for the [phone app](../mobile/README.md). The Ring needs a [Relay](../../services/relay/README.md). The dialog offers `relay.ottiri.com`, which asks for an [access code](../../services/push/ACCESS.md). Your own Relay needs no code. It must have a `wss://` address with a valid certificate, unless it runs on the same machine. No Relay is contacted before you ask for a Ring.

A computer without a screen joins from the command line. Start its Host once, then run this and approve the words it shows on a device of the Ring:

```sh
"$pair/ottirid" --profile "$profile" pair --relay wss://RELAY
```

**SSH.** Add an alias from your `~/.ssh/config` in the same dialog. The other computer needs `ottirid` in `~/.local/bin` or on the PATH of a noninteractive shell, and a Host that already serves the profile `~/.ottiri-local`. The connection never asks for a password, and it never installs or starts anything there.

## Updates

**Settings**, **Computers** lists the build of each computer. The newest build is the one that the update server offers, or one that you put beside the running pair as `BUILD/` or `BUILD/SAME_NAME/`, whichever has the later commit.

**Update** downloads the new pair in the background, and Ottiri can be used meanwhile. A message says when it is ready. Nothing restarts before **Update now**; **Later** keeps the download, also when the window is closed. Another computer restarts by itself when its download is over, unless sessions started to work there meanwhile: then the same message asks first. A build that was damaged after its download does not start: the message names its folder, and once that is deleted **Update** downloads it again.

An update puts the new pair in a folder of its own, ends the sessions of that Host and starts them again. Agents continue their conversation. If the new Host does not answer, the old one comes back by itself. The old pair stays as the way back:

```sh
"$pair/ottiri" --profile "$profile" back       # from either pair, outside its sessions
"$new/ottirid" --profile "$profile" update     # move to this build, without a window; on Windows outside its sessions
```

With the Host stopped you can do the same step by step:

```sh
"$new/ottirid" --profile "$profile" upgrade --from "$old/ottirid"
"$new/ottirid" --profile "$profile" rollback --to "$old/ottirid"
```

If systemd runs the Host, set `KillMode=process`. Otherwise systemd also stops the process that watches the update.

### Your own update server

A build asks an update server only when it was built with public keys in `OTTIRI_UPDATE_PUBKEY`, separated by spaces. Use two: the key that you sign with and a reserve. The address is `BASE` in `pair/src/feed.rs`. Build both programs with the keys, then lay out the files of the server:

```sh
tools/ottiri feed "$pair" OUTPUT --public KEY.pub RESERVE.pub --sign SIGN_COMMAND SECRET_KEY
```

The sign command gets a file as its last argument and writes the signature to `FILE.sig`. Upload the programs first and `latest.json` last.

To change the key, build the next version with the reserve and a new key, and give `--sign` twice: first with the old key, then with the reserve. Go on signing with every earlier key, the oldest first, in later versions too: a computer that was off for a year still trusts only that one, and newer builds ignore it. Builds up to 0.3.2 read only the first signature.

## Tests

### Unit tests

The parts are separate Cargo roots. Run each one you changed:

```sh
cargo test --locked --manifest-path apps/desktop/NAME/Cargo.toml   # app, client, pair, profile, terminal
cargo test --locked -p ottiri-host
```

The test of `client` needs `OTTIRI_TEST_DAEMON`, see [its page](client/README.md#tests). Some tests of `ottirid` run a Relay. Build the Relay first and name it and its workerd with absolute paths:

```sh
(cd services/relay && npm ci && npm run build)
export OTTIRI_RELAY_DIR="$PWD/services/relay"
export OTTIRI_ADOPTION_RELAY_DIR="$OTTIRI_RELAY_DIR"
export WORKERD="$OTTIRI_RELAY_DIR/node_modules/@cloudflare/workerd-linux-64/bin/workerd"
```

### End-to-end tests

The scripts in `tests/` drive the real programs with temporary profiles and homes, in an Xvfb server of their own. They need Python 3, Xvfb, `xdotool`, `xprop` and `xclip`. The agents are the installed Claude Code, Codex and Pi CLIs, answered by a model server on loopback, so no account is used.

```sh
python3 -B apps/desktop/tests/workspace.py "$pair/ottiri" "$pair/ottirid" daily
```

The arguments are `VIEWER DAEMON`, the paths of `ottiri` and `ottirid`, unless the table says otherwise. Most scripts take `--shots DIR` to save screenshots.

| Script | Covers | Needs |
|---|---|---|
| `workspace.py VIEWER DAEMON daily\|mouse\|faults\|remote` | Terminals in one window; `remote` uses a fake `ssh` | |
| `window.py VIEWER DAEMON top\|menus\|bar` | The top bar, the menus of the list, the bar beside a terminal | Claude Code for `bar` |
| `projects.py` | The list by Project, and what a person chooses, renames, joins and deletes | |
| `habits.py`, `details.py` | Order, focus, sizes, dead keys, wrapped lines | |
| `settings.py` | Settings, update and way back with a pair beside this one | |
| `interrupts.py` | The question before an update that interrupts sessions, with the real Claude CLI | |
| `files.py` | Changes and files of a project | |
| `links.py VIEWER DAEMON terminal\|agents\|conversation` | What a click on a path or an address opens, and Copy in the Conversation | Claude Code, Codex, Pi, except for `terminal` |
| `pair.py` | The command line and one terminal | Pi |
| `agents.py` | Agents, their status and prompts | Claude Code, Codex, Pi |
| `asks.py` | Permission prompts in the Inbox | Claude Code, Codex |
| `conversation.py`, `conversation_input.py` | The Conversation view | Claude Code, Codex |
| `steps.py` | The steps of an agent in the Conversation: folded, opened, failed, running | Claude Code, Codex |
| `access.py`, `options.py`, `search.py` | Agent access, startup options, search | Claude Code |
| `attention.py VIEWER DAEMON SERVER` | Desktop notifications | Claude Code, the example `notification_server` |
| `notices.py VIEWER DAEMON SERVER` | What the Host tells the user: notifications, list, Inbox, seen on another device | Claude Code, the example `notification_server` |
| `status.py DAEMON` | Status that is read from the screen | Claude Code, Codex |
| `build_pin.py DAEMON` | A profile refuses another build | |
| `startup_failure.py VIEWER` | A Host that does not start | |
| `host_upgrade.py [OLD_OTTIRID] NEW_OTTIRID` | `upgrade` and `rollback` | A debug build as the new one also tests what a crash leaves |
| `ring.py PART VIEWER DAEMON` | The Ring, on a local Relay | The Relay variables above, `openssl` |
| `updates.py here\|ring\|ssh VIEWER DAEMON --sign SIGN` | Updates from a local server | The Relay variables above, `openssl` |
| `installer.py SETUP` | Windows: install, open, sign in, remove | The installer |
| `disk_image.py IMAGE --sign SIGN` | Mac: install, open, an update, sign in | The disk image |

Build the helpers like this:

```sh
cargo build --manifest-path apps/desktop/app/Cargo.toml --example notification_server
cargo build -p ottiri-release --features test-sign --example sign        # SIGN
cargo test --locked --manifest-path apps/mobile/crates/ffi/Cargo.toml --test native_window --no-run
```

`PART` of `ring.py` is `membership`, `hosts`, `projects`, `aliases`, `agents`, `artifacts`, `access`, `changes`, `phone`, `hosted`, `grants` or `day`. `phone`, `hosted` and `day` need `--phone`, the `native_window` program that the last command prints, and `--qr`, the path of `zbarimg`. `grants` needs `npm ci` in `services/push`.

### Local servers only

These variables keep a test away from the public servers. Release builds have them too, so you can test the programs you ship.

| Variable | Effect |
|---|---|
| `OTTIRI_LOCAL_RELAY=1` | Only a Relay on this machine. Give the absolute path of a CA certificate (DER) instead of `1` to trust it as well |
| `OTTIRI_LOCAL_ACCESS=http://127.0.0.1:PORT` | The access server |
| `OTTIRI_LOCAL_UPDATES="http://127.0.0.1:PORT KEY_FILE"` | The update server and its public key |
