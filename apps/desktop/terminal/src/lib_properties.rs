//! Properties of a live terminal that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use std::sync::{Arc, Mutex};

const COLS: usize = 20;
const PLAIN: (bool, bool, bool, bool) = (false, false, false, false);

#[derive(Default)]
struct Sent {
    input: Vec<Vec<u8>>,
    sizes: Vec<(u16, u16)>,
}

struct Recorder(Arc<Mutex<Sent>>);

impl Transport for Recorder {
    fn drain(&mut self) -> Vec<Event> {
        Vec::new()
    }
    fn input(&mut self, data: &[u8]) {
        self.0.lock().unwrap().input.push(data.to_vec());
    }
    fn resize(&mut self, cols: u16, rows: u16) {
        self.0.lock().unwrap().sizes.push((cols, rows));
    }
}

/// A session of 20 x 5 cells that shows `text`, and what it sends.
fn showing(text: &str) -> (Session, Arc<Mutex<Sent>>) {
    let sent = Arc::<Mutex<Sent>>::default();
    let mut session = Session::new(Box::new(Recorder(sent.clone())));
    session.apply_event(Event::Size(COLS as u16, 5));
    session.apply_event(Event::Output(text.into()));
    (session, sent)
}

fn input(sent: &Mutex<Sent>) -> String {
    String::from_utf8(std::mem::take(&mut sent.lock().unwrap().input).concat()).unwrap()
}

fn press(kind: i32, button: i32, col: usize, row: usize) -> Mouse {
    let edge = (row * COLS + col) as i32;
    mouse(kind, button, (col as i32, row as i32), edge, PLAIN)
}

fn key(key: Key, shift: bool) -> KeyEvent {
    let mut event = KeyEvent::default();
    event.text = key.into();
    event.modifiers.shift = shift;
    event
}

/// `text` in the form in which a program puts it in the clipboard.
fn base64(text: &str) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for part in text.as_bytes().chunks(3) {
        let byte = |at: usize| u32::from(*part.get(at).unwrap_or(&0));
        let all = byte(0) << 16 | byte(1) << 8 | byte(2);
        for at in 0..4 {
            out.push(match at <= part.len() {
                true => DIGITS[(all >> (18 - 6 * at)) as usize & 63].into(),
                false => '=',
            });
        }
    }
    out
}

/// Output that leaves something behind: text, a mode, a color, the other screen.
fn output() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        3 => "[a-z界é ]{1,30}",
        2 => Just("\r\n".to_owned()),
        1 => prop::sample::select(vec![
            "\x1b[?2004h", "\x1b[?1h", "\x1b[?1049h", "\x1b[?1000h\x1b[?1006h", "\x1b[31;44m", "\x1b[?25l", "\x1b[2;4r",
        ]).prop_map(str::to_owned),
    ];
    prop::collection::vec(piece, 0..12).prop_map(|pieces| pieces.concat())
}

