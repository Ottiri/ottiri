//! Board and Inbox: the sessions of every Host, grouped by what the Hosts report.
use crate::{
    access,
    sessions::ago,
    workspace::{InboxRow, Item, Need, clock, kind, state_line},
};
use ottiri_protocol::{
    msg::{AgentStatus, Speaker, TerminalInfo},
    notice::{Notice, NoticeKind},
    notice_text,
};
use slint::Model;

/// Where a session belongs. The order is that of the Inbox sections.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lane {
    Attention,
    Ready,
    Running,
    Other,
}

impl Lane {
    const ALL: [(Self, &str); 4] = [
        (Self::Attention, "NEEDS ATTENTION"),
        (Self::Ready, "READY"),
        (Self::Running, "IN PROGRESS"),
        (Self::Other, "OTHER SESSIONS"),
    ];
}

pub struct Entry {
    pub lane: Lane,
    /// When its status last changed, or when it was started.
    pub since: u64,
    pub item: Item,
}

/// What its agent said that it needs, each until the person answers or says "Done".
fn needed(info: &TerminalInfo) -> impl DoubleEndedIterator<Item = &Notice> {
    let all = info.notices.iter();
    all.filter(|it| it.kind == NoticeKind::Needed)
}

/// The same for the Inbox, the oldest first: a new one moves no button.
pub fn needs(info: &TerminalInfo) -> Vec<Need> {
    let need = |it: &Notice| Need {
        id: it.id.to_string().into(),
        text: match notice_text::line(it, true, clock) {
            Some(text) => crate::label(&text).into(),
            None => "It needs you".into(),
        },
    };
    needed(info).map(need).collect()
}

/// It ended or failed before what the person asked for was over, and nobody looked at it yet.
pub fn stopped(info: &TerminalInfo) -> bool {
    let stopped = |it: &Notice| it.kind == NoticeKind::Stopped && !it.seen;
    info.notices.iter().any(stopped)
}

/// On one line: what the agent wrote for the person that still counts.
pub fn words(info: &TerminalInfo, online: bool) -> Option<String> {
    if !online {
        return None;
    }
    // The newest first: the line can be cut.
    let said = needed(info).rev();
    let said: Vec<_> = said
        .filter_map(|it| notice_text::line(it, true, clock))
        .collect();
    let waits = info.waits_for.as_ref().and_then(|it| it.text.as_deref());
    let said = match said.is_empty() {
        true => waits?.to_owned(),
        false => said.join(" · "),
    };
    let words = crate::label(&said);
    (!words.is_empty()).then_some(words)
}

/// On one line: what the agent of a session that is ready said about it, while the Host tells it.
fn result(info: &TerminalInfo) -> Option<String> {
    let mut all = info.notices.iter().rev();
    let notice = all.find(|it| it.kind == NoticeKind::Finished)?;
    let words = crate::label(&notice_text::line(notice, true, clock)?);
    (!words.is_empty()).then_some(words)
}

/// What the person is told about it, in full, unless the state or the prompt says all of it.
fn told(info: &TerminalInfo, title: &str) -> (String, String) {
    let says = |it: &&Notice| match it.kind {
        // These have their own places.
        NoticeKind::Question | NoticeKind::Access | NoticeKind::Needed => false,
        NoticeKind::Finished => it.text.is_some() || it.why.is_some(),
        _ => true,
    };
    if let Some(notice) = info.notices.iter().rev().find(says) {
        let words = notice_text::words(notice, (title, info.spec.direct_agent()), true, clock);
        let below: Vec<_> = words.below.iter().map(|it| crate::label(it)).collect();
        return (crate::label(&words.title), below.join("\n"));
    }
    let waits = info.waits_for.as_ref().and_then(|it| it.text.as_deref());
    (String::new(), waits.map(crate::label).unwrap_or_default())
}

