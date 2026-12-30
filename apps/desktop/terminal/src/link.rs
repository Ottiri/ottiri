//! What a click on printed text can open: a web address, or a file that the text names. All of
//! it is untrusted. A text rarely says exactly where a path starts and ends, so there can be
//! several readings, and whoever opens one asks the Host which of them exists.
use crate::{Run, place, pointer};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// Not checked yet.
    Web(String),
    File(Named),
}

/// A file as a text names it, on the Host of its session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    /// As it is printed at that place, for a message.
    pub said: String,
    /// What it can mean, the most exact first: absolute, from `~/`, or from the session's folder.
    pub paths: Vec<String>,
    /// `said` is what the text shows there. A link can show something else.
    pub printed: bool,
}

/// Longer than this is no path.
const LONG: usize = 4096;
/// How many lines a program may have broken a path into, before and after the clicked one.
const BROKEN: usize = 3;
/// It broke the line there only when at most this many cells were left.
const EDGE: usize = 12;
/// A single name is a file only with one of these endings: `a.b` is often something else.
const ENDINGS: &[&str] = &[
    "bash", "bmp", "c", "cc", "cfg", "conf", "cpp", "cs", "css", "csv", "diff", "gif", "go", "h",
    "hpp", "html", "ini", "java", "jpeg", "jpg", "js", "json", "jsonl", "jsx", "kt", "lock", "log",
    "lua", "md", "mjs", "mp4", "patch", "pdf", "php", "png", "py", "rb", "rs", "scss", "sh",
    "slint", "sql", "svelte", "svg", "swift", "toml", "ts", "tsv", "tsx", "txt", "vue", "webm",
    "webp", "xml", "yaml", "yml", "zig",
];

fn rooted(text: &str) -> bool {
    place::is_whole(text) || text.starts_with("~/")
}

fn ending(name: &str) -> Option<&str> {
    let (before, end) = name.rsplit_once('.')?;
    let fits = (1..=8).contains(&end.len()) && end.chars().all(|c| c.is_ascii_alphanumeric());
    (fits && !before.is_empty() && end.contains(|c: char| c.is_ascii_alphabetic())).then_some(end)
}

/// Whether `text` is one name with the ending of a file.
fn single(text: &str) -> bool {
    let known = |end: &str| ENDINGS.contains(&end.to_ascii_lowercase().as_str());
    !text.contains(|c| c == '/' || hidden(c)) && ending(text).is_some_and(known)
}

/// Whether `text` is most probably a path, so that it can be shown as a link. `/clear` is a
/// command and `and/or` are words.
pub fn is_path(text: &str) -> bool {
    if text.len() > LONG || text.contains("//") || text.chars().any(hidden) {
        return false;
    }
    if place::is_windows(text) || !text.contains('/') && text.contains('\\') {
        return is_windows_path(text);
    }
    let name = text.rsplit('/').next().unwrap_or_default();
    let deep = text.trim_end_matches('/').matches('/').count() > 1;
    match rooted(text) {
        true => (deep || text.starts_with("~/")) && text.len() > 2 || ending(name).is_some(),
        false => text.contains('/') && !text.contains(':') && ending(name).is_some(),
    }
}

/// `C:\work\a.txt` or `src\a.txt`. `\n` in other text is no path.
fn is_windows_path(text: &str) -> bool {
    let whole = place::is_windows(text);
    let names = &text[if whole { 2 } else { 0 }..];
    let mut parts = names.split(['/', '\\']);
    let begins = parts.next().is_some_and(|it| it.is_empty() == whole);
    let last = names.trim_end_matches(['/', '\\']);
    let last = last.rsplit(['/', '\\']).next().unwrap_or_default();
    let odd = |c| matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|');
    begins && !names.contains(odd) && (whole && !last.is_empty() || ending(last).is_some())
}

/// The same for one that stands by itself, as in backticks.
pub fn is_file(text: &str) -> bool {
    is_path(text) || single(text)
}

/// Without the number of a line and what follows it: `:42`, `:42:7`, `:42-50`, `:42:text` as
/// `grep` prints it, `(12,5)`, `#L42` or `#L42-L50`.
fn without_line(text: &str) -> &str {
    for (at, c) in text.char_indices().skip(1) {
        let rest = &text[at + c.len_utf8()..];
        let number = match c {
            ':' | '(' => rest,
            '#' => rest.strip_prefix('L').unwrap_or_default(),
            _ => continue,
        };
        let after = number.trim_start_matches(|c: char| c.is_ascii_digit());
        let ends = after.is_empty() || after.starts_with([':', '-', ',', ')']);
        if after.len() < number.len() && ends {
            return &text[..at];
        }
    }
    text
}

