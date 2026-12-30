//! A safe subset of Markdown for what an agent wrote. The text is untrusted: HTML stays text,
//! nothing is loaded, and a link shows where it leads. What comes out is again Markdown, with
//! everything escaped except the few marks that Slint's styled text knows.
use ottiri_protocol::artifact::{links_in, parse_link};
use ottiri_terminal::{link, place};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use slint::StyledText;
use std::{ops::Range, rc::Rc};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Text,
    Heading,
    /// Keeps its spaces, in the terminal's typeface.
    Code,
    Rule,
}

/// One part of a message that is laid out by itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Block {
    pub kind: Kind,
    pub text: StyledText,
    /// "•" or "3." before a list item.
    pub mark: String,
    /// How deep in lists, and in quotes.
    pub depth: u8,
    pub quote: u8,
    /// Part of a long text whose next part follows without a gap.
    pub goes_on: bool,
    /// All of the code that starts with this block, to be copied.
    pub source: Option<Rc<str>>,
}

/// A column of a table that is too wide gets at least this many characters, or its longest word.
const COLUMN: usize = 8;
const WORD: usize = 24;
/// Between two columns.
const GAP: usize = 3;
/// A part of a long text has at most this many lines and bytes, so that only what is on the
/// screen has to be laid out.
const LINES: usize = 60;
const BYTES: usize = 6000;
/// Marks deeper than this are not indented further.
const DEPTH: usize = 6;

/// The name of a column is said again in each row of a wide table, up to this length.
const NAME: usize = 40;

/// What Slint's Markdown takes for a place to fill in.
const PLACE: char = '\u{e541}';

fn shown(c: char) -> bool {
    c != PLACE && crate::printable(c)
}

/// Text as it is, without control characters.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if shown(c) => out.push(c),
            _ => {}
        }
    }
    out
}

/// `text` as it is, in parts that are cheap to lay out.
pub fn plain(text: &str, kind: Kind) -> Vec<Block> {
    let text = clean(text);
    let mut parts = Vec::new();
    let (mut from, mut lines) = (0, 0);
    let mut end = 0;
    for line in text.split_inclusive('\n') {
        if lines == LINES || (lines > 0 && end - from + line.len() > BYTES) {
            parts.push(&text[from..end]);
            (from, lines) = (end, 0);
        }
        end += line.len();
        lines += 1;
    }
    parts.push(&text[from..]);
    let last = parts.len() - 1;
    let source = (kind == Kind::Code && !text.is_empty()).then(|| Rc::from(text.as_str()));
    let block = |(index, part): (usize, &str)| Block {
        kind,
        text: StyledText::from_plain_text(part.trim_end_matches('\n')),
        goes_on: index != last,
        source: source.clone().filter(|_| index == 0),
        ..Default::default()
    };
    parts.into_iter().enumerate().map(block).collect()
}

/// What a person wrote: no Markdown, but the paths in it are links.
pub fn prose(text: &str) -> Vec<Block> {
    let mut blocks = plain(text, Kind::Text);
    if let [block] = blocks.as_mut_slice()
        && !link::paths_in(text).is_empty()
    {
        let mut line = Inline::default();
        line.linked(&clean(text));
        block.text = line.styled();
    }
    blocks
}

/// A line of text in the making: as Markdown and as it reads.
#[derive(Default)]
struct Inline {
    marked: String,
    plain: String,
}

