//! Properties of the screen recognisers that fixed bugs left behind. The screens are recorded
//! ones (`tests/fixtures/prompts`); a property draws something else into them, at the place and
//! in the way the agent does, and says what the recogniser must still see.

use super::*;
use proptest::prelude::*;
use proptest::sample::{select, Index};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

struct Recorded {
    name: String,
    agent: HookAgent,
    cols: u16,
    rows: u16,
    raw: Vec<u8>,
}

impl Recorded {
    fn screen(&self) -> ScreenModel {
        let mut m = ScreenModel::new(self.cols, self.rows);
        m.feed(&self.raw);
        m
    }
}

impl std::fmt::Debug for Recorded {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.name)
    }
}

/// Every recorded screen.
fn recorded() -> &'static [Recorded] {
    static ALL: OnceLock<Vec<Recorded>> = OnceLock::new();
    ALL.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/prompts");
        let mut raws: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "raw"))
            .collect();
        raws.sort();
        raws.iter()
            .map(|raw| {
                let json = std::fs::read(raw.with_extension("json")).unwrap();
                let meta: Value = serde_json::from_slice(&json).unwrap();
                Recorded {
                    name: raw.file_stem().unwrap().to_string_lossy().into(),
                    agent: match meta["agent"].as_str() {
                        Some("claude") => HookAgent::Claude,
                        _ => HookAgent::Codex,
                    },
                    cols: meta["cols"].as_u64().unwrap() as u16,
                    rows: meta["rows"].as_u64().unwrap() as u16,
                    raw: std::fs::read(raw).unwrap(),
                }
            })
            .collect()
    })
}

/// The recorded screens whose names start with one of `heads`.
fn named(heads: &[&str]) -> Vec<&'static Recorded> {
    let found: Vec<_> = recorded()
        .iter()
        .filter(|r| heads.iter().any(|h| r.name.starts_with(h)))
        .collect();
    assert!(!found.is_empty(), "{heads:?}");
    found
}

/// A screen with an empty composer between two rules, and where its parts are.
#[derive(Clone, Debug)]
struct Framed {
    from: &'static Recorded,
    /// The rule above the input, the input's first row, and the rule below it.
    top: usize,
    head: usize,
    bottom: usize,
}

/// Recorded screens of `agent` with an empty composer between two rules.
fn framed(agent: HookAgent) -> &'static [Framed] {
    static CLAUDE: OnceLock<Vec<Framed>> = OnceLock::new();
    static CODEX: OnceLock<Vec<Framed>> = OnceLock::new();
    let (cell, heads): (_, &[&str]) = match agent {
        HookAgent::Claude => (
            &CLAUDE,
            &[
                "claude-2.1.337-composer-idle",
                "claude-2.1.339-composer-idle",
                "claude-2.1.339-composer-working",
                "claude-2.1.341-midturn-t",
            ],
        ),
        _ => (
            &CODEX,
            &[
                "codex-0.174.0-composer-idle",
                "codex-0.174.0-composer-working",
                "codex-0.175.0-midturn-t",
            ],
        ),
    };
    cell.get_or_init(|| {
        let found: Vec<Framed> = named(heads)
            .into_iter()
            .filter_map(|from| {
                let m = from.screen();
                let (rows, ends) = (m.rows(), m.row_ends());
                let (head, _) = composer_head(agent, &rows, m.grid(&ends))?;
                let rule = |r: &String| is_rule(r.trim_end());
                let bottom = head + rows[head..].iter().position(rule)?;
                let whole = composer_empty_on(agent, &m)
                    && head > 3
                    && rule(&rows[head - 1])
                    && !rows[bottom + 1..].iter().any(|r| r.contains('●'));
                whole.then_some(Framed {
                    from,
                    top: head - 1,
                    head,
                    bottom,
                })
            })
            .collect();
        assert!(found.len() >= 5, "{agent:?}: {}", found.len());
        found
    })
}

fn any_framed(agent: HookAgent) -> impl Strategy<Value = Framed> {
    any::<Index>().prop_map(move |i| framed(agent)[i.index(framed(agent).len())].clone())
}

/// Draw `text` over the whole row, and leave the caret where it was.
fn draw(m: &mut ScreenModel, row: usize, text: &str) {
    m.feed(format!("\x1b7\x1b[{};1H\x1b[0m\x1b[2K{text}\x1b8", row + 1).as_bytes());
}

/// Put the caret at a cell and show it.
fn caret(m: &mut ScreenModel, row: usize, col: usize) {
    m.feed(format!("\x1b[0m\x1b[{};{}H\x1b[?25h", row + 1, col + 1).as_bytes());
}

fn width(s: &str) -> usize {
    s.chars().count()
}

/// The first `n` characters.
fn start(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Replace all below the composer of `f` with `rows`.
fn below(m: &mut ScreenModel, f: &Framed, rows: &[String]) {
    assert!(rows.len() < usize::from(f.from.rows) - f.bottom, "no room");
    for row in f.bottom + 1..usize::from(f.from.rows) {
        let text = rows.get(row - f.bottom - 1).map_or("", String::as_str);
        draw(m, row, text);
    }
}

fn shown(m: &ScreenModel) -> String {
    m.rows().join("\n")
}

fn plain_word() -> impl Strategy<Value = String> {
    "[b-z][a-z0-9]{0,9}".prop_filter("a word that dialogs use", |w| {
        !["to", "confirm", "cancel"].contains(&w.as_str())
    })
}

fn agents() -> impl Strategy<Value = HookAgent> {
    select(vec![HookAgent::Claude, HookAgent::Codex])
}

fn claude_mode() -> impl Strategy<Value = String> {
    select(vec![
        "⏵⏵ accept edits on",
        "⏸ plan mode on",
        "⏵⏵ auto mode on",
        "⏵⏵ bypass permissions on",
        "⏸ manual mode on",
    ])
    .prop_map(String::from)
}

/// What Claude Code counts in its footer: `1 shell, 2 monitors`.
fn claude_count() -> impl Strategy<Value = String> {
    let some = |one: &'static str| {
        (1u32..200).prop_map(move |n| format!("{n} {one}{}", if n == 1 { "" } else { "s" }))
    };
    prop_oneof![
        some("shell"),
        some("monitor"),
        (some("shell"), some("monitor")).prop_map(|(a, b)| format!("{a}, {b}")),
    ]
}

