# Reconnect to Terminal state, not a byte window

Implemented in `crates/host/src/server/terminal_state.rs` (feature `ghostty-vt`, on by default). [`tools/terminal-state`](../../tools/terminal-state/README.md) builds the library and has a compatibility probe.

## Why

A viewer that attaches to a Terminal needs its current state. Replaying the last bytes of its output does not give that. Pi, for example, enters the alternate screen and enables mouse reporting once, at startup. After enough redraws those commands are out of any byte window, and a viewer that attaches then stays on the normal screen without a working wheel. A larger buffer only delays the failure.

## Decision

Keep a headless terminal emulator in the Daemon for **every** Terminal, including shells. Use [libghostty-vt 1.1.0](https://github.com/ghostty-org/ghostty/tree/vt-1.1.0), not the Ghostty application. Feed the emulator original PTY output and actual grid changes in order, even with no viewers. Keep bounded primary-screen history separately from screen state. Evicting old lines must never reset input modes or the active screen. Pi, not the Daemon, owns the transcript inside its fullscreen UI.

On attach or output loss, send a self-contained rendering of current state, then live bytes starting exactly after the snapshot. The rendering is plain VT on the existing output stream, because viewers differ: the Desktop draws with libghostty-vt, the Mobile with xterm.js. Do not send old raw stream history or replay side effects such as clipboard writes, terminal queries or bells. Exactly one side answers terminal queries. An `ottirid` Host answers them itself and says so (`term.native-replies`); then no viewer answers. No extra traffic through the Relay while Terminal View is closed.

## What a change here must keep

1. Compare a continuously attached xterm.js with a fresh one after attach **and subsequent output**. Check both screens across fullscreen exit, cursor and saved cursor, wrapping and margins, styles, Unicode widths, tab stops, keyboard, mouse protocol and encoding, paste, and unfinished CSI/OSC/UTF-8. A formatter for the active screen alone cannot restore the hidden primary screen.
2. Order attach with output, resize and detach. Make a single cut, queue later bytes once, and never hold the PTY reader while waiting for a client. Bound history, serialization, continuation and slow-client queues. Recover using a new state cut, not an arbitrary suffix. Test two Desktops and the Mobile size handoff, including a stalled viewer. Respect existing frame sizes and pacing. If the wire format has to change, negotiate it in `ottiri-protocol` before use.
3. Keep the existing prompt recognizer until parity tests show that replacing its `vt100` grid preserves Chat View and input decisions. Measure memory per Terminal and CPU under sustained redraws, with and without viewers. Test Pi's wheel, Claude, shells and fullscreen editors, including reconnect without restarting the PTY.
4. Pin source and toolchain, and include licenses and notices for the actual linked dependencies. Ghostty's MIT license permits commercial distribution. The [dependency manifest](https://github.com/ghostty-org/ghostty/blob/vt-1.1.0/deps/libghostty-vt-third-party.json) lists their terms.
