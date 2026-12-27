//! What an agent did between two of its texts, as rows of the Conversation. Three steps and more
//! fold into one line; what failed and what runs stays in view.
use crate::{
    label,
    markdown::{self, Block, Kind},
    tools,
    workspace::{TalkIcon, TalkKind, TalkLook, TalkRow, TalkState},
};
use ottiri_protocol::msg::{ChatEntry, ChatItem, StepKind};

/// Fewer steps need no line above them.
const FOLDS: usize = 3;
/// Failures, and steps that run, that a folded group shows.
const SHOWN: usize = 2;
const RUNNING: usize = 3;
/// Lines of a result, and of a change, before "Show all". A few more are not hidden.
const RESULT: usize = 12;
const CHANGE: usize = 40;
const MORE: usize = 3;
/// A longer command is shown again below its line.
const COMMAND: usize = 80;
/// The parts of a path outside the session's folder that are shown.
const PARTS: usize = 3;

/// What the agent is at.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Now {
    pub works: bool,
    /// It waits for a decision of the person.
    pub asks: bool,
    pub cwd: String,
}

impl Now {
    pub fn over(&self) -> bool {
        !self.works && !self.asks
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stand {
    Done,
    Failed,
    Stopped,
    Running,
    /// It wants to do it. `true`: it is what the person is asked about.
    Wants(bool),
}

/// A call with its result, or a result whose call is on an older page.
#[derive(Debug)]
pub struct Step<'a> {
    pub entry: &'a ChatEntry,
    pub result: Option<&'a ChatEntry>,
    /// A command of it failed, whatever the result says.
    pub failed: bool,
    pub stand: Stand,
}

impl<'a> Step<'a> {
    pub fn new(entry: &'a ChatEntry, result: Option<&'a ChatEntry>) -> Self {
        Self {
            entry,
            result,
            failed: false,
            stand: Stand::Done,
        }
    }

    fn output(&self) -> Option<(&'a str, bool)> {
        match &self.result?.item {
            ChatItem::ToolResult {
                text, truncated, ..
            } => Some((text.trim_matches('\n'), *truncated)),
            _ => None,
        }
    }

    /// Whether this is the call that ran `command`, which is one line.
    pub fn ran(&self, command: &str) -> bool {
        let ChatItem::ToolCall { input, step, .. } = &self.entry.item else {
            return false;
        };
        let named = step.as_ref().is_some_and(|it| it.target.contains(command));
        named
            || input.as_ref().is_some_and(|input| {
                let ran = tools::command(input, true).unwrap_or_default();
                let words: Vec<_> = ran.split_whitespace().collect();
                words.join(" ").contains(command)
            })
    }

    pub fn waits_only(&self) -> bool {
        self.kind() == Some(StepKind::Wait)
    }

    fn kind(&self) -> Option<StepKind> {
        match &self.entry.item {
            ChatItem::ToolCall { step, .. } => step.as_ref().map(|it| it.kind),
            _ => None,
        }
    }

    pub fn settle(&mut self) {
        let result = self.result.map(|entry| &entry.item);
        self.stand = match result {
            Some(ChatItem::ToolResult { declined: true, .. }) => Stand::Stopped,
            Some(ChatItem::ToolResult { error: true, .. }) => Stand::Failed,
            _ if self.failed => Stand::Failed,
            _ => Stand::Done,
        };
    }

