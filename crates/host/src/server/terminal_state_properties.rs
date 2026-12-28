//! Properties of the state of a Terminal that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use proptest::sample::select;

/// What a program prints: text, lines, colours and `also`.
fn printed(also: Vec<&'static str>) -> impl Strategy<Value = String> {
    let part = prop_oneof![
        6 => "[a-z]{1,9}( [a-z]{1,9}){0,14}",
        4 => Just("\r\n".to_string()),
        1 => (1u8..38).prop_map(|c| format!("\x1b[{c}m")),
        2 => select(also).prop_map(String::from),
    ];
    prop::collection::vec(part, 1..60).prop_map(|parts| parts.concat())
}

/// The screen and what is above it, as the state draws them.
fn text(s: &TerminalState) -> String {
    let all = String::from_utf8_lossy(&s.snapshot()).into_owned();
    all.split_once("\x1b[H")
        .map(|(_, s)| s.to_string())
        .unwrap()
}

/// `output` on a Terminal, and a copy made of its state.
fn both(output: &str, cols: u16, rows: u16) -> (TerminalState, TerminalState) {
    let mut live = TerminalState::new(cols, rows, 65536).unwrap();
    live.push_live(output.as_bytes());
    let mut copy = TerminalState::new(cols, rows, 65536).unwrap();
    copy.push_live(&live.snapshot());
    (live, copy)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Bug: a window that was opened again broke long lines: where a line had wrapped, two lines
    /// were left, also after the window became wider. A copy made of the state is the same
    /// screen, and stays the same in any size.
    #[test]
    fn a_copy_of_the_state_wraps_as_the_original_does(
        // Without characters of two cells: the empty cell that one leaves at the edge becomes a
        // space in the copy, which shows only in another size.
        output in printed(vec!["\t", "öäü ", "    "]),
        full_screen in prop::option::of(printed(vec!["\t", "öäü "])),
        cols in 12u16..80,
        rows in 8u16..30,
        widths in prop::collection::vec(12u16..120, 1..4),
    ) {
        let over = full_screen.map(|o| format!("\x1b[0m\x1b[?1049h\x1b[H{o}")).unwrap_or_default();
        let (mut live, mut copy) = both(&format!("{output}{over}"), cols, rows);
        prop_assert_eq!(text(&copy), text(&live));
        for width in widths {
            live.resize(width, rows).unwrap();
            copy.resize(width, rows).unwrap();
            prop_assert_eq!(text(&copy), text(&live), "at {} columns", width);
        }
    }

    /// Bug: a window that came back had an empty row more. The rows below
    /// a wrapped line whose rest was erased stay where they are.
    #[test]
    fn a_wrapped_line_without_its_rest_keeps_its_rows(
        cols in 12u16..80,
        rest in 1usize..10,
        below in "[a-z]{1,9}",
        erases in select(vec!["\x1b[K", "\x1b[2K", "\x1b[J"]),
    ) {
        let line = "x".repeat(usize::from(cols) + rest);
        let (live, copy) = both(&format!("{line}\r{erases}\r\n{below}"), cols, 12);
        prop_assert_eq!(text(&copy), text(&live));
    }

    /// Bug: a window that came back had the wrong colours. A full-screen program that sets
    /// its own colours does not get those of the shell.
    #[test]
    fn a_full_screen_program_keeps_its_own_colours(
        shell in 31u8..38,
        word in "[a-z]{1,9}",
    ) {
        let output = format!("\x1b[{shell}m\x1b[?1049h\x1b[H\x1b[0m{word}");
        let (live, copy) = both(&output, 20, 8);
        prop_assert_eq!(text(&copy), text(&live));
    }

    /// Bug: lines are lost when a full-screen program that scrolls a part of its screen is shown again:
    /// the part is set before its screen is drawn.
    #[test]
    fn a_full_screen_program_that_scrolls_a_part_is_copied_whole(
        output in printed(vec!["\x1b[K"]),
        top in 1u16..5,
        height in 2u16..8,
        cols in 12u16..80,
        rows in 12u16..30,
    ) {
        let output = format!("\x1b[?1049h{output}\x1b[{top};{}r", top + height);
        let (live, copy) = both(&output, cols, rows);
        prop_assert_eq!(text(&copy), text(&live));
    }
}