/// What Claude Code writes at the right, above its input box.
fn claude_note() -> impl Strategy<Value = String> {
    let time = prop_oneof![
        (1u32..60).prop_map(|s| format!("{s}s")),
        (1u32..60, 0u32..60).prop_map(|(m, s)| format!("{m}m {s}s")),
        (1u32..24, 0u32..60).prop_map(|(h, m)| format!("{h}h {m}m")),
        (1u32..60).prop_map(|m| format!("{m}m")),
    ];
    let login = "Your login expires in";
    let update = "✔ Update installed · /restart to apply";
    let usage = (
        1u32..=100,
        select(vec!["Jan", "Jun", "Dec"]),
        1u32..=31,
        1u32..=12,
        select(vec!["am", "pm", ":30am", ":05pm"]),
        select(vec!["UTC", "Europe/Vienna", "America/New_York"]),
    )
        .prop_map(|(used, month, day, hour, half, zone)| {
            format!(
                "You've used {used}% of your weekly limit · resets {month} {day}, {hour}{half} \
                 ({zone}) · /usage-credits to keep using Claude Code"
            )
        });
    prop_oneof![
        Just(update.to_string()),
        (1u32..30).prop_map(move |n| {
            let days = if n == 1 { "day" } else { "days" };
            format!("{login} {n} {days} · run /login to renew")
        }),
        usage,
        time.prop_map(|t| format!("◎ /goal active ({t})")),
        r"[1-9][0-9]{0,2}(\.[0-9])?[km]?"
            .prop_map(|n| format!("new task? /clear to save {n} tokens")),
        Just("◎ /goal paused".to_string()),
        "(nano|vim|vi|emacs|notepad|hx)".prop_map(|e| format!("ctrl+g to edit in {e}")),
        select(vec![
            "stop hook problem · ctrl+o to see",
            "esc again to clear",
            "no image over SSH · copy the file over, paste its path",
            "command moved to the background",
            "ctrl+y to paste deleted text",
            "draft stashed",
            "draft restored",
            "◐ medium · /effort",
            "● xhigh · /effort",
        ])
        .prop_map(String::from),
    ]
}

/// `note` as Claude Code draws it above a box of `cols` columns: at the right, and cut when it is
/// too long. `None` when too little of it is left.
fn at_the_right(note: &str, cols: usize) -> Option<String> {
    let room = cols - 4;
    let text = if width(note) <= room {
        note.to_string()
    } else {
        format!("{}…", start(note, room - 1))
    };
    let lead = cols - 2 - width(&text);
    // The weekly limit is read only as far as it says when it resets.
    let told = !text.starts_with("You've used") || text.contains("· resets");
    told.then(|| format!("{}{text}", " ".repeat(lead)))
}

