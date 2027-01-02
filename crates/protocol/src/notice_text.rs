//! What a [`Notice`] says to the user: one text for the Desktop and the phone (the table in
//! `NOTICES.md`, section 1).

use crate::notice::{Notice, NoticeKind, NoticeSession, NoticeWhy, WaitsFor};

/// The words of a notification. Names and what an agent says are as the Host sent them: who shows
/// them removes what must not be shown.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Words {
    pub title: String,
    /// The lines below it. Often none.
    pub below: Vec<String>,
}

/// The words for `notice` of the session `name` of `agent` (as in `LaunchSpec.agent`). Without `own` the agent's own words are left out
/// (the switch "Messages from agents"): the user still hears that something is needed or over.
/// `clock` writes a time (Unix ms) as the user reads it, such as "14:30".
pub fn words(
    notice: &Notice,
    (name, agent): (&str, Option<&str>),
    own: bool,
    clock: impl Fn(u64) -> String,
) -> Words {
    let said = notice.text.as_deref().filter(|it| own && !it.is_empty());
    let mut below = Vec::new();
    let title = match notice.kind {
        // Pi itself never asks: this is a dialog of an extension, and may want more than a choice.
        NoticeKind::Question if agent == Some("pi") => {
            let waits = "Pi is waiting for your input".to_owned();
            if name == "Pi" {
                waits
            } else {
                below.push(waits);
                name.to_owned()
            }
        }
        NoticeKind::Question => format!("{name} needs your input"),
        NoticeKind::Access => format!("{name} asks for access"),
        NoticeKind::Needed => format!("{name} needs you"),
        NoticeKind::Finished => {
            let gap = notice.why.map(|why| gap(why, notice));
            match (gap, said, notice.text_at) {
                (Some(gap), ..) => format!("{name}: work finished, but {gap}"),
                (None, Some(_), None) => name.to_owned(),
                _ => format!("{name}: work finished"),
            }
        }
        NoticeKind::Stopped => format!("{name} stopped"),
        NoticeKind::NoNews if notice.why == Some(NoticeWhy::Offline) => {
            format!("{name}: no news from {}", others(&notice.who, notice.more))
        }
        NoticeKind::NoNews => format!("{name}: no news for 30 minutes"),
        NoticeKind::StillGoing => format!("{name}: still going after 2 hours"),
    };
    match notice.kind {
        NoticeKind::Question | NoticeKind::Access => {
            let of = notice.belongs_to.as_ref();
            below.extend(of.map(|it| format!("for {}", called(it))));
        }
        NoticeKind::Stopped => below.extend(reason(notice.why).map(str::to_owned)),
        NoticeKind::NoNews | NoticeKind::StillGoing
            if notice.why != Some(NoticeWhy::Offline) && notice.who.is_some() =>
        {
            below.push(format!("Waiting for {}", others(&notice.who, notice.more)));
        }
        _ => {}
    }
    below.extend(said.map(|said| match (notice.kind, notice.text_at) {
        (_, Some(at)) => format!("{}: {said}", clock(at)),
        // It is no result: the work goes on.
        (NoticeKind::NoNews | NoticeKind::StillGoing, None) => format!("It said: {said}"),
        _ => said.to_owned(),
    }));
    Words { title, below }
}

/// What a list says of it on one line, beside the name of its session: what the end leaves open, and
/// the agent's words, older ones with their time. `None`: no more than that it is over or needs them.
pub fn line(notice: &Notice, own: bool, clock: impl Fn(u64) -> String) -> Option<String> {
    let gap = match notice.kind {
        NoticeKind::Finished => notice.why.map(|why| gap(why, notice)),
        NoticeKind::Needed => None,
        _ => return None,
    };
    let gap = gap.map(|gap| format!("Work finished, but {gap}"));
    let said = words(notice, ("", None), own, clock).below.pop();
    let parts: Vec<String> = gap.into_iter().chain(said).collect();
    (!parts.is_empty()).then(|| parts.join(". "))
}

/// "Waits for Programmer and 1 more".
pub fn waits_for(waits: &WaitsFor) -> String {
    let who = Some(waits.who.clone());
    format!("Waits for {}", others(&who, waits.more))
}

fn called(session: &NoticeSession) -> &str {
    let name = session.name.as_deref().filter(|it| !it.trim().is_empty());
    name.unwrap_or("another agent")
}

