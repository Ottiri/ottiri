# ottiri-terminal

The terminal of the Ottiri window, for Linux: libghostty-vt keeps the screen, Slint's software renderer draws it. The crate starts no Host, shell or session. The application gives it a connection.

## Transport

The application implements `Transport`. `run` opens a window for one terminal; `Session` is the same terminal without a window. `run` calls `connect` once and gives it a wake function. Call that function whenever `drain` has new events.

- Events are applied in order. `Event::Size` must come before the first output, and again before the first output after `Event::Reset`. Output without a size closes the terminal with an error.
- A size has at most 1,000,000 cells and no zero.
- `resize` is a request. Answer it with `Event::Size` once the size applies.
- After `Event::Closed` no input is sent.
- `reply` gets the terminal's answers to queries of the program. Forward them only when the Host does not answer queries itself. Otherwise the program gets two answers and reads the second as typed text.

## Paste and history

- Text with control characters other than Tab and line breaks is refused.
- Text with a Tab or a line break goes in directly when the program uses bracketed paste. Otherwise the caller must allow it, because the program would run each line at once.
- A paste has at most 1 MiB (`MAX_PASTE_BYTES`). It is sent whole or refused.
- The terminal keeps 10,000 lines of history.

## Tests

Prepare [libghostty-vt](../../../tools/terminal-state/README.md) first. `OTTIRI_VT_DIR` names it when it is not in the default folder. From the repository root:

```sh
cargo test --locked --manifest-path apps/desktop/terminal/Cargo.toml
```