proptest! {
    /// Bug: a read of the output that ended inside a character lost up to three bytes of the next
    /// read. The footer of Claude Code was then misread, and a reply waited.
    #[test]
    fn output_draws_the_same_screen_however_it_is_split(
        which in any::<Index>(),
        cuts in prop::collection::vec(any::<Index>(), 1..40),
    ) {
        let from = &recorded()[which.index(recorded().len())];
        // Cuts inside characters, where there are any.
        let inside: Vec<usize> = (1..from.raw.len())
            .filter(|i| from.raw[*i] & 0xC0 == 0x80)
            .collect();
        let mut at: Vec<usize> = cuts
            .iter()
            .enumerate()
            .map(|(k, c)| match k % 4 {
                0 => c.index(from.raw.len()),
                _ if inside.is_empty() => c.index(from.raw.len()),
                _ => inside[c.index(inside.len())],
            })
            .collect();
        at.push(from.raw.len());
        at.sort_unstable();
        let mut m = ScreenModel::new(from.cols, from.rows);
        let mut done = 0;
        for end in at {
            m.feed(&from.raw[done..end]);
            let held = from.raw.get(end).is_some_and(|b| b & 0xC0 == 0x80);
            prop_assert_eq!(m.pending(), held, "{} at {}", from.name, end);
            done = end;
        }
        let whole = from.screen();
        prop_assert_eq!(m.rows(), whole.rows(), "{}", from.name);
        prop_assert_eq!(m.styles(), whole.styles());
        prop_assert_eq!(m.caret(), whole.caret());
        prop_assert_eq!(composer_on(from.agent, &m), composer_on(from.agent, &whole));
    }

    /// Bug: a reply was typed while the user's own draft was in the input, and both were sent as
    /// one message.
    #[test]
    fn a_draft_is_read_as_typed_and_the_input_is_not_empty(
        (agent, f) in agents().prop_flat_map(|a| (Just(a), any_framed(a))),
        words in prop::collection::vec(plain_word(), 1..6),
    ) {
        let mut m = f.from.screen();
        prop_assert!(composer_empty_on(agent, &m));
        let text = words.join(" ");
        let text = start(&text, usize::from(f.from.cols) - 4);
        let text = text.trim_end();
        let (mark, space) = match agent {
            HookAgent::Claude => ('❯', '\u{a0}'),
            _ => ('›', ' '),
        };
        draw(&mut m, f.head, &format!("{mark}{space}{text}"));
        caret(&mut m, f.head, 2 + width(text));
        let read = composer_text_on(agent, &m);
        prop_assert_eq!(read.as_deref(), Some(text), "{}", shown(&m));
        prop_assert!(!composer_empty_on(agent, &m), "{}", shown(&m));
        prop_assert!(!codex_nothing_typed_on(&m));
    }

    /// Bug: on the narrow screen of a phone Claude Code cuts its footer at the edge, and the parts
    /// it shows only while it works were not known. The input was not recognised, so a reply
    /// waited until the turn was over, or for ever.
    #[test]
    fn claudes_footer_is_known_whole_and_cut_at_the_edge(
        f in any_framed(HookAgent::Claude),
        mode in claude_mode(),
        count in prop::option::of(claude_count()),
        parts in prop::sample::subsequence(vec![
            "? for shortcuts",
            "esc to interrupt",
            "← for agents",
            "↓ to manage",
            "/tasks to see subagents",
        ], 0..=3),
    ) {
        let cols = usize::from(f.from.cols);
        let mut all = vec![mode];
        all.extend(count.clone());
        all.extend(parts.iter().map(|p| p.to_string()));
        let whole = format!("  {}", all.join(" · "));
        let row = if width(&whole) <= cols {
            whole
        } else {
            let cut = start(&whole, cols - 1);
            // What is left of the last part has to name one part alone.
            let last = cut.rsplit(" · ").next().unwrap().trim_end();
            let told = ["? for s", "esc to i", "← f", "↓ to m", "/"];
            let known = last.ends_with('·') || all.iter().any(|p| p == last)
                || told.iter().any(|t| last.starts_with(t));
            prop_assume!(known && !last.is_empty());
            // Cut right after the count: see the next one.
            prop_assume!(count.as_deref() != Some(last));
            format!("{cut}…")
        };
        let mut m = f.from.screen();
        below(&mut m, &f, std::slice::from_ref(&row));
        prop_assert!(composer_on(HookAgent::Claude, &m), "{row:?}\n{}", shown(&m));
    }

    /// Bug: as before, when the edge is in or right after the count of what runs in the background.
    #[test]
    fn claudes_footer_cut_in_the_count_is_known(
        f in any_framed(HookAgent::Claude),
        count in claude_count(),
        which in any::<Index>(),
    ) {
        let cols = usize::from(f.from.cols);
        let modes = ["⏵⏵ accept edits on", "⏸ plan mode on", "⏵⏵ bypass permissions on"];
        let parts = ["? for shortcuts · ", "esc to interrupt · ", "← for agents · ", "↓ to manage · "];
        // Every row in which the last cell shown is in the count, or the blank after it.
        let rows: Vec<String> = modes
            .iter()
            .flat_map(|mode| (0..1usize << parts.len()).map(move |set| (mode, set)))
            .filter_map(|(mode, set)| {
                let before: String = (0..parts.len()).filter(|i| set >> i & 1 == 1).map(|i| parts[i]).collect();
                let head = format!("  {mode} · {before}");
                let shown = (cols - 1).checked_sub(width(&head))?;
                (1..=width(&count) + 1).contains(&shown)
                    .then(|| format!("{}…", start(&format!("{head}{count} · /tasks"), cols - 1)))
            })
            .collect();
        prop_assume!(!rows.is_empty());
        let row = &rows[which.index(rows.len())];
        let mut m = f.from.screen();
        below(&mut m, &f, std::slice::from_ref(row));
        prop_assert!(composer_on(HookAgent::Claude, &m), "{row:?}\n{}", shown(&m));
    }

    /// Bug: the cut hint of a picker (`↓ to ma…`) was taken for the footer of Claude Code: a reply
    /// would have picked an entry.
    #[test]
    fn a_cut_hint_without_the_mode_before_it_is_no_footer(
        f in any_framed(HookAgent::Claude),
        hint in select(vec![
            "↓ to manage",
            "/tasks to see subagents",
            "← for agents",
            "esc to cancel",
            "enter to select",
            "↑/↓ to navigate",
        ]),
        keep in 1usize..30,
        first in prop::option::of(select(vec!["esc to interrupt", "? for shortcuts"])),
        mode in claude_mode(),
    ) {
        let cols = usize::from(f.from.cols);
        let edge = |head: &str| {
            let hint = start(hint, keep.min(width(hint) - 1));
            let lead = cols - 1 - width(head) - width(&hint);
            format!("{}{head}{hint}…", " ".repeat(lead))
        };
        let first = first.map_or(String::new(), |p| format!("{p} · "));
        let mut rows = vec![edge(&first)];
        // After the mode too, when a dialog has a hint that starts so.
        if CLAUDE_DIALOG_HINTS.contains(&hint) {
            rows.push(edge(&format!("{mode} · ")));
        }
        for row in rows {
            let mut m = f.from.screen();
            below(&mut m, &f, std::slice::from_ref(&row));
            prop_assert!(!known_on(HookAgent::Claude, &m), "{row:?}\n{}", shown(&m));
        }
    }

    /// Bug: Codex wraps the session's title in its status row on a narrow screen, writes the
    /// effort `default` there, and the title can be a question. The folder wraps too when it is
    /// long, can hold spaces, and is written another way on Windows. None of it was known, so a
    /// reply waited for ever.
    #[test]
    fn codex_status_row_is_known_with_any_title_and_effort(
        f in any_framed(HookAgent::Codex),
        model in "(gpt|GPT)-[1-9](\\.[0-9])?(-[A-Z][a-z]{2,6})?",
        effort in select(vec!["none", "minimal", "low", "medium", "high", "xhigh", "default"]),
        dir in prop_oneof![
            "[/~](/[a-z]{1,8}){1,3}",
            "(/[a-z]{1,9}(-[a-z0-9]{1,9}){0,3}){2,5}( [a-z]{1,9}){0,3}(/[a-z]{1,9}){0,2}",
            r"(C:|~|\\\\[a-z]{3})\\[A-Z][a-z]{1,9}( [a-z]{1,9}){0,2}(\\[a-z]{1,5}){0,3}(-[a-z]{1,9}){0,3}",
        ],
        title in prop::collection::vec(plain_word(), 0..12),
        asks in any::<bool>(),
        typing in any::<bool>(),
        warns in 1u32..40,
    ) {
        let cols = usize::from(f.from.cols);
        let first = format!("{model} {effort} · {dir}");
        let mut words = vec![first];
        if !title.is_empty() {
            // The separator stays on the row before.
            words[0].push_str(" ·");
            words.extend(title);
            if asks {
                words.last_mut().unwrap().push('?');
            }
        }
        let mut rows = vec![String::new()];
        for piece in words.join(" ").split_inclusive([' ', '-', '/']) {
            let last = rows.last_mut().unwrap();
            if width(last) + width(piece.trim_end()) > cols - 2 {
                *last = last.trim_end().into();
                rows.push(piece.into());
            } else {
                last.push_str(piece);
            }
        }
        prop_assume!(rows.len() <= 6 && rows.iter().all(|row| width(row) <= cols - 2));
        // A question alone on its row says nothing about where it came from.
        prop_assume!(!asks || rows.len() == 1 || !rows[0].ends_with(" ·"));
        let mut rows: Vec<String> = rows.iter().map(|r| format!("  {r}")).collect();
        // A full row above the short warning: see the next one.
        prop_assume!(typing || width(rows.last().unwrap()) + 2 <= cols);
        let mut m = f.from.screen();
        if typing {
            // Codex hides its hints then.
            draw(&mut m, f.head, "› ship");
            caret(&mut m, f.head, 6);
        } else {
            let tail = format!("⚠ {warns} · f2");
            let lead = cols - 1 - width(&tail) - width("  ← for agents");
            rows.push(format!("  ← for agents{}{tail}", " ".repeat(lead)));
        }
        // Codex moves its input up when it needs more rows below than the recording has.
        prop_assume!(rows.len() < usize::from(f.from.rows) - f.bottom);
        below(&mut m, &f, &rows);
        prop_assert!(composer_on(HookAgent::Codex, &m), "{rows:?}\n{}", shown(&m));
        prop_assert_eq!(composer_empty_on(HookAgent::Codex, &m), !typing);
    }

    /// Bug: as before, when the status row fills the screen's width and the short warning is below.
    #[test]
    fn a_full_status_row_above_the_short_warning_is_known(
        f in any_framed(HookAgent::Codex),
        title in "[b-z]{1,60}",
        spare in 0usize..4,
    ) {
        let cols = usize::from(f.from.cols);
        let status = start(&format!("  gpt-6 low · /tmp/a · {title:x<150}"), cols - spare);
        let tail = "⚠ 1 · f2";
        let lead = cols - 1 - width(tail) - width("  ← for agents");
        let hint = format!("  ← for agents{}{tail}", " ".repeat(lead));
        let mut m = f.from.screen();
        below(&mut m, &f, &[status, hint]);
        prop_assert!(composer_on(HookAgent::Codex, &m), "{}", shown(&m));
    }

    /// Bug: the short warning of Codex was read as its footer wherever it stood. It is one only at
    /// the right edge after hints of Codex, in the last row.
    #[test]
    fn a_short_warning_is_codex_footer_only_at_the_edge(
        f in any_framed(HookAgent::Codex),
        warns in 1u32..40,
        short in 3usize..20,
        other in plain_word(),
        how in 0..3,
    ) {
        let cols = usize::from(f.from.cols);
        let tail = format!("⚠ {warns} · f2");
        let row = |head: &str, short: usize| {
            let lead = cols - 1 - short - width(&tail) - width(head);
            format!("{head}{}{tail}", " ".repeat(lead))
        };
        let status = "  gpt-6 low · /tmp/a".to_string();
        let rows = match how {
            0 => vec![status, row("  ← for agents", short)],
            1 => vec![status, row(&format!("  {other}"), 0)],
            _ => vec![status, row("  ← for agents", 0), format!("  {other}")],
        };
        prop_assume!(f.bottom + rows.len() < usize::from(f.from.rows));
        let mut m = f.from.screen();
        below(&mut m, &f, &rows);
        prop_assert!(!known_on(HookAgent::Codex, &m), "{rows:?}\n{}", shown(&m));
    }

    /// Whatever an agent writes around its input box, the box takes a message while the caret is in
    /// it. It does not without the caret, or when a menu opened above it for a word of the message.
    #[test]
    fn an_input_with_the_caret_takes_a_message_whatever_is_around_it(
        (agent, f) in agents().prop_flat_map(|agent| (Just(agent), any_framed(agent))),
        above in prop::collection::vec("[ -~●✻⚠❯│]{0,48}", 1..3),
        under in prop::collection::vec("[ -~●✻⚠❯│]{0,48}", 1..3),
        draft in prop_oneof![Just(String::new()), "[a-z]{1,8}( [/@$]?[a-z]{1,8}){0,3} [a-z]{1,8}"],
        opens in "[a-z]{1,8} [/@$][a-z]{1,6} [a-z]{1,8}",
        entry in "  [/+]? ?[a-z]{2,8}( {3,9}[a-z]{3,9}){0,2}",
    ) {
        let cols = usize::from(f.from.cols);
        prop_assume!(f.bottom + under.len() < usize::from(f.from.rows));
        let mark = if agent == HookAgent::Claude { "❯\u{a0}" } else { "› " };
        let mut m = f.from.screen();
        for (i, row) in above.iter().enumerate() {
            draw(&mut m, f.top - 1 - i, &start(row, cols - 2));
        }
        below(&mut m, &f, &under);
        caret(&mut m, f.head, 2);
        prop_assert!(composer_empty_on(agent, &m), "{}", shown(&m));
        let typed = |m: &mut ScreenModel, text: &str| {
            draw(m, f.head, &format!("{mark}{text}"));
            caret(m, f.head, 2 + width(text));
        };
        if !draft.is_empty() {
            typed(&mut m, &draft);
            let text = composer_text_on(agent, &m);
            prop_assert_eq!(text.as_deref(), Some(draft.as_str()), "{}", shown(&m));
        }
        typed(&mut m, &opens);
        prop_assert!(composer_on(agent, &m), "{}", shown(&m));
        prop_assume!(entry.trim_end() != start(&above[0], cols - 2).trim_end());
        draw(&mut m, f.top - 1, &entry);
        prop_assert_eq!(composer_on(agent, &m), known_on(agent, &m), "{}", shown(&m));
        // The keyboard is elsewhere: a dialog or a panel has it.
        typed(&mut m, "text");
        prop_assert!(composer_on(agent, &m), "{}", shown(&m));
        m.feed(b"\x1b[?25l");
        prop_assert_eq!(composer_on(agent, &m), known_on(agent, &m), "{}", shown(&m));
    }

    /// Bug: each new row that Claude Code writes right above its input was taken for a menu: the
    /// update and the login notice, the weekly limit, the state of a goal, a failed Stop hook,
    /// Notepad as the editor, a draft put aside. Every reply waited while it was there.
    #[test]
    fn a_note_above_the_input_is_no_menu(f in any_framed(HookAgent::Claude), note in claude_note()) {
        let mut m = f.from.screen();
        let row = at_the_right(&note, usize::from(f.from.cols));
        prop_assume!(row.is_some());
        let row = row.unwrap();
        // Longer than half of the screen: see the next one.
        let half = width(&row) - width(row.trim());
        let short = claude_box_row(row.trim()) == Some(BoxRow::Short);
        prop_assume!(!short || half * 2 >= usize::from(f.from.cols));
        // Only these were seen cut, and nothing else is read so.
        let cuts = ["Your login", "✔ Update", "You've used"].iter().any(|n| note.starts_with(n));
        prop_assume!(cuts || !row.ends_with('…'));
        draw(&mut m, f.top - 2, "");
        draw(&mut m, f.top - 1, &row);
        prop_assert!(composer_empty_on(HookAgent::Claude, &m), "{row:?}\n{}", shown(&m));
        // While it works, its spinner row is there in place of the blank one.
        draw(&mut m, f.top - 2, "✢ Nucleating… (7s · ↓ 416 tokens)");
        prop_assert!(composer_empty_on(HookAgent::Claude, &m), "{row:?}\n{}", shown(&m));
    }

    /// Bug: as before, on the narrow screen of a phone, where a short note is longer than half of
    /// the row.
    #[test]
    fn a_short_note_above_a_narrow_input_is_no_menu(cols in 42usize..60, note in claude_note()) {
        let row = at_the_right(&note, cols);
        prop_assume!(row.is_some() && claude_box_row(&note) == Some(BoxRow::Short));
        let rows = [
            String::new(),
            row.unwrap(),
            "─".repeat(cols),
            "❯\u{a0}".to_string(),
            "─".repeat(cols),
            "  ? for shortcuts".to_string(),
        ];
        prop_assert!(composer(HookAgent::Claude, &rows), "{}", rows.join("\n"));
    }

    /// Bug: a notice above the input hid the menu right above it, and Enter would have picked the
    /// menu's entry.
    #[test]
    fn a_long_note_never_hides_a_menu(
        f in any_framed(HookAgent::Claude),
        note in claude_note(),
        entry in "  (/[a-z]{2,8}|\\+ [a-z]{2,8}\\.rs|❯ [a-z]{2,8})( {3,9}[a-z]{3,9}){0,2}",
    ) {
        let cols = usize::from(f.from.cols);
        let row = at_the_right(&note, cols);
        prop_assume!(row.is_some());
        let row = row.unwrap();
        // A short hint is alone on its row, and no menu was seen above one.
        prop_assume!(claude_box_row(row.trim()) == Some(BoxRow::Footed));
        // A menu is open only for a word that starts like its entries.
        let typed = || {
            let mut m = f.from.screen();
            draw(&mut m, f.head, "❯\u{a0}/a");
            caret(&mut m, f.head, 4);
            m
        };
        let mut m = typed();
        draw(&mut m, f.top - 2, &start(&entry, cols));
        draw(&mut m, f.top - 1, &row);
        prop_assert!(!composer_on(HookAgent::Claude, &m), "{}", shown(&m));
        // Nor is the note one where a menu's entry stands.
        let mut m = typed();
        draw(&mut m, f.top - 1, &format!("  {}", start(&note, cols - 8)));
        prop_assert!(!composer_on(HookAgent::Claude, &m), "{}", shown(&m));
    }

    /// Bug: with the keyboard on Claude Code's list of subagents, below the footer, a reply would
    /// have gone to the list. Only the caret tells, and without the list the input was not
    /// recognised at all.
    #[test]
    fn the_list_of_subagents_leaves_the_input_alone_only_without_the_keyboard(
        which in any::<Index>(),
        name in "[a-z]{2,8}(-[a-z]{2,8})?",
        task in "[A-Z][a-z]{2,9}( [a-z.]{2,9}){0,2}",
        time in "([1-9][0-9]?s|[1-9]m [1-5]?[0-9]s|[1-9]h [1-5]?[0-9]m)",
        tokens in "([1-9][0-9]{0,2}|[1-9][0-9]?\\.[0-9]k)",
        focus in any::<bool>(),
    ) {
        let all: Vec<_> = named(&[
            "claude-2.1.341-midturn-subagent-100x30",
            "claude-2.1.341-midturn-subagent-50x40",
            "claude-2.1.341-midturn-subagent-60x40",
        ]);
        let from = all[which.index(all.len())];
        let mut m = from.screen();
        let at = m.rows().iter().rposition(|r| r.starts_with("  ◯ ")).unwrap();
        let end = format!("  {time} · ↓ {tokens} tokens");
        let left = start(&format!("  ◯ {name}  {task}"), usize::from(from.cols) - width(&end));
        draw(&mut m, at, &format!("{left}{end}"));
        prop_assert!(composer_on(HookAgent::Claude, &m), "{}", shown(&m));
        if focus {
            m.feed(b"\x1b[?25l");
        } else {
            caret(&mut m, at, 2);
        }
        prop_assert!(!composer_on(HookAgent::Claude, &m), "{}", shown(&m));
    }

    /// Bug: a session with a name has it in the upper rule of Claude Code's input, which was then
    /// no rule.
    #[test]
    fn the_name_of_a_session_does_not_hide_the_input(
        f in any_framed(HookAgent::Claude),
        name in "[A-Za-zäöü0-9][A-Za-zäöü0-9 .:!?-]{0,28}[A-Za-z0-9]",
    ) {
        let cols = width(f.from.screen().rows()[f.bottom].trim_end());
        let end = format!(" {name} ─");
        let mut m = f.from.screen();
        draw(&mut m, f.top, &format!("{}{end}", "─".repeat(cols - width(&end))));
        prop_assert!(composer_empty_on(HookAgent::Claude, &m), "{}", shown(&m));
        // A rule of another width is not of this box.
        let mut m = f.from.screen();
        draw(&mut m, f.top, &format!("{}{end}", "─".repeat(cols - 3 - width(&end))));
        prop_assert!(!composer_on(HookAgent::Claude, &m), "{}", shown(&m));
    }

    /// Bug: Enter never followed a slash command. A space closes its menu, but the caret that
    /// Claude Code draws itself, the hint about the arguments after it, and a list without a focus
    /// above the box were not known.
    #[test]
    fn a_closed_command_is_ready_for_enter(
        f in any_framed(HookAgent::Claude),
        command in "/[a-z]{2,10}( [a-z]{2,8}){0,2}",
        hint in prop::option::of("\\[[a-z]{2,8}\\]( [a-z<>]{2,8})?"),
        drawn in any::<bool>(),
        parked in any::<bool>(),
        list in prop_oneof![
            Just(Vec::new()),
            Just(vec!["  No commands match \"/x\"".to_string()]),
            prop::collection::vec("    [a-z]{2,8} {2,6}[a-z]{2,8}", 1..4),
        ],
        closed in any::<bool>(),
    ) {
        let mut m = f.from.screen();
        let listed = !list.is_empty();
        if listed {
            draw(&mut m, f.top - list.len() - 1, "");
        }
        for (i, row) in list.iter().rev().enumerate() {
            draw(&mut m, f.top - 1 - i, row);
        }
        let col = 2 + width(&command) + usize::from(closed);
        // The command has a colour of its own, the hint another.
        draw(&mut m, f.head, &format!("❯\u{a0}\x1b[38;5;153m{command}"));
        // Claude Code gives a longer hint a row of its own.
        let room = usize::from(f.from.cols).saturating_sub(col + 3);
        if let Some(hint) = hint.as_ref().filter(|h| closed && width(h) <= room) {
            let at = format!("\x1b[{};{}H\x1b[38;5;246m{hint}", f.head + 1, col + 2);
            m.feed(at.as_bytes());
        }
        caret(&mut m, f.head, col);
        if drawn {
            m.feed(b"\x1b[?25l\x1b[7m \x1b[0m");
            // The console of Windows leaves the hidden cursor elsewhere.
            if !parked {
                m.feed(format!("\x1b[{};{}H", f.head + 1, col + 1).as_bytes());
            }
        }
        let ready = composer_on(HookAgent::Claude, &m);
        if closed {
            prop_assert!(ready, "{}", shown(&m));
            let text = composer_text_on(HookAgent::Claude, &m);
            prop_assert_eq!(text.as_deref(), Some(command.as_str()));
        } else if listed {
            // The list is about the word that is still open.
            prop_assert!(!ready, "{}", shown(&m));
        }
    }

    /// Bug: a reply that ends in the name of a file was never sent: the menu for the name could
    /// still come. A space closes it, also when that space was wrapped because the name ends its
    /// row.
    #[test]
    fn a_file_name_is_closed_by_a_space_wherever_it_ends(
        f in any_framed(HookAgent::Claude),
        before in "[b-z][a-z ]{0,30}[a-z]",
        name in "@[a-z./]{1,60}",
        fill in any::<bool>(),
        drawn in any::<bool>(),
        parked in any::<bool>(),
        closed in any::<bool>(),
    ) {
        let room = usize::from(f.from.cols) - 4;
        let most = room - 1 - width(&before);
        let mut name = start(&name, most);
        if fill {
            while width(&name) < most {
                name.push('x');
            }
        }
        let text = format!("{before} {name}");
        let full = width(&text) == room;
        // One more row for the wrapped space: the box grows upwards.
        let mut m = f.from.screen();
        let head = f.head - usize::from(full);
        if full {
            draw(&mut m, f.top - 2, "");
            draw(&mut m, f.top - 1, &"─".repeat(room + 4));
        }
        draw(&mut m, head, &format!("❯\u{a0}{text}"));
        if full {
            draw(&mut m, head + 1, "");
        }
        let (row, col) = match (full, closed) {
            (true, true) => (head + 1, 2),
            _ => (head, 2 + width(&text) + usize::from(closed)),
        };
        prop_assume!(is_rule(m.rows()[f.bottom].trim_end()));
        caret(&mut m, row, col);
        if full && closed {
            m.feed(b"\x1b[?25l");
            if parked {
                m.feed(if drawn { b"\x1b[7m \x1b[0m" } else { b"" });
                m.feed(b"\x1b[999;999H");
            }
        } else if drawn {
            m.feed(b"\x1b[?25l\x1b[7m \x1b[0m");
            if !parked {
                m.feed(format!("\x1b[{};{}H", row + 1, col + 1).as_bytes());
            }
        }
        let got = composer_text_on(HookAgent::Claude, &m);
        prop_assert_eq!(got.as_deref(), closed.then_some(text.as_str()), "{}", shown(&m));
    }

    /// Bug: Codex draws its input shaded and without rules where it knows the background, and a
    /// reply waited there for ever. A menu, a picker or the help stands right on the padding.
    #[test]
    fn the_shaded_input_of_codex_is_known_by_its_padding(
        which in any::<Index>(),
        lines in prop::collection::vec(prop_oneof![
            "[a-z]{1,9}( [a-z0-9]{1,9}){0,3}",
            Just(String::new()),
            "[1-9]\\. [a-z]{2,9}",
            Just("gpt-6 low · /tmp/a".to_string()),
        ], 0..5),
        menu in prop::option::of("  [/$]?[a-z]{2,9} {2,8}[a-z]{2,9}"),
    ) {
        let all = named(&["codex-0.175.0-shaded-idle", "codex-0.175.0-shaded-working-100x30"]);
        let from = all[which.index(all.len())];
        let mut m = from.screen();
        let rows = m.rows();
        let head = rows.iter().rposition(|r| r.starts_with('›')).unwrap();
        let mut draft = vec!["first".to_string()];
        draft.extend(lines);
        draft.push("last".into());
        if menu.is_none() && draft.len() == 2 {
            prop_assert!(composer_empty_on(HookAgent::Codex, &m), "{}", shown(&m));
        }
        // The input grows upwards.
        let last = head;
        let head = head + 1 - draft.len();
        draw(&mut m, head - 1, "");
        draw(&mut m, head - 2, menu.as_deref().unwrap_or(""));
        for (i, line) in draft.iter().enumerate() {
            let mark = if i == 0 { "› " } else { "  " };
            draw(&mut m, head + i, &format!("{mark}{line}"));
        }
        caret(&mut m, last, 6);
        let want = menu.is_none().then(|| draft.join("\n"));
        prop_assert_eq!(composer_text_on(HookAgent::Codex, &m), want, "{}", shown(&m));
    }

    /// Bug: Codex lists the arguments of two commands with the focus on the first, and Enter takes
    /// none of them. The list was taken for a menu, so `/mcp` and `/goal` were never sent.
    #[test]
    fn a_list_of_arguments_does_not_hold_a_command_back(
        which in any::<Index>(),
        older in prop::collection::vec("[ a-z]{0,20}[a-z]", 1..4),
        other in "  [a-z]{3,9}",
    ) {
        let all = named(&["codex-0.175.0-shaded-arguments-goal-", "codex-0.175.0-shaded-arguments-mcp-1"]);
        let from = all[which.index(all.len())];
        let mut m = from.screen();
        let first = m.rows().iter().position(|r| *r == "› clear" || *r == "› verbose").unwrap();
        for (i, row) in older.iter().enumerate().take(first) {
            draw(&mut m, first - 1 - i, row);
        }
        prop_assert!(composer_on(HookAgent::Codex, &m), "{}", shown(&m));
        // Another list, or another focus, is a menu.
        draw(&mut m, first + 1, &other);
        prop_assume!(!["  login", "  edit"].contains(&other.as_str()));
        prop_assert!(!composer_on(HookAgent::Codex, &m), "{}", shown(&m));
    }
}

