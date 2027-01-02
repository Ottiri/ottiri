//! Linux live terminal window for an application-owned transport.
//!
//! The transport owns connection, authorization, session lifetime, and terminal
//! query policy. This crate owns only the live Ghostty viewport and Slint input.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

#[cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]
pub mod accessibility;
pub mod link;
pub mod place;
mod pointer;
mod vt;

pub use link::{Link, Named};
pub use pointer::{Act, Button, Kind, Mouse};
use slint::{ComponentHandle, Model, ModelRc, VecModel, language::KeyEvent, platform::Key};
use std::{cell::RefCell, rc::Rc, time::Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use vt::Grid;
pub use vt::Paint;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    text: String,
    paint: Paint,
}

slint::slint! {
    #[edition = "1.19"]
    export { Terminal, CellRun } from "src/terminal.slint";
}

/// Maximum bytes accepted in one transport input operation.
pub const MAX_INPUT_BYTES: usize = 1024 * 1024;
/// Maximum UTF-8 byte length of pasted text.
///
/// Twelve bytes are reserved for the optional bracketed-paste markers, so the
/// complete encoded paste always fits within [`MAX_INPUT_BYTES`]. Paste must
/// also be nonempty, single-line text without control characters.
pub const MAX_PASTE_BYTES: usize = MAX_INPUT_BYTES - 12;
const MAX_CELLS: u32 = 1_000_000;
const INITIAL_SIZE: (u16, u16) = (120, 40);

/// Ordered events produced by a live terminal transport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Authoritative terminal dimensions. A valid size must precede output.
    Size(u16, u16),
    /// Ordered bytes from the terminal session.
    Output(Vec<u8>),
    /// The Host repeats the whole screen after a reconnect. Forget the old one; the next
    /// output needs a new size first.
    Reset,
    /// Human-readable connection or session state.
    Status(String),
    /// Final close reason. Input is disabled after this event.
    Closed(String),
}

/// Application-owned connection to one live terminal session.
///
/// `drain` is called on the Slint event thread after the wake function supplied
/// to `run` is invoked. Implementations must preserve event order. `input` is
/// never called after a `Closed` event and receives at most [`MAX_INPUT_BYTES`]
/// bytes per call from this library.
pub trait Transport {
    fn drain(&mut self) -> Vec<Event>;
    fn input(&mut self, data: &[u8]);
    /// Input of the mouse, which is worth nothing later: it goes now or not at all.
    fn pointer(&mut self, data: &[u8]) {
        self.input(data);
    }
    fn resize(&mut self, cols: u16, rows: u16);
}

fn model<T: Clone + 'static>(items: impl IntoIterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(items.into_iter().collect::<VecModel<_>>())
}

/// [`Session::status`] while there is nothing to report.
pub const CONNECTED: &str = "Connected";

/// Text to paint from one terminal column, in one style.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub column: i32,
    pub text: String,
    pub paint: Paint,
}

impl Span {
    /// Terminal columns this span covers.
    pub fn cells(&self) -> i32 {
        self.text.width() as i32
    }

    /// The filled parts of a block character: x, y, width and height in eighths of the cell.
    pub fn parts(&self) -> &'static [[i32; 4]] {
        const TOP: [i32; 4] = [0, 0, 8, 4];
        const BOTTOM: [i32; 4] = [0, 4, 8, 4];
        const LEFT: [i32; 4] = [0, 0, 4, 8];
        const RIGHT: [i32; 4] = [4, 0, 4, 8];
        const UP_LEFT: [i32; 4] = [0, 0, 4, 4];
        const UP_RIGHT: [i32; 4] = [4, 0, 4, 4];
        const DOWN_LEFT: [i32; 4] = [0, 4, 4, 4];
        const DOWN_RIGHT: [i32; 4] = [4, 4, 4, 4];
        match self.text.as_str() {
            "▀" => &[TOP],
            "▁" => &[[0, 7, 8, 1]],
            "▂" => &[[0, 6, 8, 2]],
            "▃" => &[[0, 5, 8, 3]],
            "▄" => &[BOTTOM],
            "▅" => &[[0, 3, 8, 5]],
            "▆" => &[[0, 2, 8, 6]],
            "▇" => &[[0, 1, 8, 7]],
            "█" => &[[0, 0, 8, 8]],
            "▉" => &[[0, 0, 7, 8]],
            "▊" => &[[0, 0, 6, 8]],
            "▋" => &[[0, 0, 5, 8]],
            "▌" => &[LEFT],
            "▍" => &[[0, 0, 3, 8]],
            "▎" => &[[0, 0, 2, 8]],
            "▏" => &[[0, 0, 1, 8]],
            "▐" => &[RIGHT],
            "▔" => &[[0, 0, 8, 1]],
            "▕" => &[[7, 0, 1, 8]],
            "▖" => &[DOWN_LEFT],
            "▗" => &[DOWN_RIGHT],
            "▘" => &[UP_LEFT],
            "▙" => &[LEFT, BOTTOM],
            "▚" => &[UP_LEFT, DOWN_RIGHT],
            "▛" => &[LEFT, TOP],
            "▜" => &[TOP, RIGHT],
            "▝" => &[UP_RIGHT],
            "▞" => &[UP_RIGHT, DOWN_LEFT],
            "▟" => &[RIGHT, BOTTOM],
            _ => &[],
        }
    }
}

// Keep ASCII runs together, but restart at a cell boundary after fallback glyphs.
fn spans(line: Vec<Run>) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut column = 0;
    for run in line {
        let mut push = |text: &str| {
            if !text.is_empty() {
                spans.push(Span {
                    column,
                    text: text.into(),
                    paint: run.paint,
                });
                column += text.width() as i32;
            }
        };
        let mut start = 0;
        if !run.text.is_ascii() {
            for (i, glyph) in run.text.grapheme_indices(true) {
                if !glyph.is_ascii() {
                    push(&run.text[start..i]);
                    push(glyph);
                    start = i + glyph.len();
                }
            }
        }
        push(&run.text[start..]);
    }
    spans
}

/// `wrapped`: whether a row continues the one above it. That is one line for a person.
fn selection(
    lines: &[Vec<Run>],
    cols: usize,
    (start, end): (usize, usize),
    wrapped: impl Fn(u16) -> bool,
) -> String {
    let mut text = String::new();
    for (i, line) in lines
        .iter()
        .enumerate()
        .take(end.div_ceil(cols))
        .skip(start / cols)
    {
        if i > start / cols && !wrapped(i as u16) {
            text.push('\n');
        }
        let mut column = i * cols;
        for run in line {
            for glyph in run.text.graphemes(true) {
                let next = column + glyph.width();
                if next > start && column < end {
                    text.push_str(glyph);
                }
                column = next;
            }
        }
    }
    text
}

