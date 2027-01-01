//! What an agent's tool call does, for people: "Edited src/a.rs", "Ran npm test". Each agent
//! names its tools differently; the Chat View gets a [`Step`] in shared terms, and for an edit
//! the change itself. A command counts as reading or searching only when it is certain to do
//! nothing else; every other one is run.

use crate::script;
use ottiri_protocol::msg::{Step, StepKind, CHAT_STEP_TEXT_MAX_CHARS};
use serde_json::{json, Value};

/// The most lines on each side that are compared one by one.
const COMPARED: usize = 400;
/// Lines that stay the same, shown around a change.
const AROUND: usize = 2;

/// A tool call as the Chat View shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Told {
    pub step: Step,
    /// Takes the place of the call's own input.
    pub input: Option<String>,
}

fn step(kind: StepKind, target: impl Into<String>) -> Step {
    Step {
        kind,
        target: target.into(),
        about: None,
        added: None,
        removed: None,
    }
}

fn told(kind: StepKind, target: impl Into<String>) -> Told {
    Told {
        step: step(kind, target),
        input: None,
    }
}

/// The call of tool `name` with `input` (its arguments; the text of a tool that takes one).
pub fn tell(name: &str, input: &Value) -> Told {
    let mut told = read(name, input);
    let s = &mut told.step;
    s.target = match s.kind {
        StepKind::Read | StepKind::Edit | StepKind::Write => end_of(&line(&s.target)),
        _ => start_of(&line(&s.target)),
    };
    s.about = s
        .about
        .take()
        .map(|a| start_of(&line(&a)))
        .filter(|a| !a.is_empty());
    told
}

fn read(name: &str, input: &Value) -> Told {
    use StepKind::*;
    let text = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or_default();
    let file = || match text("file_path") {
        "" => text("notebook_path"),
        path => path,
    };
    match name {
        "Bash" | "PowerShell" | "exec_command" | "shell" | "shell_command" | "bash"
        | "powershell" => {
            let Some(cmd) = command(input) else {
                return told(Other, name);
            };
            let mut t = match name {
                // Its words follow other rules.
                "PowerShell" | "powershell" => step(Run, cmd.trim()),
                _ => by_command(&cmd),
            };
            t.about = Some(match text("description") {
                "" => text("justification").into(),
                about => about.into(),
            });
            Told {
                step: t,
                input: None,
            }
        }
        "exec" if input.is_string() => by_script(input.as_str().unwrap_or_default()),
        "apply_patch" => match input.as_str().or_else(|| input["input"].as_str()) {
            Some(patch) => patched(patch),
            None => told(Edit, ""),
        },
        "Read" | "NotebookRead" | "view_image" | "read" | "ls" => told(
            Read,
            match file() {
                "" => text("path"),
                path => path,
            },
        ),
        "Edit" => changed(file(), &[(text("old_string"), text("new_string"))]),
        "MultiEdit" => {
            let edits: Vec<_> = input["edits"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|e| {
                    let text = |k: &str| e[k].as_str().unwrap_or_default();
                    (text("old_string"), text("new_string"))
                })
                .collect();
            changed(file(), &edits)
        }
        // Pi's.
        "edit" => {
            let edits: Vec<_> = input["edits"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|e| {
                    let text = |k: &str| e[k].as_str().unwrap_or_default();
                    (text("oldText"), text("newText"))
                })
                .collect();
            changed(text("path"), &edits)
        }
        "write" => {
            let mut t = changed(text("path"), &[("", text("content"))]);
            t.step.kind = Write;
            t
        }
        "codemode" => told(Run, "a script"),
        "NotebookEdit" => changed(file(), &[("", text("new_source"))]),
        "Write" => {
            let mut t = changed(file(), &[("", text("content"))]);
            t.step.kind = Write;
            t
        }
        "Grep" | "Glob" | "grep" | "find" => told(Search, text("pattern")),
        "WebFetch" => told(Web, text("url")),
        "WebSearch" | "web_search" => told(WebSearch, text("query")),
        "Task" | "Agent" | "spawn_agent" => told(
            Agent,
            match text("description") {
                "" => text("message"),
                about => about,
            },
        ),
        // It waits, or types into a command that runs.
        "write_stdin" => match text("chars") {
            "" => told(Wait, ""),
            typed => told(Run, typed),
        },
        "BashOutput" | "TaskOutput" | "wait" | "sleep" | "wait_agent" => told(Wait, ""),
        "TodoWrite" | "TaskCreate" | "TaskUpdate" | "ExitPlanMode" | "EnterPlanMode"
        | "update_plan" => told(Plan, text("subject")),
        "AskUserQuestion" | "request_user_input" => told(
            Question,
            input["questions"][0]["question"]
                .as_str()
                .unwrap_or_default(),
        ),
        _ => {
            let called = match name.strip_prefix("mcp__").and_then(|n| n.split_once("__")) {
                // `ottiri_artifact_publish` of `ottiri`
                Some((server, tool)) => {
                    let short = tool.strip_prefix(server).map(|t| t.trim_start_matches('_'));
                    let short = short.filter(|t| !t.is_empty()).unwrap_or(tool);
                    format!("{} · {}", short.replace('_', " "), server.replace('_', " "))
                }
                None => name.to_string(),
            };
            let what = ["skill", "file_path", "path", "query", "url", "name"]
                .iter()
                .map(|k| text(k))
                .find(|t| !t.is_empty());
            told(
                Other,
                match what {
                    Some(what) => format!("{called} {what}"),
                    None => called,
                },
            )
        }
    }
}