/// What a command shows inside a dialog, indented as both agents draw it.
fn shown_text() -> impl Strategy<Value = String> {
    prop_oneof![
        6 => "[a-z$/-]{1,12}( [a-z0-9-]{1,12}){0,5}",
        1 => "─{20,60}",
        1 => "╭─{20,40}╮",
        1 => Just(String::new()),
        1 => Just("Do you want to proceed?".to_string()),
    ]
}

/// A Claude Code dialog about `body`, as many of its last rows as the screen has. Between dashed
/// lines, as it draws a command, or without them, as it draws an address to fetch.
fn claude_dialog(body: &[String], dashed: bool, height: usize) -> Vec<String> {
    let recorded = named(&["claude-2.1.337-bash-100x30"])[0].screen().rows();
    let end = recorded
        .iter()
        .rposition(|r| r.contains("Do you want "))
        .unwrap();
    let mut rows = vec!["● Working on it".to_string(), String::new()];
    rows.push("─".repeat(100));
    rows.push(" Bash command".into());
    if dashed {
        rows.push("╌".repeat(100));
    }
    let side = if dashed { " │ " } else { "   " };
    rows.extend(body.iter().map(|l| format!("{side}{l}")));
    if dashed {
        rows.push("╌".repeat(100));
    } else {
        rows.push(String::new());
    }
    rows.extend_from_slice(&recorded[end..]);
    while rows.last().is_some_and(|r| r.is_empty()) {
        rows.pop();
    }
    rows.split_off(rows.len().saturating_sub(height))
}

