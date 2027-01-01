//! What an update interrupts: a Host starts again with it, and with the Host its agents. Someone
//! has to know that before it starts.
use super::*;

/// More sessions than this are only counted.
const NAMED: usize = 5;

/// A session in the middle of its work.
#[derive(Clone, Debug, PartialEq)]
pub struct Interrupted {
    pub id: Uuid,
    title: String,
    host: String,
    /// It needs the person to go on.
    waits: bool,
    /// What it waits for in the background.
    background: Option<String>,
    /// Its agent can go on with the conversation.
    stays: bool,
}

/// The question, as the dialog shows it.
#[derive(Debug, Default, PartialEq)]
pub struct Question {
    pub text: String,
    /// The title and what is said about it.
    pub rows: Vec<(String, String)>,
    pub more: usize,
}

/// The sessions on `targets` that an update would interrupt.
pub fn interrupted(
    hosts: &[HostSnapshot],
    targets: &[String],
    name: impl Fn(&str) -> String,
    title: impl Fn(&str, &TerminalInfo) -> String,
) -> Vec<Interrupted> {
    let mut found = Vec::new();
    for host in hosts {
        let id = &host.status.host;
        if !targets.contains(id) || !host.status.usable() {
            continue;
        }
        for info in host.terminals.iter().flatten() {
            let waits = info.permission_prompt.is_some()
                || info.agent_status == Some(AgentStatus::NeedsYou);
            let works = info.agent_status == Some(AgentStatus::Working);
            if info.exit_code.is_some() || !(waits || works) {
                continue;
            }
            let background = info.background.as_ref().filter(|it| it.works && !waits);
            found.push(Interrupted {
                id: info.terminal,
                title: title(id, info),
                host: label(&name(id)),
                waits,
                background: background.map(|it| label(&it.label)),
                stays: info.spec.agent_session().is_some(),
            });
        }
    }
    found
}

pub fn question(sessions: &[Interrupted]) -> Question {
    if sessions.is_empty() {
        return Question {
            text: "No session is working any more. The update interrupts nothing.".into(),
            ..Default::default()
        };
    }
    let waiting = sessions.iter().filter(|it| it.waits).count();
    let working = sessions.len() - waiting;
    let one = sessions.len() == 1;
    let count = |n: usize| match n {
        1 => "1 session".to_owned(),
        n => format!("{n} sessions"),
    };
    let does = |n: usize, one: &'static str, more: &'static str| if n == 1 { one } else { more };
    let works = format!("{} {} working", count(working), does(working, "is", "are"));
    let waits = does(waiting, "waits for you", "wait for you");
    let what = match (working, waiting) {
        (_, 0) => works,
        (0, _) => format!("{} {waits}", count(waiting)),
        _ => format!("{works}, and {waiting} {waits}"),
    };
    let stays = match (sessions.iter().all(|it| it.stays), one) {
        (true, true) => "Its conversation stays.",
        (true, false) => "Their conversations stay.",
        (false, true) => "It has no conversation to continue yet, so it is lost.",
        (false, false) => "Their conversations stay, except where it says otherwise.",
    };
    let it = if one { "it" } else { "them" };
    let rows = sessions.iter().take(NAMED).map(|it| {
        let state = match (&it.background, it.waits) {
            (_, true) => "waiting for you".to_owned(),
            (Some(what), _) => format!("working, {what}"),
            _ => "working".to_owned(),
        };
        let lost = if it.stays || one {
            ""
        } else {
            " · nothing to continue yet"
        };
        (it.title.clone(), format!("{} · {state}{lost}", it.host))
    });
    Question {
        text: format!("{what}. The update interrupts {it}. {stays}"),
        rows: rows.collect(),
        more: sessions.len().saturating_sub(NAMED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(title: &str, waits: bool, stays: bool) -> Interrupted {
        Interrupted {
            id: Uuid::nil(),
            title: title.into(),
            host: "forge".into(),
            waits,
            background: None,
            stays,
        }
    }

    #[test]
    fn the_question_counts_and_names_what_is_interrupted() {
        let text = |list: &[Interrupted]| question(list).text;
        assert_eq!(
            text(&[session("a", false, true)]),
            "1 session is working. The update interrupts it. Its conversation stays."
        );
        assert_eq!(
            text(&[session("a", true, true)]),
            "1 session waits for you. The update interrupts it. Its conversation stays."
        );
        let both = [
            session("Fix login", false, true),
            session("b", false, true),
            session("c", true, true),
        ];
        assert_eq!(
            text(&both),
            "2 sessions are working, and 1 waits for you. The update interrupts them. \
             Their conversations stay."
        );
        let rows = question(&both).rows;
        assert_eq!(rows[0], ("Fix login".into(), "forge · working".into()));
        assert_eq!(rows[2].1, "forge · waiting for you");
        assert_eq!(
            text(&[]),
            "No session is working any more. The update interrupts nothing."
        );
    }

    #[test]
    fn a_session_without_a_conversation_is_not_promised_one() {
        let lost = session("a", false, false);
        assert!(
            question(std::slice::from_ref(&lost))
                .text
                .ends_with("so it is lost.")
        );
        let asked = question(&[lost, session("b", false, true)]);
        assert!(asked.text.ends_with("except where it says otherwise."));
        assert!(asked.rows[0].1.ends_with("nothing to continue yet"));
        assert_eq!(asked.rows[1].1, "forge · working");
    }

    #[test]
    fn many_sessions_are_counted() {
        let many: Vec<_> = (0..8)
            .map(|n| session(&n.to_string(), false, true))
            .collect();
        let asked = question(&many);
        assert_eq!((asked.rows.len(), asked.more), (NAMED, 3));
    }
}
