use crate::{
    Run,
    pointer::{Button, Kind, Mouse},
};
use std::{ffi::c_void, ptr::NonNull, slice, str};

const COLS: u16 = 120;
const ROWS: u16 = 40;

#[repr(C)]
#[derive(Default)]
struct Glyph {
    ptr: *const u8,
    len: usize,
    gap: usize,
    rgb: u32,
    fill: u32,
    marks: u8,
}

const NO_FILL: u32 = u32::MAX;

/// How a run of cells is painted. Inverse, dim and hidden text are already resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paint {
    /// Text color, `0xRRGGBB`.
    pub rgb: u32,
    /// Cell background, where it differs from the terminal's own.
    pub fill: Option<u32>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
}

impl Default for Paint {
    fn default() -> Self {
        Self {
            rgb: 0xedf3ee,
            fill: None,
            bold: false,
            italic: false,
            underline: false,
            strike: false,
        }
    }
}

impl Paint {
    fn of(glyph: &Glyph) -> Self {
        let mark = |bit| glyph.marks & bit != 0;
        Self {
            rgb: glyph.rgb,
            fill: (glyph.fill != NO_FILL).then_some(glyph.fill),
            bold: mark(1),
            italic: mark(2),
            underline: mark(4),
            strike: mark(8),
        }
    }

    /// Whether a space in this paint looks like an untouched cell.
    fn blank(&self) -> bool {
        self.fill.is_none() && !self.underline && !self.strike
    }
}

unsafe extern "C" {
    fn ottiri_vt_new(cols: u16, rows: u16) -> *mut c_void;
    fn ottiri_vt_resize(grid: *mut c_void, cols: u16, rows: u16) -> bool;
    fn ottiri_vt_cursor(grid: *mut c_void, x: *mut u16, y: *mut u16) -> bool;
    fn ottiri_vt_bottom(grid: *mut c_void) -> bool;
    fn ottiri_vt_wheel(
        grid: *mut c_void,
        delta: i32,
        col: u16,
        row: u16,
        mods: u8,
        buf: *mut u8,
        cap: usize,
        len: *mut usize,
    ) -> bool;
    fn ottiri_vt_tracking(grid: *mut c_void) -> bool;
    fn ottiri_vt_mouse(
        grid: *mut c_void,
        action: i32,
        button: i32,
        col: u16,
        row: u16,
        mods: u8,
        buf: *mut u8,
        cap: usize,
        len: *mut usize,
    ) -> bool;
    fn ottiri_vt_link(
        grid: *mut c_void,
        col: u16,
        row: u16,
        buf: *mut u8,
        cap: usize,
        len: *mut usize,
    ) -> bool;
    fn ottiri_vt_mark(grid: *mut c_void, row: u16) -> bool;
    fn ottiri_vt_marked(grid: *mut c_void, row: *mut i64) -> bool;
    fn ottiri_vt_alternate(grid: *mut c_void) -> bool;
    fn ottiri_vt_scroll(grid: *mut c_void, delta: i32) -> bool;
    fn ottiri_vt_show(grid: *mut c_void, row: usize) -> bool;
    fn ottiri_vt_place(grid: *mut c_void, total: *mut u64, top: *mut u64) -> bool;
    fn ottiri_vt_clip(grid: *mut c_void, len: *mut usize) -> *const u8;
    fn ottiri_vt_wrapped(grid: *mut c_void, row: u16) -> bool;
    fn ottiri_vt_mode(grid: *mut c_void, mode: u16) -> bool;
    fn ottiri_vt_free(grid: *mut c_void);
    fn ottiri_vt_feed(grid: *mut c_void, bytes: *const u8, len: usize);
    fn ottiri_vt_begin(grid: *mut c_void) -> bool;
    fn ottiri_vt_row(grid: *mut c_void) -> bool;
    fn ottiri_vt_glyph(grid: *mut c_void, out: *mut Glyph) -> bool;
}

pub struct Grid(NonNull<c_void>, u16, u16);

impl Grid {
    pub fn new() -> Self {
        let grid = unsafe { ottiri_vt_new(COLS, ROWS) };
        Self(
            NonNull::new(grid).expect("libghostty-vt initialization failed"),
            ROWS,
            COLS,
        )
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 {
            return;
        }
        assert!(
            unsafe { ottiri_vt_resize(self.0.as_ptr(), cols, rows) },
            "VT resize failed"
        );
        self.1 = rows;
        self.2 = cols;
    }

