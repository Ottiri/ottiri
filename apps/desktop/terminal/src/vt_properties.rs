//! Properties of the terminal screen that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

/// Output as programs write it: text, colors, moves and modes.
fn output() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        "[a-z ]{1,12}",
        "[é界→▀▄█😀한]{1,6}",
        Just("e\u{301}".to_owned()),
        Just("\r\n".to_owned()),
        (1u16..60).prop_map(|col| format!("\x1b[{col}G")),
        (0u8..=255, 0u8..=255).prop_map(|(a, b)| format!("\x1b[38;2;{a};{b};9;48;5;{a}m")),
        Just("\x1b[0m".to_owned()),
        Just("\x1b[?2004h".to_owned()),
        Just("\x1b[?25l".to_owned()),
        "[a-z]{1,8}"
            .prop_map(|name| format!("\x1b]8;;https://e.x/{name}\x1b\\{name}\x1b]8;;\x1b\\")),
        "[a-z]{1,8}".prop_map(|name| format!("\x1b]2;{name}\x07")),
    ];
    prop::collection::vec(piece, 1..24).prop_map(|pieces| pieces.concat())
}

/// The text and the paint of every cell of a row.
fn painted(row: &[Run]) -> Vec<(char, Paint)> {
    let cells = |run: &Run| run.text.chars().map(|c| (c, run.paint)).collect::<Vec<_>>();
    row.iter().flat_map(cells).collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// Bug: letters flew over the screen. Output came in pieces that cut a character or a control
    /// sequence in two, and each piece was read by itself.
    #[test]
    fn where_output_is_cut_does_not_matter(text in output(), cuts in prop::collection::vec(any::<prop::sample::Index>(), 0..12)) {
        let bytes = text.as_bytes();
        let mut whole = Grid::new();
        whole.feed(bytes);
        let mut cuts: Vec<_> = cuts.iter().map(|cut| cut.index(bytes.len() + 1)).collect();
        cuts.push(bytes.len());
        cuts.sort();
        let (mut split, mut from) = (Grid::new(), 0);
        for to in cuts {
            split.feed(&bytes[from..to]);
            from = to;
        }
        prop_assert_eq!(split.rows(), whole.rows());
        prop_assert_eq!(split.cursor(), whole.cursor());
        prop_assert_eq!(split.mode(2004), whole.mode(2004));
    }

    /// Bug: the backgrounds, inverse text and lines with which agents mark a cursor, a diff or a
    /// choice were not painted, or ran on over cells that the program never touched.
    #[test]
    fn paint_covers_exactly_the_cells_it_was_given(
        marks in prop::collection::vec((0usize..6, 1usize..4, 0u8..5), 1..8),
    ) {
        let (mut text, mut expected) = (String::new(), Vec::new());
        for (gap, len, style) in marks {
            let sgr = ["48;2;1;2;3", "7", "4", "9", "1"][usize::from(style)];
            text.push_str(&format!("\x1b[0m\x1b[{}C\x1b[{sgr}m{}", gap.max(1), "x".repeat(len)));
            expected.extend(std::iter::repeat_n(None, gap.max(1)));
            expected.extend(std::iter::repeat_n(Some(style), len));
        }
        let mut grid = Grid::new();
        grid.feed(text.as_bytes());
        let row = painted(&grid.rows()[0]);
        prop_assert_eq!(row.len(), expected.len());
        for ((c, paint), style) in row.into_iter().zip(expected) {
            prop_assert_eq!(c, if style.is_some() { 'x' } else { ' ' });
            let plain = Paint::default();
            prop_assert_eq!(paint.fill, match style {
                Some(0) => Some(0x010203),
                Some(1) => Some(plain.rgb),
                _ => None,
            });
            prop_assert_eq!(paint.underline, style == Some(2));
            prop_assert_eq!(paint.strike, style == Some(3));
            if let Some(style) = style {
                prop_assert_eq!(paint.bold, style == 4);
            }
        }
    }

    /// Bug: with an old mouse protocol a click far to the right was reported in bytes that are no
    /// text. The Host refuses such input, so the user lost the whole session view.
    #[test]
    fn a_mouse_report_is_always_text(
        mode in prop::sample::select(vec![9u16, 1000, 1002, 1003]),
        format in prop::sample::select(vec![0u16, 0, 0, 1005, 1006, 1015]),
        (col, row) in (0u16..240, 0u16..240),
        lines in prop_oneof![8 => -3i32..4, 1 => Just(i32::MIN), 1 => Just(i32::MAX)],
        (shift, control, alt) in any::<(bool, bool, bool)>(),
    ) {
        let mut grid = Grid::new();
        grid.resize(240, 240);
        grid.feed(format!("\x1b[?{mode}h\x1b[?{format}h").as_bytes());
        let wheel = grid.modified_wheel(lines, col, row, shift, control, alt);
        prop_assert!(str::from_utf8(&wheel).is_ok());
        prop_assert!(wheel.len() <= crate::MAX_INPUT_BYTES);
        for kind in [Kind::Down, Kind::Move, Kind::Up] {
            let mouse = Mouse { kind, button: Some(Button::Left), cell: (col, row), edge: 0, shift, shortcut: control, control, alt };
            prop_assert!(str::from_utf8(&grid.mouse(&mouse, mouse.button)).is_ok());
        }
    }
}