/// Characters that change how a name looks, or cannot be seen.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

/// What `path` can mean: Git puts `a/` and `b/` before the names in a diff.
pub fn readings(path: String) -> Vec<String> {
    let bare = path.strip_prefix("a/").or_else(|| path.strip_prefix("b/"));
    let bare = bare.filter(|bare| !bare.is_empty()).map(str::to_owned);
    std::iter::once(path).chain(bare).collect()
}

/// The part of a word around `at` inside brackets or after `=`: `Read(src/main.rs)`,
/// `--out=/tmp/x.png`.
fn inner(word: &str, at: usize) -> std::ops::Range<usize> {
    let start = word[..at]
        .rfind(['(', '[', '{', '='])
        .map_or(0, |at| at + 1);
    let end = word[at..].find([')', ']', '}']);
    start..end.map_or(word.len(), |len| at + len)
}

/// The word around `at` when a backslash does not end one.
fn wide_word(text: &str, at: usize) -> std::ops::Range<usize> {
    let ends = |c: char| c != '\\' && pointer::ends_link(c);
    let start = text[..at].rfind(ends);
    let start = start.map_or(0, |it| {
        it + text[it..].chars().next().map_or(0, char::len_utf8)
    });
    let end = text[at..].find(ends);
    start..end.map_or(text.len(), |len| at + len)
}

/// Whether the word around `at` is a path of Windows. Elsewhere a backslash ends a word.
fn has_windows_path(word: &str, at: usize) -> bool {
    let fits = |it: &str| it.contains('\\') && is_path(it) && is_windows_path(it);
    word.len() <= LONG && (fits(tidy(word)) || fits(tidy(&word[inner(word, at)])))
}

fn windows_word(text: &str, at: usize) -> Option<std::ops::Range<usize>> {
    let word = wide_word(text, at);
    (word.contains(&at) && has_windows_path(&text[word.clone()], at - word.start)).then_some(word)
}

/// Where the path in `text` is, without the brackets and the sentence around it.
fn trimmed(text: &str) -> std::ops::Range<usize> {
    let start = text.len() - text.trim_start_matches(['(', '[', '{', '@']).len();
    let end = start + pointer::without_sentence(&text[start..]).len();
    start..end
}

/// The path that `text` names, without what stands around it.
fn tidy(text: &str) -> &str {
    let text = without_line(&text[trimmed(text)]);
    &text[trimmed(text)]
}

/// The paths in a line of prose: where each is, and what it names.
pub fn paths_in(text: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let mut found = Vec::new();
    let mut at = 0;
    // Up to here the text is known to have no path of Windows: long text stays cheap.
    let mut none = 0;
    while let Some(c) = text[at..].chars().next() {
        let next = at + c.len_utf8();
        // Quotes can hold a path with spaces.
        if matches!(c, '"' | '\'') {
            let line = text[next..].split('\n').next().unwrap_or_default();
            if let Some(len) = line.find(c)
                && rooted(&line[..len])
                && is_path(without_line(&line[..len]))
            {
                found.push((next..next + len, without_line(&line[..len]).to_owned()));
                at = next + len + 1;
                continue;
            }
        }
        if pointer::ends_link(c) {
            at = next;
            continue;
        }
        let len = text[at..].find(pointer::ends_link);
        let len = len.unwrap_or(text.len() - at);
        let mut end = at + len;
        if at >= none && text[end..].starts_with('\\') {
            let wide = at..wide_word(text, at).end;
            match has_windows_path(&text[wide.clone()], 0) {
                true => end = wide.end,
                false => none = wide.end,
            }
        }
        let word = &text[at..end];
        let start = at;
        at += word.len();
        if word.len() > LONG {
            continue;
        }
        // The last bracket or `=`, seen from the end of what is inside.
        let last = word
            .trim_end_matches([')', ']', '}', '.', ',', ';', ':'])
            .len();
        let part = inner(word, last);
        let part = match is_path(tidy(&word[part.clone()])) {
            true if word.contains('=') || !is_path(tidy(word)) => part,
            _ => 0..word.len(),
        };
        let at = start + part.start;
        let word = &word[part];
        let (range, path) = (trimmed(word), tidy(word));
        // One that ends with a slash is a folder.
        if is_path(path) && !path.ends_with(['/', '\\']) {
            found.push((at + range.start..at + range.end, path.to_owned()));
        }
    }
    found
}