/// Whether the Ctrl key is held, and the key of the system (Cmd, Windows). On a Mac Slint calls
/// Cmd `control` and Ctrl `meta`, so that a shortcut is one with Cmd there.
pub fn ctrl_and_system(event: &KeyEvent) -> (bool, bool) {
    let held = &event.modifiers;
    if cfg!(target_os = "macos") {
        (held.meta, held.control)
    } else {
        (held.control, held.meta)
    }
}

/// How many lines a distance in px is. A notch of a wheel is always 60 px (Slint's window
/// backend) and moves three lines; the text follows a finger, a row for a row.
fn lines_of(distance: f32, row: f32) -> f32 {
    const NOTCH: f32 = 60.;
    let notches = distance / NOTCH;
    if notches != 0. && notches.fract() == 0. {
        notches * 3.
    } else {
        distance / row.max(1.)
    }
}

fn key_bytes(event: &KeyEvent, application_cursor: bool) -> Vec<u8> {
    let text = event.text.as_str();
    let m = &event.modifiers;
    let (ctrl, system) = ctrl_and_system(event);
    if system {
        return vec![];
    }
    let Some(c) = text.chars().next() else {
        return vec![];
    };
    let is = |k: Key| c == char::from(k);
    let modifier = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(ctrl);
    for (key, suffix) in [
        (Key::UpArrow, "A"),
        (Key::DownArrow, "B"),
        (Key::RightArrow, "C"),
        (Key::LeftArrow, "D"),
        (Key::Home, "H"),
        (Key::End, "F"),
        (Key::Insert, "2~"),
        (Key::Delete, "3~"),
        (Key::PageUp, "5~"),
        (Key::PageDown, "6~"),
        (Key::F1, "P"),
        (Key::F2, "Q"),
        (Key::F3, "R"),
        (Key::F4, "S"),
        (Key::F5, "15~"),
        (Key::F6, "17~"),
        (Key::F7, "18~"),
        (Key::F8, "19~"),
        (Key::F9, "20~"),
        (Key::F10, "21~"),
        (Key::F11, "23~"),
        (Key::F12, "24~"),
    ] {
        if is(key) {
            return if modifier == 1 {
                let prefix = if matches!(key, Key::F1 | Key::F2 | Key::F3 | Key::F4)
                    || (application_cursor && !suffix.ends_with('~'))
                {
                    'O'
                } else {
                    '['
                };
                format!("\x1b{prefix}{suffix}")
            } else if let Some(n) = suffix.strip_suffix('~') {
                format!("\x1b[{n};{modifier}~")
            } else {
                format!("\x1b[1;{modifier}{suffix}")
            }
            .into_bytes();
        }
    }
    // On a Mac, Option writes characters: `@` on a German keyboard. With other keys it is Alt.
    let writes = cfg!(target_os = "macos")
        && !ctrl
        && !c.is_control()
        && !('\u{f700}'..='\u{f8ff}').contains(&c);
    let mut bytes = Vec::new();
    if m.alt && !writes {
        bytes.push(0x1b);
    }
    if is(Key::Return) {
        bytes.push(b'\r');
    } else if is(Key::Backspace) {
        bytes.push(if ctrl { 8 } else { 127 });
    } else if is(Key::Backtab) || (is(Key::Tab) && m.shift) {
        bytes.extend(b"\x1b[Z");
    } else if is(Key::Tab) || is(Key::Escape) {
        bytes.push(c as u8);
    } else if c.is_control() || ('\u{f700}'..='\u{f8ff}').contains(&c) {
        return vec![];
    } else if ctrl && text.len() == 1 {
        bytes.push(match c.to_ascii_uppercase() {
            ' ' => 0,
            '@'..='_' => c as u8 & 31,
            '?' => 127,
            _ => return vec![],
        });
    } else {
        bytes.extend(text.as_bytes());
    }
    bytes
}

/// The program would run each line of a paste as it arrives. A person decides on that.
pub const PASTE_LINES: &str = "Paste refused: the program would run each line at once";

/// `lines`: also several lines to a program that cannot tell a paste from typing.
fn paste_bytes(bracketed: bool, lines: bool, text: &str) -> Result<Vec<u8>, &'static str> {
    if text.is_empty() {
        return Err("Paste refused: empty text");
    }
    let breaks = |c: char| matches!(c, '\r' | '\n');
    if text
        .chars()
        .any(|c| c.is_control() && c != '\t' && !breaks(c))
    {
        return Err("Paste refused: the text holds control characters");
    }
    // A Tab makes a shell complete what is there, so it counts too.
    if !bracketed && !lines && text.contains(['\t', '\r', '\n']) {
        return Err(PASTE_LINES);
    }
    if text.len() > MAX_PASTE_BYTES {
        return Err("Paste refused: UTF-8 payload exceeds the 1 MiB input limit");
    }
    if bracketed {
        let mut bytes = Vec::with_capacity(text.len() + 12);
        bytes.extend_from_slice(b"\x1b[200~");
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        bytes.extend_from_slice(normalized.as_bytes());
        bytes.extend_from_slice(b"\x1b[201~");
        Ok(bytes)
    } else {
        Ok(text.replace("\r\n", "\r").replace('\n', "\r").into_bytes())
    }
}

/// The live state of one terminal, independent of any window.
///
/// Keep one per attached session. A hidden session still needs [`Session::drain`] so its
/// screen stays current, but only a visible one needs [`Session::lines`].
pub struct Session {
    transport: Box<dyn Transport>,
    grid: Grid,
    initialized: bool,
    /// The connection was replaced, and the screen is still the one from before.
    stale: bool,
    closed: bool,
    status: String,
    closed_reason: String,
    requested_size: (u16, u16),
    scroll: f32,
    presses: pointer::Presses,
    selected: Selected,
    /// What Shift+Enter sends. `None`: the same as Enter.
    pub shift_enter: Option<&'static str>,
}

/// What a person selected. The text is kept as it was: output goes on while they decide.
#[derive(Default)]
enum Selected {
    #[default]
    None,
    /// From and to, counted from the start of the marked row, with that many columns.
    Text(i64, i64, i64, String),
    /// The view still shows it.
    Dropped,
}