pub fn lane(info: &TerminalInfo, online: bool) -> Lane {
    let asks = |it: &Notice| it.kind.needs_user();
    match info.agent_status {
        // Nobody can answer an agent on a computer that is off. Its Host says that it is offline.
        _ if !online => Lane::Other,
        _ if stopped(info) => Lane::Attention,
        _ if info.exit_code.is_some() => Lane::Other,
        _ if info.notices.iter().any(asks) => Lane::Attention,
        _ if info.permission_prompt.is_some() => Lane::Attention,
        Some(AgentStatus::NeedsYou) => Lane::Attention,
        _ if access::waiting(info).is_some() => Lane::Attention,
        Some(AgentStatus::Working) => Lane::Running,
        Some(AgentStatus::Finished) if info.waits_for.is_some() => Lane::Running,
        Some(AgentStatus::Finished) => Lane::Ready,
        Some(AgentStatus::Ended) | None => Lane::Other,
    }
}

pub fn entry(
    host: &str,
    (host_name, project): (&str, &str),
    info: &TerminalInfo,
    title: String,
    (online, unseen, agent_words): (bool, bool, bool),
    request: Option<(String, String)>,
    now: u64,
) -> Entry {
    let since = info.status_at_ms.unwrap_or(info.created_at_ms);
    let (state, tone) = state_line(info, online, unseen);
    let agent = info.spec.direct_agent().map(|_| kind(info));
    let said = info.last_line.as_ref();
    let prompt = info.permission_prompt.as_ref().filter(|_| online);
    let text = |text: &str| -> String {
        let shown = |c: &char| *c == '\n' || crate::printable(*c);
        text.chars().filter(shown).collect()
    };
    // On one line: what is asked about. The question itself is nearly always the same.
    let subject = prompt.map(|prompt| {
        let lines: Vec<_> = prompt.text.lines().collect();
        let (question, about) = lines.split_last().unwrap_or((&"", &[]));
        let short = if about.is_empty() {
            (*question).into()
        } else {
            about.join(" · ")
        };
        crate::label(&short)
    });
    let lane = lane(info, online);
    let ready = agent_words && lane == Lane::Ready;
    let words = words(info, online).or_else(|| result(info).filter(|_| ready));
    let (told, told_below) = match online {
        true => told(info, &title),
        false => Default::default(),
    };
    Entry {
        lane,
        since,
        item: Item {
            host: host.into(),
            id: info.terminal.to_string().into(),
            title: title.into(),
            project: project.into(),
            path: crate::label(&info.spec.cwd).into(),
            host_name: host_name.into(),
            agent: agent.unwrap_or_default().into(),
            state: state.into(),
            tone,
            age: ago(since, now).into(),
            said: said.map(|line| text(&line.text)).unwrap_or_default().into(),
            said_by: match said.map(|line| line.from) {
                Some(Speaker::User) => "You",
                Some(Speaker::Agent) => agent.unwrap_or("Agent"),
                None => "",
            }
            .into(),
            prompt: prompt
                .map(|prompt| text(&prompt.text))
                .unwrap_or_default()
                .into(),
            prompt_line: subject.unwrap_or_default().into(),
            prompt_id: prompt
                .map(|prompt| prompt.id.to_string())
                .unwrap_or_default()
                .into(),
            options: Default::default(),
            cut: prompt.is_some_and(|prompt| cut(&prompt.text)),
            online,
            request_reason: request
                .as_ref()
                .map(|it| it.1.as_str())
                .unwrap_or_default()
                .into(),
            request: request.map(|it| it.0).unwrap_or_default().into(),
            told: told.into(),
            told_below: told_below.into(),
            words: words.unwrap_or_default().into(),
            needed: online && needed(info).next().is_some(),
            needs: Default::default(),
        },
    }
}

/// Whether the Host marked text as missing. Text that looks so by itself counts too: then the
/// terminal shows the whole.
fn cut(prompt: &str) -> bool {
    prompt.lines().any(|line| line.trim_end().ends_with('…'))
}

