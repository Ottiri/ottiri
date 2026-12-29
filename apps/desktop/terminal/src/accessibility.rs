//! Slint's built-in adapter emits text runs only for an editor. The live
//! terminal instead owns one read-only AT-SPI Text object for the viewport.
use accesskit::{
    Action, ActionData, ActionHandler, ActionRequest, ActivationHandler, Affine,
    DeactivationHandler, Node, NodeId, Rect, Role, TextDirection, TextPosition, TextSelection,
    TreeId, TreeInfo, TreeUpdate,
};
use slint::ComponentHandle;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use std::{cell::RefCell, rc::Rc};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
#[cfg(target_os = "linux")]
use winit::{
    dpi::{PhysicalPosition, PhysicalSize},
    event::WindowEvent,
};

const WINDOW: NodeId = NodeId(0);
const TERMINAL: NodeId = NodeId(1);
const STATUS: NodeId = NodeId(2);
const FIRST_ROW: u64 = 3;

/// What a screen reader learns about the one visible terminal of a window.
#[derive(Default)]
pub struct Screen {
    pub title: String,
    pub status: String,
    pub closed: bool,
    /// Columns and rows of the pane. At least 1 each.
    pub size: (usize, usize),
    /// Text of the visible rows, one entry per row from the top.
    pub lines: Vec<String>,
    pub cursor: Option<(usize, usize)>,
    /// Anchor and extent as cell offsets. Equal: nothing is selected.
    pub selection: (usize, usize),
    /// Top left of the first cell in the window, in logical pixels.
    pub origin: (f32, f32),
    /// Width and height of a cell, in logical pixels.
    pub cell: (f32, f32),
}

/// A window that shows one [`Screen`].
pub trait Accessible: ComponentHandle + 'static {
    fn screen(&self) -> Screen;
    fn focused(&self) -> bool;
    fn select(&self, anchor: usize, extent: usize);
    /// Run the handler given to `on_changed`.
    fn changed(&self);
    fn on_changed(&self, handler: impl FnMut() + 'static);
}

struct Handler<T: Accessible>(slint::Weak<T>);

impl<T: Accessible> ActivationHandler for Handler<T> {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        let _ = self.0.upgrade_in_event_loop(|ui| ui.changed());
        None
    }
}

impl<T: Accessible> DeactivationHandler for Handler<T> {
    fn deactivate_accessibility(&mut self) {}
}

impl<T: Accessible> ActionHandler for Handler<T> {
    fn do_action(&mut self, request: ActionRequest) {
        if request.target_node == TERMINAL
            && let Some(ActionData::SetTextSelection(selection)) = request.data
        {
            // Selection only. Never synthesize keystrokes or move the remote cursor.
            let _ = self.0.upgrade_in_event_loop(move |ui| {
                let view = snapshot(&ui);
                if let (Some(anchor), Some(extent)) =
                    (view.cell(selection.anchor), view.cell(selection.focus))
                {
                    ui.select(anchor, extent);
                }
            });
        }
    }
}

#[cfg(target_os = "linux")]
fn bounds(position: PhysicalPosition<i32>, size: PhysicalSize<u32>) -> Rect {
    Rect::from_origin_size(
        (f64::from(position.x), f64::from(position.y)),
        (f64::from(size.width), f64::from(size.height)),
    )
}

/// Nothing reads the terminal of a window here yet.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn attach(_: &impl Accessible) {}

/// Tell VoiceOver about the window's terminal. Call [`Accessible::changed`] after a redraw.
#[cfg(target_os = "macos")]
pub fn attach(ui: &impl Accessible) {
    use accesskit_macos::SubclassingAdapter;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let adapter: Rc<RefCell<Option<SubclassingAdapter>>> = Rc::default();
    let weak = ui.as_weak();
    // The native window may not exist yet.
    let ready = {
        let adapter = adapter.clone();
        move |window: &slint::Window| {
            if adapter.borrow().is_some() {
                return;
            }
            let view =
                window.with_winit_window(|native| match native.window_handle().ok()?.as_raw() {
                    RawWindowHandle::AppKit(handle) => Some(handle.ns_view),
                    _ => None,
                });
            if let Some(view) = view.flatten() {
                let handler = || Handler(weak.clone());
                // SAFETY: this is the live view of the window that is borrowed here.
                let new = unsafe { SubclassingAdapter::new(view.as_ptr(), handler(), handler()) };
                *adapter.borrow_mut() = Some(new);
            }
        }
    };
    ui.window().on_winit_window_event({
        let ready = ready.clone();
        move |window, _| {
            ready(window);
            EventResult::Propagate
        }
    });
    let weak = ui.as_weak();
    ui.on_changed(move || {
        let ui = weak.unwrap();
        ready(ui.window());
        let events = adapter.borrow_mut().as_mut().map(|adapter| {
            [
                adapter.update_view_focus_state(ui.focused()),
                adapter.update_if_active(|| snapshot(&ui).tree()),
            ]
        });
        // The system may ask for the text again while it hears of a change.
        for events in events.into_iter().flatten().flatten() {
            events.raise();
        }
    });
}