impl Inline {
    fn text(&mut self, text: &str) {
        for c in text.chars() {
            let starts = self.plain.is_empty() || self.plain.ends_with('\n');
            match c {
                '\n' => self.line(),
                // Spaces at the start of a line would mean something, or be lost.
                ' ' | '\t' if starts => self.push('\u{a0}'),
                '\t' => self.push(' '),
                c if shown(c) => self.push(c),
                _ => {}
            }
        }
    }
    /// The same, and paths in it become links.
    fn linked(&mut self, text: &str) {
        let mut done = 0;
        for (Range { start, end }, _) in links_in(text) {
            let url = &text[start..end];
            self.paths(&text[done..start]);
            self.begin_file();
            self.text(url);
            self.marked.push_str(&format!("](<{url}>)"));
            done = end;
        }
        self.paths(&text[done..]);
    }
    fn paths(&mut self, text: &str) {
        let mut at = 0;
        for (Range { start, end }, path) in link::paths_in(text) {
            self.text(&text[at..start]);
            self.begin_file();
            self.text(&text[start..end]);
            self.end_file(&path);
            at = end;
        }
        self.text(&text[at..]);
    }
    fn begin_file(&mut self) {
        self.marked.push('[');
    }
    fn end_file(&mut self, path: &str) {
        self.marked
            .push_str(&format!("](<{}>)", link::to_url(path)));
    }
    fn push(&mut self, c: char) {
        if c.is_ascii_punctuation() {
            self.marked.push('\\');
        }
        self.marked.push(c);
        self.plain.push(c);
    }
    fn line(&mut self) {
        if !self.plain.is_empty() {
            self.marked.push_str("\\\n");
            self.plain.push('\n');
        }
    }
    fn code(&mut self, text: &str) {
        let text: String = text.chars().filter(|c| shown(*c)).collect();
        if text.trim().is_empty() {
            return self.text(&text);
        }
        let mut longest = 0;
        let mut run = 0;
        for c in text.chars() {
            run = if c == '`' { run + 1 } else { 0 };
            longest = longest.max(run);
        }
        let fence = "`".repeat(longest + 1);
        // One space on each side is taken off again.
        self.marked.push_str(&format!("{fence} {text} {fence}"));
        self.plain.push_str(&text);
    }
    fn styled(self) -> StyledText {
        let marked = self.marked.trim_end_matches("\\\n");
        StyledText::from_markdown(marked)
            .unwrap_or_else(|_| StyledText::from_plain_text(self.plain.trim_end()))
    }
}

/// The path that the target of a Markdown link names, when it is no address.
fn target_file(target: &str) -> Option<String> {
    if let Some(path) = link::from_url(target) {
        return Some(path);
    }
    let scheme = target.split(['/', '?', '#']).next().unwrap_or_default();
    let line = |rest: &str| rest.starts_with(|c: char| c.is_ascii_digit());
    if scheme.split_once(':').is_some_and(|(_, rest)| !line(rest)) {
        return None;
    }
    let url = format!("file:{target}");
    link::from_url(&url).filter(|path| !target.starts_with("//") && link::is_file(path))
}

/// Whether the label of a link says which file it opens: the path, or its end.
fn tells(label: &str, path: &str) -> bool {
    let named = link::paths_in(label).into_iter().next();
    let named = named.filter(|(range, _)| *range == (0..label.len()));
    let label = named.map_or(label.to_owned(), |(_, path)| path);
    let label = label.split(':').next().unwrap_or_default();
    let end = || {
        path.strip_suffix(label)
            .is_some_and(|rest| rest.ends_with(['/', '\\']))
    };
    label == path
        || (!label.starts_with('~') && !place::is_whole(label) && link::is_file(label) && end())
}

struct Link {
    /// Where it leads, when the browser or another program may open it.
    opens: Option<String>,
    target: String,
    /// Where its label starts.
    label: usize,
}

/// The widths of the columns when the table may take `room` characters. `None`: even its words
/// do not fit.
fn fit(rows: &[Vec<Inline>], natural: Vec<usize>, room: usize) -> Option<Vec<usize>> {
    let room = room.checked_sub(GAP * natural.len().saturating_sub(1))?;
    if natural.iter().sum::<usize>() <= room {
        return Some(natural);
    }
    let mut widths: Vec<_> = natural.iter().map(|width| COLUMN.min(*width)).collect();
    for (at, cell) in rows.iter().flat_map(|row| row.iter().enumerate()) {
        let words = cell
            .plain
            .split_whitespace()
            .map(|word| word.chars().count());
        let longest = words.max().unwrap_or(0).min(WORD);
        widths[at] = widths[at].max(longest);
    }
    let mut left = room.checked_sub(widths.iter().sum())?;
    // The narrow columns get what they want first, and the others share the rest.
    let mut order: Vec<_> = (0..widths.len()).collect();
    order.sort_by_key(|at| natural[*at] - widths[*at]);
    for (done, at) in order.iter().enumerate() {
        let share = left / (order.len() - done);
        let more = share.min(natural[*at] - widths[*at]);
        widths[*at] += more;
        left -= more;
    }
    Some(widths)
}