/// The path of a `file:` address. The computer it can name is the session's own.
pub fn from_url(url: &str) -> Option<String> {
    let rest = url
        .get(5..)
        .filter(|_| url[..5].eq_ignore_ascii_case("file:"))?;
    let rest = match rest.strip_prefix("//") {
        Some(rest) => &rest[rest.find('/')?..],
        None => rest,
    };
    let path = decoded(without_line(rest))?;
    // `file:///C:/work`
    let path = match path.strip_prefix('/').filter(|it| place::is_windows(it)) {
        Some(path) => path.to_owned(),
        None => path,
    };
    let fits = !path.is_empty() && path.len() <= LONG && !path.chars().any(hidden);
    fits.then_some(path)
}

/// An address for a path of any kind. [`from_url`] reads it back.
pub fn to_url(path: &str) -> String {
    let mut url = String::from("file:");
    for byte in path.bytes() {
        match byte {
            b'/' | b'.' | b'-' | b'_' | b'~' => url.push(byte.into()),
            byte if byte.is_ascii_alphanumeric() => url.push(byte.into()),
            byte => url.push_str(&format!("%{byte:02X}")),
        }
    }
    // Two slashes would stand for a computer.
    url.replacen("file://", "file:///", 1)
}

/// Text with `%20` and the like. `None`: it is not UTF-8.
pub fn decoded(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = bytes.get(at + 1..at + 3).filter(|_| bytes[at] == b'%');
        let hex = hex.filter(|hex| hex.iter().all(u8::is_ascii_hexdigit));
        match hex.and_then(|hex| std::str::from_utf8(hex).ok()) {
            Some(hex) => {
                out.push(u8::from_str_radix(hex, 16).ok()?);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// One printed line, which can take several rows.
struct Line {
    text: String,
    /// Where the clicked cell is.
    at: Option<usize>,
    /// How many cells are free at the end, up to the edge or a frame.
    free: usize,
}

/// Lines that programs draw around text.
fn frame(c: char) -> bool {
    c.is_whitespace() || "│┃|╎▏▎▌".contains(c)
}

impl Line {
    fn inside(&self) -> std::ops::Range<usize> {
        let start = self.text.len() - self.text.trim_start_matches(frame).len();
        start..self.text.trim_end_matches(frame).len().max(start)
    }
    fn word(&self, at: usize) -> std::ops::Range<usize> {
        if let Some(word) = windows_word(&self.text, at) {
            return word;
        }
        let before = self.text[..at].char_indices().rev();
        let mut before = before.take_while(|(_, c)| !pointer::ends_link(*c));
        let start = before.by_ref().last().map_or(at, |(start, _)| start);
        let len = self.text[at..].find(pointer::ends_link);
        start..len.map_or(self.text.len(), |len| at + len)
    }
}

/// The file named at `cell`. `wrapped` tells whether a row continues the one above it.
pub(crate) fn file(
    rows: &[Vec<Run>],
    cols: usize,
    (col, row): (u16, u16),
    wrapped: impl Fn(u16) -> bool,
) -> Option<Named> {
    let mut lines: Vec<Line> = Vec::new();
    let mut here = None;
    for (number, runs) in rows.iter().enumerate() {
        if number == 0 || !wrapped(number as u16) {
            lines.push(Line {
                text: String::new(),
                at: None,
                free: cols,
            });
        }
        let index = lines.len() - 1;
        let line = &mut lines[index];
        let cells = pointer::cells(runs, cols);
        let blank = |cell: &&&str| cell.trim().is_empty();
        let free = cells.iter().rev().take_while(blank).count();
        let used = &cells[..cells.len() - free];
        line.free = match used.split_last() {
            Some((edge, before)) if edge.starts_with(frame) => {
                before.iter().rev().take_while(blank).count()
            }
            _ => free,
        };
        for (place, cell) in cells.into_iter().enumerate() {
            if (place, number) == (usize::from(col), usize::from(row)) {
                line.at = Some(line.text.len());
                here = Some(index);
            }
            line.text.push_str(cell);
        }
    }
    let here = here?;
    let line = &lines[here];
    // The second cell of a wide character is empty.
    let at = line.at.filter(|at| *at < line.text.len())?;
    let mut paths = Vec::new();
    let mut add = |text: &str| {
        let text = match from_url(text) {
            Some(path) => path,
            None => tidy(text).to_owned(),
        };
        for text in readings(text) {
            if !text.is_empty() && text.len() <= LONG && !paths.contains(&text) {
                paths.push(text);
            }
        }
    };

    for quote in ['"', '\'', '`'] {
        let before = &line.text[..at];
        let open = before
            .rfind(quote)
            .filter(|_| before.matches(quote).count() % 2 == 1);
        let Some(open) = open else { continue };
        let inside = &line.text[open + 1..];
        if let Some(len) = inside.find(quote).filter(|len| open + 1 + len > at)
            && is_file(tidy(&inside[..len]))
        {
            add(&inside[..len]);
        }
    }
    if line.text[at..].starts_with(pointer::ends_link) && windows_word(&line.text, at).is_none() {
        let said = paths.first()?.clone();
        return Some(Named {
            said,
            paths,
            printed: true,
        });
    }

    let span = line.word(at);
    let word = &line.text[span.clone()];
    if word.len() > LONG {
        return None;
    }
    // A program that breaks lines itself leaves a path in pieces: the last word of a line, and
    // the first one of the next.
    let mut before = vec![""];
    let mut after = vec![""];
    let mut meets = span.start == line.inside().start;
    for line in lines[..here].iter().rev().take(BROKEN) {
        let inside = line.inside();
        if !meets || inside.is_empty() || line.free > EDGE {
            break;
        }
        let last = line.text[..inside.end].char_indices().next_back()?.0;
        let piece = line.word(last).start.max(inside.start);
        if line.text[last..].starts_with(pointer::ends_link) {
            break;
        }
        before.push(&line.text[piece..inside.end]);
        meets = piece == inside.start;
    }
    let mut meets = span.end >= line.inside().end && line.free <= EDGE;
    for line in lines[here + 1..].iter().take(BROKEN) {
        let inside = line.inside();
        if !meets || inside.is_empty() {
            break;
        }
        let piece = line.word(inside.start).end.min(inside.end);
        if piece == inside.start {
            break;
        }
        after.push(&line.text[inside.start..piece]);
        meets = piece == inside.end && line.free <= EDGE;
    }
    let said = tidy(word).to_owned();
    for first in (0..before.len()).rev() {
        for last in (0..after.len()).rev() {
            let start: String = before[..=first].iter().rev().copied().collect();
            let end: String = after[..=last].concat();
            let whole = format!("{start}{word}{end}");
            let broken = first + last > 0;
            // Only what surely starts a path is put together.
            if broken && !(rooted(tidy(&whole)) && is_path(tidy(&whole))) {
                continue;
            }
            if broken || from_url(&whole).is_some() || is_file(tidy(&whole)) {
                add(&whole);
            }
        }
    }
    // `Read(src/main.rs)` and `--out=/tmp/x.png`.
    let inner = &word[inner(word, at - span.start)];
    if inner != word && is_file(tidy(inner)) {
        add(inner);
    }
    let said = match paths.len() {
        0 => return None,
        1 => paths[0].clone(),
        _ => said,
    };
    Some(Named {
        said,
        paths,
        printed: true,
    })
}

#[cfg(test)]
#[path = "link_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vt::Grid;

    /// The readings of the text at a cell of a screen of 30 columns.
    fn at(text: &str, cell: (u16, u16)) -> Vec<String> {
        let mut grid = Grid::new();
        grid.resize(30, 6);
        grid.feed(text.as_bytes());
        let rows = grid.rows();
        file(&rows, 30, cell, |row| grid.wrapped(row)).map_or(Vec::new(), |named| named.paths)
    }

    #[test]
    fn a_path_is_found_without_what_stands_around_it() {
        for (text, path) in [
            ("/tmp/a/crop.png", "/tmp/a/crop.png"),
            ("~/notes.txt", "~/notes.txt"),
            ("src/main.rs", "src/main.rs"),
            ("src/main.rs:42", "src/main.rs"),
            ("src/main.rs:42:7.", "src/main.rs"),
            ("src/main.rs:42-50", "src/main.rs"),
            ("src/main.rs#L4-L9", "src/main.rs"),
            ("(src/main.rs).", "src/main.rs"),
            ("`src/main.rs`,", "src/main.rs"),
            ("\"src/main.rs\"", "src/main.rs"),
            ("@src/main.rs", "src/main.rs"),
            ("README.md", "README.md"),
            ("'my files/a b.txt'", "my files/a b.txt"),
            ("file:///tmp/a%20b.png", "/tmp/a b.png"),
            ("file://tower/tmp/a.png", "/tmp/a.png"),
            ("Read(src/main.rs)", "src/main.rs"),
            ("--out=/tmp/x.png", "/tmp/x.png"),
            ("src/main.rs:12:fn main() {", "src/main.rs"),
            ("src/x.ts(12,5): error", "src/x.ts"),
            ("+++ b/src/main.rs", "src/main.rs"),
        ] {
            let found = at(text, (11.min(text.len() as u16 - 3), 0));
            assert_eq!(found.last().map(String::as_str), Some(path), "{text}");
        }
    }

    #[test]
    fn words_are_no_paths() {
        for text in [
            "and/or",
            "hello world",
            "1.5",
            "/clear",
            "e.g.",
            "a.b",
            "12/25",
            r"a\nb",
            r"\033[0m.x",
        ] {
            assert!(at(text, (2, 0)).is_empty(), "{text}");
        }
        assert!(at("see src/main.rs", (3, 0)).is_empty(), "a space");
        assert!(at("see src/main.rs", (28, 0)).is_empty(), "nothing");
    }

    #[test]
    fn a_path_goes_on_in_the_next_line() {
        let long = "/scratch/a-long-folder/another-one/crop.png";
        let whole = Some(long.to_owned());
        // The terminal wrapped it.
        assert_eq!(
            at(&format!("see {long} now"), (3, 1)).first(),
            whole.as_ref()
        );
        // The program did, with an indent or a frame.
        let (one, two) = long.split_at(23);
        for text in [
            format!("  see {one}\r\n  {two} now"),
            format!("│ {one} │\r\n│ {two}   │"),
        ] {
            assert_eq!(at(&text, (12, 0)).first(), whole.as_ref(), "{text}");
            assert_eq!(at(&text, (5, 1)).first(), whole.as_ref(), "{text}");
        }
        // Each of these lines is whole.
        let list = at("/tmp/a.png\r\n/tmp/b.png", (3, 0));
        assert_eq!(list, ["/tmp/a.png"]);
        // This line ended before the edge.
        let list = at("see /tmp/docs/\r\nindex.html is", (6, 0));
        assert_eq!(list, ["/tmp/docs/"]);
    }

    #[test]
    fn other_addresses_name_no_path() {
        assert_eq!(from_url("https://e.x/a"), None);
        assert_eq!(from_url("file://host"), None);
        assert_eq!(from_url("file:///a%0ab"), None);
        assert_eq!(from_url("ü"), None);
    }

    #[test]
    fn paths_in_prose() {
        let names = |text: &str| -> Vec<String> {
            let found = paths_in(text).into_iter();
            found
                .map(|(range, path)| format!("{}={path}", &text[range]))
                .collect()
        };
        assert_eq!(
            names("See /tmp/a/b.png, (src/x.rs:4) and \"/my dir/c d.txt\"."),
            [
                "/tmp/a/b.png=/tmp/a/b.png",
                "src/x.rs:4=src/x.rs",
                "/my dir/c d.txt=/my dir/c d.txt"
            ]
        );
        assert_eq!(
            names("Read(src/a.rs) --out=/tmp/x/y.png /tmp/a/"),
            ["src/a.rs=src/a.rs", "/tmp/x/y.png=/tmp/x/y.png"]
        );
        assert_eq!(
            names(r#"C:\work\a.rs:4, src\b.rs and "C:\my dir\c d.txt"; "x/a.rs\n""#),
            [
                r"C:\work\a.rs:4=C:\work\a.rs",
                r"src\b.rs=src\b.rs",
                r"C:\my dir\c d.txt=C:\my dir\c d.txt",
                "x/a.rs=x/a.rs"
            ]
        );
        assert!(names("/tmp/re\u{202e}port.html").is_empty());
        // Hostile text stays cheap.
        let start = std::time::Instant::now();
        names(&")".repeat(32 * 1024));
        names(&"a/b) ".repeat(6000));
        names(&r"a\b\".repeat(8000));
        assert!(start.elapsed().as_secs() < 2);
        assert!(names("Use /clear and/or https://e.x/a.png, don't use Node.js").is_empty());
    }
}
