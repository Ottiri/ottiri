//! What a mouse button does: report to the program, select, open a link or paste.
use crate::{Link, Run};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Two presses within this time on one cell belong together.
const AGAIN: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left = 1,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Down,
    Up,
    Move,
}

#[derive(Clone, Copy, Debug)]
pub struct Mouse {
    pub kind: Kind,
    /// `None` while moving.
    pub button: Option<Button>,
    pub cell: (u16, u16),
    /// The nearest border between two cells, as an offset into the viewport.
    pub edge: usize,
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
}

/// What the window has to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    Nothing,
    /// From and to, as cell offsets of the viewport. They can lie outside of it.
    Select(i64, i64),
    /// The selection is complete.
    Selected(String),
    /// Untrusted: whatever the program printed.
    Link(Link),
    PasteSelection,
    Paste,
}

/// Presses that happened so far.
#[derive(Default)]
pub(crate) struct Presses {
    last: Option<(Instant, (u16, u16), u8)>,
    /// The program got the press of this button, so it gets the release too.
    pub reported: Option<Button>,
    /// Where the program saw the mouse last.
    pub at: (u16, u16),
    /// A press on this link. It opens on release over the same link.
    pub link: Option<Link>,
    /// What a drag selects: the range of the press, and how many presses there were.
    pub drag: Option<(i64, i64, u8)>,
}

impl Presses {
    /// 1 for a single press, 2 for a word, 3 for a line.
    pub fn count(&mut self, cell: (u16, u16), now: Instant) -> u8 {
        let count = match self.last {
            Some((at, before, count)) if before == cell && now - at < AGAIN => count % 3 + 1,
            _ => 1,
        };
        self.last = Some((now, cell, count));
        count
    }
}

/// One entry for each cell. The second cell of a wide character is empty.
pub(crate) fn cells(line: &[Run], cols: usize) -> Vec<&str> {
    let mut cells = Vec::with_capacity(cols);
    for glyph in line.iter().flat_map(|run| run.text.graphemes(true)) {
        cells.push(glyph);
        cells.extend(std::iter::repeat_n("", glyph.width().saturating_sub(1)));
    }
    cells.resize(cols, " ");
    cells
}

/// The end of a word, and the lines that programs draw.
fn separates(cell: &str) -> bool {
    cell.chars()
        .next()
        .is_some_and(|c| c.is_whitespace() || "()[]{}',\"`│┃|".contains(c))
}

/// The word around `cell`, or the run of separators there.
pub(crate) fn word(lines: &[Vec<Run>], cols: usize, (col, row): (u16, u16)) -> (usize, usize) {
    let Some(line) = lines.get(usize::from(row)) else {
        return (0, 0);
    };
    let (cells, col) = (cells(line, cols), usize::from(col).min(cols - 1));
    // Separators do not form words: only equal ones belong together.
    let same = |other: usize| match separates(cells[col]) {
        true => cells[other] == cells[col],
        false => !separates(cells[other]),
    };
    let start = (0..col).rev().take_while(|at| same(*at)).last();
    let end = (col..cols).take_while(|at| same(*at)).last();
    let base = usize::from(row) * cols;
    (base + start.unwrap_or(col), base + end.unwrap_or(col) + 1)
}

/// What cannot be part of an address or a path in running text.
pub(crate) fn ends_link(c: char) -> bool {
    c.is_whitespace() || c.is_control() || "\"'<>`\\^{}│┃".contains(c)
}

/// `text` without the punctuation after it, which belongs to the sentence around it.
pub(crate) fn without_sentence(text: &str) -> &str {
    let mut text = text;
    // Counted once: a long row of brackets must stay cheap.
    let count = |which| text.matches(which).count();
    let (mut round, mut square) = ((count('('), count(')')), (count('['), count(']')));
    while let Some(c) = text.chars().next_back() {
        let brackets = match c {
            ')' => Some(&mut round),
            ']' => Some(&mut square),
            '.' | ',' | ';' | ':' | '!' | '?' => None,
            _ => break,
        };
        if let Some((open, close)) = brackets {
            if *open >= *close {
                break;
            }
            *close -= 1;
        }
        text = &text[..text.len() - c.len_utf8()];
    }
    text
}

/// The web address printed at `cell`, also when it continues on the next row. `wrapped`
/// tells whether a row continues the one above it.
pub(crate) fn address(
    lines: &[Vec<Run>],
    cols: usize,
    (col, row): (u16, u16),
    wrapped: impl Fn(u16) -> bool,
) -> Option<String> {
    let (mut first, mut last) = (row, row);
    while first > 0 && wrapped(first) {
        first -= 1;
    }
    while usize::from(last) + 1 < lines.len() && wrapped(last + 1) {
        last += 1;
    }
    let cells: Vec<_> = (first..=last)
        .flat_map(|row| lines.get(usize::from(row)))
        .flat_map(|line| cells(line, cols))
        .collect();
    let at = usize::from(row - first) * cols + usize::from(col);
    let ends = |cell: &str| cell.starts_with(ends_link);
    if at >= cells.len() || ends(cells[at]) {
        return None;
    }
    let start = cells[..at].iter().rposition(|cell| ends(cell));
    let start = start.map_or(0, |before| before + 1);
    let text: String = cells[start..]
        .iter()
        .take_while(|cell| !ends(cell))
        .copied()
        .collect();
    let at = cells[start..at]
        .iter()
        .map(|cell| cell.len())
        .sum::<usize>();
    let lower = text.to_ascii_lowercase();
    let from = ["https://", "http://"]
        .iter()
        .flat_map(|scheme| lower.match_indices(scheme))
        .map(|(from, _)| from)
        .filter(|from| *from <= at)
        .max()?;
    let end = from + without_sentence(&text[from..]).len();
    (at < end).then(|| text[from..end].to_owned())
}