/// Whether `text` holds the lines in their order, or says that something is missing.
fn tells_all(text: &str, lines: &[String]) -> bool {
    let mut left = text.lines();
    let whole = lines
        .iter()
        .map(|l| clean(&l.replace(is_box, " ")))
        .filter(|l| !l.is_empty())
        .all(|want| left.any(|got| got == want));
    whole || text.lines().any(|l| l.ends_with('…'))
}

proptest! {
    /// Bug: the text of a permission question stopped at the dashed line around the command, or
    /// was cut without a word, and the command could be approved from the phone unseen.
    #[test]
    fn a_question_of_claude_is_shown_whole_or_marked_as_cut(
        body in prop::collection::vec(shown_text(), 1..45),
        long in 1usize..20,
        dashed in any::<bool>(),
        height in 12usize..60,
    ) {
        let mut body = body;
        body[0] = body[0].repeat(long);
        // Without dashed lines: see the next one.
        let height = if dashed { height } else { 60 };
        let rows = claude_dialog(&body, dashed, height);
        let found = extract(HookAgent::Claude, &rows);
        prop_assert!(found.is_some(), "{}", rows.join("\n"));
        let text = found.unwrap().text;
        prop_assert!(tells_all(&text, &body), "{}\n->\n{text}", rows.join("\n"));
        prop_assert!(width(&text) <= PROMPT_TEXT_MAX_CHARS);
    }

    /// An answer reaches only the question it was given to. Two long commands can look the same
    /// where they are shown cut, and are still two questions.
    #[test]
    fn a_question_is_told_from_one_that_differs_in_what_is_cut(
        lines in prop::collection::vec("[a-z]{60,80}", 12..20),
        at in 0usize..60,
    ) {
        let hidden = lines.len() - 2;
        let mut other = lines.clone();
        let old = other[hidden].remove(at);
        other[hidden].insert(at, if old == 'a' { 'b' } else { 'a' });
        let read = |body: &[String]| extract(HookAgent::Claude, &claude_dialog(body, true, 60)).unwrap();
        let (one, two) = (read(&lines), read(&other));
        prop_assert_eq!(&one.text, &two.text);
        prop_assert!(one.text.contains('…'));
        prop_assert_ne!(one.fingerprint, two.fingerprint);
        prop_assert_eq!(one.fingerprint, read(&lines).fingerprint);
    }

    /// Bug: as before, for a question without dashed lines (an address to fetch, or an older Claude
    /// Code) that is taller than the screen: its start is above the screen, and nothing says so.
    #[test]
    fn a_question_without_dashed_lines_is_marked_as_cut_too(
        body in prop::collection::vec("[a-z/]{1,12}", 8..45),
        height in 12usize..30,
    ) {
        let rows = claude_dialog(&body, false, height);
        let found = extract(HookAgent::Claude, &rows);
        prop_assert!(found.is_some(), "{}", rows.join("\n"));
        prop_assert!(tells_all(&found.unwrap().text, &body), "{}", rows.join("\n"));
    }

    /// Bug: a command could show a second question of Codex inside the dialog, and the text began
    /// there: what was really asked was hidden. Codex draws its own title bold.
    #[test]
    fn a_command_cannot_hide_what_codex_asks(
        body in prop::collection::vec(prop_oneof![
            3 => "[a-z$/-]{1,12}( [a-z0-9-]{1,12}){0,4}",
            2 => Just("Would you like to run the following command?".to_string()),
            1 => Just(String::new()),
            1 => Just("$ ls".to_string()),
        ], 1..14),
        bold in any::<bool>(),
        off in 0usize..12,
    ) {
        let m = named(&["codex-exec-100x30"])[0].screen();
        let (rows, styles) = (m.rows(), m.styles());
        let title = rows.iter().position(|r| r.contains("Would you like to ")).unwrap();
        let options = rows.iter().position(|r| r.contains("1. ")).unwrap();
        prop_assert!(styles[title].bold);
        let command = format!("$ {}", body[0]);
        let mut lines = vec![command];
        lines.extend(body[1..].iter().cloned());
        let mut all: Vec<(String, RowStyle)> =
            rows[..=title].iter().cloned().zip(styles.iter().copied()).collect();
        all.push((String::new(), RowStyle::default()));
        for line in &lines {
            let row = format!("  {line}").trim_end().to_string();
            // A command that is drawn bold imitates it: then there is no telling, and no text.
            let bold = bold && line.starts_with("Would");
            all.push((row, RowStyle { bold, faint: false }));
        }
        all.push((String::new(), RowStyle::default()));
        all.extend(rows[options..].iter().cloned().zip(styles[options..].iter().copied()));
        // The title may be above the screen.
        let all = all.split_off(off.min(title + 6));
        let (rows, styles): (Vec<_>, Vec<_>) = all.into_iter().unzip();
        if let Some(found) = extract_styled(HookAgent::Codex, &rows, &styles) {
            prop_assert!(tells_all(&found.text, &lines), "{}\n->\n{}", rows.join("\n"), found.text);
            prop_assert!(found.text.starts_with("Would you like to "));
            prop_assert!(off <= title);
        }
    }

    /// Bug: the question of Codex about a tool of an MCP server had no buttons, and later none
    /// when the tool takes no arguments. It has its four answers whatever the names are.
    #[test]
    fn a_tool_question_of_codex_has_its_four_answers(
        server in "[A-Z][a-z]{1,9}( [a-z]{2,8})?",
        tool in "[a-z]{2,9}(_[a-z]{2,9}){0,2}",
        args in prop::collection::vec("[a-z]{2,9}: [a-z0-9 ]{0,20}[a-z0-9]", 0..5),
        fake in prop::option::of(select(CODEX_MCP_FIELDS.to_vec())),
    ) {
        let m = named(&["codex-0.175.0-mcp-approval-100x30"])[0].screen();
        let (rows, styles) = (m.rows(), m.styles());
        let field = rows.iter().position(|r| r.contains("Field 1/1")).unwrap();
        let first = rows.iter().position(|r| r.contains("1. Allow")).unwrap();
        let mut all: Vec<(String, RowStyle)> =
            rows[..=field].iter().cloned().zip(styles.iter().copied()).collect();
        let question = format!("  Allow the {server} MCP server to run tool \"{tool}\"?");
        all.push((question.clone(), RowStyle::default()));
        let mut args = args;
        if !args.is_empty() {
            args.extend(fake.map(String::from));
            all.push((String::new(), RowStyle::default()));
            all.extend(args.iter().map(|a| (format!("  {a}"), RowStyle::default())));
            all.push((String::new(), RowStyle::default()));
        }
        all.extend(rows[first..].iter().cloned().zip(styles[first..].iter().copied()));
        let (rows, styles): (Vec<_>, Vec<_>) = all.into_iter().unzip();
        let found = extract_styled(HookAgent::Codex, &rows, &styles);
        prop_assert!(found.is_some(), "{}", rows.join("\n"));
        let found = found.unwrap();
        let labels: Vec<&str> = found.options.iter().map(|o| o.label.as_str()).collect();
        prop_assert_eq!(labels, ["Allow", "Allow for this session", "Always allow", "Cancel"]);
        let mut lines = vec![question.trim().to_string()];
        lines.extend(args);
        prop_assert!(tells_all(&found.text, &lines), "{}", found.text);
    }

    /// Bug: "No" to a permission question ends the turn of Claude Code without a report, and the
    /// session stayed on Running. The screen says so, until anything else comes after it.
    #[test]
    fn a_refusal_is_seen_until_something_follows(
        which in any::<Index>(),
        after in prop::option::of("(● [A-Z][a-z]{2,9}|✢ [A-Z][a-z]{3,9}…|❯ [a-z]{2,9})"),
        note in prop::option::of(claude_note()),
        file in "[a-z]{1,8}(/[a-z]{1,8}){0,2}\\.(rs|txt)",
        mac in any::<bool>(),
    ) {
        let all = named(&["claude-2.1.358-refused-"]);
        let from = all[which.index(all.len())];
        let mut m = from.screen();
        // Bug: this was not seen on a Mac, where Claude Code has another dot.
        for (i, row) in m.rows().iter().enumerate().filter(|(_, r)| mac && r.contains('●')) {
            draw(&mut m, i, &row.replace('●', "⏺"));
        }
        prop_assert!(claude_refused_on(&m), "{}", shown(&m));
        let rows = m.rows();
        if let Some(i) = rows.iter().rposition(|r| r.contains("⎿") && r.contains("Rejected ")) {
            let at = rows[i].find(" to ").unwrap() + 4;
            draw(&mut m, i, &format!("{}{file}", &rows[i][..at]));
        }
        let ends = m.row_ends();
        let (head, _) = composer_head(HookAgent::Claude, &rows, m.grid(&ends)).unwrap();
        let last = rows[..head - 1].iter().rposition(|r| {
            !r.is_empty() && !r.contains('…') && claude_box_row(r.trim()).is_none()
        });
        let last = last.unwrap();
        prop_assume!(last + 4 < head);
        for row in last + 1..head - 1 {
            draw(&mut m, row, "");
        }
        if let Some(note) = note.and_then(|n| at_the_right(&n, from.cols.into())) {
            draw(&mut m, head - 2, &note);
        }
        prop_assert!(claude_refused_on(&m), "{}", shown(&m));
        if let Some(after) = after {
            draw(&mut m, last + 2, &after);
            prop_assert!(!claude_refused_on(&m), "{}", shown(&m));
        }
    }

    /// Bug: nothing said that an agent asks at its start whether to trust the folder, nor that Codex
    /// asks on Windows how to set up its sandbox. It asks only while the question, its answers with
    /// one focus, and its keys end the screen.
    #[test]
    fn a_start_question_is_seen_with_any_focus_and_only_at_the_end(
        which in any::<Index>(),
        second in any::<bool>(),
        after in prop::option::of("[a-z]{2,9}( [a-z]{2,9}){0,2}"),
        twice in any::<bool>(),
        instead in any::<bool>(),
        ctrl in select(vec!["^", "⌃", "ctrl+"]),
    ) {
        let all = named(&["claude-2.1.358-trust-", "codex-0.175.0-trust-", "codex-0.175.0-windows-"]);
        let from = all[which.index(all.len())];
        let mut m = from.screen();
        // Bug: nobody heard of this question on a Mac and on Windows, where Codex names the Ctrl
        // key otherwise.
        let keys = m.rows().iter().position(|r| r.contains("^c quit"));
        if let Some(keys) = keys {
            let named = m.rows()[keys].replace('^', ctrl);
            draw(&mut m, keys, &named);
        }
        let rows = m.rows();
        prop_assert!(start_question_on(from.agent, &m).is_some(), "{}", shown(&m));
        let is_answer = |r: &String| {
            let trust = ["No, exit", "Yes, I trust this folder", "Trust and continue", "Back to Agent"];
            let sandbox = ["Set up default", "Use non-admin", " Quit"];
            trust.iter().chain(&sandbox)
                .any(|a| r.contains(a))
        };
        let answers: Vec<usize> = (0..rows.len()).filter(|i| is_answer(&rows[*i])).collect();
        prop_assert!(answers.len() >= 2, "{}", shown(&m));
        let mark = if from.agent == HookAgent::Claude { '❯' } else { '›' };
        for (k, at) in answers.iter().enumerate() {
            let label = rows[*at].trim_start_matches([' ', mark]);
            let focus = k == usize::from(second) || twice;
            let lead = if focus { mark } else { ' ' };
            draw(&mut m, *at, &format!(" {lead} {label}"));
        }
        prop_assert_eq!(start_question_on(from.agent, &m).is_some(), !twice, "{}", shown(&m));
        if let Some(after) = after {
            let last = rows.iter().rposition(|r| !r.is_empty()).unwrap();
            let at = if instead { last } else { last + 1 };
            prop_assume!(at < rows.len());
            draw(&mut m, at, &format!("  {after}"));
            prop_assert!(!start_question_on(from.agent, &m).is_some(), "{}", shown(&m));
        }
    }

    /// Bug: Claude Code's caret on the first letter of its own suggestion made that letter look
    /// typed, so the input was not empty and a message waited. The same without a caret, in a terminal
    /// that has no focus.
    #[test]
    fn a_suggestion_is_nobodys_text(
        f in any_framed(HookAgent::Claude),
        words in "[A-Za-z][a-z]{0,8}( [a-z]{1,8}){1,3}",
        typed in 0usize..4,
        // The terminal's, or its own. Without focus it has none.
        drawn in prop::option::of(any::<bool>()),
    ) {
        let mut m = f.from.screen();
        let words = start(&words, usize::from(f.from.cols) - 6);
        let words = words.trim_end();
        let typed = typed.min(width(words) - 1);
        let (own, rest) = words.split_at(typed);
        draw(&mut m, f.head, &format!("❯\u{a0}{own}\x1b[2m{rest}"));
        caret(&mut m, f.head, 2 + typed);
        if drawn.is_none() {
            m.feed(b"\x1b[?25l");
        }
        if drawn == Some(true) {
            let first = start(rest, 1);
            m.feed(format!("\x1b[?25l\x1b[7m{first}\x1b[0m").as_bytes());
            m.feed(format!("\x1b[{};{}H", f.head + 1, 3 + typed).as_bytes());
        }
        prop_assert_eq!(composer_empty_on(HookAgent::Claude, &m), typed == 0, "{}", shown(&m));
    }
}
