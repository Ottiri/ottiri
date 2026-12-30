//! What can be started or resumed on a Host: its projects and their past agent sessions.
use crate::hosts::Hosts;
use ottiri_hostlink::{HostError, HostErrorCode};
use ottiri_protocol::{launch::LaunchSpec, startup_params::Refusal};
use ottiri_terminal::place;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

/// The agents whose status the Host can report, by the name the Host knows them.
pub const AGENTS: [&str; 3] = ["claude", "codex", "pi"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// A raw shell. Empty means the Host's own choice.
    Shell(String),
    /// An agent, on a past session or a new one. The Host starts a past session with the
    /// options it had.
    Agent(&'static str, Option<Past>, Options),
}

/// How a new agent session starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Run commands and edit files without asking.
    pub skip_permissions: bool,
    /// As typed: `--model opus --effort high`.
    pub parameters: String,
}

/// Whether an agent can skip its permission prompts at all.
pub fn can_skip(agent: &str) -> bool {
    matches!(agent, "claude" | "codex")
}

/// Startup Parameters as the Host keeps them: one entry for each option, with its value. The
/// Host checks them and splits them into arguments; no shell is involved.
pub fn parameters(line: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let (mut begin, mut quote, mut word) = (0, None, true);
    let mut chars = line.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let starts = word && quote.is_none();
        word = false;
        match (c, quote) {
            ('\\', None | Some('"')) => drop(chars.next()),
            ('"' | '\'', None) => quote = Some(c),
            (c, Some(open)) if c == open => quote = None,
            (c, None) if c.is_whitespace() => word = true,
            // A single dash is a value.
            ('-', None) if starts && chars.peek().is_some_and(|(_, c)| !c.is_whitespace()) => {
                entries.push(line[begin..at].trim());
                begin = at;
            }
            _ => {}
        }
    }
    entries.push(line[begin..].trim());
    entries.retain(|entry| !entry.is_empty());
    entries.into_iter().map(Into::into).collect()
}

/// The Host's error in words a person can use.
pub fn reason(error: &str) -> String {
    match Refusal::parse(error) {
        Some(refusal) => format!(
            "the startup parameter “{}” {}",
            refusal.entry, refusal.reason
        ),
        None => error.into(),
    }
}

/// Whether nobody knows if the Host did what it was asked: no answer came.
pub fn unanswered(error: &HostError) -> bool {
    matches!(
        error.code,
        HostErrorCode::Indeterminate | HostErrorCode::Timeout
    )
}

/// Why something was not done, or that `host` gave no answer and what may be then. `refused`
/// begins the first, `doubt` is a sentence for the second; the technical reason is in the log.
pub fn not_done(error: &HostError, host: &str, refused: &str, doubt: &str) -> String {
    if unanswered(error) {
        eprintln!("ottiri: no answer from {host}: {error}");
        format!("No answer from {host}. {doubt}")
    } else {
        format!("{refused}: {}", reason(&error.message))
    }
}

/// One session in a Host's history.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Past {
    pub id: String,
    pub agent: String,
    #[serde(default)]
    pub title: String,
    /// When its last message was written, in ISO 8601.
    #[serde(default)]
    pub timestamp: String,
}

/// A session in the history of a whole Host.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Recent {
    #[serde(flatten)]
    pub past: Past,
    pub project_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Project {
    pub path: String,
    #[serde(default)]
    pub last_active: String,
}

impl Start {
    /// The launch, and the title the Host shows until the agent names its session.
    pub fn launch(&self, project: &str) -> (LaunchSpec, String) {
        let cwd = project.to_owned();
        match self {
            Self::Shell(command) => (
                LaunchSpec {
                    cwd,
                    shell_mode: Some("raw".into()),
                    shell_command: (!command.is_empty()).then(|| command.clone()),
                    ..Default::default()
                },
                match place::split(command).1 {
                    "" => "Shell".into(),
                    name => name.strip_suffix(".exe").unwrap_or(name).into(),
                },
            ),
            // A past session keeps its own options. The Host has them, unless it had none: then
            // it takes what comes from here, so nothing may.
            Self::Agent(agent, past, options) => (
                LaunchSpec {
                    agent: Some((*agent).into()),
                    // Claude and Pi start on an id chosen here. Codex names its own later.
                    session_id: match past {
                        Some(past) => Some(past.id.clone()),
                        None if *agent == "codex" => None,
                        None => Some(Uuid::new_v4().to_string()),
                    },
                    cwd,
                    shell_mode: Some("claude".into()),
                    skip_permissions: (past.is_none()
                        && options.skip_permissions
                        && can_skip(agent))
                    .then_some(true),
                    startup_parameters: Some(parameters(&options.parameters))
                        .filter(|entries| past.is_none() && !entries.is_empty()),
                    ..Default::default()
                },
                past.as_ref()
                    .map(|past| crate::label(&past.title))
                    .filter(|title| !title.is_empty())
                    .unwrap_or_else(|| "New chat".into()),
            ),
        }
    }
}

