//! What a Host tells about a session's project: its files, its Git changes and their text.
//! Everything here comes from files that anybody may have written, so it is only text.
use crate::{label, printable};
use serde::Deserialize;
use std::collections::BTreeMap;

/// More lines than this are not shown. Nobody reads them here, and each one costs memory.
const LINES: usize = 20_000;
/// A longer line is cut, for the same reason: some files have one line of megabytes.
const WIDTH: usize = 2_000;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct GitFile {
    path: String,
    #[serde(default)]
    orig_path: Option<String>,
    staged: String,
    unstaged: String,
}

/// The Host's answer to `get_git_status`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Status {
    pub is_repo: bool,
    branch: String,
    ahead: u32,
    behind: u32,
    files: Vec<GitFile>,
}

impl Status {
    /// The branch, and how it differs from the one it follows.
    pub fn summary(&self) -> String {
        let mut text = label(&self.branch);
        for (count, word) in [(self.ahead, "ahead"), (self.behind, "behind")] {
            if count > 0 {
                text += &format!(" · {count} {word}");
            }
        }
        text
    }
}

/// Which two states of a file are compared, in the Host's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    Unstaged,
    Staged,
    Untracked,
}

impl Mode {
    pub fn word(self) -> &'static str {
        match self {
            Self::Unstaged => "unstaged",
            Self::Staged => "staged",
            Self::Untracked => "untracked",
        }
    }

    pub fn heading(self) -> &'static str {
        match self {
            Self::Unstaged => "NOT STAGED",
            Self::Staged => "STAGED",
            Self::Untracked => "NEW FILES",
        }
    }
}

/// One changed file. A file that is staged and changed again is two of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// From the top folder of the repository.
    pub path: String,
    pub mode: Mode,
    pub letter: char,
    /// What happened, when the letter alone does not say it.
    pub note: String,
}

impl Change {
    /// The same row after the Host was asked again.
    pub fn same(&self, other: &Self) -> bool {
        (&self.path, self.mode) == (&other.path, other.mode)
    }

    pub fn deleted(&self) -> bool {
        self.letter == 'D'
    }
}

/// The rows of the list: not staged, staged, new.
pub fn changes(status: &Status) -> Vec<Change> {
    let mut found = Vec::new();
    for file in &status.files {
        let column = |text: &str| text.chars().next().unwrap_or(' ');
        let (staged, unstaged) = (column(&file.staged), column(&file.unstaged));
        let change = |mode, letter, note: String| Change {
            path: file.path.clone(),
            mode,
            letter,
            note,
        };
        // Both sides of a merge touched it. There is one file to look at.
        if staged == 'U' || unstaged == 'U' || matches!((staged, unstaged), ('A', 'A') | ('D', 'D'))
        {
            found.push(change(Mode::Unstaged, '!', "conflict".into()));
            continue;
        }
        if staged == '?' {
            found.push(change(Mode::Untracked, 'A', String::new()));
            continue;
        }
        let note = |letter| match &file.orig_path {
            Some(from) if letter == 'R' || letter == 'C' => format!("from {}", label(from)),
            _ => String::new(),
        };
        if !matches!(staged, ' ' | '!') {
            found.push(change(Mode::Staged, staged, note(staged)));
        }
        if !matches!(unstaged, ' ' | '!') {
            found.push(change(Mode::Unstaged, unstaged, note(unstaged)));
        }
    }
    found.sort_by_key(|change| change.mode);
    found
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Same,
    Added,
    Removed,
    /// Where the next lines are, or something Git or this window says about the file.
    Note,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: Kind,
    /// The number in the file, or in the old one for a removed line.
    pub number: Option<u32>,
    pub text: String,
}

/// The text of one file or of its changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    pub lines: Vec<Line>,
    pub added: usize,
    pub removed: usize,
}

impl Page {
    fn push(&mut self, kind: Kind, number: Option<u32>, text: &str) {
        self.lines.push(Line {
            kind,
            number,
            text: shown(text),
        });
    }

    fn note(text: &str) -> Self {
        let mut page = Self::default();
        page.push(Kind::Note, None, text);
        page
    }
}

/// Text that cannot reorder or hide itself. Tabs become spaces; the rest gets a visible mark.
fn shown(text: &str) -> String {
    let mut line = String::new();
    for (at, c) in text.strip_suffix('\r').unwrap_or(text).chars().enumerate() {
        match c {
            _ if at == WIDTH => {
                line.push('…');
                break;
            }
            '\t' => line.push_str("    "),
            c if printable(c) => line.push(c),
            _ => line.push('\u{fffd}'),
        }
    }
    line
}

/// The two first line numbers of `@@ -3,4 +5,6 @@`.
fn starts(header: &str) -> Option<(u32, u32)> {
    let mut parts = header.split(' ').skip(1);
    let mut start = |sign| {
        let range = parts.next()?.strip_prefix(sign)?;
        range.split(',').next()?.parse().ok()
    };
    Some((start('-')?, start('+')?))
}