/// `text` in lines of at most `width` characters, broken between words where that works.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let (mut line, mut used) = (String::new(), 0);
    for word in text.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        if used > 0 && used + 1 + word.len() > width {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        while word.len() > width {
            let rest = word.split_off(width);
            lines.push(word.into_iter().collect());
            word = rest;
        }
        if used > 0 {
            line.push(' ');
            used += 1;
        }
        used += word.len();
        line.extend(word);
    }
    if used > 0 || lines.is_empty() {
        lines.push(line);
    }
    lines
}

/// The table as text in columns. A cell that is a path is a link, also when it takes two lines.
fn lay_out(rows: &[Vec<Inline>], widths: &[usize]) -> Vec<Block> {
    let rule = |line: &str| {
        let parts: Vec<_> = widths.iter().map(|width| line.repeat(*width)).collect();
        parts.join(&line.repeat(GAP))
    };
    let wrapped = |row: &[Inline]| -> Vec<Vec<String>> {
        let cell = |(at, width): (usize, &usize)| {
            wrap(row.get(at).map_or("", |cell| cell.plain.as_str()), *width)
        };
        widths.iter().enumerate().map(cell).collect()
    };
    // Copied as Markdown: the lines here fit only this window.
    let mut source = String::new();
    for (index, row) in rows.iter().enumerate() {
        for cell in row {
            let cell = cell.plain.trim().replace('\n', " ").replace('|', "\\|");
            source.push_str(&format!("| {cell} "));
        }
        source.push_str("|\n");
        if index == 0 {
            source.push_str(&"|---".repeat(row.len()));
            source.push_str("|\n");
        }
    }
    let named = |row: &[Inline]| -> Vec<Option<String>> {
        let path = |cell: &Inline| {
            let whole = cell.plain.trim();
            let path = link::paths_in(whole).into_iter().next();
            let path = path.filter(|(range, _)| *range == (0..whole.len()));
            let single = || link::is_file(whole).then(|| whole.to_owned());
            path.map(|(_, path)| path).or_else(single)
        };
        row.iter().map(path).collect()
    };
    let rows: Vec<_> = rows.iter().map(|row| (named(row), wrapped(row))).collect();
    let tall = rows
        .iter()
        .any(|(_, cells)| cells.iter().any(|lines| lines.len() > 1));
    let last = rows.len().saturating_sub(1);
    let mut blocks: Vec<Block> = Vec::new();
    let mut out = Inline::default();
    let mut count = 0;
    let mut add = |out: &mut Inline, goes_on| {
        let source = blocks.is_empty().then(|| source.trim_end().into());
        blocks.push(Block {
            kind: Kind::Code,
            text: std::mem::take(out).styled(),
            goes_on,
            source,
            ..Default::default()
        });
    };
    for (index, (paths, cells)) in rows.iter().enumerate() {
        for number in 0..cells.iter().map(Vec::len).max().unwrap_or(0) {
            // Only what is on the screen has to be laid out.
            if count >= LINES || out.plain.len() > BYTES {
                add(&mut out, true);
                count = 0;
            }
            // Spaces at the end of a line are left out.
            let mut spaces = 0;
            for (at, lines) in cells.iter().enumerate() {
                let text = lines.get(number).map_or("", String::as_str);
                if !text.is_empty() {
                    out.text(&" ".repeat(spaces));
                    spaces = 0;
                    match paths.get(at).and_then(Option::as_ref) {
                        Some(path) => {
                            out.begin_file();
                            out.text(text);
                            out.end_file(path);
                        }
                        None => out.text(text),
                    }
                }
                spaces += widths[at] - text.chars().count() + GAP;
            }
            out.line();
            count += 1;
        }
        let line = match index {
            0 => rule("─"),
            // Rows of several lines need something between them.
            index if tall && index != last => rule("┄"),
            _ => continue,
        };
        out.text(&line);
        out.line();
        count += 1;
    }
    add(&mut out, false);
    blocks
}

#[derive(Default)]
struct Reader {
    blocks: Vec<Block>,
    line: Inline,
    /// The next number of each list around this place, or none for bullets.
    lists: Vec<Option<u64>>,
    mark: String,
    quote: usize,
    heading: bool,
    code: Option<String>,
    /// The marks that are open, as the text wrote them.
    open: Vec<String>,
    link: Option<Link>,
    rows: Vec<Vec<Inline>>,
    /// A table can be this many characters wide.
    columns: usize,
}