    fn live(&self) -> bool {
        matches!(self.stand, Stand::Running | Stand::Wants(_))
    }
}

/// Say of the last steps of the thread which of them go on.
pub fn go_on(steps: &mut [Step], now: &Now) {
    if now.over() {
        return;
    }
    let open = steps.iter_mut().filter(|it| {
        it.result.is_none()
            && it.stand == Stand::Done
            && matches!(it.entry.item, ChatItem::ToolCall { .. })
    });
    let mut open: Vec<_> = open.collect();
    // Of several, one can run already and another be the one that is asked about.
    let only = open.len() == 1;
    for step in &mut open {
        step.stand = match now.asks {
            true => Stand::Wants(only),
            false => Stand::Running,
        };
    }
}

/// What was done, and what is to be done.
fn verbs(kind: StepKind) -> (&'static str, &'static str) {
    match kind {
        StepKind::Read => ("Read", "Read"),
        StepKind::Search => ("Searched for", "Search for"),
        StepKind::Run => ("Ran", "Run"),
        StepKind::Edit => ("Edited", "Edit"),
        StepKind::Write => ("Wrote", "Write"),
        StepKind::Web => ("Opened", "Open"),
        StepKind::WebSearch => ("Searched the web for", "Search the web for"),
        StepKind::Agent => ("Asked an agent", "Ask an agent"),
        StepKind::Wait => ("Waited", "Wait"),
        StepKind::Plan => ("Planned", "Plan"),
        StepKind::Question => ("Asked you", "Ask you"),
        StepKind::Other => ("Used", "Use"),
    }
}

fn icon(kind: Option<StepKind>) -> TalkIcon {
    match kind {
        Some(StepKind::Read) => TalkIcon::Read,
        Some(StepKind::Search) => TalkIcon::Search,
        Some(StepKind::Run) => TalkIcon::Run,
        Some(StepKind::Edit) => TalkIcon::Edit,
        Some(StepKind::Write) => TalkIcon::Write,
        Some(StepKind::Web | StepKind::WebSearch) => TalkIcon::Web,
        Some(StepKind::Agent) => TalkIcon::Agent,
        Some(StepKind::Wait) => TalkIcon::Wait,
        Some(StepKind::Plan) => TalkIcon::Plan,
        Some(StepKind::Question) => TalkIcon::Question,
        Some(StepKind::Other) | None => TalkIcon::Tool,
    }
}

/// "1 failed · 3 edits · 1 command", in the order of what matters.
fn counts(steps: &[&Step]) -> String {
    use StepKind::*;
    let kinds: Vec<_> = steps.iter().filter_map(|it| it.kind()).collect();
    let bad = steps.iter().filter(|it| it.stand == Stand::Failed).count();
    let failed = (bad > 0).then(|| format!("{bad} failed"));
    if kinds.is_empty() {
        // An old Host does not say what they are.
        return failed.unwrap_or_default();
    }
    let number = |of: &[StepKind]| kinds.iter().filter(|kind| of.contains(kind)).count();
    let some = |n: usize, one: &str, more: &str| match n {
        0 => None,
        1 => Some(format!("1 {one}")),
        n => Some(format!("{n} {more}")),
    };
    let rest = number(&[Wait, Plan, Question, Other]) + steps.len() - kinds.len();
    let parts = [
        failed,
        some(number(&[Edit]), "edit", "edits"),
        some(number(&[Write]), "new file", "new files"),
        some(number(&[Run]), "command", "commands"),
        some(number(&[Read]), "file read", "files read"),
        some(number(&[Search]), "search", "searches"),
        some(number(&[Web, WebSearch]), "web page", "web pages"),
        some(number(&[Agent]), "agent", "agents"),
        some(rest, "other", "others"),
    ];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

fn number(steps: usize) -> String {
    match steps {
        1 => "1 step".into(),
        n => format!("{n} steps"),
    }
}

/// A path as people name it: from the session's folder, or its last parts.
fn short(path: &str, cwd: &str) -> String {
    let cwd = cwd.trim_end_matches(['/', '\\']);
    let inside = path.strip_prefix(cwd).filter(|_| !cwd.is_empty());
    if let Some(inside) = inside.and_then(|it| it.strip_prefix(['/', '\\'])) {
        return inside.to_owned();
    }
    let whole = path.starts_with(['/', '~', '…']) || path.get(1..3) == Some(":\\");
    let cuts: Vec<_> = path.rmatch_indices(['/', '\\']).take(PARTS).collect();
    match cuts.last() {
        Some((at, _)) if whole && cuts.len() == PARTS && *at > 0 && path[..*at] != *"…" => {
            format!("…{}", &path[*at..])
        }
        _ => path.to_owned(),
    }
}

/// Agents often go to the folder where they already are.
fn from_here<'a>(command: &'a str, cwd: &str) -> &'a str {
    let rest = command.strip_prefix("cd ").unwrap_or_default();
    let Some((to, rest)) = rest.split_once(" && ") else {
        return command;
    };
    let to = to.trim().trim_matches(['"', '\'']).trim_end_matches('/');
    match !cwd.is_empty() && to == cwd.trim_end_matches('/') {
        true => rest.trim_start(),
        false => command,
    }
}