/// Read a unified diff of one file.
pub fn diff(text: &str) -> Page {
    let mut page = Page::default();
    let (mut old, mut new, mut inside) = (0, 0, false);
    for line in text.lines() {
        // Lines of the file start with a sign or a space, so this is a second header: a file
        // that became a link has one for each.
        inside &= !line.starts_with("diff ");
        if let Some((a, b)) = line.starts_with("@@ ").then(|| starts(line)).flatten() {
            (old, new, inside) = (a, b, true);
            // Git ends the header with the function the lines are in.
            let place = line.splitn(3, "@@").nth(2).unwrap_or_default().trim();
            // A deleted file has no new lines.
            let text = format!("Line {}  {place}", if b == 0 { a } else { b });
            page.push(Kind::Note, None, text.trim_end());
        } else if !inside {
            // The file names are above the diff already. The rest says what is not in lines.
            let known = ["diff ", "index ", "--- ", "+++ ", "similarity ", "copy "];
            if !line.is_empty() && !known.iter().any(|start| line.starts_with(start)) {
                page.push(
                    Kind::Note,
                    None,
                    match line.split(" mode ").next() {
                        Some("new file") => "New file",
                        Some("deleted file") => "Deleted file",
                        _ => line,
                    },
                );
            }
        } else if let Some(text) = line.strip_prefix('+') {
            page.push(Kind::Added, Some(new), text);
            page.added += 1;
            new += 1;
        } else if let Some(text) = line.strip_prefix('-') {
            page.push(Kind::Removed, Some(old), text);
            page.removed += 1;
            old += 1;
        } else if let Some(text) = line.strip_prefix('\\') {
            page.push(Kind::Note, None, text.trim());
        } else {
            page.push(
                Kind::Same,
                Some(new),
                line.strip_prefix(' ').unwrap_or(line),
            );
            (old, new) = (old + 1, new + 1);
        }
    }
    let count = page.lines.len();
    if count == 0 {
        return Page::note("No difference in the text");
    }
    if count > LINES {
        page.lines.truncate(LINES);
        page.push(
            Kind::Note,
            None,
            &format!("{} more lines are not shown", count - LINES),
        );
    }
    page
}

/// Read a file of `size` bytes from its beginning.
pub fn file(bytes: &[u8], size: u64) -> Page {
    if size == 0 {
        return Page::note("This file is empty");
    }
    let cut = (bytes.len() as u64) < size;
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        // The end can lie inside a character.
        Err(error) if cut && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or_default()
        }
        Err(_) => return Page::note("This is not a text file"),
    };
    if text.contains('\0') {
        return Page::note("This is not a text file");
    }
    let mut page = Page::default();
    for (line, number) in text.lines().zip(1..).take(LINES) {
        page.push(Kind::Same, Some(number), line);
    }
    if cut || text.lines().nth(LINES).is_some() {
        page.push(Kind::Note, None, "The rest of this file is not shown");
    }
    page
}

/// A file or folder as `list_dir` and `search_dir` name it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
}

/// Folders the Host was asked for. An error is what it answered.
pub type Folders = BTreeMap<String, Result<Vec<Entry>, String>>;

/// The rows of the tree with their depth. A folder is open when `folders` has it.
pub fn tree(root: &str, folders: &Folders) -> Vec<(usize, Result<Entry, String>)> {
    fn add(
        at: &str,
        depth: usize,
        folders: &Folders,
        rows: &mut Vec<(usize, Result<Entry, String>)>,
    ) {
        match folders.get(at) {
            None => {}
            Some(Err(error)) => rows.push((depth, Err(error.clone()))),
            Some(Ok(entries)) => {
                for entry in entries {
                    rows.push((depth, Ok(entry.clone())));
                    if entry.is_dir {
                        add(&entry.path, depth + 1, folders, rows);
                    }
                }
            }
        }
    }
    let mut rows = Vec::new();
    add(root, 0, folders, &mut rows);
    rows
}

/// The folder part of a path, and its last name.
pub fn split(path: &str) -> (&str, &str) {
    let path = path.trim_end_matches('/');
    path.rsplit_once('/').unwrap_or(("", path))
}