/// The folder name of a project in Claude Code's storage.
fn encoded(project: &str) -> String {
    let keep = |c: char| if c.is_ascii_alphanumeric() { c } else { '-' };
    project.chars().map(keep).collect()
}

fn read<T: for<'de> Deserialize<'de>>(value: serde_json::Value) -> Vec<T> {
    let serde_json::Value::Array(items) = value else {
        return Vec::new();
    };
    // One entry this window cannot read must not hide the others.
    items
        .into_iter()
        .filter_map(|item| serde_json::from_value(item).ok())
        .collect()
}

impl Hosts {
    /// The past sessions of one project, newest first. `done` runs once, on another thread.
    pub fn past(
        &self,
        host: &str,
        project: &str,
        done: impl FnOnce(Result<Vec<Past>, HostError>) + Send + 'static,
    ) {
        let params = json!({"encodedName": encoded(project), "projectPath": project});
        match self.host(host) {
            Err(error) => done(Err(error)),
            Ok(host) => host.call(
                "get_sessions".into(),
                params,
                Box::new(move |reply| {
                    done(reply.map(|value| {
                        let mut past: Vec<Past> = read(value);
                        past.retain(|past| AGENTS.contains(&past.agent.as_str()));
                        past.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
                        past
                    }))
                }),
            ),
        }
    }

    /// The latest sessions of every project on a Host. `done` runs once, on another thread.
    pub fn recent(
        &self,
        host: &str,
        done: impl FnOnce(Result<Vec<Recent>, HostError>) + Send + 'static,
    ) {
        match self.host(host) {
            Err(error) => done(Err(error)),
            Ok(host) => host.call(
                "get_all_recent_sessions".into(),
                json!({ "limit": 1000 }),
                Box::new(move |reply| {
                    done(reply.map(|value| {
                        let mut recent: Vec<Recent> = read(value);
                        recent.retain(|it| {
                            AGENTS.contains(&it.past.agent.as_str())
                                && place::is_whole(&it.project_path)
                        });
                        recent
                    }))
                }),
            ),
        }
    }

    /// The projects a Host's agents have worked in. `found` runs once per agent, on another
    /// thread; an agent whose history cannot be listed is left out.
    pub fn projects(&self, host: &str, found: impl Fn(Vec<Project>) + Send + Sync + 'static) {
        let Ok(host) = self.host(host) else {
            return;
        };
        let found = Arc::new(found);
        for agent in AGENTS {
            let found = found.clone();
            host.call(
                format!("list_{agent}_projects"),
                json!({}),
                Box::new(move |reply| {
                    if let Ok(value) = reply {
                        found(read(value));
                    }
                }),
            );
        }
    }
}

/// Unix milliseconds of an ISO 8601 time in UTC, to the second.
pub fn millis(iso: &str) -> Option<u64> {
    let number = |range: std::ops::Range<usize>| iso.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let seconds = number(11..13)? * 3600 + number(14..16)? * 60 + number(17..19)?;
    // Days since 1970, counting years from March so that a leap day comes last.
    let year = if month > 2 { year } else { year - 1 };
    let month = (month + 9) % 12;
    let days = year * 365 + year.div_euclid(4) - year.div_euclid(100)
        + year.div_euclid(400)
        + (month * 153 + 2) / 5
        + day
        - 719_469;
    u64::try_from((days * 86_400 + seconds) * 1000).ok()
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64)
}

/// How long ago, in words. A Host's clock can be ahead of this one.
pub fn ago(then: u64, now: u64) -> String {
    let minutes = now.saturating_sub(then) / 60_000;
    match minutes {
        0 => "now".into(),
        1..60 => format!("{minutes} min ago"),
        60..1440 => format!("{} hr ago", minutes / 60),
        1440..2880 => "1 day ago".into(),
        _ => format!("{} days ago", minutes / 1440),
    }
}