/// The verb and the rest of a step's line.
fn words(step: &Step, now: &Now) -> (String, String) {
    let (done, does, target) = match &step.entry.item {
        ChatItem::ToolCall {
            step: Some(told), ..
        } => {
            let (done, does) = verbs(told.kind);
            let target = match told.kind {
                StepKind::Read | StepKind::Edit | StepKind::Write => {
                    let files = told.target.split(", ").map(|it| short(it, &now.cwd));
                    files.collect::<Vec<_>>().join(", ")
                }
                StepKind::Run => from_here(&told.target, &now.cwd).to_owned(),
                _ => told.target.clone(),
            };
            (done.to_owned(), does.to_owned(), target)
        }
        ChatItem::ToolCall { name, summary, .. } => (label(name), label(name), summary.clone()),
        ChatItem::ToolResult { text, .. } => {
            let first = text.lines().next().unwrap_or_default();
            ("Result".into(), "Result".into(), first.to_owned())
        }
        _ => Default::default(),
    };
    let runs = step.kind() == Some(StepKind::Run);
    let verb = match step.stand {
        Stand::Done => done,
        // "Failed npm test" needs no verb between.
        Stand::Failed | Stand::Stopped | Stand::Running if runs => String::new(),
        Stand::Failed | Stand::Stopped | Stand::Running => does,
        Stand::Wants(_) => {
            let mut chars = does.chars();
            let first = chars.next().map(|c| c.to_ascii_lowercase());
            format!(
                "Wants to {}{}",
                first.map(String::from).unwrap_or_default(),
                chars.as_str()
            )
        }
    };
    (verb, label(&target))
}

/// The line that says why it failed.
fn cause(text: &str) -> Option<String> {
    let lines = || {
        text.lines()
            .map(str::trim)
            .filter(|line| line.chars().any(char::is_alphanumeric))
    };
    let named = |line: &&str| line.contains("Error") || line.contains("error:");
    lines()
        .find(named)
        .or_else(|| lines().next_back())
        .map(label)
}

/// What was read of a text, by its name. It is read when it was not kept.
type Kept<'a> = dyn Fn(&str, &dyn Fn() -> Vec<Block>) -> std::rc::Rc<Vec<Block>> + 'a;

/// The rows of one group. `open` knows what is unfolded, and `blocks` keeps what was read.
pub struct Drawn<'a> {
    pub now: &'a Now,
    pub open: &'a dyn Fn(&str) -> bool,
    pub blocks: &'a Kept<'a>,
}

/// The names under which `open` knows a group, a whole result and a step.
pub fn fold(id: &str) -> String {
    format!("fold {id}")
}
pub fn all(id: &str) -> String {
    format!("all {id}")
}