    /// Columns and rows.
    pub fn size(&self) -> (u16, u16) {
        (self.2, self.1)
    }

    /// Browse the history: positive lines go up.
    pub fn scroll(&mut self, lines: i32) {
        assert!(
            unsafe { ottiri_vt_scroll(self.0.as_ptr(), lines.saturating_neg()) },
            "VT scroll failed"
        );
    }

    /// Whether a full-screen program runs. It has no history.
    pub fn alternate(&self) -> bool {
        unsafe { ottiri_vt_alternate(self.0.as_ptr()) }
    }

    /// How many rows there are, and the first one that is shown.
    pub fn place(&self) -> (i64, i64) {
        let (mut total, mut top) = (0, 0);
        assert!(
            unsafe { ottiri_vt_place(self.0.as_ptr(), &mut total, &mut top) },
            "VT position unavailable"
        );
        (total as i64, top as i64)
    }

    fn show(&mut self, row: i64) {
        assert!(
            unsafe { ottiri_vt_show(self.0.as_ptr(), row.max(0) as usize) },
            "VT scroll failed"
        );
    }

    /// The rows from `first` to `last`, counted from the top of the viewport and also outside
    /// of it, and whether each continues the one above it. Returns the first row there was.
    pub fn read(&mut self, first: i64, last: i64) -> (i64, Vec<Vec<Run>>, Vec<bool>) {
        let (total, top) = self.place();
        let follows = top + i64::from(self.1) >= total;
        let from = (top + first).max(0);
        let end = (top + last).min(total - 1);
        let (mut lines, mut wraps, mut at) = (Vec::new(), Vec::new(), from);
        while at <= end {
            self.show(at);
            // The last screen cannot start further down.
            let skip = at - self.place().1;
            let rows = self.rows().into_iter().enumerate();
            for (row, line) in rows.skip(skip.max(0) as usize) {
                if at <= end {
                    lines.push(line);
                    wraps.push(self.wrapped(row as u16));
                    at += 1;
                }
            }
        }
        match follows {
            true => self.bottom(),
            false => self.show(top),
        }
        (from - top, lines, wraps)
    }

    /// Follow live output again after browsing history.
    pub fn bottom(&mut self) {
        assert!(
            unsafe { ottiri_vt_bottom(self.0.as_ptr()) },
            "VT scroll failed"
        );
    }

    /// Positive lines scroll up. At a zero-based cell, return application mouse
    /// reports instead of moving the viewport when tracking is active.
    #[cfg(test)]
    pub fn wheel(&mut self, lines: i32, col: u16, row: u16) -> Vec<u8> {
        self.modified_wheel(lines, col, row, false, false, false)
    }

    pub fn modified_wheel(
        &mut self,
        lines: i32,
        col: u16,
        row: u16,
        shift: bool,
        control: bool,
        alt: bool,
    ) -> Vec<u8> {
        if lines == 0 {
            return Vec::new();
        }
        let mut report = [0; 128];
        let mut len = 0;
        // Ghostty uses negative deltas for up and encodes one press per line.
        assert!(
            unsafe {
                ottiri_vt_wheel(
                    self.0.as_ptr(),
                    lines.saturating_neg(),
                    col,
                    row,
                    u8::from(shift) | (u8::from(control) << 1) | (u8::from(alt) << 2),
                    report.as_mut_ptr(),
                    report.len(),
                    &mut len,
                )
            },
            "VT wheel failed"
        );
        let count = lines.unsigned_abs() as usize;
        // Reject deltas that cannot fit in one input frame before allocating.
        if len == 0 || count > crate::MAX_INPUT_BYTES / len {
            return Vec::new();
        }
        // Legacy X10 coordinates may be arbitrary octets. The Desktop
        // input channel accepts only UTF-8. Never corrupt a report or let
        // an unsupported mouse position disconnect the entire viewer.
        if std::str::from_utf8(&report[..len]).is_err() {
            return Vec::new();
        }
        report[..len].repeat(count)
    }