/// Convert a [`Span`] to the `CellRun` with its `CellPart`s that `slint!` generated in the calling crate.
#[macro_export]
macro_rules! cell_run {
    ($run:ident, $part:ident, $span:expr) => {{
        let span: $crate::Span = $span;
        let color = |rgb| slint::Color::from_argb_encoded(0xff00_0000 | rgb);
        $run {
            column: span.column,
            cells: span.cells(),
            ink: color(span.paint.rgb),
            fill: span.paint.fill.map_or(Default::default(), color),
            bold: span.paint.bold,
            italic: span.paint.italic,
            underline: span.paint.underline,
            strike: span.paint.strike,
            parts: match span.parts() {
                [] => Default::default(),
                parts => slint::ModelRc::new(slint::VecModel::from_iter(parts.iter().map(
                    |&[x, y, width, height]| $part {
                        x,
                        y,
                        width,
                        height,
                    },
                ))),
            },
            text: span.text.into(),
        }
    }};
}

impl Session {
    pub fn new(transport: Box<dyn Transport>) -> Self {
        Self {
            transport,
            grid: Grid::new(),
            initialized: false,
            stale: false,
            closed: false,
            status: CONNECTED.into(),
            closed_reason: String::new(),
            requested_size: (0, 0),
            scroll: 0.0,
            presses: Default::default(),
            selected: Selected::None,
            shift_enter: None,
        }
    }

    fn unselect(&mut self) {
        if matches!(self.selected, Selected::Text(..)) {
            self.selected = Selected::Dropped;
        }
    }

    /// Where the selection is now, as cell offsets of the viewport; outside of it when the
    /// text scrolled away. `None`: the view may leave it as it is.
    pub fn highlight(&mut self) -> Option<(i32, i32)> {
        if let Selected::Text(start, end, cols, _) = &self.selected {
            let at = |row: i64, cell: i64| (row * cols + cell).clamp(-(1 << 30), 1 << 30) as i32;
            if let Some(row) = self.grid.marked() {
                return Some((at(row, *start), at(row, *end)));
            }
            self.selected = Selected::Dropped;
        }
        matches!(self.selected, Selected::Dropped).then(|| {
            self.selected = Selected::None;
            (0, 0)
        })
    }

    /// The text to copy for a selection that the view shows. It is over then.
    pub fn copy(&mut self, cols: usize, start: i32, end: i32) -> String {
        match std::mem::take(&mut self.selected) {
            Selected::Text(_, _, _, text) => text,
            _ => self.selection(cols, start.into(), end.into()),
        }
    }

    /// Text that a program in this session put in the clipboard. Untrusted.
    pub fn copied(&mut self) -> Option<String> {
        self.grid.copied()
    }

    /// The window takes the mouse away in the middle of a press.
    pub fn let_go(&mut self) {
        self.presses.drag = None;
        self.presses.link = None;
        if let Some(button) = self.presses.reported.take() {
            let mouse = Mouse {
                kind: Kind::Up,
                button: Some(button),
                cell: self.presses.at,
                edge: 0,
                shift: false,
                shortcut: false,
                control: false,
                alt: false,
            };
            let report = self.grid.mouse(&mouse, Some(button));
            self.pointer(&report);
        }
    }

    /// The start of a drag, where its text is now.
    fn dragged(&mut self, cols: usize) -> Option<(i64, i64, u8)> {
        let (start, end, count) = self.presses.drag?;
        let moved = self.grid.marked()? * cols as i64;
        Some((start + moved, end + moved, count))
    }

    fn close(&mut self, reason: impl Into<String>) {
        if !self.closed {
            self.closed = true;
            self.closed_reason = reason.into();
            if self.closed_reason.is_empty() {
                self.closed_reason = "Connection closed".into();
            }
        }
    }

    fn apply_event(&mut self, event: Event) -> bool {
        if self.closed {
            return false;
        }
        match event {
            Event::Size(cols, rows) => {
                if cols == 0 || rows == 0 || u32::from(cols) * u32::from(rows) > MAX_CELLS {
                    self.close("Transport sent invalid terminal dimensions");
                    return true;
                }
                if std::mem::take(&mut self.stale) {
                    self.grid = Grid::new();
                    self.unselect();
                }
                self.grid.resize(cols, rows);
                self.initialized = true;
                true
            }
            Event::Output(bytes) => {
                if !self.initialized {
                    self.close("Transport output arrived before the initial terminal size");
                    return true;
                }
                self.grid.feed(&bytes);
                true
            }
            Event::Reset => {
                // The new screen can take long, or never come. Until then the old one is
                // the last output of this session.
                self.stale = true;
                self.initialized = false;
                // The program behind the new screen never saw the old press.
                self.presses = Default::default();
                // Whatever failed on the old connection says nothing about this one.
                self.status = CONNECTED.into();
                true
            }
            Event::Status(status) => {
                self.status = status;
                true
            }
            Event::Closed(reason) => {
                self.close(reason);
                true
            }
        }
    }

    /// Apply everything the transport received. `true`: something visible may have changed.
    pub fn drain(&mut self) -> bool {
        let events = self.transport.drain();
        let mut changed = false;
        for event in events {
            changed |= self.apply_event(event);
        }
        changed
    }

    fn input(&mut self, bytes: &[u8]) {
        if !self.closed && !bytes.is_empty() && bytes.len() <= MAX_INPUT_BYTES {
            self.transport.input(bytes);
        }
    }

    fn pointer(&mut self, bytes: &[u8]) {
        if !self.closed && !bytes.is_empty() && bytes.len() <= MAX_INPUT_BYTES {
            self.transport.pointer(bytes);
        }
    }