/// The session to read in the Inbox. It never changes by itself to another one, because its
/// buttons answer a prompt: only `opened` (the Inbox, or another filter) chooses.
pub fn choose(
    entries: &[Entry],
    filter: i32,
    current: Option<(String, String)>,
    opened: bool,
) -> Option<(String, String)> {
    let key = |item: &Item| (item.host.to_string(), item.id.to_string());
    let current = current.filter(|current| entries.iter().any(|e| key(&e.item) == *current));
    if !opened {
        return current;
    }
    let rows = inbox(entries, filter, None);
    let mut listed = rows.iter().filter(|row| row.heading.is_empty());
    // The most urgent section comes first.
    let first = listed.clone().next().map(|row| key(&row.item));
    let urgent = |wanted: &(String, String)| {
        let mut waiting = entries.iter().filter(|e| e.lane == Lane::Attention);
        waiting.any(|e| key(&e.item) == *wanted)
    };
    let keep = current.filter(|current| {
        listed.any(|row| key(&row.item) == *current)
            && (urgent(current) || !first.as_ref().is_some_and(urgent))
    });
    keep.or(first)
}

/// The items of one lane, latest change first.
pub fn in_lane(entries: &[Entry], lane: Lane) -> Vec<Item> {
    let mut found: Vec<_> = entries.iter().filter(|entry| entry.lane == lane).collect();
    found.sort_by_key(|entry| (std::cmp::Reverse(entry.since), entry.item.id.clone()));
    found.into_iter().map(|entry| entry.item.clone()).collect()
}

/// The Inbox list for a filter: all, or one lane. `reading` is shown as selected.
pub fn inbox(entries: &[Entry], filter: i32, reading: Option<(&str, &str)>) -> Vec<InboxRow> {
    let wanted = match filter {
        1 => Some(Lane::Attention),
        2 => Some(Lane::Ready),
        3 => Some(Lane::Running),
        _ => None,
    };
    let mut rows = Vec::new();
    for (lane, heading) in Lane::ALL {
        let items = in_lane(entries, lane);
        if items.is_empty() || wanted.is_some_and(|wanted| wanted != lane) {
            continue;
        }
        rows.push(InboxRow {
            heading: heading.into(),
            ..Default::default()
        });
        rows.extend(items.into_iter().map(|item| InboxRow {
            heading: Default::default(),
            selected: reading == Some((item.host.as_str(), item.id.as_str())),
            item,
        }));
    }
    rows
}

pub fn counts(entries: &[Entry]) -> [i32; 4] {
    let of = |lane| entries.iter().filter(|entry| entry.lane == lane).count() as i32;
    [
        entries.len() as i32,
        of(Lane::Attention),
        of(Lane::Ready),
        of(Lane::Running),
    ]
}

/// Whether two items show the same. Their lists are separate models.
pub fn same(a: &Item, b: &Item) -> bool {
    a.options.iter().eq(b.options.iter())
        && a.needs.iter().eq(b.needs.iter())
        && Item {
            options: b.options.clone(),
            needs: b.needs.clone(),
            ..a.clone()
        } == *b
}