/// Publish the window's terminal over AT-SPI. Call [`Accessible::changed`] after a redraw.
#[cfg(target_os = "linux")]
pub fn attach(ui: &impl Accessible) {
    let handler = || Handler(ui.as_weak());
    let adapter = Rc::new(RefCell::new(accesskit_unix::Adapter::new(
        handler(),
        handler(),
        handler(),
    )));
    // The native window may not exist yet. Seed its bounds on the first event,
    // then query X11 only on geometry changes, not on every terminal redraw.
    ui.window().on_winit_window_event({
        let adapter = adapter.clone();
        let mut initialized = false;
        move |window, event| {
            if !initialized || matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_)) {
                window.with_winit_window(|native| {
                    let outer = bounds(
                        native.outer_position().unwrap_or_default(),
                        native.outer_size(),
                    );
                    let inner = bounds(
                        native.inner_position().unwrap_or_default(),
                        native.inner_size(),
                    );
                    adapter.borrow_mut().set_root_window_bounds(outer, inner);
                    initialized = true;
                });
            }
            EventResult::Propagate
        }
    });
    let weak = ui.as_weak();
    ui.on_changed(move || {
        let ui = weak.unwrap();
        let mut adapter = adapter.borrow_mut();
        adapter.update_window_focus_state(ui.focused());
        adapter.update_if_active(|| snapshot(&ui).tree());
    });
}

fn snapshot(ui: &impl Accessible) -> Viewport {
    let screen = ui.screen();
    let (columns, rows) = screen.size;
    let cursor = screen
        .cursor
        .filter(|&(x, y)| !screen.closed && x < columns && y < rows);
    let mut lines = screen.lines.into_iter();
    let lines = (0..rows)
        .map(|i| {
            Row::new(
                lines.next().unwrap_or_default(),
                columns,
                cursor
                    .filter(|&(_, row)| row == i)
                    .map_or(0, |(col, _)| col),
            )
        })
        .collect();
    Viewport {
        columns,
        lines,
        cursor,
        closed: screen.closed,
        title: screen.title,
        status: screen.status,
        anchor: screen.selection.0,
        extent: screen.selection.1,
        origin: screen.origin,
        cell: screen.cell,
        scale: ui.window().scale_factor(),
    }
}

struct Viewport {
    columns: usize,
    lines: Vec<Row>,
    cursor: Option<(usize, usize)>,
    closed: bool,
    title: String,
    status: String,
    anchor: usize,
    extent: usize,
    origin: (f32, f32),
    cell: (f32, f32),
    scale: f32,
}

// AccessKit indexes selectable characters, AT-SPI indexes Unicode scalars,
// and the terminal indexes cells. Keep the boundaries of each visible cluster.
struct Row {
    text: String,
    lengths: Vec<u8>,
    columns: Vec<usize>,
    words: Vec<u8>,
}

impl Row {
    fn new(mut text: String, width: usize, cursor: usize) -> Self {
        let mut lengths = vec![];
        let mut columns = vec![0];
        let mut words = vec![];
        let mut column = 0;
        let mut space = true;
        for (byte, glyph) in text.grapheme_indices(true) {
            column += glyph.width();
            if column > width {
                text.truncate(byte);
                column = *columns.last().unwrap();
                break;
            }
            let whitespace = glyph.trim().is_empty();
            if space
                && !whitespace
                && let Ok(index) = u8::try_from(lengths.len())
            {
                words.push(index);
            }
            space = whitespace;
            if let Ok(len) = u8::try_from(glyph.len()) {
                lengths.push(len);
                columns.push(column);
            } else {
                // AccessKit's per-character byte lengths cannot exceed 255.
                for c in glyph.chars() {
                    lengths.push(c.len_utf8() as u8);
                    columns.push(column);
                }
            }
        }
        // Ghostty omits trailing empty cells, even when the cursor is in one.
        for col in column..cursor {
            text.push(' ');
            lengths.push(1);
            columns.push(col + 1);
        }
        Self {
            text,
            lengths,
            columns,
            words,
        }
    }