    /// Whether a program asked for the mouse.
    pub fn tracking(&self) -> bool {
        unsafe { ottiri_vt_tracking(self.0.as_ptr()) }
    }

    /// The report of one mouse event. Empty when the program did not ask for this kind.
    pub fn mouse(&mut self, mouse: &Mouse, button: Option<Button>) -> Vec<u8> {
        let action = match mouse.kind {
            Kind::Down => 0,
            Kind::Up => 1,
            Kind::Move => 2,
        };
        let mods =
            u8::from(mouse.shift) | (u8::from(mouse.control) << 1) | (u8::from(mouse.alt) << 2);
        let (mut report, mut len) = ([0; 128], 0);
        let encoded = unsafe {
            ottiri_vt_mouse(
                self.0.as_ptr(),
                action,
                button.map_or(0, |button| button as i32),
                mouse.cell.0,
                mouse.cell.1,
                mods,
                report.as_mut_ptr(),
                report.len(),
                &mut len,
            )
        };
        assert!(encoded, "VT mouse report failed");
        // Not UTF-8: see `modified_wheel`.
        match str::from_utf8(&report[..len]) {
            Ok(_) => report[..len].to_vec(),
            Err(_) => Vec::new(),
        }
    }

    /// The address of the OSC 8 link at a cell of the viewport.
    pub fn link(&self, (col, row): (u16, u16)) -> Option<String> {
        let (mut text, mut len) = (vec![0; 4096], 0);
        let found = unsafe {
            ottiri_vt_link(
                self.0.as_ptr(),
                col,
                row,
                text.as_mut_ptr(),
                text.len(),
                &mut len,
            )
        };
        text.truncate(len);
        found.then(|| String::from_utf8(text).ok())?
    }

    /// Follow the text of this viewport row. See [`Grid::marked`].
    pub fn mark(&mut self, row: u16) -> bool {
        unsafe { ottiri_vt_mark(self.0.as_ptr(), row) }
    }

    /// Where the marked row is now, from the top of the viewport. `None`: its text is gone.
    pub fn marked(&self) -> Option<i64> {
        let mut row = 0;
        unsafe { ottiri_vt_marked(self.0.as_ptr(), &mut row) }.then_some(row)
    }

    /// Whether the wheel is to press the arrow keys, as in `less`.
    pub fn wheel_keys(&self) -> bool {
        self.alternate() && !self.tracking() && self.mode(1007)
    }

    /// The text that a program put in the clipboard since the last call. Untrusted.
    pub fn copied(&mut self) -> Option<String> {
        let mut len = 0;
        let bytes = unsafe { ottiri_vt_clip(self.0.as_ptr(), &mut len) };
        if len == 0 {
            return None;
        }
        // Lent until the next feed. Copy it before returning.
        String::from_utf8(unsafe { slice::from_raw_parts(bytes, len) }.to_vec()).ok()
    }

    /// Whether a row of the viewport continues the one above it.
    pub fn wrapped(&self, row: u16) -> bool {
        unsafe { ottiri_vt_wrapped(self.0.as_ptr(), row) }
    }

    pub fn cursor(&self) -> Option<(u16, u16)> {
        let (mut x, mut y) = (0, 0);
        unsafe { ottiri_vt_cursor(self.0.as_ptr(), &mut x, &mut y) }.then_some((x, y))
    }

    pub fn mode(&self, dec: u16) -> bool {
        unsafe { ottiri_vt_mode(self.0.as_ptr(), dec) }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        // Ghostty consumes the slice synchronously, including split VT sequences.
        unsafe { ottiri_vt_feed(self.0.as_ptr(), bytes.as_ptr(), bytes.len()) }
    }