    /// Ask for a new size. A repeated size is not sent again.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let size = (cols, rows);
        if !self.closed && cols != 0 && rows != 0 && size != self.requested_size {
            self.requested_size = size;
            self.unselect();
            self.transport.resize(cols, rows);
        }
    }

    pub fn closed(&self) -> Option<&str> {
        self.closed.then_some(self.closed_reason.as_str())
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    /// Column and row, while the cursor is visible in the viewport.
    pub fn cursor(&self) -> Option<(u16, u16)> {
        self.grid.cursor()
    }

    /// The visible rows.
    pub fn lines(&mut self) -> Vec<Vec<Span>> {
        self.grid.rows().into_iter().map(spans).collect()
    }

    /// Text between two cell offsets of the viewport, also above and below it.
    pub fn selection(&mut self, cols: usize, start: i64, end: i64) -> String {
        if start >= end {
            return String::new();
        }
        let width = cols as i64;
        let (first, last) = (start.div_euclid(width), (end - 1).div_euclid(width));
        let (first, lines, wraps) = self.grid.read(first, last);
        let at = |cell: i64| (cell - first * width).max(0) as usize;
        selection(&lines, cols, (at(start), at(end)), |row| {
            wraps[usize::from(row)]
        })
    }

    /// The first row that is shown and the number of rows that fit, as shares of the whole
    /// history. `None`: everything is shown.
    pub fn place(&self) -> Option<(f32, f32)> {
        let ((total, top), shown) = (self.grid.place(), i64::from(self.grid.size().1));
        (total > shown).then(|| (top as f32 / total as f32, shown as f32 / total as f32))
    }

    /// Show the newest output again.
    pub fn follow(&mut self) {
        self.grid.bottom();
    }

    /// The person uses this view. When another viewer gave the session its size, take it back.
    pub fn claim(&mut self, cols: u16, rows: u16) {
        if self.initialized && self.grid.size() != (cols, rows) {
            self.requested_size = (0, 0);
            self.resize(cols, rows);
        }
    }

    /// The mouse holds a selection beyond the edge of the view. Positive lines go up.
    pub fn drag_past(&mut self, lines: i32) -> bool {
        let drags = !self.closed && self.presses.drag.is_some();
        if drags {
            self.grid.scroll(lines);
        }
        drags
    }

    /// Scroll by a distance as the window tells it, in px, where a row has the height `row`.
    pub fn scrolled(
        &mut self,
        distance: f32,
        row: f32,
        at: (u16, u16),
        keys: (bool, bool, bool),
    ) -> bool {
        self.wheel(lines_of(distance, row), at, keys)
    }

    /// Scroll by fractional lines. `false`: less than one line so far.
    pub fn wheel(
        &mut self,
        delta: f32,
        (col, row): (u16, u16),
        (shift, control, alt): (bool, bool, bool),
    ) -> bool {
        let total = self.scroll + delta;
        let lines = total.trunc() as i32;
        self.scroll = total - lines as f32;
        if lines == 0 || self.closed {
            return false;
        }
        if !shift && self.grid.wheel_keys() {
            let key = match (lines > 0, self.grid.mode(1)) {
                (true, false) => "\x1b[A",
                (true, true) => "\x1bOA",
                (false, false) => "\x1b[B",
                (false, true) => "\x1bOB",
            };
            let count = lines.unsigned_abs().min(1000) as usize;
            self.pointer(key.repeat(count).as_bytes());
            return true;
        }
        let bytes = self
            .grid
            .modified_wheel(lines, col, row, shift, control, alt);
        self.pointer(&bytes);
        true
    }

    /// What the text at a cell leads to: an OSC 8 link, or an address or path that is printed.
    /// Untrusted.
    fn link(&mut self, cell: (u16, u16), cols: usize) -> Option<Link> {
        if let Some(url) = self.grid.link(cell) {
            return Some(match link::from_url(&url) {
                Some(path) => Link::File(Named {
                    said: path.clone(),
                    paths: vec![path],
                    printed: false,
                }),
                None => Link::Web(url),
            });
        }
        let rows = self.grid.rows();
        let wrapped = |row| self.grid.wrapped(row);
        let web = pointer::artifact(&rows, cols, cell)
            .or_else(|| pointer::address(&rows, cols, cell, wrapped))
            .map(Link::Web);
        // A program that uses the mouse keeps its own Ctrl+click on a mere name.
        let tracking = !self.closed && self.grid.tracking();
        let file = || {
            let file = link::file(&rows, cols, cell, wrapped);
            file.filter(|file| !tracking || file.paths.iter().any(|path| path.contains('/')))
        };
        web.or_else(|| file().map(Link::File))
    }

    /// Whether a Ctrl+click at a cell opens something.
    pub fn leads(&mut self, cell: (u16, u16), cols: usize) -> bool {
        self.link(cell, cols).is_some()
    }

    fn word(&mut self, cols: usize, cell: (u16, u16)) -> (i64, i64) {
        let (start, end) = pointer::word(&self.grid.rows(), cols, cell);
        (start as i64, end as i64)
    }

    /// Handle one mouse event in a viewport of `cols` columns. Ctrl+click (Cmd+click on a
    /// Mac) opens a link.
    /// Otherwise a program that asked for the mouse gets it, unless Shift is held.
    pub fn mouse(&mut self, mouse: &Mouse, cols: usize) -> Act {
        use Button::{Left, Middle, Right};
        match mouse.kind {
            Kind::Down => {
                self.presses.drag = None;
                self.unselect();
                self.presses.link = match mouse.button {
                    Some(Left) if mouse.shortcut => self.link(mouse.cell, cols),
                    _ => None,
                };
                if self.presses.link.is_some() {
                    return Act::Nothing;
                }
                if !self.closed && !mouse.shift && self.grid.tracking() {
                    // A second button does not take over: the program still waits for the first.
                    if self.presses.reported.is_none() {
                        self.presses.reported = mouse.button;
                    }
                    self.presses.at = mouse.cell;
                    let report = self.grid.mouse(mouse, mouse.button);
                    self.pointer(&report);
                    return Act::Select(0, 0);
                }
                match mouse.button {
                    Some(Left) => {
                        let count = self.presses.count(mouse.cell, Instant::now());
                        let base = i64::from(mouse.cell.1) * cols as i64;
                        let (start, end) = match count {
                            1 => (mouse.edge as i64, mouse.edge as i64),
                            2 => self.word(cols, mouse.cell),
                            _ => (base, base + cols as i64),
                        };
                        // The view gets the new selection from here.
                        self.selected = Selected::None;
                        // The drag counts from the marked row.
                        if self.grid.mark(mouse.cell.1) {
                            self.presses.drag = Some((start - base, end - base, count));
                        }
                        Act::Select(start, end)
                    }
                    Some(Middle) => Act::PasteSelection,
                    Some(Right) => Act::Paste,
                    None => Act::Nothing,
                }
            }
            Kind::Move => {
                if let Some((start, end, count)) = self.dragged(cols) {
                    let row = i64::from(mouse.cell.1) * cols as i64;
                    let (first, last) = match count {
                        1 => return Act::Select(start, mouse.edge as i64),
                        2 => self.word(cols, mouse.cell),
                        _ => (row, row + cols as i64),
                    };
                    return Act::Select(start.min(first), end.max(last));
                }
                let reported = self.presses.reported;
                self.presses.at = mouse.cell;
                if !self.closed && (reported.is_some() || !mouse.shift) && self.grid.tracking() {
                    let report = self.grid.mouse(mouse, reported);
                    self.pointer(&report);
                }
                Act::Nothing
            }
            // The window lost the mouse.
            Kind::Up if mouse.button.is_none() => {
                self.let_go();
                Act::Nothing
            }
            Kind::Up => {
                if let Some(link) = self.presses.link.take() {
                    return match self.link(mouse.cell, cols) == Some(link.clone()) {
                        true => Act::Link(link),
                        false => Act::Nothing,
                    };
                }
                if self.presses.reported.is_some() {
                    if self.presses.reported == mouse.button {
                        self.presses.reported = None;
                    }
                    let report = self.grid.mouse(mouse, mouse.button);
                    self.pointer(&report);
                    return Act::Nothing;
                }
                let dragged = self.dragged(cols);
                self.presses.drag = None;
                let edge = mouse.edge as i64;
                match dragged {
                    Some((start, _, 1)) if start == edge => Act::Nothing,
                    Some((start, end, count)) => {
                        let (start, end) = match count {
                            1 => (start.min(edge), start.max(edge)),
                            2 => {
                                let word = self.word(cols, mouse.cell);
                                (start.min(word.0), end.max(word.1))
                            }
                            _ => {
                                let row = i64::from(mouse.cell.1) * cols as i64;
                                (start.min(row), end.max(row + cols as i64))
                            }
                        };
                        let text = self.selection(cols, start, end);
                        if let (false, Some(row)) = (text.is_empty(), self.grid.marked()) {
                            let at = |cell: i64| cell - row * cols as i64;
                            self.selected =
                                Selected::Text(at(start), at(end), cols as i64, text.clone());
                        }
                        Act::Selected(text)
                    }
                    None => Act::Nothing,
                }
            }
        }
    }

    /// Send text that the window made itself, as if it was typed.
    pub fn type_text(&mut self, text: &str) {
        self.grid.bottom();
        self.status = CONNECTED.into();
        self.input(text.as_bytes());
    }

    /// Hand a file to the program. Agents attach an image whose path is pasted, not typed.
    pub fn give_file(&mut self, path: &str) {
        let path = as_word(path);
        if self.grid.mode(2004) {
            self.paste(&path, false);
        }
        self.type_text(&match self.grid.mode(2004) {
            true => " ".into(),
            false => path + " ",
        });
    }

    /// Send a key press. `false`: it has no terminal meaning.
    pub fn key(&mut self, event: &KeyEvent) -> bool {
        if self.closed {
            return false;
        }
        let shifted = |key: Key| {
            let held = &event.modifiers;
            held.shift
                && !(held.control || held.alt || held.meta)
                && event.text.starts_with(char::from(key))
        };
        // A full-screen program has no history here, so it gets the keys.
        if !self.grid.alternate() {
            let page = i32::from(self.grid.size().1.max(2)) - 1;
            for (key, lines) in [
                (Key::PageUp, page),
                (Key::PageDown, -page),
                (Key::Home, i32::MAX),
                (Key::End, -i32::MAX),
            ] {
                if shifted(key) {
                    self.grid.scroll(lines);
                    return true;
                }
            }
        }
        let bytes = match self.shift_enter {
            Some(keys) if shifted(Key::Return) => keys.into(),
            _ => key_bytes(event, self.grid.mode(1)),
        };
        if bytes.is_empty() {
            return false;
        }
        self.unselect();
        self.grid.bottom();
        // An earlier refusal is over. Sending may report a new one.
        self.status = CONNECTED.into();
        self.input(&bytes);
        true
    }

    /// Send pasted text, or explain in the status why it was refused.
    /// [`PASTE_LINES`] is the reason that a person can overrule with `lines`.
    pub fn paste(&mut self, text: &str, lines: bool) {
        if self.closed {
            return;
        }
        self.unselect();
        match paste_bytes(self.grid.mode(2004), lines, text) {
            Ok(bytes) => {
                self.grid.bottom();
                self.status = CONNECTED.into();
                self.input(&bytes);
            }
            Err(reason) => self.status = reason.into(),
        }
    }

    fn render(&mut self, ui: &Terminal) {
        if let Some((x, y)) = self.cursor() {
            ui.set_cursor_column(x.into());
            ui.set_cursor_row(y.into());
        } else {
            ui.set_cursor_column(-1);
        }
        ui.set_lines(model(self.lines().into_iter().map(|line| {
            model(
                line.into_iter()
                    .map(|span| cell_run!(CellRun, CellPart, span)),
            )
        })));
        if let Some((anchor, extent)) = self.highlight() {
            ui.set_anchor(anchor);
            ui.set_extent(extent);
        }
        let (top, share) = self.place().unwrap_or((0., 1.));
        ui.set_scroll_top(top);
        ui.set_scroll_share(share);
        ui.set_status(self.status.as_str().into());
        ui.set_closed_reason(self.closed_reason.as_str().into());
        ui.set_closed(self.closed);
        ui.invoke_accessibility_update();
    }
}