impl Drawn<'_> {
    pub fn rows(&self, steps: &[Step]) -> Vec<TalkRow> {
        let mut rows = Vec::new();
        let Some(first) = steps.first() else {
            return rows;
        };
        if steps.len() < FOLDS {
            for step in steps {
                self.step(&mut rows, step, false);
            }
        } else {
            let last = |of: &dyn Fn(&Step) -> bool, most: usize| -> Vec<&str> {
                let found = steps.iter().rev().filter(|it| of(it)).take(most);
                found.map(|it| it.entry.id.as_str()).collect()
            };
            let mut shown = last(&|it| it.stand == Stand::Failed, SHOWN);
            shown.extend(last(&|it| it.live(), RUNNING));
            let shown = |it: &&Step| shown.contains(&it.entry.id.as_str());
            // A step that somebody reads does not go away when more of them come.
            let open = steps.iter().any(|it| {
                (self.open)(&fold(&it.entry.id)) || ((self.open)(&it.entry.id) && !shown(&it))
            });
            let done: Vec<_> = steps.iter().filter(|it| !it.live()).collect();
            let total = if done.is_empty() {
                steps.len()
            } else {
                done.len()
            };
            rows.push(TalkRow {
                kind: TalkKind::Fold,
                id: fold(&first.entry.id).into(),
                name: number(total).into(),
                note: counts(&done).into(),
                icon: match done.is_empty() {
                    true => TalkIcon::Wait,
                    false => TalkIcon::Done,
                },
                open,
                ..Default::default()
            });
            for step in steps.iter().filter(|it| open || shown(it)) {
                self.step(&mut rows, step, open);
            }
            if open {
                rows.push(TalkRow {
                    kind: TalkKind::Close,
                    id: fold(&first.entry.id).into(),
                    note: format!("Close {}", number(steps.len())).into(),
                    ..Default::default()
                });
            }
        }
        for row in &mut rows {
            row.look = TalkLook::Work;
        }
        if let Some(row) = rows.first_mut() {
            row.starts = true;
        }
        if let Some(row) = rows.last_mut() {
            row.ends = true;
        }
        rows
    }

    fn step(&self, rows: &mut Vec<TalkRow>, step: &Step, deep: bool) {
        let start = rows.len();
        let id = step.entry.id.as_str();
        let (verb, target) = words(step, self.now);
        let open = (self.open)(id);
        let (state, tag) = match step.stand {
            Stand::Done => (TalkState::None, ""),
            Stand::Failed => (TalkState::Failed, "Failed"),
            Stand::Stopped => (TalkState::Stopped, "Stopped"),
            Stand::Running => (TalkState::Running, "Running"),
            Stand::Wants(true) => (TalkState::Waits, "Waits for you"),
            Stand::Wants(false) => (TalkState::Waits, ""),
        };
        let mut row = TalkRow {
            kind: TalkKind::Step,
            id: id.into(),
            name: verb.into(),
            note: target.into(),
            tag: tag.into(),
            state,
            icon: match step.stand {
                Stand::Failed => TalkIcon::Failed,
                Stand::Running => TalkIcon::Wait,
                _ => icon(step.kind()),
            },
            open,
            ..Default::default()
        };
        if let ChatItem::ToolCall {
            step: Some(told), ..
        } = &step.entry.item
        {
            let sign =
                |sign: char, n: Option<u32>| n.filter(|n| *n > 0).map(|n| format!("{sign}{n}"));
            let counts = [sign('+', told.added), sign('−', told.removed)];
            let counts: Vec<_> = counts.into_iter().flatten().collect();
            row.counts = counts.join(" ").into();
        }
        rows.push(row);
        if open {
            self.detail(rows, step);
        } else if step.stand == Stand::Failed
            && let Some(cause) = step.output().and_then(|(text, _)| cause(text))
        {
            rows.push(TalkRow {
                kind: TalkKind::Cause,
                id: id.into(),
                note: cause.into(),
                ..Default::default()
            });
        }
        for row in &mut rows[start..] {
            row.deep = deep;
        }
    }

    fn detail(&self, rows: &mut Vec<TalkRow>, step: &Step) {
        let id = step.entry.id.as_str();
        let mut changes = false;
        if let ChatItem::ToolCall {
            input,
            truncated,
            step: told,
            ..
        } = &step.entry.item
        {
            if let Some(about) = told.as_ref().and_then(|it| it.about.as_ref()) {
                rows.push(remark(id, about));
            }
            let kind = told.as_ref().map(|it| it.kind);
            if let Some(told) = told
                && matches!(
                    kind,
                    Some(StepKind::Read | StepKind::Edit | StepKind::Write)
                )
                && !told.target.is_empty()
            {
                // The whole path, which can be opened.
                let of = format!("path {id}");
                let paths = || markdown::prose(&told.target.replace(", ", "\n"));
                push(rows, id, &of, &(self.blocks)(&of, &paths));
            }
            changes = told.as_ref().is_some_and(|it| it.added.is_some());
            if let Some(input) = input {
                if changes {
                    self.change(rows, id, input);
                } else if let Some(command) = tools::command(input, *truncated) {
                    let plain = kind == Some(StepKind::Run)
                        && from_here(command.trim(), &self.now.cwd).len() <= COMMAND
                        && !command.trim().contains('\n');
                    if !plain {
                        let of = format!("command {id}");
                        let command = || markdown::plain(command.trim_matches('\n'), Kind::Code);
                        push(rows, id, &of, &(self.blocks)(&of, &command));
                    }
                } else if !matches!(
                    kind,
                    Some(StepKind::Read | StepKind::Web | StepKind::WebSearch | StepKind::Wait)
                ) {
                    let of = format!("input {id}");
                    let fields = || tools::readable(input.trim_matches('\n'), *truncated);
                    push(rows, id, &of, &(self.blocks)(&of, &fields));
                }
                if *truncated {
                    rows.push(left_out(id));
                }
            }
        }
        // That a file was changed is what the change says.
        if changes && step.stand == Stand::Done && step.result.is_some() {
            return;
        }
        match step.output().or_else(|| match &step.entry.item {
            ChatItem::ToolResult {
                text, truncated, ..
            } => Some((text.trim_matches('\n'), *truncated)),
            _ => None,
        }) {
            Some((text, _)) if text.trim().is_empty() => rows.push(remark(id, "No output")),
            Some((text, truncated)) => {
                let whole = (self.open)(&all(id));
                let last = step.stand == Stand::Failed;
                let (part, total) = match text.trim_start().starts_with('{') {
                    // Its fields are few.
                    true => (text.to_owned(), None),
                    false => part(text, RESULT, last, whole),
                };
                let of = format!("result {last} {whole} {id}");
                let read = || {
                    let mut blocks = tools::readable(&part, truncated);
                    if let Some(first) = blocks.first_mut().filter(|_| total.is_some()) {
                        // The button copies what is not shown, too.
                        first.source = Some(text.into());
                    }
                    blocks
                };
                push(rows, id, &of, &(self.blocks)(&of, &read));
                more(rows, id, total, whole);
                if truncated && (whole || total.is_none()) {
                    rows.push(left_out(id));
                }
            }
            None => rows.push(remark(
                id,
                match step.live() {
                    true => "No result yet",
                    false => "No result",
                },
            )),
        }
    }

    /// The lines of a change, those of one kind together.
    fn change(&self, rows: &mut Vec<TalkRow>, id: &str, text: &str) {
        let whole = (self.open)(&all(id));
        let (part, total) = part(text, CHANGE, false, whole);
        let mut runs: Vec<(char, String)> = Vec::new();
        for line in part.lines() {
            let mark = line.chars().next().unwrap_or(' ');
            let rest = line.get(mark.len_utf8()..).unwrap_or_default();
            let line = match mark {
                '+' => format!("+ {rest}"),
                '-' => format!("− {rest}"),
                '@' if rest.is_empty() => "…".into(),
                '@' => rest.to_owned(),
                _ => format!("  {rest}"),
            };
            match runs.last_mut() {
                Some((of, lines)) if *of == mark => {
                    lines.push('\n');
                    lines.push_str(&line);
                }
                _ => runs.push((mark, line)),
            }
        }
        let start = rows.len();
        for (number, (mark, lines)) in runs.iter().enumerate() {
            let of = format!("change {whole} {number} {id}");
            let blocks = (self.blocks)(&of, &|| markdown::plain(lines, Kind::Code));
            for block in blocks.iter() {
                rows.push(TalkRow {
                    kind: TalkKind::Diff,
                    id: id.into(),
                    text: block.text.clone(),
                    name: mark.to_string().into(),
                    follows: true,
                    goes_on: true,
                    ..Default::default()
                });
            }
        }
        if let Some(row) = rows.get_mut(start) {
            row.follows = false;
        }
        if rows.len() > start
            && let Some(row) = rows.last_mut()
        {
            row.goes_on = false;
        }
        more(rows, id, total, whole);
    }
}

