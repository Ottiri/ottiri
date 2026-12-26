# Daemon Terminal state

The Host keeps the screen of every Terminal in libghostty-vt ([ADR-0013](../../docs/adr/0013-daemon-terminal-state.md)). `prepare.sh` builds that library, and Cargo links it.

Run `tools/terminal-state/prepare.sh [rust-target] [absolute-output-directory]` with Zig 0.17.0. It clones Ghostty at a pinned revision and builds it from source. The default destination is `~/.cache/ottiri/libghostty-vt/58deb5fb92503433c9da25047f9e7932b0ef1a2c/<rust-target>`. Cargo uses the static library there without network access.

To build on a machine without network, copy the prepared directory there, including the file `ottiri-target`, and set `OTTIRI_GHOSTTY_PREFIX` to its absolute path. The header and library must match the Rust target. Distribute the upstream license and dependency notices together with the program.

## Compatibility probe

The probe checks that a fresh xterm.js, which gets the library's rendering, behaves like one that saw the whole stream. It needs Linux, Zig 0.17.0, a C compiler and Node 22. From the root of this repository:

```sh
g=$(mktemp -d)
git clone --depth 1 --branch vt-1.1.0 https://github.com/ghostty-org/ghostty.git "$g/src"
test "$(git -C "$g/src" rev-parse HEAD)" = 58deb5fb92503433c9da25047f9e7932b0ef1a2c || exit 1
(cd "$g/src" && zig build -Demit-lib-vt -Doptimize=ReleaseFast -j4)
prefix=$g/src/zig-out
cc -Wall -Wextra -Werror -I"$prefix/include" tools/terminal-state/snapshot.c \
  -L"$prefix/lib" -Wl,-rpath,"$prefix/lib" -lghostty-vt -o "$g/probe"
npm install --prefix "$g" @xterm/xterm@6.0.0
cp tools/terminal-state/check.mjs "$g/"
node "$g/check.mjs" "$g/probe"
```

An optional second argument is a Pi 1.10.0 PTY capture at 90 columns by 24 rows that ends before Pi exits. Never check in a real conversation.

The probe compares text, cursor position, active screen, xterm modes and the bytes of a wheel turn. It does not compare all cell attributes, and it does not run the Daemon. It uses the same C code as the Daemon (`crates/host/src/server/terminal_state.c`).