impl accessibility::Accessible for Terminal {
    fn screen(&self) -> accessibility::Screen {
        let cell = |x: i32, y: i32| Some((usize::try_from(x).ok()?, usize::try_from(y).ok()?));
        accessibility::Screen {
            title: self.get_window_title().into(),
            status: if self.get_closed() {
                format!("Closed: {}", self.get_closed_reason())
            } else {
                self.get_status().into()
            },
            closed: self.get_closed(),
            size: (self.get_columns() as usize, self.get_rows() as usize),
            lines: self
                .get_lines()
                .iter()
                .map(|line| line.iter().map(|run| run.text.to_string()).collect())
                .collect(),
            cursor: cell(self.get_cursor_column(), self.get_cursor_row()),
            selection: (
                self.get_anchor().max(0) as usize,
                self.get_extent().max(0) as usize,
            ),
            origin: (0.0, 0.0),
            cell: (self.get_cell_width(), self.get_cell_height()),
        }
    }
    fn focused(&self) -> bool {
        self.get_terminal_focused()
    }
    fn select(&self, anchor: usize, extent: usize) {
        self.set_anchor(anchor as i32);
        self.set_extent(extent as i32);
    }
    fn changed(&self) {
        self.invoke_accessibility_update();
    }
    fn on_changed(&self, handler: impl FnMut() + 'static) {
        self.on_accessibility_update(handler);
    }
}