/// The command of a shell tool's arguments: a text, or an argv.
pub fn command(input: &Value) -> Option<String> {
    let c = input.get("command").or_else(|| input.get("cmd"))?;
    match c {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Array(argv) => crate::chat::command_line(argv),
        _ => None,
    }
}

/// A Codex script: what its calls do together. When that is not certain it is only "a script",
/// and its own text stays to be read.
fn by_script(source: &str) -> Told {
    use StepKind::*;
    let Some(calls) = script::calls(source) else {
        return told(Run, "a script");
    };
    let (mut commands, mut patches, mut others) = (Vec::new(), Vec::new(), Vec::new());
    let mut about = None;
    for c in &calls {
        match (c.name.as_str(), &c.args) {
            ("exec_command", args) => {
                about = about.or_else(|| args["justification"].as_str().map(String::from));
                match command(args) {
                    Some(cmd) => commands.push(cmd),
                    // Its command is put together while it runs.
                    None => return told(Run, "a script"),
                }
            }
            ("apply_patch", Value::String(patch)) => patches.push(patch.as_str()),
            ("apply_patch", _) => return told(Edit, "files with a script"),
            // It only waits for the command before it.
            ("write_stdin", Value::Object(args))
                if !commands.is_empty() && args.get("chars").is_none_or(|typed| typed == "") => {}
            _ => others.push(c),
        }
    }
    if !others.is_empty() && !(commands.is_empty() && patches.is_empty()) {
        return told(Run, "a script");
    }
    if !patches.is_empty() {
        let mut t = patched(&patches.join("\n"));
        t.step.about = (!commands.is_empty())
            .then(|| format!("Also ran {}", commands.join(" · ")))
            .or(about);
        return t;
    }
    if !commands.is_empty() {
        let steps: Vec<_> = commands.iter().map(|c| by_command(c)).collect();
        let kind = steps[0].kind;
        let alike = kind != Run && steps.iter().all(|s| s.kind == kind);
        let targets: Vec<_> = match alike {
            true => steps.iter().map(|s| s.target.as_str()).collect(),
            false => commands.iter().map(String::as_str).collect(),
        };
        let mut s = step(
            if alike { kind } else { Run },
            targets.join(if alike { ", " } else { " · " }),
        );
        s.about = about;
        return Told {
            step: s,
            input: Some(json!({"cmd": commands.join("\n")}).to_string()),
        };
    }
    match others[..] {
        [] => told(Run, "a script"),
        [one] if one.args.is_null() => read(&one.name, &one.args),
        [one] => Told {
            input: Some(one.args.to_string()),
            ..read(&one.name, &one.args)
        },
        [first, ..] => {
            let names: Vec<_> = others.iter().map(|c| read(&c.name, &c.args).step).collect();
            let alike = names.iter().all(|s| s.target == names[0].target);
            let target = match alike {
                true => format!("{} ×{}", names[0].target, names.len()),
                false => {
                    let names: Vec<_> = names.iter().map(|s| s.target.as_str()).collect();
                    names.join(", ")
                }
            };
            told(read(&first.name, &first.args).step.kind, target)
        }
    }
}