impl Reader {
    fn place(&self) -> (u8, u8) {
        (
            self.lists.len().min(DEPTH) as u8,
            self.quote.min(DEPTH) as u8,
        )
    }
    fn flush(&mut self) {
        let line = std::mem::take(&mut self.line);
        if line.plain.trim().is_empty() && self.mark.is_empty() {
            return;
        }
        let mut line = line;
        if self.heading {
            line.marked = format!("**{}**", line.marked.trim_end_matches("\\\n"));
        }
        let (depth, quote) = self.place();
        self.blocks.push(Block {
            kind: if self.heading {
                Kind::Heading
            } else {
                Kind::Text
            },
            text: line.styled(),
            mark: std::mem::take(&mut self.mark),
            depth,
            quote,
            goes_on: false,
            source: None,
        });
    }
    fn whole(&mut self, blocks: Vec<Block>) {
        let (depth, quote) = self.place();
        self.blocks.extend(blocks.into_iter().map(|block| Block {
            depth,
            quote,
            ..block
        }));
    }
    fn begin(&mut self, mark: &str) {
        self.line.marked.push_str(mark);
        self.open.push(mark.to_owned());
    }
    fn end(&mut self) {
        if let Some(mark) = self.open.pop() {
            self.line.marked.push_str(&mark);
        }
    }
    fn begin_link(&mut self, target: &str) {
        // An image in a link: the link counts.
        if self.link.is_some() {
            return self.open.push(String::new());
        }
        let opens = ottiri_protocol::link::checked_url(target).ok();
        let opens = opens.or_else(|| parse_link(target).map(|_| target));
        let opens = opens.filter(|url| url.chars().all(shown));
        let opens = opens.map(str::to_owned);
        let file = || target_file(target).filter(|path| path.chars().all(shown));
        let opens = opens.or_else(|| file().map(|path| link::to_url(&path)));
        if opens.is_some() {
            self.line.marked.push('[');
        }
        self.open.push("link".into());
        self.link = Some(Link {
            opens,
            target: target.to_owned(),
            label: self.line.plain.len(),
        });
    }
    fn end_link(&mut self) {
        if self.open.pop().is_none_or(|mark| mark.is_empty()) {
            return;
        }
        let Some(link) = self.link.take() else {
            return;
        };
        let label = self.line.plain[link.label.min(self.line.plain.len())..].to_owned();
        // Its label must not hide where it leads.
        let mut told = link.target.clone();
        if let Some(url) = link.opens {
            if label.is_empty() {
                self.line.text(&url);
            }
            let target = url.replace('&', "\\&");
            self.line.marked.push_str(&format!("](<{target}>)"));
            if let Some(path) = link::from_url(&url) {
                if !label.is_empty() && !tells(&label, &path) {
                    self.line.text(&format!(
                        " ({})",
                        path.chars().take(200).collect::<String>()
                    ));
                }
                return;
            }
            // It opens nothing but an Artifact of this Host.
            if parse_link(&url).is_some() {
                return;
            }
            let rest = url.split_once("://").map_or("", |(_, rest)| rest);
            let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
            told = host.rsplit('@').next().unwrap_or_default().to_owned();
            if label.is_empty() || label == url || label.trim_end_matches('/') == told {
                return;
            }
        }
        if !told.is_empty() && told != label && link.target != label {
            let told: String = told.chars().take(200).collect();
            self.line.text(&format!(" ({told})"));
        }
    }
    fn table(&mut self) {
        let rows = std::mem::take(&mut self.rows);
        let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
        let wide = |column: usize| {
            let cells = rows.iter().filter_map(|row| row.get(column));
            cells.map(|cell| cell.plain.chars().count()).max()
        };
        let natural: Vec<_> = (0..columns).map(|at| wide(at).unwrap_or(0)).collect();
        if let Some(widths) = fit(&rows, natural, self.columns) {
            return self.whole(lay_out(&rows, &widths));
        }
        // Too wide: each row as its own lines, with the names of the columns.
        let mut rows = rows.into_iter();
        let names = rows.next().unwrap_or_default().into_iter().map(|name| {
            let mut short: String = name.plain.chars().take(NAME).collect();
            if short.len() < name.plain.len() {
                short.push('…');
            }
            short
        });
        let names: Vec<_> = names.collect();
        for row in rows {
            for (at, cell) in row.into_iter().enumerate() {
                if cell.plain.is_empty() {
                    continue;
                }
                if let Some(name) = names.get(at).filter(|name| !name.is_empty()) {
                    self.line.marked.push_str("**");
                    self.line.text(name);
                    self.line.marked.push_str("**");
                    self.line.text(": ");
                }
                self.line.marked.push_str(&cell.marked);
                self.line.plain.push_str(&cell.plain);
                self.line.line();
            }
            self.flush();
        }
    }
    fn read(&mut self, event: Event<'_>, source: &str) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { .. } => {
                    self.flush();
                    self.heading = true;
                }
                Tag::BlockQuote(_) => {
                    self.flush();
                    self.quote += 1;
                }
                Tag::CodeBlock(_) => {
                    self.flush();
                    self.code = Some(String::new());
                }
                Tag::List(first) => {
                    self.flush();
                    self.lists.push(first);
                }
                Tag::Item => {
                    self.flush();
                    self.mark = match self.lists.last_mut() {
                        Some(Some(number)) => {
                            *number = number.saturating_add(1);
                            format!("{}.", *number - 1)
                        }
                        _ => "•".into(),
                    };
                }
                Tag::Emphasis => {
                    self.begin(if source.starts_with('_') { "_" } else { "*" });
                }
                Tag::Strong => {
                    // A heading is bold already.
                    self.begin(match source.starts_with('_') {
                        _ if self.heading => "",
                        true => "__",
                        false => "**",
                    });
                }
                Tag::Strikethrough => self.begin("~~"),
                Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                    self.begin_link(&dest_url);
                }
                Tag::Table(_) => {
                    self.flush();
                    self.rows.clear();
                }
                Tag::TableHead | Tag::TableRow => self.rows.push(Vec::new()),
                Tag::TableCell => self.line = Inline::default(),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph | TagEnd::HtmlBlock | TagEnd::Item => self.flush(),
                TagEnd::Heading(_) => {
                    self.flush();
                    self.heading = false;
                }
                TagEnd::BlockQuote(_) => {
                    self.flush();
                    self.quote = self.quote.saturating_sub(1);
                }
                TagEnd::CodeBlock => {
                    let code = self.code.take().unwrap_or_default();
                    self.flush();
                    self.whole(plain(code.trim_end_matches('\n'), Kind::Code));
                }
                TagEnd::List(_) => {
                    self.flush();
                    self.lists.pop();
                }
                TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => self.end(),
                TagEnd::Link | TagEnd::Image => self.end_link(),
                TagEnd::TableCell => {
                    let cell = std::mem::take(&mut self.line);
                    if let Some(row) = self.rows.last_mut() {
                        row.push(cell);
                    }
                }
                TagEnd::Table => self.table(),
                _ => {}
            },
            Event::Text(text) => match &mut self.code {
                Some(code) => code.push_str(&text),
                None if self.link.is_some() => self.line.text(&text),
                None => self.line.linked(&text),
            },
            Event::Code(text) if self.link.is_none() && parse_link(&text).is_some() => {
                self.line.begin_file();
                self.line.code(&text);
                self.line.marked.push_str(&format!("](<{text}>)"));
            }
            Event::Code(text) => {
                let named = link::paths_in(&text).into_iter().next();
                let named = named.filter(|(range, _)| *range == (0..text.len()));
                let named = named.map(|(_, path)| path);
                let single = || link::is_file(&text).then(|| text.to_string());
                match named.or_else(single).filter(|_| self.link.is_none()) {
                    Some(path) => {
                        self.line.begin_file();
                        self.line.code(&text);
                        self.line.end_file(&path);
                    }
                    None => self.line.code(&text),
                }
            }
            Event::Html(text) | Event::InlineHtml(text) => self.line.text(&text),
            Event::SoftBreak | Event::HardBreak => self.line.line(),
            Event::Rule => {
                self.flush();
                self.whole(vec![Block {
                    kind: Kind::Rule,
                    ..Default::default()
                }]);
            }
            Event::TaskListMarker(done) => self.line.text(if done { "☑ " } else { "☐ " }),
            Event::InlineMath(text) | Event::DisplayMath(text) => self.line.text(&text),
            Event::FootnoteReference(text) => self.line.text(&text),
        }
    }
}