/// A mouse event as `TerminalView` reports it.
pub fn mouse(
    kind: i32,
    button: i32,
    (col, row): (i32, i32),
    edge: i32,
    (shift, shortcut, control, alt): (bool, bool, bool, bool),
) -> Mouse {
    Mouse {
        kind: match kind {
            0 => Kind::Down,
            1 => Kind::Up,
            _ => Kind::Move,
        },
        button: match button {
            1 => Some(Button::Left),
            2 => Some(Button::Right),
            3 => Some(Button::Middle),
            _ => None,
        },
        cell: (col as u16, row as u16),
        edge: edge as usize,
        shift,
        shortcut,
        control,
        alt,
    }
}

/// Open one Linux Slint software-rendered terminal window.
///
/// `connect` is called exactly once. It receives a thread-safe wake function
/// that schedules `Transport::drain` on Slint's event thread. The application
/// remains responsible for creating or attaching the session and for all
/// connection authority.
pub fn run(
    title: &str,
    connect: impl FnOnce(
        Box<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn Transport>, Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("SLINT_BACKEND").is_none() {
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .renderer_name("software".into())
            .select()?;
    }

    let ui = Terminal::new()?;
    ui.set_window_title(title.into());
    ui.set_status("Connecting…".into());
    accessibility::attach(&ui);

    let weak = ui.as_weak();
    let transport = connect(Box::new(move || {
        let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_drain());
    }))?;
    let session = Rc::new(RefCell::new(Session::new(transport)));

    ui.on_drain({
        let session = session.clone();
        let weak = ui.as_weak();
        move || {
            let ui = weak.unwrap();
            let mut session = session.borrow_mut();
            if session.drain() {
                session.render(&ui);
            }
        }
    });
    ui.on_wheel({
        let session = session.clone();
        let weak = ui.as_weak();
        move |distance, height, col, row, shift, control, alt| {
            let mut session = session.borrow_mut();
            let at = (col as u16, row as u16);
            if session.scrolled(distance, height, at, (shift, control, alt)) {
                session.render(&weak.unwrap());
            }
        }
    });
    ui.on_mouse({
        let session = session.clone();
        let weak = ui.as_weak();
        move |kind, button, col, row, edge, shift, shortcut, control, alt| {
            let ui = weak.unwrap();
            let mouse = mouse(
                kind,
                button,
                (col, row),
                edge,
                (shift, shortcut, control, alt),
            );
            // Without a workspace there is no clipboard for the mouse and nothing opens links.
            if let Act::Select(anchor, extent) = session
                .borrow_mut()
                .mouse(&mouse, ui.get_columns() as usize)
            {
                ui.set_anchor(anchor as i32);
                ui.set_extent(extent as i32);
            }
        }
    });
    ui.on_follow({
        let session = session.clone();
        let weak = ui.as_weak();
        move || {
            let mut session = session.borrow_mut();
            session.follow();
            session.render(&weak.unwrap());
        }
    });
    ui.on_drag_past({
        let session = session.clone();
        let weak = ui.as_weak();
        move |lines| {
            let mut session = session.borrow_mut();
            if session.drag_past(lines) {
                session.render(&weak.unwrap());
            }
        }
    });
    ui.on_resize({
        let session = session.clone();
        move |cols, rows| session.borrow_mut().resize(cols as u16, rows as u16)
    });
    ui.on_selection({
        let session = session.clone();
        let weak = ui.as_weak();
        move |start, end| {
            let cols = weak.unwrap().get_columns() as usize;
            session.borrow_mut().copy(cols, start, end).into()
        }
    });
    ui.on_key({
        let session = session.clone();
        let weak = ui.as_weak();
        move |key| {
            let mut session = session.borrow_mut();
            if session.key(&key) {
                session.render(&weak.unwrap());
            }
        }
    });
    ui.on_paste({
        let session = session.clone();
        let weak = ui.as_weak();
        move |text| {
            let mut session = session.borrow_mut();
            session.paste(&text, false);
            session.render(&weak.unwrap());
        }
    });

    {
        let mut session = session.borrow_mut();
        session.resize(INITIAL_SIZE.0, INITIAL_SIZE.1);
        session.drain();
        session.render(&ui);
    }
    ui.show()?;
    Ok(slint::run_event_loop()?)
}

/// A path as one word for a shell or an agent.
pub fn as_word(path: &str) -> String {
    // Each of these ends a word or begins something else in one of the shells.
    let odd = |c: char| c.is_whitespace() || "&();,'".contains(c);
    match path.contains(odd) {
        true => format!("\"{path}\""),
        false => path.to_owned(),
    }
}