    fn node(mut self, row: usize, last: bool, (width, height): (f32, f32), scale: f32) -> Node {
        let mut node = Node::new(Role::TextRun);
        let (width, height) = (width * scale, f64::from(height * scale));
        let right = *self.columns.last().unwrap();
        if !last {
            self.text.push('\n');
            self.lengths.push(1);
            self.columns.push(right);
        }
        node.set_bounds(Rect::new(
            0.,
            row as f64 * height,
            right as f64 * width as f64,
            (row + 1) as f64 * height,
        ));
        node.set_text_direction(TextDirection::LeftToRight);
        node.set_character_positions(
            self.columns[..self.lengths.len()]
                .iter()
                .map(|&x| x as f32 * width)
                .collect::<Vec<_>>(),
        );
        node.set_character_widths(
            self.columns
                .windows(2)
                .map(|pair| (pair[1] - pair[0]) as f32 * width)
                .collect::<Vec<_>>(),
        );
        // Word indices are u8; never publish only a prefix of a wide row.
        if u8::try_from(self.lengths.len()).is_ok() {
            node.set_word_starts(self.words);
        }
        node.set_character_lengths(self.lengths);
        node.set_value(self.text);
        node
    }
}

impl Viewport {
    fn cell(&self, pos: TextPosition) -> Option<usize> {
        let row = pos.node.0.checked_sub(FIRST_ROW)? as usize;
        let col = self.lines.get(row)?.columns.get(pos.character_index)?;
        Some(row * self.columns + col)
    }

    fn position(&self, cell: usize, end: bool) -> TextPosition {
        // As with clipboard copy, a selection ending at the row boundary
        // includes the last glyph, not a newline from the following row.
        let row = (cell.saturating_sub(usize::from(end)) / self.columns).min(self.lines.len() - 1);
        let col = cell - row * self.columns;
        let columns = &self.lines[row].columns;
        let index = if end {
            columns.partition_point(|&x| x < col).min(columns.len() - 1)
        } else {
            columns.partition_point(|&x| x <= col) - 1
        };
        TextPosition {
            node: NodeId(FIRST_ROW + row as u64),
            character_index: index,
        }
    }

    fn tree(self) -> TreeUpdate {
        let mut window = Node::new(Role::Window);
        window.set_label(if self.closed {
            format!("{} · disconnected", self.title)
        } else {
            self.title.clone()
        });
        window.push_child(TERMINAL);
        window.push_child(STATUS);
        let mut terminal = Node::new(Role::Terminal);
        terminal.set_label("Terminal");
        terminal.set_read_only();
        terminal.add_action(Action::SetTextSelection);
        let rows = self.lines.len();
        let scale = self.scale as f64;
        let (width, height) = (f64::from(self.cell.0), f64::from(self.cell.1));
        let terminal_bounds = Rect::new(
            0.,
            0.,
            self.columns as f64 * width * scale,
            rows as f64 * height * scale,
        );
        let origin = (
            f64::from(self.origin.0) * scale,
            f64::from(self.origin.1) * scale,
        );
        if origin != (0., 0.) {
            // Moves the rows too: their bounds are relative to the terminal.
            terminal.set_transform(Affine::translate(origin));
        }
        window.set_bounds(Rect::new(
            0.,
            0.,
            origin.0 + terminal_bounds.x1,
            origin.1 + terminal_bounds.y1 + 24. * scale,
        ));
        terminal.set_bounds(terminal_bounds);
        // While selecting, AT-SPI's caret follows the selection focus. Keep
        // the distinct VT cursor available then, without speaking coordinates
        // over every new character in the usual unselected case.
        let mut description = match self.cursor {
            Some((x, y)) if self.anchor != self.extent => {
                format!("Cursor row {}, column {}", y + 1, x + 1)
            }
            Some(_) => String::new(),
            None if self.closed => self.status.clone(),
            None => "Cursor hidden".into(),
        };
        if self.anchor != self.extent {
            description.push_str(&format!(
                "; {} cells selected",
                self.anchor.abs_diff(self.extent)
            ));
            terminal.set_text_selection(TextSelection {
                anchor: self.position(self.anchor, self.anchor > self.extent),
                focus: self.position(self.extent, self.extent > self.anchor),
            });
        } else if let Some((x, y)) = self.cursor {
            let focus = self.position(y * self.columns + x, false);
            terminal.set_text_selection(TextSelection {
                anchor: focus,
                focus,
            });
        }
        terminal.set_description(description);
        let mut status = Node::new(Role::Status);
        status.set_label("Session status");
        status.set_value(self.status);
        status.set_bounds(Rect::new(
            0.,
            rows as f64 * height * scale,
            self.columns as f64 * width * scale,
            rows as f64 * height * scale + 24. * scale,
        ));
        let mut nodes = vec![(WINDOW, window), (STATUS, status)];
        for (i, line) in self.lines.into_iter().enumerate() {
            let id = NodeId(FIRST_ROW + i as u64);
            terminal.push_child(id);
            nodes.push((id, line.node(i, i + 1 == rows, self.cell, self.scale)));
        }
        nodes.push((TERMINAL, terminal));
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(WINDOW)),
            tree_id: TreeId::ROOT,
            focus: TERMINAL,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> Viewport {
        Viewport {
            columns: 8,
            lines: vec![
                Row::new("a界e\u{301}b".into(), 8, 0),
                Row::new("next".into(), 8, 0),
            ],
            cursor: Some((4, 0)),
            closed: false,
            title: "Terminal test".into(),
            status: "Connected".into(),
            anchor: 0,
            extent: 0,
            origin: (0., 0.),
            cell: (9., 18.),
            scale: 1.,
        }
    }