    pub fn rows(&mut self) -> Vec<Vec<Run>> {
        let grid = self.0.as_ptr();
        assert!(unsafe { ottiri_vt_begin(grid) }, "VT frame update failed");
        let mut rows = Vec::with_capacity(self.1.into());
        for _ in 0..self.1 {
            assert!(unsafe { ottiri_vt_row(grid) }, "VT row unavailable");
            let mut row: Vec<Run> = Vec::new();
            let mut glyph = Glyph::default();
            loop {
                assert!(
                    unsafe { ottiri_vt_glyph(grid, &mut glyph) },
                    "VT cell unavailable"
                );
                if glyph.len == 0 {
                    break;
                }
                // The shim lends this nonempty cluster until the next call. Copy it
                // into owned run text before advancing the cell iterator.
                let bytes = unsafe { slice::from_raw_parts(glyph.ptr, glyph.len) };
                let text = str::from_utf8(bytes).expect("invalid VT grapheme");
                let paint = Paint::of(&glyph);
                let mut gap = glyph.gap;
                if gap > 0 && !paint.blank() {
                    row.push(Run {
                        text: " ".repeat(gap),
                        paint: Paint::default(),
                    });
                    gap = 0;
                }
                // Untouched cells must not take over a background or a line either.
                let same = |run: &Run| run.paint == paint && (gap == 0 || paint.blank());
                if !row.last().is_some_and(same) {
                    row.push(Run {
                        text: String::new(),
                        paint,
                    });
                }
                let run = row.last_mut().unwrap();
                run.text.extend(std::iter::repeat_n(' ', gap));
                run.text.push_str(text);
            }
            rows.push(row);
        }
        rows
    }
}

impl Drop for Grid {
    fn drop(&mut self) {
        // Grid is the unique owner of the terminal and reusable render handles.
        unsafe { ottiri_vt_free(self.0.as_ptr()) }
    }
}