#[cfg(test)]
#[path = "lib_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;
    use slint::SharedString;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Recording {
        events: Vec<Event>,
        input: Vec<Vec<u8>>,
        sizes: Vec<(u16, u16)>,
    }

    struct Fake(Arc<Mutex<Recording>>);

    impl Transport for Fake {
        fn drain(&mut self) -> Vec<Event> {
            std::mem::take(&mut self.0.lock().unwrap().events)
        }

        fn input(&mut self, data: &[u8]) {
            self.0.lock().unwrap().input.push(data.to_vec());
        }

        fn resize(&mut self, cols: u16, rows: u16) {
            self.0.lock().unwrap().sizes.push((cols, rows));
        }
    }

    #[test]
    fn live_keys_are_terminal_bytes_not_local_shortcuts() {
        let mut event = KeyEvent::default();
        for (key, bytes) in [
            (Key::Return, "\r"),
            (Key::Backspace, "\x7f"),
            (Key::Tab, "\t"),
            (Key::Escape, "\x1b"),
            (Key::F1, "\x1bOP"),
            (Key::F6, "\x1b[17~"),
            (Key::F7, "\x1b[18~"),
            (Key::UpArrow, "\x1b[A"),
            (Key::AltGr, ""),
        ] {
            event.text = key.into();
            assert_eq!(key_bytes(&event, false), bytes.as_bytes());
        }
        event.text = Key::UpArrow.into();
        assert_eq!(key_bytes(&event, true), b"\x1bOA");
        event.text = "ö".into();
        assert_eq!(key_bytes(&event, false), "ö".as_bytes());
        // Ctrl is the key with that name, also on a Mac. Cmd belongs to the window.
        let mac = cfg!(target_os = "macos");
        (event.modifiers.control, event.modifiers.meta) = (mac, !mac);
        event.text = "c".into();
        assert_eq!(key_bytes(&event, false), b"");
        (event.modifiers.control, event.modifiers.meta) = (!mac, mac);
        assert_eq!(key_bytes(&event, false), b"\x03");
        event.text = Key::LeftArrow.into();
        assert_eq!(key_bytes(&event, false), b"\x1b[1;5D");
        event.modifiers.shift = true;
        event.text = Key::Delete.into();
        assert_eq!(key_bytes(&event, false), b"\x1b[3;6~");

        // With Alt a key is another one: in an agent Alt+Enter is a new line and does not send.
        (event.modifiers.control, event.modifiers.meta) = (false, false);
        event.modifiers.alt = true;
        for (shift, text, bytes) in [
            (false, SharedString::from(Key::Return), "\x1b\r"),
            (false, Key::Backspace.into(), "\x1b\x7f"),
            (false, "b".into(), "\x1bb"),
            (false, ".".into(), "\x1b."),
            (true, "B".into(), "\x1bB"),
            (false, Key::LeftArrow.into(), "\x1b[1;3D"),
        ] {
            // On a Mac, Option writes characters.
            let writes = mac && !text.starts_with(|c: char| c.is_control() || c > '\u{f6ff}');
            let bytes = if writes { &bytes[1..] } else { bytes };
            event.modifiers.shift = shift;
            event.text = text;
            assert_eq!(key_bytes(&event, false), bytes.as_bytes());
        }
        event.text = "@".into();
        let typed: &[u8] = if mac { b"@" } else { b"\x1b@" };
        assert_eq!(key_bytes(&event, false), typed);
    }

    /// A session of 20 x 5 cells that shows `text`, and what it does.
    fn showing(text: &str) -> (Session, Arc<Mutex<Recording>>) {
        let recording = Arc::<Mutex<Recording>>::default();
        let mut session = Session::new(Box::new(Fake(recording.clone())));
        session.apply_event(Event::Size(20, 5));
        session.apply_event(Event::Output(text.into()));
        (session, recording)
    }

    fn at(kind: i32, col: i32, row: i32) -> Mouse {
        let button = if kind == 2 { 0 } else { 1 };
        mouse(
            kind,
            button,
            (col, row),
            row * 20 + col,
            (false, false, false, false),
        )
    }

    fn sent(recording: &Mutex<Recording>) -> String {
        let input = std::mem::take(&mut recording.lock().unwrap().input);
        String::from_utf8(input.concat()).unwrap()
    }

    #[test]
    fn a_selection_stays_with_its_text() {
        let (mut session, _) = showing("one\r\ntwo\r\nthree\r\nfour\r\nfive");
        session.mouse(&at(0, 0, 1), 20);
        session.mouse(&at(2, 2, 1), 20);
        // The text moves up a line during the drag, and further after it.
        session.apply_event(Event::Output("\r\nsix".into()));
        assert_eq!(session.mouse(&at(1, 3, 0), 20), Act::Selected("two".into()));
        assert_eq!(session.highlight(), Some((0, 3)));
        session.apply_event(Event::Output("\r\nseven\r\neight".into()));
        assert_eq!(session.highlight(), Some((-40, -37)));
        session.wheel(2., (0, 0), (false, false, false));
        assert_eq!(session.highlight(), Some((0, 3)));
        assert_eq!(session.copy(20, 0, 3), "two");
        assert_eq!(session.highlight(), None);

        session.mouse(&at(0, 0, 1), 20);
        session.mouse(&at(1, 3, 1), 20);
        let mut key = KeyEvent::default();
        key.text = "x".into();
        assert!(session.key(&key));
        assert_eq!(session.highlight(), Some((0, 0)), "typing ends a selection");
        assert_eq!(session.highlight(), None);
    }

    #[test]
    fn a_selection_reaches_into_the_history() {
        let text: Vec<_> = (0..40).map(|n| format!("line {n}")).collect();
        let (mut session, _) = showing(&text.join("\r\n"));
        // From line 38 up past the edge. The view follows.
        session.mouse(&at(0, 7, 3), 20);
        assert!(session.drag_past(20));
        assert_eq!(session.mouse(&at(2, 0, 0), 20), Act::Select(467, 0));
        let Act::Selected(text) = session.mouse(&at(1, 0, 0), 20) else {
            panic!("nothing selected");
        };
        assert_eq!(text.lines().count(), 24);
        assert!(text.starts_with("line 15\nline 16\n") && text.ends_with("\nline 38"));
        // Reading it left the view where it was, and following the output still works.
        assert_eq!(session.lines()[0][0].text, "line 15");
        session.grid.bottom();
        assert_eq!(session.selection(20, -40, 7), "line 33\nline 34\nline 35");
        session.apply_event(Event::Output("\r\nlast".into()));
        assert_eq!(session.lines()[4][0].text, "last");
        assert!(!session.drag_past(1), "no button is held");
    }

    #[test]
    fn shift_and_page_keys_browse_the_history() {
        let (mut session, recording) = showing(&"x\r\n".repeat(30));
        let mut key = KeyEvent::default();
        key.modifiers.shift = true;
        key.text = Key::PageUp.into();
        assert!(session.key(&key));
        assert_eq!((session.cursor(), sent(&recording).as_str()), (None, ""));
        key.text = Key::PageDown.into();
        session.key(&key);
        assert_eq!(session.cursor(), Some((0, 4)));
        assert_eq!(session.place(), Some((26. / 31., 5. / 31.)));
        key.text = Key::Home.into();
        session.key(&key);
        assert_eq!(session.place(), Some((0., 5. / 31.)));
        key.text = Key::End.into();
        session.key(&key);
        assert_eq!(session.cursor(), Some((0, 4)));
        key.text = Key::PageDown.into();
        session.apply_event(Event::Output("\x1b[?1049h".into()));
        session.key(&key);
        assert_eq!(
            (sent(&recording).as_str(), session.place()),
            ("\x1b[6;2~", None)
        );
    }

    #[test]
    fn a_view_takes_its_size_back() {
        let (mut session, recording) = showing("");
        let sizes = || std::mem::take(&mut recording.lock().unwrap().sizes);
        session.resize(20, 5);
        session.claim(20, 5);
        assert_eq!(sizes(), [(20, 5)]);
        session.apply_event(Event::Size(90, 64));
        session.resize(20, 5);
        assert_eq!(sizes(), []);
        session.claim(20, 5);
        assert_eq!(sizes(), [(20, 5)]);
        // A press below the last row of a small screen selects nothing.
        session.apply_event(Event::Size(20, 2));
        for kind in [0, 1, 0, 2, 1] {
            session.mouse(&at(kind, 3, 4), 20);
        }
    }

    #[test]
    fn the_wheel_moves_a_full_screen_program_without_the_mouse() {
        let (mut session, recording) = showing("\x1b[?1049h");
        let plain = (false, false, false);
        session.wheel(2., (0, 0), plain);
        assert_eq!(sent(&recording), "\x1b[A\x1b[A");
        session.apply_event(Event::Output("\x1b[?1h".into()));
        session.wheel(-1., (0, 0), plain);
        assert_eq!(sent(&recording), "\x1bOB");
        session.apply_event(Event::Output("\x1b[?1007l".into()));
        session.wheel(-1., (0, 0), plain);
        session.apply_event(Event::Output("\x1b[?1007h\x1b[?1049l".into()));
        session.wheel(-1., (0, 0), plain);
        assert_eq!(sent(&recording), "");
    }

    #[test]
    fn a_program_can_copy_but_not_read_the_clipboard() {
        let (mut session, recording) = showing("\x1b]52;c;aGVsbG8=\x07");
        assert_eq!(session.copied().as_deref(), Some("hello"));
        assert_eq!(session.copied(), None);
        session.apply_event(Event::Output("\x1b]52;c;?\x07".into()));
        assert_eq!((session.copied(), sent(&recording)), (None, String::new()));
    }

    #[test]
    fn a_lost_mouse_releases_the_button() {
        let (mut session, recording) = showing("\x1b[?1003h\x1b[?1006h");
        session.mouse(&at(0, 1, 1), 20);
        session.mouse(&at(2, 4, 2), 20);
        sent(&recording);
        session.mouse(&mouse(1, 0, (9, 4), 0, (false, false, false, false)), 20);
        assert_eq!(sent(&recording), "\x1b[<0;5;3m");
        session.mouse(&at(2, 5, 2), 20);
        assert_eq!(sent(&recording), "\x1b[<35;6;3M", "no button is held");
    }

    #[test]
    fn shift_enter_is_its_own_key_where_the_program_knows_it() {
        let (mut session, recording) = showing("");
        let mut key = KeyEvent::default();
        key.text = Key::Return.into();
        key.modifiers.shift = true;
        session.key(&key);
        assert_eq!(sent(&recording), "\r");
        session.shift_enter = Some("\x1b[13;2u");
        session.key(&key);
        key.modifiers.shift = false;
        session.key(&key);
        assert_eq!(sent(&recording), "\x1b[13;2u\r");
    }

    #[test]
    fn several_lines_need_a_decision_without_bracketed_paste() {
        let (mut session, recording) = showing("");
        session.paste("one\r\ntwo\n", false);
        assert_eq!(
            (session.status(), sent(&recording).as_str()),
            (PASTE_LINES, "")
        );
        session.paste("one\r\ntwo\n", true);
        assert_eq!(sent(&recording), "one\rtwo\r");
        session.paste("a\x1bb", true);
        assert_eq!(sent(&recording), "");
    }

    #[test]
    fn rendering_and_copy_use_terminal_columns_across_runs() {
        let mut grid = Grid::new();
        grid.feed("a界e\u{301}\x1b[31mb\r\nnext".as_bytes());
        let lines = grid.rows();
        let row = spans(lines[0].clone());
        assert_eq!(row.last().unwrap().column, 4);
        assert_eq!(selection(&lines, 120, (2, 4), |_| false), "界e\u{301}");
        assert_eq!(selection(&lines, 120, (4, 122), |_| false), "b\nne");
    }

    #[test]
    fn multiline_requires_bracketing_and_never_accepts_injected_terminators() {
        assert_eq!(
            paste_bytes(true, false, "a\r\nb\rc\td").unwrap(),
            b"\x1b[200~a\nb\nc\td\x1b[201~"
        );
        for bad in ["\x1b[201~", "\u{9b}201~", "\x7f", "\0", "\x03"] {
            assert!(paste_bytes(true, false, bad).is_err());
        }
        for bad in ["input\n", "input\r", "a\tb"] {
            assert!(paste_bytes(false, false, bad).is_err());
        }
    }
    #[test]
    fn large_utf8_paste_is_complete_and_bracketed_without_splitting() {
        let text = "界".repeat(MAX_PASTE_BYTES / 3);
        let bytes = paste_bytes(true, false, &text).unwrap();
        assert!(bytes.starts_with(b"\x1b[200~"));
        assert!(bytes.ends_with(b"\x1b[201~"));
        assert_eq!(&bytes[6..bytes.len() - 6], text.as_bytes());
        assert!(bytes.len() <= MAX_INPUT_BYTES);
        assert!(paste_bytes(false, false, "line\nnext").is_err());
        assert!(paste_bytes(false, false, &(text + "界")).is_err());
    }

    #[test]
    fn ordered_status_and_closed_events_are_visible_state_and_disable_input() {
        let recording = Arc::new(Mutex::new(Recording {
            events: vec![
                Event::Size(80, 24),
                Event::Output(b"ready".to_vec()),
                Event::Status("Reconnecting".into()),
                Event::Closed("Session ended".into()),
            ],
            ..Recording::default()
        }));
        let mut session = Session::new(Box::new(Fake(recording.clone())));
        assert!(session.drain());
        assert_eq!(session.status, "Reconnecting");
        assert_eq!(session.closed_reason, "Session ended");
        assert!(session.closed);
        session.input(b"ignored");
        session.resize(90, 30);
        let recording = recording.lock().unwrap();
        assert!(recording.input.is_empty());
        assert!(recording.sizes.is_empty());
    }

    #[test]
    fn output_before_size_closes_with_protocol_error() {
        let recording = Arc::new(Mutex::new(Recording {
            events: vec![Event::Output(b"too soon".to_vec())],
            ..Recording::default()
        }));
        let mut session = Session::new(Box::new(Fake(recording)));
        session.drain();
        assert!(session.closed);
        assert!(
            session
                .closed_reason
                .contains("before the initial terminal size")
        );
    }
}