/// Bug: a font left lines between block characters. Together the two of a pair fill the cell.
#[test]
fn block_characters_fill_their_part_of_the_cell() {
    let filled = |text: &str| {
        let mut grid = Grid::new();
        grid.feed(text.as_bytes());
        let mut spans = spans(grid.rows().swap_remove(0));
        spans.retain(|span| !span.parts().is_empty());
        assert_eq!(spans.len(), text.chars().count(), "{text}");
        spans.iter().fold(0u64, |all, span| {
            (0..64)
                .filter(|at| {
                    span.parts().iter().any(|&[x, y, w, h]| {
                        (x..x + w).contains(&(at % 8)) && (y..y + h).contains(&(at / 8))
                    })
                })
                .fold(all, |all, at| {
                    assert!(all >> at & 1 == 0, "{text} overlaps");
                    all | 1 << at
                })
        })
    };
    for pair in ["█", "▀▄", "▌▐", "▙▝", "▛▗", "▜▖", "▟▘", "▚▞"] {
        assert_eq!(filled(pair), u64::MAX, "{pair}");
    }
    for c in ('\u{2580}'..='\u{259f}').filter(|c| !('░'..='▓').contains(c)) {
        assert_ne!(filled(&c.to_string()), 0, "{c}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// Bug: characters that take two columns shifted all text after them, and so did the letters
    /// for which the font has no picture.
    #[test]
    fn every_span_starts_in_the_column_of_its_text(text in "[a-z é界한]{1,10}(e\u{301}|→|😀)?[a-z界]{0,6}") {
        let mut grid = Grid::new();
        grid.feed(text.as_bytes());
        let row = grid.rows().swap_remove(0);
        let shown = row.clone();
        let cells = pointer::cells(&shown, 120);
        let mut next = 0;
        for span in spans(row) {
            prop_assert_eq!(span.column, next, "no hole and no overlap");
            let first = span.text.graphemes(true).next().unwrap();
            prop_assert_eq!(cells[span.column as usize], first);
            next += span.cells();
        }
    }

    /// Bug: a long command that the terminal had wrapped was copied with line breaks in it, and a
    /// shell ran the first half.
    #[test]
    fn copied_text_has_the_line_breaks_of_the_program(lines in prop::collection::vec("[a-z]{1,45}", 1..7)) {
        let (mut session, _) = showing(&lines.join("\r\n"));
        let end = 5 * COLS as i64;
        // Also what scrolled out at the top.
        let text = session.selection(COLS, -20 * COLS as i64, end);
        prop_assert_eq!(text.trim_end_matches('\n'), lines.join("\n"));
    }

    /// Bug: output that went on during a selection moved other text under it, so the user copied
    /// something else.
    #[test]
    fn a_selection_keeps_the_text_that_was_pressed(
        lines in prop::collection::vec("[a-z]{6,19}", 5..9),
        row in 0usize..5,
        (from, to) in (0usize..3, 3usize..6),
        (during, later) in (0usize..12, 0usize..12),
    ) {
        let (mut session, _) = showing(&lines.join("\r\n"));
        let expected = &lines[lines.len() - 5 + row][from..to];
        session.mouse(&press(0, 1, from, row), COLS);
        session.apply_event(Event::Output("\r\nmore".repeat(during).into()));
        // The user lets go over the same text, where it is now.
        session.grid.scroll(during as i32);
        let act = session.mouse(&press(1, 1, to, row), COLS);
        prop_assert_eq!(act, Act::Selected(expected.to_owned()));
        session.apply_event(Event::Output("\r\nmore".repeat(later).into()));
        prop_assert_eq!(session.copy(COLS, 0, 1), expected);
    }

    /// Bug: while a window was moved or a sidebar opened, the same size was sent again and again,
    /// and each time the program drew its whole screen.
    #[test]
    fn a_size_is_asked_for_once(sizes in prop::collection::vec((0u16..4, 0u16..4), 0..30)) {
        let (mut session, sent) = showing("");
        for &(cols, rows) in &sizes {
            session.resize(cols, rows);
        }
        let mut expected: Vec<_> = sizes.into_iter().filter(|&(cols, rows)| cols > 0 && rows > 0).collect();
        expected.dedup();
        prop_assert_eq!(&sent.lock().unwrap().sizes, &expected);
    }

    /// Bug: when another device had given the session its size, a click or a key in this window
    /// did not take the size back: the window had asked for its own size before.
    #[test]
    fn whoever_uses_a_view_gets_its_size(steps in prop::collection::vec((any::<bool>(), 10u16..13, 5u16..7), 1..20)) {
        let (mut session, sent) = showing("");
        let mut real = (COLS as u16, 5);
        for (claims, cols, rows) in steps {
            if !claims {
                // Another device.
                real = (cols, rows);
                session.apply_event(Event::Size(cols, rows));
                continue;
            }
            let before = sent.lock().unwrap().sizes.len();
            session.claim(cols, rows);
            let asked = sent.lock().unwrap().sizes[before..].to_vec();
            prop_assert_eq!(asked, if real == (cols, rows) { vec![] } else { vec![(cols, rows)] });
            real = (cols, rows);
            session.apply_event(Event::Size(cols, rows));
        }
    }

    /// Bug: after a reconnect the Host repeats the whole screen, and it was added to the old one:
    /// everything stood there twice, in the modes and colors of before.
    #[test]
    fn a_repeated_screen_replaces_the_old_one(old in output(), new in output(), status in "[a-z]{0,5}") {
        let (mut session, _) = showing(&old);
        session.apply_event(Event::Status(status));
        session.apply_event(Event::Reset);
        // What failed on the old connection says nothing about this one.
        prop_assert_eq!(session.status(), CONNECTED);
        // The window paints again, also when nothing else comes.
        prop_assert!(session.apply_event(Event::Size(COLS as u16, 5)));
        session.apply_event(Event::Output(new.clone().into()));
        let (mut fresh, _) = showing(&new);
        prop_assert_eq!(session.lines(), fresh.lines());
        prop_assert_eq!(session.cursor(), fresh.cursor());
        prop_assert_eq!(session.place(), fresh.place());
        for mode in [1, 1000, 2004] {
            prop_assert_eq!(session.grid.mode(mode), fresh.grid.mode(mode), "{}", mode);
        }
    }

    /// Bug: a lost connection cleared the screen at once. While the Host was away the user could
    /// not read the last output any more.
    #[test]
    fn the_last_screen_stays_until_the_new_one_begins(old in output(), times in 1usize..4) {
        let (mut session, _) = showing(&old);
        let before = session.lines();
        for _ in 0..times {
            session.apply_event(Event::Reset);
            session.apply_event(Event::Status("Connecting".into()));
            prop_assert_eq!(&session.lines(), &before);
        }
    }

    /// Bug: a paste of several lines reached a program as typing, and it sent a message or ran a
    /// command at every line break. Text could also end the paste itself and go on as keys.
    #[test]
    fn a_paste_never_becomes_typing(text in "([a-z界 ]{0,6}(\r\n|\r|\n|\t|\u{1b}\\[201~|\u{9b}201~|\u{3})?){0,5}", bracketed: bool) {
        let (mut session, sent) = showing(if bracketed { "\x1b[?2004h" } else { "" });
        session.paste(&text, false);
        let input = input(&sent);
        let harmless = !text.is_empty() && !text.contains(['\u{1b}', '\u{9b}', '\u{3}']);
        if bracketed && harmless {
            let inside = input.strip_prefix("\x1b[200~").and_then(|it| it.strip_suffix("\x1b[201~"));
            let lines = text.replace("\r\n", "\n").replace('\r', "\n");
            prop_assert_eq!(inside, Some(lines.as_str()));
        } else if harmless && !text.contains(['\r', '\n', '\t']) {
            prop_assert_eq!(input, text);
        } else {
            prop_assert_eq!(input, "");
            prop_assert!(session.status().starts_with("Paste refused"));
        }
    }

    /// Bug: Shift+Enter sent the message instead of starting a new line, always or only after a
    /// reconnect.
    #[test]
    fn shift_enter_is_no_enter_whatever_came_before(before in prop::collection::vec(prop::option::of(output()), 0..5)) {
        let (mut session, sent) = showing("");
        session.shift_enter = Some("\x1b[13;2u");
        for event in before {
            match event {
                Some(text) => drop(session.apply_event(Event::Output(text.into()))),
                None => {
                    session.apply_event(Event::Reset);
                    session.apply_event(Event::Size(COLS as u16, 5));
                }
            }
        }
        session.key(&key(Key::Return, true));
        prop_assert_eq!(input(&sent), "\x1b[13;2u");
        session.key(&key(Key::Return, false));
        prop_assert_eq!(input(&sent), "\r");
    }

    /// Bug: a right click in a program that uses the mouse pasted twice: the program did, and the
    /// window did too.
    #[test]
    fn a_press_goes_to_the_program_or_to_the_window(tracking: bool, button in 1i32..4, col in 0usize..20, row in 0usize..5) {
        let (mut session, sent) = showing(if tracking { "\x1b[?1000h\x1b[?1006h" } else { "" });
        let act = session.mouse(&press(0, button, col, row), COLS);
        let pastes = matches!(act, Act::Paste | Act::PasteSelection);
        prop_assert_eq!(pastes, !tracking && button != 1);
        prop_assert_eq!(!input(&sent).is_empty(), tracking);
    }

    /// Bug: a notch of the wheel moved one line and a half, and the text less than half as far as
    /// the fingers, because the distance was divided by a number that no longer held.
    #[test]
    fn a_notch_is_three_lines_and_the_text_follows_the_fingers(
        notches in prop::collection::vec(-3i32..=3, 1..8), row in 10f32..60., steps in 1usize..40,
        rows in -20i32..20,
    ) {
        let turned: f32 = notches.iter().map(|&it| lines_of(it as f32 * 60., row)).sum();
        prop_assert_eq!(turned, notches.iter().sum::<i32>() as f32 * 3.);
        // A swipe comes in many small parts, none of which is a notch.
        let part = rows as f32 * row / steps as f32;
        prop_assume!(part % 60. != 0.);
        let swiped: f32 = (0..steps).map(|_| lines_of(part, row)).sum();
        prop_assert!((swiped - rows as f32).abs() < 0.01, "{} for {}", swiped, rows);
    }

    /// Bug: the wheel did nothing in a full-screen program that does not use the mouse, such as a
    /// pager.
    #[test]
    fn the_wheel_moves_a_full_screen_program(deltas in prop::collection::vec(-3f32..3f32, 1..12)) {
        let (mut session, sent) = showing("\x1b[?1049h");
        let mut lines = 0;
        for &delta in &deltas {
            session.wheel(delta, (0, 0), (false, false, false));
            let keys = input(&sent);
            lines += keys.matches("\x1b[A").count() as i32 - keys.matches("\x1b[B").count() as i32;
        }
        // Parts of a line are kept for the next turn of the wheel.
        let all: f32 = deltas.iter().sum();
        prop_assert!((all - lines as f32).abs() < 1.01, "{all} {lines}");
    }

    /// Bug: what a program copied never reached the clipboard of the user.
    #[test]
    fn a_program_can_copy(text in "\\PC{1,40}", cut in any::<prop::sample::Index>()) {
        let bytes = format!("\x1b]52;c;{}\x07", base64(&text)).into_bytes();
        let (one, two) = bytes.split_at(cut.index(bytes.len()));
        let (mut session, _) = showing("");
        session.apply_event(Event::Output(one.to_vec()));
        session.apply_event(Event::Output(two.to_vec()));
        prop_assert_eq!(session.copied(), Some(text));
        prop_assert_eq!(session.copied(), None);
    }

    /// Bug: an agent got an image as the text of its path instead of as an image. It attaches a
    /// file only when the path is pasted, and as one word.
    #[test]
    fn a_file_is_pasted_and_not_typed(path in "/[a-z]{1,5}( [a-z]{1,5}){0,2}/[a-z]{1,5}\\.png", before in output()) {
        let (mut session, sent) = showing(&before);
        let pasting = session.grid.mode(2004);
        session.give_file(&path);
        let input = input(&sent);
        let word = match input.strip_prefix("\x1b[200~") {
            Some(rest) => rest.strip_suffix("\x1b[201~ "),
            None => input.strip_suffix(' '),
        };
        prop_assert_eq!(input.starts_with("\x1b[200~"), pasting);
        let quoted = format!("\"{path}\"");
        prop_assert_eq!(word, Some(if path.contains(' ') { &quoted } else { &path }.as_str()));
    }
}