#[cfg(test)]
#[path = "overview_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn info(id: u8, extra: serde_json::Value) -> TerminalInfo {
        let mut info = json!({
            "terminal": uuid::Uuid::from_u128(id.into()), "meta": {}, "createdAtMs": 1000,
            "pid": 1, "exitCode": null,
            "spec": {"agent": "claude", "cwd": "/home/me/river", "shellMode": "claude"},
        });
        for (key, value) in extra.as_object().unwrap() {
            info[key] = value.clone();
        }
        serde_json::from_value(info).unwrap()
    }

    fn entries(list: &[(TerminalInfo, bool)]) -> Vec<Entry> {
        list.iter()
            .map(|(info, online)| {
                entry(
                    "h",
                    ("Tulip", "river"),
                    info,
                    "T".into(),
                    (*online, true, true),
                    None,
                    121_000,
                )
            })
            .collect()
    }

    #[test]
    fn sessions_are_grouped_by_what_the_host_reports() {
        let shell = json!({"spec": {"cwd": "/", "shellMode": "raw"}});
        for (extra, online, expected) in [
            (json!({"agentStatus": "needs-you"}), true, Lane::Attention),
            (json!({"agentStatus": "working"}), true, Lane::Running),
            (json!({"agentStatus": "finished"}), true, Lane::Ready),
            (json!({"agentStatus": "ended"}), true, Lane::Other),
            (json!({}), true, Lane::Other),
            (json!({"agentStatus": "working"}), false, Lane::Other),
            (
                json!({"agentStatus": "needs-you", "exitCode": 0}),
                true,
                Lane::Other,
            ),
            (json!({"exitCode": 0}), false, Lane::Other),
            (shell.clone(), true, Lane::Other),
            (shell, false, Lane::Other),
        ] {
            assert_eq!(lane(&info(1, extra.clone()), online), expected, "{extra}");
        }
    }

    /// What needs the person stays marked until it is dealt with, also when it was seen; what is over
    /// only until then; and a session that waits for others is not ready.
    #[test]
    fn notices_decide_where_a_session_is_and_what_its_row_says() {
        let notice = |kind: &str, seen: bool, text: Option<&str>| {
            let id = uuid::Uuid::from_u128(9);
            json!({"id": id, "kind": kind, "at": 1, "seen": seen, "text": text})
        };
        let waits = json!({"name": "Tester", "more": 1, "text": "All green."});
        let row = |state: &str, notices, waits: Option<&serde_json::Value>| {
            let info = info(
                1,
                json!({"agentStatus": state, "notices": [notices], "waitsFor": waits}),
            );
            let entry = entries(&[(info, true)]).remove(0);
            (
                entry.lane,
                entry.item.state.to_string(),
                entry.item.words.to_string(),
            )
        };
        for seen in [false, true] {
            let needed = row("working", notice("needed", seen, Some("Accept it.")), None);
            let wanted = (Lane::Attention, "Needs you".into(), "Accept it.".into());
            assert_eq!(needed, wanted);
            let stopped = row("finished", notice("stopped", seen, None), None);
            let lane = if seen { Lane::Ready } else { Lane::Attention };
            assert_eq!(stopped.0, lane);
            let waiting = row("finished", notice("no-news", seen, None), Some(&waits));
            let state = "Waits for Tester and 1 more";
            assert_eq!(waiting, (Lane::Running, state.into(), "All green.".into()));
            // Words from before the last result, and what is missing in it.
            let mut lost = notice("finished", seen, Some("It works."));
            lost["why"] = "closed".into();
            lost["who"] = json!({"name": "Tester"});
            lost["textAt"] = 1.into();
            let lost = row("finished", lost, None).2;
            let qualified = lost.starts_with("Work finished, but Tester was closed before. ");
            assert!(qualified && lost.ends_with(": It works."), "{lost}");
            let over = row(
                "finished",
                notice("finished", seen, Some("It works.")),
                None,
            );
            assert_eq!((over.0, over.2.as_str()), (Lane::Ready, "It works."));
        }
    }

    /// Each has its own "Done".
    #[test]
    fn all_that_an_agent_needs_is_shown() {
        let need = |id: u128, text: &str| json!({"id": uuid::Uuid::from_u128(id), "kind": "needed", "at": id, "text": text});
        let list = json!({"notices": [need(1, "Accept the licence."), need(2, "Plug it in.")]});
        let info = info(1, list);
        let shown = needs(&info).into_iter();
        let shown: Vec<_> = shown.map(|it| (it.id, it.text.to_string())).collect();
        let id = |id| uuid::Uuid::from_u128(id).to_string().into();
        let all = [
            (id(1), "Accept the licence.".to_owned()),
            (id(2), "Plug it in.".to_owned()),
        ];
        assert_eq!(shown, all);
        let line = words(&info, true);
        assert_eq!(line.as_deref(), Some("Plug it in. · Accept the licence."));
    }

    #[test]
    fn the_inbox_lists_latest_first_and_only_what_is_reported() {
        let list = entries(&[
            (
                info(1, json!({"agentStatus": "finished", "statusAtMs": 1000})),
                true,
            ),
            (
                info(
                    2,
                    json!({"agentStatus": "finished", "statusAtMs": 61_000,
                           "lastLine": {"from": "agent", "text": "Done\u{1b}."}}),
                ),
                true,
            ),
            (
                info(
                    3,
                    json!({"agentStatus": "needs-you",
                           "permissionPrompt": {"id": 7, "text": "Bash command\ntouch \u{202e}a\nRun it?", "options": [{"label": "Yes"}]}}),
                ),
                true,
            ),
        ]);
        assert_eq!(counts(&list), [3, 1, 2, 0]);
        let id = uuid::Uuid::from_u128(2).to_string();
        let rows = inbox(&list, 0, Some(("h", &id)));
        let headings: Vec<_> = rows.iter().map(|row| row.heading.as_str()).collect();
        assert_eq!(headings, ["NEEDS ATTENTION", "", "READY", "", ""]);
        assert_eq!(rows[1].item.prompt, "Bash command\ntouch a\nRun it?");
        assert_eq!(rows[1].item.prompt_line, "Bash command · touch a");
        assert_eq!(rows[1].item.prompt_id, "7");
        let latest = &rows[3];
        assert!(latest.selected && !rows[4].selected);
        assert_eq!(latest.item.age, "1 min ago");
        assert_eq!(
            (latest.item.said_by.as_str(), latest.item.said.as_str()),
            ("Claude", "Done.")
        );
        assert_eq!(inbox(&list, 1, None).len(), 2);
        assert!(inbox(&list, 3, None).is_empty());
    }

    #[test]
    fn the_inbox_never_moves_to_another_session_by_itself() {
        let id = |n: u128| ("h".to_owned(), uuid::Uuid::from_u128(n).to_string());
        let asks = json!({"agentStatus": "needs-you"});
        let works = json!({"agentStatus": "working"});
        let one = entries(&[
            (info(1, works.clone()), true),
            (info(2, asks.clone()), true),
        ]);
        // Answered: session 1 left the Attention filter and is still the one shown.
        assert_eq!(choose(&one, 1, Some(id(1)), false), Some(id(1)));
        assert_eq!(choose(&one, 1, None, false), None);
        // It ended.
        let other = entries(&[(info(2, asks.clone()), true)]);
        assert_eq!(choose(&other, 0, Some(id(1)), false), None);
        // Opening the Inbox shows what waits, unless that is what is shown already.
        assert_eq!(choose(&one, 0, Some(id(1)), true), Some(id(2)));
        let both = entries(&[(info(1, asks.clone()), true), (info(2, asks), true)]);
        assert_eq!(choose(&both, 0, Some(id(2)), true), Some(id(2)));
        let quiet = entries(&[(info(1, works.clone()), true), (info(2, works), true)]);
        assert_eq!(choose(&quiet, 0, Some(id(2)), true), Some(id(2)));
        // Another filter shows one of its own.
        assert_eq!(choose(&one, 3, Some(id(2)), true), Some(id(1)));
        assert_eq!(choose(&one, 2, Some(id(2)), true), None);
    }

    #[test]
    fn an_unreachable_prompt_is_not_offered() {
        let asks = json!({"agentStatus": "needs-you", "permissionPrompt": {"id": 7, "text": "Run?", "options": []}});
        let offline = &entries(&[(info(1, asks), false)])[0].item;
        assert_eq!(
            (offline.prompt.as_str(), offline.state.as_str()),
            ("", "Offline")
        );
    }
}