/// How the link of an Artifact starts. An id of 36 characters follows.
const ARTIFACT: &str = "ottiri://artifact/";

/// The link of an Artifact printed at `cell`. An agent breaks its lines itself in a narrow
/// terminal, so the link can continue on the next rows, after the space they start with.
pub(crate) fn artifact(lines: &[Vec<Run>], cols: usize, (col, row): (u16, u16)) -> Option<String> {
    let (row, col) = (usize::from(row), usize::from(col));
    let (mut text, mut at) = (String::new(), None);
    for (number, line) in lines
        .iter()
        .enumerate()
        .take(row + 4)
        .skip(row.saturating_sub(3))
    {
        let cells = cells(line, cols);
        let blank = |cell: &&str| cell.starts_with(ends_link);
        let start = cells.iter().take_while(|cell| blank(cell)).count();
        let end = cells.len() - cells.iter().rev().take_while(|cell| blank(cell)).count();
        for (place, cell) in cells.iter().enumerate().take(end).skip(start) {
            if (number, place) == (row, col) {
                at = Some(text.len());
            }
            text.push_str(cell);
        }
    }
    let at = at?;
    let mut found = text.match_indices(ARTIFACT).filter_map(|(from, _)| {
        let end = from + ARTIFACT.len() + 36;
        let id = text.get(from + ARTIFACT.len()..end)?;
        let hex = |(n, c): (usize, char)| match n {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        };
        let fits = (from..end).contains(&at) && id.chars().enumerate().all(hex);
        fits.then(|| text[from..end].to_owned())
    });
    found.next()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vt::Grid;

    fn screen(text: &str) -> (Grid, Vec<Vec<Run>>) {
        let mut grid = Grid::new();
        grid.resize(20, 4);
        grid.feed(text.as_bytes());
        let rows = grid.rows();
        (grid, rows)
    }

    #[test]
    fn a_word_ends_at_separators_and_keeps_wide_characters() {
        let (_, rows) = screen("ab (src/main.rs) 界x\r\n\r\n");
        let at = |col, row| word(&rows, 20, (col, row));
        assert_eq!(at(0, 0), (0, 2));
        assert_eq!(at(7, 0), (4, 15));
        assert_eq!(at(3, 0), (3, 4));
        assert_eq!(at(18, 0), (17, 20));
        assert_eq!(at(5, 1), (20, 40));
    }

    #[test]
    fn an_address_is_found_across_rows_without_the_sentence_around_it() {
        let find = |text: &str, cell| {
            let (grid, rows) = screen(text);
            address(&rows, 20, cell, |row| grid.wrapped(row))
        };
        let long = "see https://e.x/abcdefghij/(k), ok";
        let url = Some("https://e.x/abcdefghij/(k)".to_owned());
        assert_eq!(find(long, (4, 0)), url);
        assert_eq!(find(long, (2, 1)), url);
        assert_eq!(find(long, (1, 0)), None);
        assert_eq!(find(long, (10, 1)), None, "the comma");
        assert_eq!(
            find("(http://a.b/c).", (3, 0)).as_deref(),
            Some("http://a.b/c")
        );
        assert_eq!(find("https://e.x/one\r\ntwo", (0, 1)), None);
        assert_eq!(find("file:///etc/passwd", (3, 0)), None);
    }

    #[test]
    fn an_artifact_is_found_also_when_its_program_broke_the_line() {
        let url = "ottiri://artifact/01234567-89ab-cdef-0123-456789abcdef";
        let (_, rows) = screen(&format!("see {}", &url[..14]));
        let find = |rows: &[Vec<Run>], cell| artifact(rows, 20, cell);
        assert_eq!(find(&rows, (5, 0)), None);
        let broken = format!(
            "  {}\r\n  {}\r\n  {}\r\n  {}. x",
            &url[..16],
            &url[16..32],
            &url[32..48],
            &url[48..]
        );
        let (_, rows) = screen(&broken);
        for cell in [(3, 0), (2, 1), (17, 2), (7, 3)] {
            assert_eq!(find(&rows, cell).as_deref(), Some(url), "{cell:?}");
        }
        for cell in [(0, 0), (8, 3), (10, 3)] {
            assert_eq!(find(&rows, cell), None, "{cell:?}");
        }
    }

    #[test]
    fn presses_count_on_one_cell_and_within_a_time() {
        let (mut presses, now) = (Presses::default(), Instant::now());
        let counts = [0, 100, 200, 300, 900]
            .map(|ms| presses.count((1, 1), now + Duration::from_millis(ms)));
        assert_eq!(counts, [1, 2, 3, 1, 1]);
        assert_eq!(presses.count((2, 1), now + Duration::from_millis(950)), 1);
    }
}