#[cfg(test)]
#[path = "sessions_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_read_and_worded() {
        assert_eq!(millis("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(millis("2000-02-29T12:00:00.123Z"), Some(951_825_600_000));
        assert_eq!(millis("2026-12-24T01:02:03+00:00"), Some(1_798_074_123_000));
        for bad in [
            "",
            "yesterday",
            "2026-12-24",
            "1960-01-01T00:00:00Z",
            "２０２６-12-24T00:00:00",
        ] {
            assert_eq!(millis(bad), None, "{bad}");
        }
        let minute = 60_000;
        for (minutes, words) in [
            (0, "now"),
            (59, "59 min ago"),
            (60, "1 hr ago"),
            (1440, "1 day ago"),
            (4400, "3 days ago"),
        ] {
            assert_eq!(ago(0, minutes * minute), words);
        }
        assert_eq!(ago(9 * minute, 0), "now");
    }

    #[test]
    fn launches_resume_exactly_the_chosen_session() {
        let past = Past {
            id: "s-1".into(),
            agent: "codex".into(),
            title: "Fix\nit".into(),
            timestamp: String::new(),
        };
        // What the dialog held for a new session must not reach an old one.
        let chosen = Options {
            skip_permissions: true,
            parameters: "--model opus".into(),
        };
        let (spec, title) = Start::Agent("codex", Some(past), chosen).launch("/p");
        assert_eq!(
            (spec.skip_permissions, &spec.startup_parameters),
            (None, &None)
        );
        assert_eq!(spec.agent_session(), Some(("codex", "s-1")));
        assert!(spec.is_direct_agent());
        assert_eq!((spec.cwd.as_str(), title.as_str()), ("/p", "Fix it"));
        let new = |agent| Start::Agent(agent, None, Options::default()).launch("/p").0;
        assert_eq!(new("codex").session_id, None);
        for agent in ["claude", "pi"] {
            assert_ne!(
                new(agent).session_id.unwrap(),
                new(agent).session_id.unwrap()
            );
        }
        let (spec, title) = Start::Shell("/bin/sh".into()).launch("/p");
        assert_eq!((spec.direct_agent(), title.as_str()), (None, "sh"));
    }

    #[test]
    fn options_reach_the_launch_only_when_they_are_set() {
        let launch = |agent, skip_permissions, line: &str| {
            let options = Options {
                skip_permissions,
                parameters: line.into(),
            };
            let spec = Start::Agent(agent, None, options).launch("/p").0;
            (spec.skip_permissions, spec.startup_parameters)
        };
        assert_eq!(launch("claude", false, " "), (None, None));
        assert_eq!(launch("codex", true, "").0, Some(true));
        assert_eq!(launch("pi", true, "").0, None, "Pi has no prompts to skip");
        let entries = launch("claude", false, "--model opus").1;
        assert_eq!(entries, Some(vec!["--model opus".into()]));
    }

    #[test]
    fn a_line_is_split_before_each_option() {
        for (line, entries) in [
            ("", vec![]),
            ("  --model  opus   -c x=1 ", vec!["--model  opus", "-c x=1"]),
            ("--say 'a --b' --c", vec!["--say 'a --b'", "--c"]),
            (r#"--say "a \" --b" -c"#, vec![r#"--say "a \" --b""#, "-c"]),
            (
                r"--dir a\ --b --file - --é",
                vec![r"--dir a\ --b", "--file -", "--é"],
            ),
            ("opus --model", vec!["opus", "--model"]),
            ("--a-b=c-d -", vec!["--a-b=c-d -"]),
            ("--open 'quote --x", vec!["--open 'quote --x"]),
        ] {
            assert_eq!(parameters(line), entries, "{line}");
            assert_eq!(parameters(&parameters(line).join(" ")), entries, "{line}");
        }
    }

    #[test]
    fn unreadable_entries_do_not_hide_the_others() {
        let list = json!([{"id": 3}, {"id": "a", "agent": "pi", "extra": 1}]);
        assert_eq!(read::<Past>(list).len(), 1);
        assert!(read::<Past>(json!(null)).is_empty());
    }
}