/// The first lines of a text, or the last ones, and how many there are when that is not all.
fn part(text: &str, most: usize, last: bool, whole: bool) -> (String, Option<usize>) {
    let lines: Vec<_> = text.lines().collect();
    if lines.len() <= most + MORE {
        return (text.to_owned(), None);
    }
    let shown = match last {
        _ if whole => &lines[..],
        true => &lines[lines.len() - most..],
        false => &lines[..most],
    };
    (
        shown.join("\n").trim_start_matches('\n').to_owned(),
        Some(lines.len()),
    )
}

fn more(rows: &mut Vec<TalkRow>, id: &str, total: Option<usize>, whole: bool) {
    if let Some(total) = total {
        rows.push(TalkRow {
            kind: TalkKind::More,
            id: all(id).into(),
            note: match whole {
                true => "Show less".into(),
                false => format!("Show all {total} lines").into(),
            },
            ..Default::default()
        });
    }
}

pub fn remark(id: &str, text: &str) -> TalkRow {
    TalkRow {
        kind: TalkKind::Note,
        id: id.into(),
        note: label(text).into(),
        ..Default::default()
    }
}

pub fn left_out(id: &str) -> TalkRow {
    remark(id, "The Host left out the rest. The terminal has it.")
}

/// `of`: the name these blocks are kept by, or nothing when they are not kept.
pub fn push(rows: &mut Vec<TalkRow>, id: &str, of: &str, blocks: &[Block]) {
    let mut follows = false;
    for (number, block) in blocks.iter().enumerate() {
        let copies = block.source.is_some() && !of.is_empty();
        rows.push(TalkRow {
            kind: match block.kind {
                Kind::Text => TalkKind::Text,
                Kind::Heading => TalkKind::Heading,
                Kind::Code => TalkKind::Code,
                Kind::Rule => TalkKind::Rule,
            },
            id: id.into(),
            text: block.text.clone(),
            name: block.mark.as_str().into(),
            depth: block.depth.into(),
            quote: block.quote.into(),
            follows,
            goes_on: block.goes_on,
            copies_code: match copies {
                true => format!("code {number} {of}").into(),
                false => Default::default(),
            },
            ..Default::default()
        });
        follows = block.goes_on;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_commands_are_short() {
        for (path, said) in [
            ("/work/app/src/a.rs", "src/a.rs"),
            ("/work/apple/src/deep/a.rs", "…/src/deep/a.rs"),
            ("/etc/hosts", "/etc/hosts"),
            ("/a/b/c", "/a/b/c"),
            ("…/b/c/d", "…/b/c/d"),
            ("src/one/two/three/a.rs", "src/one/two/three/a.rs"),
            ("C:\\Users\\me\\x\\y.txt", "…\\me\\x\\y.txt"),
            ("/work/app", "/work/app"),
        ] {
            assert_eq!(short(path, "/work/app/"), said, "{path}");
        }
        assert_eq!(short("/a/é/c/d", ""), "…/é/c/d");
        assert_eq!(from_here("cd /work/app && make", "/work/app"), "make");
        assert_eq!(from_here("cd '/work/app/' && make", "/work/app"), "make");
        assert_eq!(
            from_here("cd /work && make", "/work/app"),
            "cd /work && make"
        );
        assert_eq!(from_here("cd && make", ""), "cd && make");
    }

    #[test]
    fn a_failure_says_why() {
        assert_eq!(cause("a\nTypeError: b\nc").unwrap(), "TypeError: b");
        assert_eq!(cause("a\n1 failed\n\n---\n").unwrap(), "1 failed");
        assert_eq!(cause("\n"), None);
    }

    #[test]
    fn a_long_result_shows_its_first_or_last_lines() {
        let text = |n: usize| {
            (1..=n)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(part(&text(15), 12, false, false), (text(15), None));
        assert_eq!(part(&text(16), 12, false, false), (text(12), Some(16)));
        let (last, total) = part(&text(16), 12, true, false);
        assert!(last.starts_with("5\n") && last.ends_with("\n16") && total == Some(16));
        assert_eq!(part(&text(16), 12, true, true), (text(16), Some(16)));
    }
}
