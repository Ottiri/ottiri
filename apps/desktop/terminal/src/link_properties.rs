//! Properties of the paths and links in a terminal that fixed bugs left behind.

use super::*;
use crate::vt::Grid;
use proptest::prelude::*;

const COLS: u16 = 30;

/// What is under every cell that shows a part of `text`, from `from` on.
fn under(text: &str, cells: std::ops::Range<usize>) -> Vec<Option<Named>> {
    let mut grid = Grid::new();
    grid.resize(COLS, 8);
    grid.feed(text.as_bytes());
    let rows = grid.rows();
    let cols = usize::from(COLS);
    let cell = |at: usize| ((at % cols) as u16, (at / cols) as u16);
    cells
        .map(|at| file(&rows, cols, cell(at), |row| grid.wrapped(row)))
        .collect()
}

proptest! {
    /// Bug: a path did not open for the user when the terminal had wrapped it, or when a line
    /// number, a bracket or the end of a sentence stood beside it.
    #[test]
    fn every_cell_of_a_printed_path_leads_to_it(
        before in prop::sample::select(vec!["", "see ", "(", "at \"", "@", "Read(", "--out="]),
        path in prop_oneof![
            "(/|~/|[a-z]{1,8}/)([a-z]{1,9}/){1,5}[a-z]{1,9}\\.(rs|png|md)",
            r"([A-Z]:\\|[a-z]{1,8}\\)([a-z]{1,9}\\){1,5}[a-z]{1,9}\.(rs|png|md)",
        ],
        after in prop::sample::select(vec!["", ":42", ":42:7", ":42-50", "#L4-L9", "(12,5)", ".", ",", " now"]),
    ) {
        let close = match before {
            "(" | "Read(" => ")",
            "at \"" => "\"",
            _ => "",
        };
        let text = format!("{before}{path}{after}{close}");
        let start = before.len();
        for named in under(&text, start..start + path.len()) {
            let paths = named.map_or(Vec::new(), |named| named.paths);
            prop_assert!(paths.contains(&path), "{text}: {paths:?}");
        }
    }

    /// Bug: a path that an agent had broken over two lines itself led to nothing, or to a file
    /// with half of the name.
    #[test]
    fn a_path_that_the_program_broke_is_put_together(
        path in "/[a-z]{12,20}/[a-z]{12,20}/[a-z]{1,8}\\.png",
        indent in 0usize..4,
        spare in 0usize..8,
    ) {
        let first = usize::from(COLS) - indent - spare;
        prop_assume!(first < path.len());
        let (one, two) = path.split_at(first);
        let pad = " ".repeat(indent);
        let text = format!("{pad}{one}\r\n{pad}{two}");
        let below = usize::from(COLS) + indent;
        for part in [indent..indent + one.len(), below..below + two.len()] {
            for named in under(&text, part) {
                let first = named.and_then(|named| named.paths.into_iter().next());
                prop_assert_eq!(first.as_ref(), Some(&path), "{}", text);
            }
        }
    }

    /// Bug: a file whose name had a space, a percent sign or a colon could not be opened from the
    /// Conversation: the address made for it named another file.
    #[test]
    fn an_address_leads_back_to_its_path(path in "(/|~/|[a-z]/|C:/|C:\\\\)?([a-zA-Z0-9%:# ü界._-]{1,8}/){0,4}[a-zA-Z%# ü界._-]{1,8}") {
        // A number after `:` or `#L` is a line, but not in an address made here.
        prop_assert_eq!(from_url(&to_url(&path)), Some(path));
    }

    /// Bug: a name with characters that turn the text around looked like another file. An agent
    /// could make a user open what they did not see.
    #[test]
    fn a_name_that_hides_something_is_no_path(
        path in "/[a-z]{1,8}/[a-z]{1,8}\\.html",
        at in any::<prop::sample::Index>(),
        hidden in prop::sample::select(vec!['\u{202e}', '\u{202a}', '\u{2066}', '\u{200b}', '\u{200f}', '\u{ad}', '\u{61c}', '\u{feff}']),
    ) {
        let mut named = path.clone();
        named.insert(1 + at.index(path.len() - 1), hidden);
        prop_assert!(!is_file(&named));
        prop_assert!(paths_in(&named).is_empty());
        prop_assert_eq!(from_url(&to_url(&named)), None);
    }
}