// ── Commands ──────────────────────────────────────────────────────────────

/// Whether a command that ended with `code` failed. A search that found nothing ends with 1.
pub fn failed(command: &str, code: i64) -> bool {
    code != 0 && !(code == 1 && by_command(command).kind == StepKind::Search)
}

fn by_command(cmd: &str) -> Step {
    let seen = pipeline(cmd).and_then(|stages| {
        let (first, rest) = stages.split_first()?;
        rest.iter()
            .all(|s| shortens(s))
            .then(|| looks(first))
            .flatten()
    });
    seen.unwrap_or_else(|| step(StepKind::Run, cmd.trim()))
}

/// The stages of `cmd` as their words when it is one pipeline and nothing else, after a `cd`.
/// `None`: it holds something that could do more (`;`, `$(…)`, a redirection to a file…).
fn pipeline(cmd: &str) -> Option<Vec<Vec<String>>> {
    let mut stages = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut chars = cmd.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                let w = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => w.push(c),
                    }
                }
            }
            '"' => {
                let w = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            c @ ('"' | '\\' | '$' | '`') => w.push(c),
                            c => {
                                w.push('\\');
                                w.push(c);
                            }
                        },
                        '$' | '`' => return None,
                        c => w.push(c),
                    }
                }
            }
            // A path of Windows is not meant for these rules.
            '\\' => match chars.next()? {
                c if c == ' ' || (c.is_ascii_punctuation() && c != '\\') => {
                    word.get_or_insert_default().push(c)
                }
                _ => return None,
            },
            ' ' | '\t' => stages.last_mut()?.extend(word.take()),
            '|' if chars.peek() != Some(&'|') && chars.peek() != Some(&'&') => {
                stages.last_mut()?.extend(word.take());
                stages.push(Vec::new());
            }
            '&' if chars.peek() == Some(&'&') => {
                chars.next();
                stages.last_mut()?.extend(word.take());
                // Only a change of folder may come first.
                if stages.len() != 1 || stages[0].len() != 2 || stages[0][0] != "cd" {
                    return None;
                }
                stages[0].clear();
            }
            // Errors that are thrown away, or shown.
            '>' if word.as_deref() == Some("2") => {
                word = None;
                let gone = ["/dev/null", " /dev/null", "&1"]
                    .into_iter()
                    .find(|to| chars.clone().take(to.len()).eq(to.chars()))?;
                chars.nth(gone.len() - 1);
                if !matches!(chars.peek(), None | Some(' ' | '|')) {
                    return None;
                }
            }
            '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')' | '$' | '`' | '{' | '}' | '#' | '!' => {
                return None
            }
            c => word.get_or_insert_default().push(c),
        }
    }
    stages.last_mut()?.extend(word);
    stages.iter().all(|s| !s.is_empty()).then_some(stages)
}

fn print_range(script: &str) -> bool {
    script.strip_suffix('p').is_some_and(|r| {
        !r.is_empty()
            && r.chars()
                .all(|c| c.is_ascii_digit() || matches!(c, ',' | '$'))
    })
}

/// A stage that only shows part of what comes in.
fn shortens(words: &[String]) -> bool {
    let rest = &words[1..];
    match words[0].as_str() {
        "head" | "tail" => rest.iter().all(|w| {
            w.trim_start_matches(['-', '+', 'n', 'c'])
                .chars()
                .all(|c| c.is_ascii_digit())
        }),
        "sed" => matches!(rest, [n, r] if n == "-n" && print_range(r)),
        "cat" | "sort" | "uniq" => rest.is_empty(),
        _ => false,
    }
}

/// The options of a command that change nothing about what it does. Any other one can: some run
/// a program, wait or write.
struct Options {
    /// Letters that stand alone or together: `-rn`.
    short: &'static str,
    /// Letters with a value: `-A3`, `-A 3`.
    valued: &'static str,
    long: &'static [&'static str],
    /// With a value: `--glob=x`, `--glob x`.
    long_valued: &'static [&'static str],
}

const CAT: Options = Options {
    short: "AbeEnstTuv",
    valued: "",
    long: &["--number", "--show-all"],
    long_valued: &[],
};
const NL: Options = Options {
    short: "p",
    valued: "bdfhilnsvw",
    long: &[],
    long_valued: &[],
};
const BAT: Options = Options {
    short: "Anp",
    valued: "lrH",
    long: &["--plain", "--number", "--paging=never"],
    long_valued: &["--language", "--line-range", "--style", "--color"],
};
const HEAD: Options = Options {
    short: "qv0123456789",
    valued: "nc",
    long: &["--quiet", "--verbose"],
    long_valued: &["--lines", "--bytes"],
};
const GREP: Options = Options {
    short: "abcEFGhHiIlLnoPqrRsTUvwxyzZ",
    valued: "ABCdDem",
    long: &[
        "--color",
        "--count",
        "--extended-regexp",
        "--files-with-matches",
        "--files-without-match",
        "--fixed-strings",
        "--ignore-case",
        "--invert-match",
        "--line-number",
        "--no-filename",
        "--no-messages",
        "--only-matching",
        "--perl-regexp",
        "--recursive",
        "--with-filename",
        "--word-regexp",
    ],
    long_valued: &[
        "--after-context",
        "--before-context",
        "--color",
        "--context",
        "--exclude",
        "--exclude-dir",
        "--include",
        "--max-count",
        "--regexp",
    ],
};
const RG: Options = Options {
    short: "acFHiIlLnNopPqsSuUvwx.0",
    valued: "ABCdegjmMtT",
    long: &[
        "--count",
        "--count-matches",
        "--files-with-matches",
        "--files-without-match",
        "--fixed-strings",
        "--heading",
        "--hidden",
        "--ignore-case",
        "--invert-match",
        "--json",
        "--line-number",
        "--multiline",
        "--no-filename",
        "--no-heading",
        "--no-ignore",
        "--no-line-number",
        "--no-messages",
        "--only-matching",
        "--pcre2",
        "--smart-case",
        "--stats",
        "--trim",
        "--unrestricted",
        "--vimgrep",
        "--with-filename",
        "--word-regexp",
    ],
    long_valued: &[
        "--after-context",
        "--before-context",
        "--color",
        "--context",
        "--glob",
        "--iglob",
        "--max-columns",
        "--max-count",
        "--max-depth",
        "--regexp",
        "--sort",
        "--threads",
        "--type",
        "--type-not",
    ],
};
const GIT_GREP: Options = Options {
    short: "acEFGhHiIlLnopPqrvwWz",
    valued: "ABCem",
    long: &[
        "--cached",
        "--count",
        "--files-with-matches",
        "--fixed-strings",
        "--ignore-case",
        "--line-number",
        "--no-color",
        "--untracked",
        "--word-regexp",
    ],
    long_valued: &["--context", "--max-count", "--max-depth"],
};

impl Options {
    /// The words of `args` that are no options, and the texts after `-e`. `None`: one of its
    /// options is not known.
    fn read<'a>(&self, args: &'a [String]) -> Option<(Vec<&'a str>, Vec<&'a str>)> {
        let (mut words, mut looked) = (Vec::new(), Vec::new());
        let mut args = args.iter().map(String::as_str);
        while let Some(w) = args.next() {
            if w == "--" {
                words.extend(args.by_ref());
            } else if w == "-" || !w.starts_with('-') {
                words.push(w);
            } else if w.starts_with("--") {
                let (name, value) = match w.split_once('=') {
                    Some((name, value)) => (name, Some(value)),
                    None => (w, None),
                };
                if self.long.contains(&w) {
                    continue;
                }
                if !self.long_valued.contains(&name) {
                    return None;
                }
                let value = value.or_else(|| args.next())?;
                if name == "--regexp" {
                    looked.push(value);
                }
            } else {
                for (at, c) in w.char_indices().skip(1) {
                    if self.valued.contains(c) {
                        let rest = &w[at + c.len_utf8()..];
                        let value = match rest.is_empty() {
                            true => args.next()?,
                            false => rest,
                        };
                        if c == 'e' {
                            looked.push(value);
                        }
                        break;
                    }
                    if !self.short.contains(c) {
                        return None;
                    }
                }
            }
        }
        Some((words, looked))
    }
}

/// A command that reads files or searches in them.
fn looks(words: &[String]) -> Option<Step> {
    let args = &words[1..];
    let read = |options: &Options| {
        let (files, _) = options.read(args)?;
        (!files.is_empty()).then(|| step(StepKind::Read, files.join(", ")))
    };
    match words[0].as_str() {
        "cat" => read(&CAT),
        "nl" => read(&NL),
        "bat" => read(&BAT),
        "head" | "tail" => read(&HEAD),
        "sed" => match args {
            [n, range, rest @ ..]
                if n == "-n"
                    && print_range(range)
                    && !rest.is_empty()
                    && rest.iter().all(|w| !w.starts_with('-')) =>
            {
                Some(step(StepKind::Read, rest.join(", ")))
            }
            _ => None,
        },
        "rg" => searched(&RG, args),
        "grep" | "egrep" | "fgrep" => searched(&GREP, args),
        "git" if args.first().is_some_and(|w| w == "grep") => searched(&GIT_GREP, &args[1..]),
        _ => None,
    }
}

/// The words a search looks for.
fn searched(options: &Options, args: &[String]) -> Option<Step> {
    let (words, mut looked) = options.read(args)?;
    if looked.is_empty() {
        looked.push(words.first()?);
    }
    Some(step(StepKind::Search, looked.join(", ")))
}

// ── Changes ───────────────────────────────────────────────────────────────

#[derive(Default)]
struct Change {
    text: String,
    added: u32,
    removed: u32,
}

impl Change {
    fn line(&mut self, mark: char, line: &str) {
        match mark {
            '+' => self.added += 1,
            '-' => self.removed += 1,
            _ => {}
        }
        self.text.push(mark);
        self.text.push_str(line);
        self.text.push('\n');
    }

    fn told(self, kind: StepKind, target: &str) -> Told {
        let counts = !self.text.is_empty();
        Told {
            step: Step {
                added: counts.then_some(self.added),
                removed: counts.then_some(self.removed),
                ..step(kind, target)
            },
            input: counts.then(|| self.text.trim_end_matches('\n').to_string()),
        }
    }
}

/// `file` with each old text replaced by its new one.
fn changed(file: &str, edits: &[(&str, &str)]) -> Told {
    let mut c = Change::default();
    for (n, (old, new)) in edits.iter().enumerate() {
        if n > 0 {
            c.line('@', "");
        }
        compare(old, new, &mut c);
    }
    c.told(StepKind::Edit, file)
}

fn compare(old: &str, new: &str, out: &mut Change) {
    let (old, new): (Vec<_>, Vec<_>) = (old.lines().collect(), new.lines().collect());
    let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let (o, n) = (&old[start..], &new[start..]);
    let end = o
        .iter()
        .rev()
        .zip(n.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let same = &o[o.len() - end..];
    let (o, n) = (&o[..o.len() - end], &n[..n.len() - end]);
    for l in &old[start.saturating_sub(AROUND)..start] {
        out.line(' ', l);
    }
    if o.len() <= COMPARED && n.len() <= COMPARED {
        // The longest list of lines that stay, from each place on.
        let w = n.len() + 1;
        let mut stay = vec![0u16; (o.len() + 1) * w];
        for i in (0..o.len()).rev() {
            for j in (0..n.len()).rev() {
                stay[i * w + j] = match o[i] == n[j] {
                    true => stay[(i + 1) * w + j + 1] + 1,
                    false => stay[(i + 1) * w + j].max(stay[i * w + j + 1]),
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < o.len() || j < n.len() {
            if i < o.len() && j < n.len() && o[i] == n[j] {
                out.line(' ', o[i]);
                (i, j) = (i + 1, j + 1);
            } else if j == n.len() || (i < o.len() && stay[(i + 1) * w + j] >= stay[i * w + j + 1])
            {
                out.line('-', o[i]);
                i += 1;
            } else {
                out.line('+', n[j]);
                j += 1;
            }
        }
    } else {
        o.iter().for_each(|l| out.line('-', l));
        n.iter().for_each(|l| out.line('+', l));
    }
    for l in same.iter().take(AROUND) {
        out.line(' ', l);
    }
}

/// An `apply_patch` text.
fn patched(patch: &str) -> Told {
    const FILES: [(&str, &str); 3] = [
        ("*** Add File: ", ""),
        ("*** Update File: ", ""),
        ("*** Delete File: ", " (deleted)"),
    ];
    let named = |l: &str| {
        FILES.iter().find_map(|(mark, note)| {
            l.strip_prefix(mark)
                .map(|f| (f.trim().to_string(), *mark, *note))
        })
    };
    let files: Vec<_> = patch.lines().filter_map(named).collect();
    let mut c = Change::default();
    let mut fresh = true;
    for l in patch.lines() {
        if let Some((file, _, note)) = named(l) {
            if files.len() > 1 || !note.is_empty() {
                c.line('@', &format!("{file}{note}"));
            }
            fresh = true;
        } else if let Some(to) = l.strip_prefix("*** Move to: ") {
            c.line('@', &format!("Now {}", to.trim()));
        } else if let Some(place) = l.strip_prefix("@@") {
            // The start of the only place needs no line.
            if !fresh || !place.trim().is_empty() {
                c.line('@', place.trim());
            }
        } else if let Some(mark) = l.chars().next().filter(|m| matches!(m, '+' | '-' | ' ')) {
            c.line(mark, &l[1..]);
            fresh = false;
        } else if l.is_empty() && !fresh {
            c.line(' ', "");
        }
    }
    let kind = match !files.is_empty() && files.iter().all(|f| f.1 == FILES[0].0) {
        true => StepKind::Write,
        false => StepKind::Edit,
    };
    let names: Vec<_> = files.iter().map(|f| f.0.as_str()).collect();
    c.told(kind, &names.join(", "))
}

// ── Texts ─────────────────────────────────────────────────────────────────

fn line(s: &str) -> String {
    crate::chat::one_line(s, usize::MAX)
}

fn start_of(s: &str) -> String {
    s.chars().take(CHAT_STEP_TEXT_MAX_CHARS).collect()
}

/// The name of a file is at the end of its path.
fn end_of(s: &str) -> String {
    let n = s.chars().count();
    if n <= CHAT_STEP_TEXT_MAX_CHARS {
        return s.to_string();
    }
    let rest = s.chars().skip(n - CHAT_STEP_TEXT_MAX_CHARS + 1);
    std::iter::once('…').chain(rest).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use StepKind::*;

    fn seen(name: &str, input: Value) -> (StepKind, String) {
        let t = tell(name, &input).step;
        (t.kind, t.target)
    }

    fn ran(cmd: &str) -> (StepKind, String) {
        seen("Bash", json!({ "command": cmd }))
    }

    #[test]
    fn a_command_that_only_looks_says_so() {
        for (cmd, kind, target) in [
            ("cat src/a.rs", Read, "src/a.rs"),
            ("sed -n '1,200p' src/a.rs", Read, "src/a.rs"),
            (
                "cd /w/x && nl -ba src/a.rs | sed -n '10,20p'",
                Read,
                "src/a.rs",
            ),
            ("head -n 20 a b", Read, "a, b"),
            ("tail -50 log 2>/dev/null", Read, "log"),
            ("rg -n \"fn main\" src | head -40", Search, "fn main"),
            (
                "grep -rn --include '*.rs' 'a|b' . 2>&1 | tail -n 5",
                Search,
                "a|b",
            ),
            ("git grep -e one -- src", Search, "one"),
            ("grep -d skip -A3 x a", Search, "x"),
            ("rg -tjs --glob '*.a' --regexp=x -e y .", Search, "x, y"),
            ("cat a\\ b", Read, "a b"),
            ("bat --paging=never -r 1:9 a", Read, "a"),
            // An option that runs a program, waits, or is not known.
            ("rg --pre=./x y", Run, "rg --pre=./x y"),
            ("rg --hostname-bin=./x y", Run, "rg --hostname-bin=./x y"),
            ("rg -z x", Run, "rg -z x"),
            ("rg -r new old", Run, "rg -r new old"),
            ("rg --file=words src", Run, "rg --file=words src"),
            ("git grep -O./x y", Run, "git grep -O./x y"),
            ("bat --pager=./x a", Run, "bat --pager=./x a"),
            ("tail -qf log", Run, "tail -qf log"),
            ("tail --follow=name log", Run, "tail --follow=name log"),
            ("cat C:\\src\\a.rs", Run, "cat C:\\src\\a.rs"),
            // Anything that could do more is run.
            ("cat a > b", Run, "cat a > b"),
            ("cat a; rm b", Run, "cat a; rm b"),
            ("cat $(ls)", Run, "cat $(ls)"),
            ("cat \"$F\"", Run, "cat \"$F\""),
            ("tail -f log", Run, "tail -f log"),
            ("sed -i s/a/b/ f", Run, "sed -i s/a/b/ f"),
            ("sed -n '1,2w x' f", Run, "sed -n '1,2w x' f"),
            ("rg x | xargs rm", Run, "rg x | xargs rm"),
            ("rg x || rm y", Run, "rg x || rm y"),
            ("rm a && cat b", Run, "rm a && cat b"),
            ("cat a 2>errors", Run, "cat a 2>errors"),
            ("cat a &", Run, "cat a &"),
            ("rg --files src", Run, "rg --files src"),
            ("cat", Run, "cat"),
            ("cat 'open", Run, "cat 'open"),
            ("npm  test\n", Run, "npm test"),
        ] {
            assert_eq!(ran(cmd), (kind, target.to_string()), "{cmd}");
        }
        assert!(!failed("rg x src", 1) && failed("rg x src", 2) && failed("npm test", 1));
        assert!(!failed("npm test", 0));
    }

    #[test]
    fn the_tools_of_claude_and_codex() {
        for (name, input, kind, target) in [
            ("Read", json!({"file_path": "/w/a.rs"}), Read, "/w/a.rs"),
            ("Grep", json!({"pattern": "x", "path": "/w"}), Search, "x"),
            (
                "WebFetch",
                json!({"url": "https://a.test"}),
                Web,
                "https://a.test",
            ),
            (
                "Agent",
                json!({"description": "Compare", "prompt": "…"}),
                Agent,
                "Compare",
            ),
            ("wait", json!({"cell_id": "1"}), Wait, ""),
            ("Skill", json!({"skill": "tidy"}), Other, "Skill tidy"),
            (
                "mcp__ottiri__ottiri_artifact_publish",
                json!({"html": "x"}),
                Other,
                "artifact publish · ottiri",
            ),
            (
                "AskUserQuestion",
                json!({"questions": [{"question": "Which?"}]}),
                Question,
                "Which?",
            ),
            (
                "shell",
                json!({"command": ["bash", "-lc", "cargo test"]}),
                Run,
                "cargo test",
            ),
            ("Bash", json!({"command": 5}), Other, "Bash"),
            ("PowerShell", json!({"command": "cat a"}), Run, "cat a"),
            ("write_stdin", json!({"session_id": 1}), Wait, ""),
            ("write_stdin", json!({"chars": "rm x\n"}), Run, "rm x"),
            ("New", Value::Null, Other, "New"),
        ] {
            assert_eq!(seen(name, input), (kind, target.to_string()), "{name}");
        }
        let long = format!("/w/{}/name.rs", "é".repeat(1000));
        let (_, t) = seen("Read", json!({ "file_path": long }));
        assert!(t.starts_with('…') && t.ends_with("/name.rs"));
        assert_eq!(t.chars().count(), CHAT_STEP_TEXT_MAX_CHARS);
    }

    #[test]
    fn a_script_shows_what_it_calls() {
        let told = |s: &str| {
            let t = tell("exec", &json!(s));
            (t.step.kind, t.step.target, t.input)
        };
        assert_eq!(
            told("const r = await tools.exec_command({cmd:\"npm test\"}); text(r.output)"),
            (Run, "npm test".into(), Some(r#"{"cmd":"npm test"}"#.into()))
        );
        let (kind, target, _) = told("await Promise.all([tools.exec_command({cmd:'cat a'}),tools.exec_command({cmd:'cat b'})])");
        assert_eq!((kind, target.as_str()), (Read, "a, b"));
        let (kind, target, input) =
            told("tools.exec_command({cmd:'cat a'});tools.exec_command({cmd:'make'})");
        assert_eq!((kind, target.as_str()), (Run, "cat a · make"));
        assert_eq!(input.as_deref(), Some(r#"{"cmd":"cat a\nmake"}"#));
        let patch = "const p = \"*** Begin Patch\\n*** Update File: src/a.txt\\n@@\\n one\\n-two\\n+TWO\\n*** End Patch\";text(await tools.apply_patch(p)); await tools.exec_command({cmd:'make'})";
        let t = tell("exec", &json!(patch));
        assert_eq!((t.step.kind, t.step.target.as_str()), (Edit, "src/a.txt"));
        assert_eq!((t.step.added, t.step.removed), (Some(1), Some(1)));
        assert_eq!(t.input.as_deref(), Some(" one\n-two\n+TWO"));
        assert_eq!(t.step.about.as_deref(), Some("Also ran make"));
        let (kind, target, input) = told("text(await tools.mcp__post__post_send({to:'x'}))");
        assert_eq!((kind, target.as_str()), (Other, "send · post"));
        assert_eq!(input.as_deref(), Some(r#"{"to":"x"}"#));
        assert_eq!(
            told("tools.mcp__a__b({});tools.mcp__a__b({})").1,
            "b · a ×2"
        );
        assert_eq!(
            told("tools.exec_command({cmd:'make'}); tools.write_stdin({session_id:r.id})").1,
            "make"
        );
        assert_eq!(
            told("text(`${(await tools.exec_command({cmd:'cat a'})).o}${(await tools.exec_command({cmd:'rm b'})).o}`)").1,
            "cat a · rm b"
        );
        let long = format!("cat a{}", " 2>&1".repeat(100_000));
        assert_eq!(by_command(&long).kind, Read);
        for s in [
            "text(ALL_TOOLS)",
            // It does more than its commands say.
            "tools.exec_command({cmd:'cat a'}); tools.mcp__post__send({})",
            "tools.exec_command({cmd:'cat a'}); tools['exec_command']({cmd:'rm x'})",
            "tools.exec_command({cmd:'cat a'}); tools.write_stdin({session_id:1,chars:'rm x'})",
            "tools.exec_command({cmd:'cat a'}); tools.write_stdin({session_id:1,chars:c})",
            "let cmd='ls'; cmd='rm x'; tools.exec_command({cmd})",
            "for (const c of l) tools.exec_command({cmd:c})",
            "",
        ] {
            assert_eq!(told(s), (Run, "a script".into(), None), "{s}");
        }
    }

    #[test]
    fn a_change_shows_only_what_changed() {
        let t = tell(
            "Edit",
            &json!({"file_path": "/w/a", "old_string": "a\nb\nc\nd\ne\nf", "new_string": "a\nb\nc\nX\ne\nY\nf"}),
        );
        assert_eq!(t.input.as_deref(), Some(" b\n c\n-d\n+X\n e\n+Y\n f"));
        assert_eq!((t.step.added, t.step.removed), (Some(2), Some(1)));
        let t = tell(
            "Write",
            &json!({"file_path": "/w/a", "content": "x\n\ny\n"}),
        );
        assert_eq!(
            (t.step.kind, t.step.added, t.input.as_deref()),
            (Write, Some(3), Some("+x\n+\n+y"))
        );
        let t = tell(
            "MultiEdit",
            &json!({"file_path": "/w/a", "edits": [
            {"old_string": "a", "new_string": "b"}, {"old_string": "c", "new_string": ""}]}),
        );
        assert_eq!(t.input.as_deref(), Some("-a\n+b\n@\n-c"));
        let t = tell("Edit", &json!({"file_path": "/w/a"}));
        assert_eq!((t.input, t.step.added), (None, None));
        // Large texts take the short way.
        let many = |c: &str| format!("{c}\n").repeat(3000);
        let t = tell(
            "Edit",
            &json!({"old_string": many("a"), "new_string": many("b")}),
        );
        assert_eq!((t.step.added, t.step.removed), (Some(3000), Some(3000)));
    }

    #[test]
    fn a_patch_names_its_files() {
        let t = tell("apply_patch", &json!("*** Begin Patch\n*** Update File: a.rs\n*** Move to: b.rs\n@@ fn x\n-x\n+y\n@@\n z\n*** Delete File: c\n*** End Patch"));
        assert_eq!((t.step.kind, t.step.target.as_str()), (Edit, "a.rs, c"));
        assert_eq!(
            t.input.as_deref(),
            Some("@a.rs\n@Now b.rs\n@fn x\n-x\n+y\n@\n z\n@c (deleted)")
        );
        let t = tell(
            "apply_patch",
            &json!("*** Begin Patch\n*** Add File: n\n+hi\n*** End Patch"),
        );
        assert_eq!((t.step.kind, t.input.as_deref()), (Write, Some("+hi")));
        assert_eq!(tell("apply_patch", &json!("nothing")).step.kind, Edit);
    }
}