#[cfg(test)]
#[path = "project_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    fn status(files: &[(&str, &str, Option<&str>)]) -> Status {
        Status {
            is_repo: true,
            branch: "main".into(),
            ahead: 2,
            behind: 0,
            files: files
                .iter()
                .map(|(columns, path, from)| GitFile {
                    path: (*path).into(),
                    orig_path: from.map(Into::into),
                    staged: columns[..1].into(),
                    unstaged: columns[1..].into(),
                })
                .collect(),
        }
    }

    #[test]
    fn a_file_is_listed_for_each_state_it_differs_in() {
        let status = status(&[
            ("??", "new.txt", None),
            ("MM", "both.rs", None),
            ("R ", "to.rs", Some("from.rs")),
            (" D", "gone.rs", None),
            ("UU", "fight.rs", None),
            ("AA", "twice.rs", None),
        ]);
        let rows: Vec<_> = changes(&status)
            .into_iter()
            .map(|change| (change.mode, change.letter, change.path, change.note))
            .collect();
        let row = |mode, letter, path: &str, note: &str| (mode, letter, path.into(), note.into());
        assert_eq!(
            rows,
            [
                row(Mode::Unstaged, 'M', "both.rs", ""),
                row(Mode::Unstaged, 'D', "gone.rs", ""),
                row(Mode::Unstaged, '!', "fight.rs", "conflict"),
                row(Mode::Unstaged, '!', "twice.rs", "conflict"),
                row(Mode::Staged, 'M', "both.rs", ""),
                row(Mode::Staged, 'R', "to.rs", "from from.rs"),
                row(Mode::Untracked, 'A', "new.txt", ""),
            ]
        );
        assert_eq!(status.summary(), "main · 2 ahead");
    }

    #[test]
    fn a_diff_gets_the_numbers_of_its_lines() {
        let page = diff(
            "diff --git a/a b/a\nindex 1..2 100644\n--- a/a\n+++ b/a\n@@ -3,3 +3,3 @@ fn main()\n same\n--- minus\n+++ plus\n\n\\ No newline at end of file\n",
        );
        let rows: Vec<_> = page
            .lines
            .iter()
            .map(|line| (line.kind, line.number, line.text.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                (Kind::Note, None, "Line 3  fn main()"),
                (Kind::Same, Some(3), "same"),
                (Kind::Removed, Some(4), "-- minus"),
                (Kind::Added, Some(4), "++ plus"),
                (Kind::Same, Some(5), ""),
                (Kind::Note, None, "No newline at end of file"),
            ]
        );
        assert_eq!((page.added, page.removed), (1, 1));
    }

    #[test]
    fn what_is_not_in_lines_is_said() {
        let text = |page: Page| page.lines[0].text.clone();
        assert_eq!(text(diff("")), "No difference in the text");
        assert_eq!(
            text(diff(
                "diff --git a/x b/x\nold mode 100644\nnew mode 100755\n"
            )),
            "old mode 100644"
        );
        assert_eq!(
            text(diff(
                "diff --git a/x b/x\nindex 1..2\nBinary files a/x and b/x differ\n"
            )),
            "Binary files a/x and b/x differ"
        );
        assert_eq!(text(file(b"", 0)), "This file is empty");
        assert_eq!(text(file(b"\x89PNG\0", 5)), "This is not a text file");
    }

    #[test]
    fn a_file_cannot_hide_text_and_is_cut_when_it_is_long() {
        let text = "a\u{202e}b\x1b[2J\tc\r\n";
        let page = file(text.as_bytes(), text.len() as u64);
        assert_eq!(page.lines.len(), 1);
        assert_eq!(page.lines[0].text, "a\u{fffd}b\u{fffd}[2J    c");
        // Cut inside the second character.
        let page = file(&"éé".as_bytes()[..3], 4);
        assert_eq!(page.lines[0].text, "é");
        assert_eq!(page.lines[1].kind, Kind::Note);
        let long = "x\n".repeat(LINES + 5);
        assert_eq!(
            file(long.as_bytes(), long.len() as u64).lines.len(),
            LINES + 1
        );
        let wide = file("y".repeat(WIDTH * 2).as_bytes(), WIDTH as u64 * 2);
        assert_eq!(wide.lines[0].text.chars().count(), WIDTH + 1);
    }

    #[test]
    fn the_tree_shows_open_folders_only() {
        let entry = |path: &str, is_dir| Entry {
            name: split(path).1.into(),
            path: path.into(),
            is_dir,
        };
        let mut folders = Folders::new();
        folders.insert(
            "/p".into(),
            Ok(vec![entry("/p/src", true), entry("/p/a", false)]),
        );
        let names = |folders: &Folders| -> Vec<_> {
            tree("/p", folders)
                .into_iter()
                .map(|(depth, row)| (depth, row.map_or_else(|error| error, |entry| entry.name)))
                .collect()
        };
        assert_eq!(names(&folders), [(0, "src".into()), (0, "a".into())]);
        folders.insert("/p/src".into(), Err("denied".into()));
        assert_eq!(
            names(&folders),
            [(0, "src".into()), (1, "denied".into()), (0, "a".into())]
        );
        assert_eq!(split("a.rs"), ("", "a.rs"));
        assert_eq!(split("src/deep/"), ("src", "deep"));
    }
}