fn others(who: &Option<NoticeSession>, more: u32) -> String {
    let first = who.as_ref().map_or("another agent", called);
    match more {
        0 => first.to_owned(),
        more => format!("{first} and {more} more"),
    }
}

/// What an end leaves open.
fn gap(why: NoticeWhy, notice: &Notice) -> String {
    let was = if notice.more == 0 { "was" } else { "were" };
    let what = match why {
        NoticeWhy::Closed => format!("{was} closed before"),
        NoticeWhy::Failed => "reported an error".to_owned(),
        NoticeWhy::Restarted => format!("{was} restarted"),
        NoticeWhy::Unchecked | NoticeWhy::Offline | NoticeWhy::Silent => {
            "could not be checked".to_owned()
        }
    };
    format!("{} {what}", others(&notice.who, notice.more))
}

fn reason(why: Option<NoticeWhy>) -> Option<&'static str> {
    Some(match why? {
        NoticeWhy::Closed => "The agent ended",
        NoticeWhy::Failed => "The agent reported an error",
        NoticeWhy::Restarted => "Ottiri was restarted there",
        NoticeWhy::Unchecked | NoticeWhy::Offline | NoticeWhy::Silent => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    /// The table of `NOTICES.md`: with the agent's words, and without them.
    #[test]
    fn each_notice_says_what_the_table_says() {
        let who = json!({"name": "Tester"});
        let ready = "The import is ready to try.";
        let cases: [(Value, &str, &str); 14] = [
            (json!({"kind": "question", "for": {"name": "Import"}}), "X needs your input|for Import", "="),
            (json!({"kind": "question", "for": {}}), "X needs your input|for another agent", "="),
            (json!({"kind": "access"}), "X asks for access", "="),
            (json!({"kind": "needed", "text": ready}), "X needs you|The import is ready to try.", "X needs you"),
            (json!({"kind": "finished", "text": ready}), "X|The import is ready to try.", "X: work finished"),
            (json!({"kind": "finished"}), "X: work finished", "="),
            (json!({"kind": "finished", "text": ready, "textAt": 7}), "X: work finished|7h: The import is ready to try.", "X: work finished"),
            (json!({"kind": "finished", "why": "closed", "who": who}), "X: work finished, but Tester was closed before", "="),
            (json!({"kind": "finished", "why": "restarted", "who": who, "more": 1}), "X: work finished, but Tester and 1 more were restarted", "="),
            (json!({"kind": "finished", "why": "unchecked", "text": ready}), "X: work finished, but another agent could not be checked|The import is ready to try.", "X: work finished, but another agent could not be checked"),
            (json!({"kind": "stopped", "why": "failed"}), "X stopped|The agent reported an error", "="),
            (json!({"kind": "no-news", "who": who, "text": ready}), "X: no news for 30 minutes|Waiting for Tester|It said: The import is ready to try.", "X: no news for 30 minutes|Waiting for Tester"),
            (json!({"kind": "no-news", "who": who, "why": "offline"}), "X: no news from Tester", "="),
            (json!({"kind": "still-going"}), "X: still going after 2 hours", "="),
        ];
        for (mut notice, own, without) in cases {
            notice["id"] = json!("00000000-0000-0000-0000-000000000001");
            notice["at"] = json!(1);
            let read: Notice = serde_json::from_value(notice.clone()).unwrap();
            let said = |with| {
                let words = words(&read, ("X", Some("claude")), with, |at| format!("{at}h"));
                [vec![words.title], words.below].concat().join("|")
            };
            assert_eq!(said(true), own, "{notice}");
            let without = if without == "=" { own } else { without };
            assert_eq!(said(false), without, "{notice}");
        }
    }

    /// A question in Pi says so, below the name of a session that has one.
    #[test]
    fn a_question_of_pi_says_that_pi_waits() {
        let mut notice = Notice::new(NoticeKind::Question, 1);
        let said = |notice: &Notice, name| {
            let words = words(notice, (name, Some("pi")), false, |_| String::new());
            [vec![words.title], words.below].concat().join("|")
        };
        assert_eq!(said(&notice, "Pi"), "Pi is waiting for your input");
        notice.belongs_to = Some(NoticeSession::default());
        assert_eq!(
            said(&notice, "Import"),
            "Import|Pi is waiting for your input|for another agent"
        );
    }
}