#[cfg(test)]
#[path = "vt_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_and_backgrounds_cover_exactly_their_cells() {
        let mut grid = Grid::new();
        grid.feed(b"\x1b[1;3mb\x1b[0m\x1b[4C\x1b[7mi\x1b[0m\x1b[44m \x1b[0;4mu\x1b[0;9ms\x1b[0;2md\x1b[0;8mh\x1b[0mz\r\n");
        grid.feed("\x1b[48;2;1;2;3m界\x1b[K".as_bytes());
        let rows = grid.rows();
        let plain = Paint::default();
        let run = |text: &str, paint| Run {
            text: text.into(),
            paint,
        };
        assert_eq!(
            rows[0],
            [
                run(
                    "b",
                    Paint {
                        bold: true,
                        italic: true,
                        ..plain
                    }
                ),
                run("    ", plain),
                run(
                    "i",
                    Paint {
                        rgb: 0x101718,
                        fill: Some(0xedf3ee),
                        ..plain
                    }
                ),
                run(
                    " ",
                    Paint {
                        fill: rows[0][3].paint.fill,
                        ..plain
                    }
                ),
                run(
                    "u",
                    Paint {
                        underline: true,
                        ..plain
                    }
                ),
                run(
                    "s",
                    Paint {
                        strike: true,
                        ..plain
                    }
                ),
                run(
                    "d",
                    Paint {
                        rgb: 0x7e8483,
                        ..plain
                    }
                ),
                run(" z", plain),
            ]
        );
        assert!(rows[0][3].paint.fill.is_some());
        // Erasing with a background fills the rest of the row.
        assert_eq!(rows[1].len(), 1);
        assert_eq!(rows[1][0].paint.fill, Some(0x010203));
        assert_eq!(rows[1][0].text.trim_end(), "界");
        assert_eq!(rows[1][0].text.chars().count(), 1 + usize::from(COLS) - 2);
    }

    #[test]
    fn split_input_matches_whole_frame_and_resolves_sgr_colors() {
        let trace = "→ \x1b[38;2;137;226;194mok\x1b[0m!\r\n\x1b[31ma\x1b[38;5;1mb\x1b[38;5;196mc";
        let mut whole = Grid::new();
        whole.feed(trace.as_bytes());
        let mut split = Grid::new();
        for byte in trace.as_bytes().chunks(1) {
            split.feed(byte);
        }
        let rows = split.rows();
        assert_eq!(rows, whole.rows());
        assert_eq!(rows, split.rows());
        assert_eq!(rows.len(), 40);
        let runs: Vec<_> = rows[0]
            .iter()
            .map(|r| (r.text.as_str(), r.paint.rgb))
            .collect();
        assert_eq!(runs, [("→ ", 0xedf3ee), ("ok", 0x89e2c2), ("!", 0xedf3ee)]);
        assert_eq!(rows[1][0].text, "ab");
        assert_ne!(rows[1][0].paint.rgb, 0xedf3ee);
        assert_eq!(rows[1][1].paint.rgb, 0xff0000);
        assert!(rows[2..].iter().all(Vec::is_empty));
    }

    #[test]
    fn cursor_edits_preserve_gaps_graphemes_and_wide_cells() {
        let mut grid = Grid::new();
        grid.feed("old text\r\x1b[2K\x1b[4G界e\u{301}!".as_bytes());
        assert_eq!(grid.rows()[0][0].text, "   界e\u{301}!");
        grid.feed(b"\x1b[?1049h\x1b[Halt");
        assert_eq!(grid.rows()[0][0].text, "alt");
        grid.feed(b"\x1b[?1049l");
        assert_eq!(grid.rows()[0][0].text, "   界e\u{301}!");
    }

    #[test]
    fn wheel_browses_history_and_bottom_resumes_live_output() {
        let mut g = Grid::new();
        g.resize(10, 3);
        g.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
        assert_eq!(g.rows()[0][0].text, "three");
        assert!(g.wheel(2, 0, 0).is_empty());
        assert_eq!(g.rows()[0][0].text, "one");
        assert_eq!(g.cursor(), None);
        assert!(g.wheel(-1, 0, 0).is_empty());
        assert_eq!(g.rows()[0][0].text, "two");
        g.feed(b"\r\nsix");
        assert_eq!(g.rows()[0][0].text, "two");
        g.bottom();
        assert_eq!(g.rows()[2][0].text, "six");
        assert_eq!(g.cursor(), Some((3, 2)));
        g.feed(b"\r\nseven");
        assert_eq!(g.rows()[2][0].text, "seven");
    }

    #[test]
    fn alternate_screen_wheel_preserves_primary_history() {
        let mut g = Grid::new();
        g.resize(10, 3);
        g.feed(b"one\r\ntwo\r\nthree\r\nfour\x1b[?1049h\x1b[Halt");
        let alt = g.rows();
        assert_eq!(alt[0][0].text, "alt");
        assert!(g.wheel(2, 0, 0).is_empty());
        assert_eq!(g.rows(), alt);
        g.feed(b"\x1b[?1002h\x1b[?1006h");
        assert_eq!(g.wheel(-1, 9, 2), b"\x1b[<65;10;3M");
        g.feed(b"\x1b[?1002l\x1b[?1006l\x1b[?1049l");
        assert_eq!(g.rows()[0][0].text, "two");
        assert!(g.wheel(1, 0, 0).is_empty());
        assert_eq!(g.rows()[0][0].text, "one");
    }

    #[test]
    fn buttons_are_reported_only_as_the_program_asked() {
        let mut g = Grid::new();
        let mouse = |kind, cell| Mouse {
            kind,
            button: None,
            cell,
            edge: 0,
            shift: false,
            shortcut: false,
            control: false,
            alt: false,
        };
        let left = Some(Button::Left);
        assert!(!g.tracking());
        assert!(g.mouse(&mouse(Kind::Down, (1, 1)), left).is_empty());
        g.feed(b"\x1b[?1000h\x1b[?1006h");
        assert!(g.tracking());
        assert_eq!(g.mouse(&mouse(Kind::Down, (1, 1)), left), b"\x1b[<0;2;2M");
        assert!(g.mouse(&mouse(Kind::Move, (2, 1)), left).is_empty());
        assert_eq!(g.mouse(&mouse(Kind::Up, (2, 1)), left), b"\x1b[<0;3;2m");
        let right = Some(Button::Right);
        assert_eq!(g.mouse(&mouse(Kind::Down, (0, 0)), right), b"\x1b[<2;1;1M");
        g.feed(b"\x1b[?1002h");
        assert_eq!(g.mouse(&mouse(Kind::Move, (5, 1)), left), b"\x1b[<32;6;2M");
        assert!(g.mouse(&mouse(Kind::Move, (5, 1)), left).is_empty());
        assert!(g.mouse(&mouse(Kind::Move, (6, 1)), None).is_empty());
        g.feed(b"\x1b[?1003h");
        assert_eq!(g.mouse(&mouse(Kind::Move, (7, 1)), None), b"\x1b[<35;8;2M");
    }

    #[test]
    fn a_link_covers_exactly_its_text() {
        let mut g = Grid::new();
        g.feed(b"a \x1b]8;;https://e.x/y\x1b\\here\x1b]8;;\x1b\\ b");
        assert_eq!(g.link((1, 0)), None);
        assert_eq!(g.link((2, 0)).as_deref(), Some("https://e.x/y"));
        assert_eq!(g.link((5, 0)).as_deref(), Some("https://e.x/y"));
        assert_eq!(g.link((6, 0)), None);
        assert_eq!(g.link((0, 999)), None);
    }

    #[test]
    fn legacy_mouse_octets_cannot_disconnect_a_utf8_session() {
        let mut g = Grid::new();
        g.feed(b"\x1b[?1000h");
        assert!(g.wheel(1, 100, 0).is_empty());
        g.feed(b"\x1b[?1006h");
        assert_eq!(g.wheel(1, 100, 0), b"\x1b[<64;101;1M");
    }

    #[test]
    fn pi_mouse_tracking_routes_wheel_without_scrolling_history() {
        let mut g = Grid::new();
        g.resize(10, 3);
        g.feed(b"one\r\ntwo\r\nthree\r\nfour\x1b[?1000h\x1b[?1006h");
        let screen = g.rows();
        assert!(g.wheel(0, 2, 1).is_empty());
        assert_eq!(
            g.modified_wheel(1, 2, 1, true, false, false),
            b"\x1b[<68;3;2M"
        );
        assert_eq!(
            g.modified_wheel(1, 2, 1, false, true, false),
            b"\x1b[<80;3;2M"
        );
        assert_eq!(
            g.modified_wheel(-1, 2, 1, false, false, true),
            b"\x1b[<73;3;2M"
        );
        assert_eq!(g.wheel(2, 2, 1), b"\x1b[<64;3;2M\x1b[<64;3;2M");
        assert_eq!(g.wheel(-1, 0, 0), b"\x1b[<65;1;1M");
        assert!(g.wheel(i32::MIN, 0, 0).is_empty());
        assert_eq!(g.rows(), screen);
        g.feed(b"\x1b[?1006l");
        assert_eq!(g.wheel(1, 0, 0), b"\x1b[M`!!");
        g.feed(b"\x1b[?1000l\x1b[?1003h\x1b[?1006h");
        assert_eq!(g.wheel(1, 0, 0), b"\x1b[<64;1;1M");
        // SGR format alone does not request mouse reports.
        g.feed(b"\x1b[?1003l");
        assert!(g.wheel(1, 0, 0).is_empty());
        assert_eq!(g.rows()[0][0].text, "one");
    }

    #[test]
    fn modes_follow_split_output() {
        let mut g = Grid::new();
        g.feed(b"abc\x1b[?200");
        assert_eq!(g.cursor(), Some((3, 0)));
        assert!(!g.mode(2004));
        g.feed(b"4h\x1b[?25l");
        assert!(g.mode(2004));
        assert_eq!(g.cursor(), None);
    }

    #[test]
    fn resize_reflows_and_tracks_viewport() {
        let mut g = Grid::new();
        g.feed(b"abcdef");
        g.resize(4, 3);
        let rows = g.rows();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1][0].text, "ef");
        g.resize(120, 40);
        assert_eq!(g.rows()[0][0].text, "abcdef");
    }

    #[test]
    fn wraps_at_120_columns_and_reports_only_the_active_viewport() {
        let mut grid = Grid::new();
        grid.feed(&[b'x'; 121]);
        let rows = grid.rows();
        assert_eq!(rows[0][0].text.len(), 120);
        assert_eq!(rows[1][0].text, "x");
        for i in 1..=2500 {
            grid.feed(format!("\r\n{i}").as_bytes());
        }
        let rows = grid.rows();
        assert_eq!(rows.len(), 40);
        assert_eq!(rows[0][0].text, "2461");
        assert_eq!(rows[39][0].text, "2500");
        assert!(grid.wheel(1000, 0, 0).is_empty());
        assert_eq!(grid.rows()[0][0].text, "1461");
        assert!(grid.wheel(i32::MIN, 0, 0).is_empty());
        assert_eq!(grid.rows(), rows);
    }
}
