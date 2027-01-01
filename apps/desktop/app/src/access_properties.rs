//! Properties of agent access that fixed bugs left behind.

use super::*;
use ottiri_hostlink::{HostStatus, StatusKind};
use proptest::prelude::*;
use serde_json::{Value, json};

const THERE: &str = "r_there";

/// Two public keys from RFC 8032, as the Ring writes them.
fn ring_key(host: &str) -> &'static str {
    match host {
        LOCAL_HOST_ID => "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo",
        _ => "PUAXw-hDiVqStwqnTRt-vJyYLM8uxJaMwM1V8Sr0Zgw",
    }
}

/// Session 1 on this computer and what it holds and asks for. Session 2 is the other end, here
/// or on another Host.
#[derive(Clone, Debug, PartialEq)]
struct Now {
    /// The Link to session 2, and whether it may answer prompts.
    link: Option<bool>,
    /// How often another Host changed that Link.
    rev: u64,
    /// Whether session 1 asks for the Link, also to answer prompts.
    request: Option<bool>,
    control: bool,
}

fn now() -> impl Strategy<Value = Now> {
    let maybe = || prop::option::of(any::<bool>());
    (maybe(), 0u64..3, maybe(), any::<bool>()).prop_map(|(link, rev, request, control)| Now {
        link,
        rev,
        request,
        control,
    })
}

fn me() -> Key {
    (LOCAL_HOST_ID.into(), Uuid::from_u128(1))
}

fn other(across: bool) -> Key {
    let host = if across { THERE } else { LOCAL_HOST_ID };
    (host.into(), Uuid::from_u128(2))
}

fn request() -> Uuid {
    Uuid::from_u128(9)
}

fn end(across: bool, host: &str, n: u128) -> Value {
    match across {
        true => json!({"host": ring_key(host), "terminal": Uuid::from_u128(n)}),
        false => json!({"terminal": Uuid::from_u128(n)}),
    }
}

fn hosts(now: &Now, across: bool, names: [&str; 2]) -> Vec<HostSnapshot> {
    let by = json!({"kind": "desktop"});
    let to = end(across, THERE, 2);
    let from = end(across, LOCAL_HOST_ID, 1);
    let mut mine = json!({"control": now.control});
    let mut theirs = json!({});
    if let Some(answers) = now.link {
        mine["links"] = json!([{"target": to, "answerPrompts": answers, "by": by}]);
        theirs["inbound"] =
            json!([{"holder": from, "answerPrompts": answers, "by": by, "rev": now.rev}]);
    } else if across && now.rev > 0 {
        theirs["removed"] = json!([{"holder": from, "rev": now.rev}]);
    }
    if let Some(answers) = now.request {
        let right = json!({"kind": "link", "target": to, "answerPrompts": answers});
        mine["requests"] = json!([{"id": request(), "reason": "help", "right": right}]);
    }
    let session = |n: u128, name: &str, rights: Value| -> TerminalInfo {
        serde_json::from_value(json!({
            "terminal": Uuid::from_u128(n), "createdAtMs": 1, "pid": 1, "exitCode": null,
            "meta": {"customTitle": name}, "rights": rights,
            "spec": {"agent": "claude", "cwd": "/work", "shellMode": "claude"},
        }))
        .unwrap()
    };
    let host = |id: &str, sessions: Vec<TerminalInfo>| {
        let mut status = HostStatus::initial(id, "1", 0);
        status.status = StatusKind::Connected;
        let all = [
            cap::AGENT_CONTROL,
            cap::AGENT_PEER,
            cap::TERM_RIGHTS_READ,
            cap::TERM_CONTROL_DEBT,
        ];
        status.daemon_capabilities = all.map(str::to_owned).into();
        HostSnapshot {
            status,
            terminals: Some(sessions),
        }
    };
    let (one, two) = (session(1, names[0], mine), session(2, names[1], theirs));
    match across {
        true => vec![host(LOCAL_HOST_ID, vec![one]), host(THERE, vec![two])],
        false => vec![host(LOCAL_HOST_ID, vec![one, two])],
    }
}

fn with<T>(hosts: &[HostSnapshot], run: impl FnOnce(&World) -> T) -> T {
    let row = |id: &str, name: &str| AvailableHost {
        id: id.into(),
        aliases: vec![id.into()],
        name: name.into(),
        color: None,
        daemon_key: serde_json::from_value(ring_key(id).into()).unwrap(),
        routes: Vec::new(),
        active_route: ottiri_hostlink::ring::hosts::RouteKind::Relay,
        reachability: ottiri_hostlink::ring::hosts::Reachability::Online,
    };
    run(&World {
        hosts,
        known: &[row(LOCAL_HOST_ID, "This computer"), row(THERE, "Tulip")],
        titles: &HashMap::new(),
        work: &Default::default(),
        apart: &Default::default(),
    })
}

fn wishes(across: bool) -> impl Strategy<Value = Wish> {
    prop_oneof![
        Just(Wish::Control { request: None }),
        Just(Wish::Link {
            target: other(across),
            request: None
        }),
        Just(Wish::Link {
            target: other(across),
            request: Some(request())
        }),
        Just(Wish::Answers {
            holder: me(),
            target: other(across)
        }),
    ]
}

