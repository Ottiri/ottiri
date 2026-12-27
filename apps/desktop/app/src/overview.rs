//! Board and Inbox: the sessions of every Host, grouped by what the Hosts report.
use crate::{
    access,
    sessions::ago,
    workspace::{InboxRow, Item, folder, kind, state_line},
};
use ottiri_protocol::msg::{AgentStatus, Speaker, TerminalInfo};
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

pub fn lane(info: &TerminalInfo, online: bool) -> Lane {
    match info.agent_status {
        // Nobody can answer an agent on a computer that is off. Its Host says that it is offline.
        _ if !online || info.exit_code.is_some() => Lane::Other,
        _ if info.permission_prompt.is_some() => Lane::Attention,
        Some(AgentStatus::NeedsYou) => Lane::Attention,
        _ if access::waiting(info).is_some() => Lane::Attention,
        Some(AgentStatus::Working) => Lane::Running,
        Some(AgentStatus::Finished) => Lane::Ready,
        Some(AgentStatus::Ended) | None => Lane::Other,
    }
}

pub fn entry(
    host: &str,
    host_name: &str,
    info: &TerminalInfo,
    title: String,
    (online, unseen): (bool, bool),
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
    Entry {
        lane: lane(info, online),
        since,
        item: Item {
            host: host.into(),
            id: info.terminal.to_string().into(),
            title: title.into(),
            project: crate::label(folder(&info.spec.cwd)).into(),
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

/// Whether two items show the same. Their option lists are separate models.
pub fn same(a: &Item, b: &Item) -> bool {
    let options = |item: &Item| item.options.iter().collect::<Vec<_>>();
    options(a) == options(b)
        && Item {
            options: b.options.clone(),
            ..a.clone()
        } == *b
}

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
                    "Tower",
                    info,
                    "T".into(),
                    (*online, true),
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
    fn a_prompt_with_missing_text_is_marked() {
        for (text, missing) in [("a\nOK?", false), ("…\na\nOK?", true), ("a…\nOK?", true)] {
            let asks = json!({"agentStatus": "needs-you", "permissionPrompt": {"id": 7, "text": text, "options": []}});
            assert_eq!(entries(&[(info(1, asks), true)])[0].item.cut, missing);
        }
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
