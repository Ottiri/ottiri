use std::collections::VecDeque;

pub const DEFAULT_REPLAY_CAPACITY: usize = 2 * 1024 * 1024;
/// RIS (full reset), the same reset the Desktop's local overflow notice starts with.
pub const RESET: &[u8] = b"\x1bc";
pub const BRACKETED_PASTE_ENABLE: &[u8] = b"\x1b[?2004h";

#[derive(Debug, Default)]
struct PasteMode(bool);

impl vte::Perform for PasteMode {
    fn csi_dispatch(
        &mut self,
        params: &vte::Params,
        intermediates: &[u8],
        ignore: bool,
        action: char,
    ) {
        if !ignore && intermediates == b"!" && action == 'p' {
            // xterm's soft reset (DECSTR) clears DEC2004 too.
            self.0 = false;
        } else if !ignore
            && intermediates == b"?"
            && matches!(action, 'h' | 'l')
            && params.iter().any(|p| p == [2004])
        {
            self.0 = action == 'h';
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if !ignore && intermediates.is_empty() && byte == b'c' {
            self.0 = false;
        }
    }
}

/// The most recent output of a Terminal, replayed to a Tab when it attaches.
pub struct ReplayBuffer {
    buf: VecDeque<u8>,
    cap: usize,
    truncated: bool,
    parser: vte::Parser,
    paste_mode: PasteMode,
}

impl std::fmt::Debug for ReplayBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplayBuffer")
            .field("buf", &self.buf)
            .field("cap", &self.cap)
            .field("truncated", &self.truncated)
            .field("paste_mode", &self.paste_mode)
            .finish_non_exhaustive()
    }
}

impl ReplayBuffer {
    pub fn new(cap: usize) -> Self {
        Self {
            buf: VecDeque::new(),
            cap,
            truncated: false,
            parser: vte::Parser::new(),
            paste_mode: PasteMode::default(),
        }
    }

    /// Append output, dropping the oldest bytes beyond the capacity.
    pub fn push(&mut self, bytes: &[u8]) {
        // Only original program output enters this parser, before any content is evicted.
        self.parser.advance(&mut self.paste_mode, bytes);
        if bytes.len() >= self.cap {
            self.truncated |= !self.buf.is_empty() || bytes.len() > self.cap;
            self.buf.clear();
            self.buf.extend(&bytes[bytes.len() - self.cap..]);
            return;
        }
        let over = (self.buf.len() + bytes.len()).saturating_sub(self.cap);
        if over > 0 {
            self.buf.drain(..over);
            self.truncated = true;
        }
        self.buf.extend(bytes);
    }

    pub fn bracketed_paste(&self) -> bool {
        self.paste_mode.0
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// `RESET`, optional DEC2004 restoration, then a tail: the whole
    /// buffer while nothing was dropped, else from just after the first newline, else from
    /// the first ESC, else nothing (the redraw nudge repaints full-screen TUIs).
    pub fn snapshot(&self) -> Vec<u8> {
        self.snapshot_tail(usize::MAX)
    }

    /// [`ReplayBuffer::snapshot`] of at most the last `max` content bytes. The synthetic
    /// prefix adds at most `RESET.len() + BRACKETED_PASTE_ENABLE.len()` bytes, independently
    /// of retained-content capacity. Restore immediately after RIS, never after the tail:
    /// its final escape sequence or UTF-8 character may need live output to complete it.
    /// When the window cuts the buffer, it is trimmed by the same rules (after
    /// the first newline in the window, else from its first ESC, else nothing).
    pub fn snapshot_tail(&self, max: usize) -> Vec<u8> {
        let from = self.buf.len().saturating_sub(max);
        let window = self.buf.range(from..);
        let mut out = Vec::with_capacity(RESET.len() + BRACKETED_PASTE_ENABLE.len() + window.len());
        out.extend_from_slice(RESET);
        if self.bracketed_paste() {
            out.extend_from_slice(BRACKETED_PASTE_ENABLE);
        }
        let start = if !self.truncated && from == 0 {
            Some(0)
        } else {
            window
                .clone()
                .position(|&b| b == b'\n')
                .map(|i| i + 1)
                .or_else(|| window.clone().position(|&b| b == 0x1b))
        };
        if let Some(start) = start {
            out.extend(self.buf.range(from + start..));
        }
        out
    }
}

#[cfg(test)]
#[path = "replay_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(bytes: &[u8]) -> vt100::Parser {
        let mut p = vt100::Parser::new(24, 80, 0);
        p.process(bytes);
        p
    }

    #[test]
    fn snapshot_live_continuation_does_not_interrupt_original_sequences() {
        for short in [false, true] {
            for (pending, continuation, enabled, text) in [
                (&b"\x1b[?2004"[..], &b"l"[..], false, "kept"),
                (&b"\x1b[31"[..], &b"mred"[..], true, "keptred"),
                (&b"\xc3"[..], &b"\xa4"[..], true, "keptä"),
            ] {
                let mut b = ReplayBuffer::new(64);
                b.push(b"\x1b[?2004h");
                b.push(&[b'x'; 128]);
                b.push(b"\nkept");
                b.push(pending);
                let snap = if short {
                    b.snapshot_tail(24)
                } else {
                    b.snapshot()
                };
                let mut p = screen(&snap);
                p.process(continuation);
                assert_eq!(p.screen().bracketed_paste(), enabled);
                assert_eq!(p.screen().contents(), text);
                if continuation == b"mred" {
                    assert_eq!(
                        p.screen().cell(0, 4).unwrap().fgcolor(),
                        vt100::Color::Idx(1)
                    );
                }
            }
            // Conversely, an incomplete enable must complete after a disabled snapshot.
            let mut b = ReplayBuffer::new(32);
            b.push(b"old line\nkept\x1b[?2004");
            let snap = if short {
                b.snapshot_tail(16)
            } else {
                b.snapshot()
            };
            let mut p = screen(&snap);
            p.process(b"h");
            assert!(p.screen().bracketed_paste());
        }
    }

    #[test]
    fn original_mode_changes_reset_and_string_payloads_are_respected() {
        for (bytes, enabled) in [
            (&b"\x1b[?1;2004;25h"[..], true),
            (&b"\x1b[?2004h\x1b[?25;2004l"[..], false),
            (&b"\x1b[?2004h\x1bc"[..], false),
            (&b"\x1bc\x1b[?2004h"[..], true),
            (&b"\x1b]0;fake [ ?2004h\x07"[..], false),
            (&b"\x1bPfake ?2004h\x1b\\"[..], false),
        ] {
            let mut b = ReplayBuffer::new(24);
            // Bytewise parsing exercises split ESC, CSI and parameters.
            for byte in bytes {
                b.push(&[*byte]);
            }
            assert_eq!(screen(&b.snapshot()).screen().bracketed_paste(), enabled);
            b.push(&[b'x'; 128]);
            assert_eq!(screen(&b.snapshot()).screen().bracketed_paste(), enabled);
            assert_eq!(
                screen(&b.snapshot_tail(4)).screen().bracketed_paste(),
                enabled
            );
        }
    }
}
