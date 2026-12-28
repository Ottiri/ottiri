//! Authoritative terminal state owned by `TermOutput`.
//!
//! Ghostty's live VT callbacks answer terminal queries.
//! Responses are captured synchronously in a fixed-size sink, then queued to the PTY only after
//! the output lock is released. Snapshot/projection terminals never have callbacks, so attach,
//! reattach and overflow recovery cannot generate replies.
//!
//! Supported by Ghostty 1.1.0: cursor/device status reports (including CPR), DA1/DA2/DA3,
//! DECRQM mode reports, XTVERSION, XTWINOPS character/pixel size reports, mode-2048 in-band size
//! reports, color-scheme queries (reported dark), and OSC palette/default-color queries. ENQ,
//! clipboard reads/writes, title reports, and program-requested window resizing remain disabled.

const REPLY_BYTES_MAX: usize = 16 * 1024;
const REPLY_COUNT_MAX: usize = 256;

#[derive(Default)]
pub(super) struct QueryReplies {
    pub items: Vec<Vec<u8>>,
    pub dropped: u64,
}

mod engine {
    use super::{QueryReplies, REPLY_BYTES_MAX, REPLY_COUNT_MAX};
    use std::{ffi::c_void, ptr::NonNull};

    type Handle = *mut c_void;

    #[repr(C)]
    struct ReplySink {
        rows: u16,
        columns: u16,
        count: usize,
        len: usize,
        dropped: u64,
        sizes: [u16; REPLY_COUNT_MAX],
        data: [u8; REPLY_BYTES_MAX],
    }

    impl ReplySink {
        fn new(columns: u16, rows: u16) -> Self {
            Self {
                rows,
                columns,
                count: 0,
                len: 0,
                dropped: 0,
                sizes: [0; REPLY_COUNT_MAX],
                data: [0; REPLY_BYTES_MAX],
            }
        }

        fn begin(&mut self) {
            self.count = 0;
            self.len = 0;
        }

        fn take(&mut self, reported_dropped: &mut u64) -> QueryReplies {
            let mut at = 0;
            let mut items = Vec::with_capacity(self.count);
            for &size in &self.sizes[..self.count] {
                let size = usize::from(size);
                items.push(self.data[at..at + size].to_vec());
                at += size;
            }
            let dropped = self.dropped.saturating_sub(*reported_dropped);
            *reported_dropped = self.dropped;
            self.begin();
            QueryReplies { items, dropped }
        }
    }

    unsafe extern "C" {
        fn ottiri_vt_new(cols: u16, rows: u16, history: usize) -> Handle;
        fn ottiri_vt_enable_replies(t: Handle, sink: *mut ReplySink) -> bool;
        fn ottiri_vt_snapshot(
            t: Handle,
            buf: *mut u8,
            cap: usize,
            scratch: *mut u8,
            scratch_cap: usize,
            visible_only: bool,
        ) -> usize;
        fn ghostty_terminal_free(t: Handle);
        fn ghostty_terminal_resize(t: Handle, cols: u16, rows: u16, width: u32, height: u32)
            -> i32;
        fn ghostty_terminal_vt_write(t: Handle, bytes: *const u8, len: usize);
    }

    pub(super) struct State {
        terminal: NonNull<c_void>,
        replies: Option<Box<ReplySink>>,
        reported_dropped: u64,
    }

    // SAFETY: the terminal and stable boxed callback sink have one owner. `TermOutput`'s mutex
    // serializes every terminal call; Ghostty invokes callbacks synchronously on that caller.
    unsafe impl Send for State {}

    impl Drop for State {
        fn drop(&mut self) {
            // SAFETY: unique handle from ottiri_vt_new; callbacks finish before the call returns and
            // the boxed sink remains alive until after this destructor.
            unsafe { ghostty_terminal_free(self.terminal.as_ptr()) }
        }
    }

    impl State {
        pub fn new(cols: u16, rows: u16, history: usize) -> Result<Self, String> {
            // SAFETY: by-value arguments, null signals allocation/configuration failure.
            let terminal = NonNull::new(unsafe { ottiri_vt_new(cols, rows, history) })
                .ok_or_else(|| "cannot initialize Terminal state".to_owned())?;
            let mut state = Self {
                terminal,
                replies: None,
                reported_dropped: 0,
            };
            let mut sink = Box::new(ReplySink::new(cols, rows));
            // SAFETY: the Box keeps the sink at a stable address for the terminal lifetime.
            if !unsafe { ottiri_vt_enable_replies(terminal.as_ptr(), &mut *sink) } {
                return Err("cannot initialize native terminal replies".into());
            }
            state.replies = Some(sink);

            Ok(state)
        }

        pub fn resize(&mut self, cols: u16, rows: u16) -> Result<QueryReplies, String> {
            if let Some(sink) = &mut self.replies {
                sink.rows = rows;
                sink.columns = cols;
                sink.begin();
            }
            // SAFETY: the live handle is exclusively borrowed for the call.
            match unsafe { ghostty_terminal_resize(self.terminal.as_ptr(), cols, rows, 0, 0) } {
                0 => Ok(self.take_replies()),
                _ => Err("cannot resize Terminal state".into()),
            }
        }

        pub fn push_live(&mut self, bytes: &[u8]) -> QueryReplies {
            if let Some(sink) = &mut self.replies {
                sink.begin();
            }
            // SAFETY: synchronous write, no retained references to the slice.
            unsafe {
                ghostty_terminal_vt_write(self.terminal.as_ptr(), bytes.as_ptr(), bytes.len())
            }
            self.take_replies()
        }

        fn take_replies(&mut self) -> QueryReplies {
            self.replies
                .as_mut()
                .map_or_else(QueryReplies::default, |sink| {
                    sink.take(&mut self.reported_dropped)
                })
        }

