//! Properties of the mouse in a terminal that fixed bugs left behind.

use super::*;
use crate::vt::Grid;
use proptest::prelude::*;

const COLS: usize = 20;

fn screen(text: &str) -> (Grid, Vec<Vec<Run>>) {
    let mut grid = Grid::new();
    grid.resize(COLS as u16, 12);
    grid.feed(text.as_bytes());
    let rows = grid.rows();
    (grid, rows)
}

fn cell(at: usize) -> (u16, u16) {
    ((at % COLS) as u16, (at / COLS) as u16)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Bug: a web address that went on in the next row of the terminal opened only its first
    /// part, and one at the end of a sentence took the full stop with it.
    #[test]
    fn every_cell_of_a_web_address_leads_to_the_whole_of_it(
        before in "([a-z]{1,9} ){0,3}\\(?",
        url in "https?://[a-z]{1,8}\\.[a-z]{2,3}/[a-z0-9/_-]{0,60}[a-z0-9](\\([a-z]{1,4}\\))?",
        after in "([.,;:!?]|\\)[.,]?)?( [a-z]{1,9}){0,2}",
    ) {
        // A bracket that closes nothing belongs to the sentence.
        let (grid, rows) = screen(&format!("{before}{url}{after}"));
        for at in before.len()..before.len() + url.len() {
            let found = address(&rows, COLS, cell(at), |row| grid.wrapped(row));
            prop_assert_eq!(found.as_ref(), Some(&url));
        }
        for at in 0..before.trim_end_matches('(').len() {
            prop_assert_eq!(address(&rows, COLS, cell(at), |row| grid.wrapped(row)), None);
        }
    }

    /// Bug: in a narrow terminal an agent broke the link of an Artifact into several lines, and
    /// a click on it opened nothing.
    #[test]
    fn a_broken_artifact_link_is_whole_on_every_cell(id in any::<u128>(), first in 12usize..18, width in 14usize..18, indent in 0usize..3) {
        let url = format!("ottiri://artifact/{}", uuid(id));
        let (mut lines, mut rest) = (vec![], url.as_str());
        let mut take = first;
        while !rest.is_empty() {
            let (line, more) = rest.split_at(take.min(rest.len()));
            lines.push(line);
            (rest, take) = (more, width);
        }
        prop_assume!(lines.len() <= 4);
        let pad = " ".repeat(indent);
        let (_, rows) = screen(&format!("{pad}{}", lines.join(&format!("\r\n{pad}"))));
        for (row, line) in lines.iter().enumerate() {
            for col in indent..indent + line.len() {
                let found = artifact(&rows, COLS, (col as u16, row as u16));
                prop_assert_eq!(found.as_ref(), Some(&url));
            }
        }
    }

    /// Bug: characters that take two columns moved everything after them: a double click
    /// selected the wrong word.
    #[test]
    fn a_word_is_where_it_is_painted(words in prop::collection::vec("[a-z界한é]{1,5}", 1..4)) {
        let (_, rows) = screen(&words.join(" "));
        let mut at = 0;
        for word in &words {
            let width = word.width();
            prop_assume!(at + width <= COLS);
            for col in at..at + width {
                prop_assert_eq!(super::word(&rows, COLS, (col as u16, 0)), (at, at + width));
            }
            at += width + 1;
        }
    }
}

proptest! {
    // One slow case says enough: smaller ones would take minutes to try.
    #![proptest_config(ProptestConfig { max_shrink_iters: 0, ..ProptestConfig::with_cases(64) })]

    /// Bug: a long row of brackets from a program took so long to read that the window stood
    /// still: each bracket counted all the others again.
    #[test]
    fn a_row_of_brackets_is_read_quickly(open in 0usize..9, piece in prop::sample::select(vec![")", "]", ")].", "?!)"])) {
        let text = "(".repeat(open) + &piece.repeat(24 * 1024 / piece.len());
        let begin = Instant::now();
        let left = without_sentence(&text);
        prop_assert!(begin.elapsed().as_millis() < 300, "{:?}", begin.elapsed());
        // The brackets that close something stay.
        prop_assert!(left.len() >= open && left.len() <= 4 * open + 4, "{left}");
    }
}

/// The usual form of an id.
fn uuid(id: u128) -> String {
    let hex = format!("{id:032x}");
    [
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..],
    ]
    .join("-")
}