proptest! {
    /// Bug: somebody else changed a Link or answered the request while the question was open, and
    /// OK then gave something that the person had not read.
    #[test]
    fn only_what_was_read_is_given(
        (across, wish) in any::<bool>().prop_flat_map(|across| (Just(across), wishes(across))),
        before in now(),
        other in now(),
        changed in any::<bool>(),
        answers in any::<bool>(),
    ) {
        let after = if changed { other } else { before.clone() };
        let ask = |now: &Now| with(&hosts(now, across, ["a", "b"]), |world| question(world, &me(), wish.clone()));
        let Ok(read) = ask(&before) else {
            return Ok(());
        };
        let sent = with(&hosts(&after, across, ["a", "b"]), |world| confirm(world, &me(), &read, answers));
        // What the question was about.
        let offers = |now: &Now| now.request == Some(true) && now.link != Some(true);
        let same = match &wish {
            Wish::Control { .. } => before.control == after.control,
            Wish::Link { request, .. } => {
                let asked = request.is_none() || after.request.is_some() && offers(&before) == offers(&after);
                before.link == after.link && (!across || before.rev == after.rev) && asked
            }
            Wish::Answers { .. } => before.link == after.link && (!across || before.rev == after.rev),
        };
        prop_assert_eq!(sent.is_ok(), same, "{:?}", sent);
        // Answers to prompts are given only where the question said so.
        let gives = match sent {
            Ok(Change::Across(_, LinkChange::Add { answer_prompts, rev, .. })) => {
                prop_assert_eq!(rev, Some(after.rev));
                answer_prompts
            }
            Ok(Change::Across(_, LinkChange::SetAnswer { rev, .. })) => {
                prop_assert_eq!(rev, Some(after.rev));
                return Ok(());
            }
            Ok(Change::Here(_, RightsChange::Grant { answer_prompts, .. } | RightsChange::LinkAdd { answer_prompts, .. })) => answer_prompts,
            _ => return Ok(()),
        };
        prop_assert_eq!(gives, answers && matches!(wish, Wish::Link { request: Some(_), .. }) && offers(&before));
    }

    /// Bug: a removal did not say which state of the Link it was for, so it also took away a
    /// Link that somebody had given again since. Without a list of that Host nothing is guessed.
    #[test]
    fn a_removal_names_the_link_that_was_shown(now in now(), answers in any::<bool>(), listed in any::<bool>()) {
        let now = Now { link: Some(answers), ..now };
        let mut hosts = hosts(&now, true, ["a", "b"]);
        if !listed {
            hosts[1].terminals = None;
        }
        with(&hosts, |world| {
            let rows = rows(world, &me(), None, &CrossView::default());
            let row = rows.iter().find(|row| row.id.starts_with("to ")).unwrap();
            let sent = press(world, &me(), &row.id, 2);
            let rev = listed.then_some(now.rev);
            let gone = Change::Across(ends(&me(), &other(true)), LinkChange::Remove { rev });
            prop_assert_eq!(sent, Ok(Press::Send(gone)));
            Ok(())
        })?;
    }

    /// Bug: an agent asked to answer the prompts of a session that it had a Link to, and that
    /// session could not be chosen.
    #[test]
    fn a_request_can_go_to_a_session_that_has_a_link(now in now(), across in any::<bool>(), asks in any::<bool>()) {
        with(&hosts(&now, across, ["a", "b"]), |world| {
            let rows = candidates(world, &me(), asks);
            prop_assert_eq!(rows.len(), 1);
            prop_assert_eq!(picked(&rows[0].id), Some(other(across)));
            prop_assert_eq!(rows[0].first == "Choose", asks || now.link.is_none());
            Ok(())
        })?;
    }

    /// Bug: a question did not say on which Host the sessions are, and gave only one of the two
    /// names. A name cannot end its own quotation either.
    #[test]
    fn a_question_names_both_ends(now in now(), across in any::<bool>(), names in ["[a-z]{1,5}[“”\"]?[a-z]{1,5}", "[a-z]{1,5}[“”\"]?[a-z]{1,5}"], answers in any::<bool>()) {
        let (holder, target) = (me(), other(across));
        let wish = match answers {
            true => Wish::Answers { holder, target },
            false => Wish::Link { target, request: None },
        };
        let hosts = hosts(&now, across, [&names[0], &names[1]]);
        let Ok(read) = with(&hosts, |world| question(world, &me(), wish)) else {
            return Ok(());
        };
        let quoted: Vec<_> = read.body.split('“').skip(1).map(|it| it.split('”').next().unwrap()).collect();
        let plain = names.each_ref().map(|name| name.replace(['“', '”', '"'], "'"));
        prop_assert_eq!(quoted, plain.each_ref());
        let place = if across { "on Tulip" } else { "on this computer" };
        prop_assert!(read.body.contains("on this computer"));
        prop_assert!(read.body.rsplit('“').next().unwrap().contains(place), "{}", read.body);
    }
}