        pub fn render(&self, limit: usize) -> Vec<u8> {
            let mut out = Vec::with_capacity(limit.min(4 * 1024 * 1024));
            let mut scratch = Vec::with_capacity(16 * 1024 * 1024);
            for visible_only in [false, true] {
                // SAFETY: append checks write capacity. Neither allocation escapes; zero means
                // discard the entire attempt. Snapshot-decoded projection terminals have no live
                // callback sink and therefore cannot emit PTY replies.
                let n = unsafe {
                    ottiri_vt_snapshot(
                        self.terminal.as_ptr(),
                        out.as_mut_ptr(),
                        out.capacity(),
                        scratch.as_mut_ptr(),
                        scratch.capacity(),
                        visible_only,
                    )
                };
                if n != 0 {
                    assert!(n <= out.capacity());
                    // SAFETY: the adapter initialized exactly this prefix.
                    unsafe { out.set_len(n) };
                    break;
                }
            }
            out
        }
    }
}

/// Restored records without a live process have no screen to allocate.
#[derive(Default)]
pub(super) struct TerminalState {
    engine: Option<engine::State>,
    invalid: bool,
}

impl TerminalState {
    pub fn new(cols: u16, rows: u16, capacity: usize) -> Result<Self, String> {
        engine::State::new(cols, rows, capacity).map(|state| Self {
            engine: Some(state),
            invalid: false,
        })
    }

    pub fn push_live(&mut self, bytes: &[u8]) -> QueryReplies {
        self.engine
            .as_mut()
            .map_or_else(QueryReplies::default, |state| state.push_live(bytes))
    }

    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<QueryReplies, String> {
        if let Some(state) = &mut self.engine {
            match state.resize(cols, rows) {
                Ok(replies) => return Ok(replies),
                Err(e) => {
                    // The PTY already changed. Bytes drawn against the wrong grid cannot be
                    // repaired by a later successful resize.
                    self.invalid = true;
                    self.engine = None;
                    return Err(e);
                }
            }
        }
        Ok(QueryReplies::default())
    }

    pub fn snapshot(&self) -> Vec<u8> {
        self.snapshot_tail(usize::MAX)
    }

    pub fn snapshot_tail(&self, limit: usize) -> Vec<u8> {
        if self.invalid {
            return Vec::new();
        }
        match &self.engine {
            Some(state) => state.render(limit),
            None => b"\x1bc".to_vec(),
        }
    }
}

#[cfg(test)]
#[path = "terminal_state_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_keeps_palette_overrides_but_not_pty_side_effects() {
        let mut state = TerminalState::new(80, 24, 65536).unwrap();
        state.push_live(b"\x1b]4;2;rgb:12/34/56\x07\x07\x1b]52;c;ZW1wdHk=\x07\x1b[6ntext");
        let bytes = state.snapshot();
        let snap = String::from_utf8_lossy(&bytes);
        assert!(snap.contains("\x1b]4;2;rgb:12/34/56"));
        assert_eq!(snap.matches("\x1b]4;").count(), 1);
        assert!(!snap.contains("\x1b]52;") && !snap.contains('\x07') && !snap.contains("\x1b[6n"));
    }

    #[test]
    fn a_wrapped_line_stays_one_line_in_a_snapshot() {
        let long: String = (0..50).map(|n| format!("word{n:02} ")).collect();
        let wide = "a日本語".repeat(20);
        for (name, before, after) in [
            ("plain", String::new(), ""),
            ("history", "line\r\n".repeat(60), "\r\nend"),
            ("no wrapping any more", String::new(), "\x1b[?7l"),
            (
                "full-screen program",
                String::new(),
                "\x1b[?1049h\x1b[2;3Hscreen",
            ),
            ("cursor elsewhere", String::new(), "\x1b[2;7H"),
            ("scrolling region", String::new(), "\x1b[2;10r"),
            ("margins", String::new(), "\x1b[?69h\x1b[5;20s"),
        ] {
            let mut live = TerminalState::new(40, 24, 65536).unwrap();
            live.push_live(before.as_bytes());
            live.push_live(format!("{long}\r\n{wide}\r\nshort{after}").as_bytes());
            let mut copy = TerminalState::new(40, 24, 65536).unwrap();
            copy.push_live(&live.snapshot());
            let text =
                |state: &TerminalState| String::from_utf8_lossy(&state.snapshot()).into_owned();
            assert_eq!(text(&copy), text(&live), "{name}");
            if after == "\x1b[?7l" {
                continue; // Its rows are kept as they are.
            }
            // Another width wraps both the same way, so the copy knows where lines continue.
            for width in [100, 23] {
                live.resize(width, 24).unwrap();
                copy.resize(width, 24).unwrap();
                assert_eq!(text(&copy), text(&live), "{name} at {width}");
            }
            assert!(
                text(&copy).contains(long.trim_end()),
                "{name}: the line is cut"
            );
        }
    }

    #[test]
    fn pi_after_long_redraw_and_resize() {
        let mut state = TerminalState::new(90, 24, 65536).unwrap();
        for byte in b"\x1b[?1049h\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h\x1b[?2004h" {
            state.push_live(&[*byte]);
        }
        state.push_live(&b"\x1b[Hredraw".repeat(250000));
        state.resize(80, 20).unwrap();
        state.push_live(b"\x1b[Hlatest\x1b[?2004");
        for snap in [state.snapshot(), state.snapshot_tail(4096)] {
            assert!(snap.starts_with(b"\x1bc"));
            for token in ["?1049h", "?1003h", "?1006h", "latest"] {
                assert!(String::from_utf8_lossy(&snap).contains(token), "{token}");
            }
            assert!(snap.ends_with(b"\x1b[?2004"));
        }
    }
}