    #[test]
    fn viewport_exposes_terminal_text_and_caret_not_an_editor() {
        let tree = view().tree();
        let terminal = &tree.nodes.last().unwrap().1;
        assert_eq!(tree.focus, TERMINAL);
        assert_eq!(terminal.role(), Role::Terminal);
        assert!(terminal.is_read_only());
        let caret = terminal.text_selection().unwrap();
        assert_eq!(caret.anchor, caret.focus);
        assert_eq!(caret.focus.node, terminal.children()[0]);
        assert_eq!(caret.focus.character_index, 3);
        assert_eq!(tree.nodes[1].1.role(), Role::Status);
        assert_eq!(tree.nodes[1].1.value(), Some("Connected"));
        let row = &tree.nodes[2].1;
        assert_eq!(row.role(), Role::TextRun);
        assert_eq!(row.value(), Some("a界e\u{301}b\n"));
        assert_eq!(row.character_lengths(), &[1, 3, 3, 1, 1]);
        assert_eq!(row.character_widths().unwrap(), &[9., 18., 9., 9., 0.]);
        assert_eq!(tree.nodes[3].1.value(), Some("next"));
    }

    #[test]
    fn a_pane_inside_a_window_reports_its_place() {
        let mut v = view();
        (v.origin, v.scale) = ((348., 196.), 2.);
        let tree = v.tree();
        let terminal = &tree.nodes.last().unwrap().1;
        assert_eq!(terminal.transform(), Some(&Affine::translate((696., 392.))));
        assert_eq!(terminal.bounds().unwrap().x1, 8. * 9. * 2.);
        assert_eq!(tree.nodes[0].1.bounds().unwrap().x1, 696. + 144.);
    }

    #[test]
    fn word_starts_require_the_entire_run_to_fit_in_u8() {
        let text = "a ".repeat(127) + "b";
        let row = Row::new(text.clone(), 255, 0).node(0, true, (9., 18.), 1.);
        assert_eq!(row.word_starts().last(), Some(&254));

        let with_newline = Row::new(text.clone(), 255, 0).node(0, false, (9., 18.), 1.);
        assert!(with_newline.word_starts().is_empty());
        let wide = Row::new(text + " c", 257, 0).node(0, true, (9., 18.), 1.);
        assert_eq!(wide.character_lengths().len(), 257);
        assert!(wide.word_starts().is_empty());
    }

    #[test]
    fn viewport_selection_rounds_outward_and_preserves_drag_direction() {
        let mut v = view();
        v.anchor = 8;
        v.extent = 2;
        let tree = v.tree();
        let selected = tree.nodes.last().unwrap().1.text_selection().unwrap();
        let v = view();
        assert_eq!(v.cell(selected.anchor), Some(5)); // exclude the row break
        assert_eq!(v.cell(selected.focus), Some(1)); // include all of 界
        assert_eq!(v.cell(v.position(2, true)), Some(3));
        assert_eq!(v.cell(v.position(10, true)), Some(10));
    }

    #[test]
    fn viewport_clips_rows_and_does_not_invent_a_hidden_caret() {
        let mut v = view();
        v.cursor = None;
        v.lines = vec![
            Row::new("abc界".into(), 4, 0),
            Row::new(String::new(), 4, 2),
        ];
        let tree = v.tree();
        assert_eq!(tree.nodes[2].1.value(), Some("abc\n"));
        assert_eq!(tree.nodes[3].1.value(), Some("  "));
        assert_eq!(tree.nodes.last().unwrap().1.text_selection(), None);
    }
}