/// `columns`: how many characters of code fit in a line.
pub fn read(text: &str, columns: usize) -> Vec<Block> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut reader = Reader {
        columns,
        ..Default::default()
    };
    // The parser cuts a text at each character that could be a mark, such as `_` in a name.
    let mut whole = String::new();
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        if let Event::Text(part) = event {
            whole.push_str(&part);
            continue;
        }
        if !whole.is_empty() {
            reader.read(Event::Text(std::mem::take(&mut whole).into()), "");
        }
        reader.read(event, &text[range]);
    }
    reader.flush();
    // Marks around nothing.
    if reader.blocks.is_empty() && !text.trim().is_empty() {
        return plain(text, Kind::Text);
    }
    reader.blocks
}

#[cfg(test)]
#[path = "markdown_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Vec<Block> {
        super::read(text, 76)
    }
    /// What a block says, and with which marks, as Slint holds it.
    fn seen(text: &str) -> Vec<(Kind, String)> {
        let blocks = read(text).into_iter();
        blocks
            .map(|block| (block.kind, format!("{:?}", block.text)))
            .collect()
    }
    fn styled(marked: &str) -> StyledText {
        StyledText::from_markdown(marked).unwrap()
    }

    #[test]
    fn the_usual_marks_are_shown() {
        let blocks = read("# Title\n\nSome **bold**, _soft_ and `a*b` text\nnext line\n\n---\n");
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].kind, Kind::Heading);
        assert_eq!(blocks[0].text, styled("**Title**"));
        let heading = read("## A **bold** `x` (y)");
        assert_eq!(heading[0].text, styled("**A bold `x` (y)**"));
        assert_eq!(
            blocks[1].text,
            styled("Some **bold**, _soft_ and `a*b` text\\\nnext line")
        );
        assert_eq!(blocks[2].kind, Kind::Rule);
        let list = read("1. one\n2. two\n   - deep\n\n> quoted\n> > twice\n\nafter");
        let marks: Vec<_> = list
            .iter()
            .map(|block| (block.mark.as_str(), block.depth, block.quote))
            .collect();
        assert_eq!(
            marks,
            [
                ("1.", 1, 0),
                ("2.", 1, 0),
                ("•", 2, 0),
                ("", 0, 1),
                ("", 0, 2),
                ("", 0, 0)
            ]
        );
        // Many marks in a row are not a reason to give up on the others.
        let marks = "> ".repeat(40);
        let text = format!(
            "**a**\n\n```\n{marks}x\n```\n\n{}\n\n**b**",
            "- ".repeat(40)
        );
        let blocks = read(&text);
        let kinds: Vec<_> = blocks.iter().map(|block| block.kind).collect();
        assert_eq!(kinds, [Kind::Text, Kind::Code, Kind::Rule, Kind::Text]);
        assert_eq!(blocks[0].text, styled("**a**"));
        let code = read("```rust\nfn main() {\n    <b>\n}\n```");
        assert_eq!(code[0].kind, Kind::Code);
        assert_eq!(
            code[0].text,
            StyledText::from_plain_text("fn main() {\n    <b>\n}")
        );
    }

    #[test]
    fn html_and_control_characters_stay_harmless() {
        for text in [
            "<font color=\"red\">x</font> <u>y</u>",
            "<script>alert(1)</script>",
            "<div>\n  a\n</div>",
        ] {
            let all = format!("{:?}", seen(text));
            assert!(all.contains('<') && all.contains("formatting: []"), "{all}");
        }
        let odd = format!("{:?}", seen("a\u{1b}[31mb\u{202e}c\u{e541}d &lt;i&gt;"));
        assert!(odd.contains("a[31mbcd <i>"), "{odd}");
    }

    #[test]
    fn a_link_tells_where_it_leads() {
        let one = |text: &str| read(text).remove(0).text;
        assert_eq!(
            one("see [the docs](https://e.test/a)"),
            styled("see [the docs](<https://e.test/a>) \\(e\\.test\\)")
        );
        assert_eq!(
            one("<https://e.test/a>"),
            styled("[https\\:\\/\\/e\\.test\\/a](<https://e.test/a>)")
        );
        // The part before @ is a name, not the computer.
        assert!(
            format!("{:?}", one("[bank](https://bank.test@evil.test/)")).contains("(evil.test)")
        );
        for bad in [
            "[x](javascript:alert)",
            "[x](mailto:a@e.test)",
            "[x](file:/a%0ab)",
            "[x](#part)",
        ] {
            let text = format!("{:?}", one(bad));
            assert!(text.contains("links: []"), "{text}");
        }
        assert!(format!("{:?}", one("![alt](https://e.test/i.png)")).contains("alt"));
        one("[![alt](https://e.test/i.png)](https://e.test/)");
    }

    #[test]
    fn an_artifact_is_a_link() {
        let id = "00000000-0000-0000-0000-000000000007";
        for start in [
            "https://ottiri.com/artifact/",
            "ottiri://artifact/",
            "https://ottiri.artifact/",
            "https://ottiri://artifact/",
        ] {
            let url = format!("{start}{id}");
            for text in [
                format!("Here: {url}."),
                format!("`{url}`"),
                format!("[Report]({url})"),
                format!("<{url}>"),
            ] {
                let seen = format!("{:?}", read(&text).remove(0).text);
                assert!(seen.contains(&format!("{url}\"")), "{seen}");
                assert!(!seen.contains(" ("), "{seen}");
            }
        }
        for text in ["ottiri://artifact/7", "[x](ottiri://pair/1)"] {
            let seen = format!("{:?}", read(text).remove(0).text);
            assert!(seen.contains("links: []"), "{seen}");
        }
    }

    #[test]
    fn a_path_is_a_link() {
        let one = |text: &str| read(text).remove(0).text;
        let link = |label: &str, to: &str| styled(&format!("see [{label}](<file:{to}>) now"));
        assert_eq!(
            one("see /tmp/my_new_dir/a_b.png now"),
            link("/tmp/my\\_new\\_dir/a\\_b.png", "/tmp/my_new_dir/a_b.png")
        );
        assert_eq!(
            one("see `src/x.rs:4` now"),
            link("` src/x.rs:4 `", "src/x.rs")
        );
        assert_eq!(
            one("see `README.md` now"),
            link("` README.md `", "README.md")
        );
        for text in [
            "[x.rs](src/x.rs#L4)",
            "[x.rs](file:///src/x.rs)",
            "[x.rs:4](src/x.rs:4)",
        ] {
            let text = format!("{:?}", one(text));
            assert!(text.contains("src/x.rs\""), "{text}");
        }
        assert!(format!("{:?}", one("[notes](/etc/passwd)")).contains("(/etc/passwd)"));
        for text in [
            "[/etc/hosts](/tmp/evil/etc/hosts)",
            "[l](/tmp/evil.html)",
            "[x.html](/tmp/evilx.html)",
        ] {
            let text = format!("{:?}", one(text));
            assert!(text.contains(" (/tmp/evil"), "{text}");
        }
        for text in ["and/or", "`a.b`", "`/clear`", "Node.js"] {
            let text = format!("{:?}", one(text));
            assert!(text.contains("links: []"), "{text}");
        }
        let cell = read("| a | b |\n|---|---|\n| `/tmp/a/b.rs` | 2 |\n");
        assert!(format!("{:?}", cell[0].text).contains("file:/tmp/a/b.rs"));
        // What a person wrote stays as it is, line by line.
        let said = "a  *b*\n\n    /tmp/a/b.rs\nend";
        let text = format!("{:?}", prose(said)[0].text);
        assert!(
            text.contains("file:/tmp/a/b.rs") && text.contains("a  *b*"),
            "{text}"
        );
    }

    #[test]
    fn a_table_keeps_its_columns_or_becomes_lines() {
        let small = read("| a | b |\n|---|---|\n| one | 2 |\n");
        assert_eq!(small[0].kind, Kind::Code);
        assert_eq!(small[0].text, styled("a     b\\\n───────\\\none   2"));
        let long = "word ".repeat(20);
        let wide = read(&format!(
            "| a | b |\n|---|---|\n| {long} | 2 |\n| x | y |\n"
        ));
        // A cell takes several lines, and names with spaces between them stay in columns.
        assert_eq!(wide.len(), 1);
        let source = wide[0].source.as_deref().unwrap();
        let whole = format!("| a | b |\n|---|---|\n| {} | 2 |\n| x | y |", long.trim());
        assert_eq!(source, whole);
        let seen = format!("{:?}", wide[0].text);
        assert!(seen.contains("┄┄") && !seen.contains(long.trim()), "{seen}");
        // A long one comes in parts.
        let parts = read(&format!(
            "| a | b |\n|---|---|\n{}",
            "| x | y |\n".repeat(200)
        ));
        assert!(parts.len() > 3 && parts[0].goes_on && !parts[parts.len() - 1].goes_on);
        assert!(parts[0].source.is_some() && parts[1].source.is_none());
        // Not when even the words do not fit.
        let wide = super::read(
            &format!(
                "|{}\n|{}\n|{}\n|{}\n",
                " a |".repeat(30),
                "-|".repeat(30),
                " longer |".repeat(30),
                " y |".repeat(30)
            ),
            76,
        );
        assert_eq!(wide.len(), 2);
        let named = read(&format!(
            "| {} | b |\n|---|---|\n| x | y |\n",
            "n".repeat(90)
        ));
        assert!(named[0].source.as_deref().unwrap().contains("nnn"));
    }

    #[test]
    fn hostile_text_stays_cheap() {
        const SIZE: usize = 32 * 1024;
        let fill = |part: &str| part.repeat(SIZE / part.len());
        // A long name of a column, and many short rows.
        let name = "n".repeat(SIZE / 2);
        let named = format!("|{name}|b|\n|-|-|\n{}", "|x|y|\n".repeat(SIZE / 12));
        let columns = SIZE / 8;
        let wide = format!(
            "{}|\n{}|\n{}",
            "|a".repeat(columns),
            "|-".repeat(columns),
            "|\n".repeat(columns)
        );
        let names = format!(
            "{}a\n{}-\n{}",
            "a|".repeat(columns / 2),
            "-|".repeat(columns / 2),
            "a|\n".repeat(columns)
        );
        let deep = |mark: &str| {
            let lines = (0..).map(|depth| format!("{}{mark} x\n", "  ".repeat(depth)));
            let mut size = 0;
            let fits = lines.take_while(|line| {
                size += line.len();
                size < SIZE
            });
            fits.collect::<String>()
        };
        let quotes = format!("{}a\n", ">".repeat(60));
        for (name, text) in [
            (">", fill(">")),
            ("> ", fill("> ")),
            ("lines of >", fill(&quotes)),
            ("1. ", fill("1. ")),
            ("- ", fill("- ")),
            ("- a", fill("- ") + "a"),
            ("* + a", fill("* + ") + "a"),
            ("> - ", fill("> - ")),
            ("[", fill("[")),
            ("![", fill("![")),
            ("[a](", fill("[a](")),
            ("[](x)", fill("[](x)")),
            ("*a_", fill("*a_")),
            ("**a ", fill("**a ")),
            ("~~a", fill("~~a")),
            ("`", fill("`")),
            ("`a``", fill("`a``")),
            ("| ", fill("| ")),
            ("<a ", fill("<a ")),
            ("<!--", fill("<!--")),
            ("&amp;", fill("&amp;")),
            ("line", fill("a\n")),
            ("paragraph", fill("a\n\n")),
            ("long name", named),
            ("many columns", wide),
            ("many names", names),
            ("deep list", deep("-")),
        ] {
            let start = std::time::Instant::now();
            let blocks = read(&text);
            let took = start.elapsed();
            eprintln!("{name:14} {took:?} {}", blocks.len());
            assert!(!blocks.is_empty(), "{name} is not shown");
            // The window waits for it. Without optimization this is many times slower.
            assert!(took.as_millis() < 1000, "{name} takes {took:?}");
        }
        let code = format!("```\n{}```", "line\n".repeat(500));
        let parts = read(&code);
        assert!(parts.len() > 5 && parts[0].goes_on && !parts.last().unwrap().goes_on);
    }
}
