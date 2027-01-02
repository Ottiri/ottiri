//! What the user asked for, followed through the letters that agents send each other (ADR-0021),
//! against an in-process server. The rules themselves have their own test in `ottiri_core::letters`.

mod common;
#[path = "common/world.rs"]
mod world;

use ottiri_core::agent_status::AgentStatus;
use ottiri_host::server::Config;
use ottiri_protocol::agent_control::{AgentCommand, AgentOp, RequestedRight, RightsChange, NOTE};
use ottiri_protocol::msg::{ClientMsg, TurnFacts};
use ottiri_protocol::notice::{Notice, NoticeKind, NoticeWhy, NotifyKind};
use serde_json::json;
use std::fs;
use std::time::Duration;
use uuid::Uuid;
use world::*;

/// A letter is in the file when its sender hears that it is on its way, before anybody types it. What
/// the user was told is there again after a restart, under the same id and as seen as it was; that of a
/// session that was closed is not.
#[test]
fn letters_and_notices_outlive_the_host() {
    let tweak = |c: &mut Config| c.test_notices = true;
    let mut w = World::new(2, tweak);
    w.user_says(0, "Import the data.");
    let read = w.begins(0);
    let letter = w.sends(0, 1, "Please test it.");
    let item = &w.file(0)["book"]["items"][letter.to_string()];
    assert_eq!(item["state"], "reserved", "{item}");
    w.ends(0, read);

    let (kept, closed) = (Uuid::new_v4(), Uuid::new_v4());
    for (n, id) in [kept, closed].into_iter().enumerate() {
        let list = json!([{"id": id, "kind": "needed", "at": 1, "text": "Look."}]);
        let put = json!({"terminal": w.agents[n].id, "notices": list});
        w.desk(0).call("test_notices", put).unwrap();
    }
    let seen = ClientMsg::NoticeSeen {
        terminal: w.agents[0].id,
        notice: kept,
        done: false,
    };
    w.desk(0).request(&seen).unwrap();
    let close = ClientMsg::TermClose {
        terminal: w.agents[1].id,
    };
    w.desk(0).request(&close).unwrap();
    until("the closed one is forgotten", || {
        let all = &w.file(0)["notices"];
        (all.as_object()?.len() == 1).then_some(())
    });

    // A newer Ottiri wrote a notice that this one does not know.
    w.hosts[0].stops();
    let path = w.hosts[0].h.paths().state.with_file_name("letters.json");
    let mut file = w.file(0);
    let list = file["notices"][w.agents[0].id.to_string()].as_array_mut();
    list.unwrap()
        .push(json!({"id": closed, "kind": "other", "at": 1}));
    fs::write(&path, file.to_string()).unwrap();
    w.restarts(0, tweak);
    let first = w.agents[0].id;
    let list = w.listed(0);
    let one = list.iter().find(|it| it.terminal == first).unwrap();
    let all: Vec<_> = one.notices.iter().map(|it| (it.id, it.seen)).collect();
    assert_eq!(all, [(kept, true)]);
    w.desk(0).request(&seen).unwrap();
    assert!(!w.file(0).to_string().contains(&closed.to_string()));

    // One that cannot be read is not written over.
    w.hosts[0].stops();
    fs::write(&path, "{").unwrap();
    w.restarts(0, tweak);
    let all = fs::read_dir(path.parent().unwrap()).unwrap();
    let bad = all.filter_map(|it| Some(it.ok()?.path()));
    let mut bad = bad.filter(|it| it.to_string_lossy().contains("letters.json.bad-"));
    assert_eq!(fs::read(bad.next().unwrap()).unwrap(), b"{");
}

/// Who sent a message that waited and came back hears it once, with the reason, and what the user asked
/// for goes on with that. One that found it out is not told.
#[test]
fn the_sender_hears_what_came_back() {
    let tweak = |_: &mut Config| ();
    let mut w = World::new(2, tweak);
    w.renamed(1, "Tester");
    w.user_says(0, "Import the data.");
    let read = w.begins(0);
    let letter = w.sends(0, 1, "Please test it.");
    w.ends(0, read);
    w.starts_again(1);
    let read = w.begins(0);
    let (text, other) = (&read[0], w.agents[1].id);
    assert_eq!(read.len(), 1);
    assert!(text.starts_with(NOTE), "{text}");
    for part in [
        letter.to_string(),
        format!("\"Tester\" ({other})"),
        "Nothing was typed there: its input box did not become free".into(),
    ] {
        assert!(text.contains(&part), "{text}");
    }
    assert_eq!(w.kinds(0), [], "the user's request goes on");

    // It waits for the next one itself.
    let letter = w.sends(0, 1, "Please test it now.");
    let wait = AgentOp::Wait {
        target: w.target(0, 1),
        reply: Some(letter),
        after: None,
        run: None,
        timeout_s: Some(20),
    };
    let wait = std::thread::spawn(w.asking(0, wait));
    w.starts_again(1);
    assert_eq!(wait.join().unwrap().unwrap()["outcome"], "returned");
    w.hears_nothing(0, "it knows that");
    w.ends(0, read);
    let told = w.finished(0);
    assert_eq!((told.worked, told.why), (0, None));

    // The Host ends before it can tell.
    w.user_says(0, "Once more.");
    let read = w.begins(0);
    let letter = w.sends(0, 1, "Please test it again.");
    w.ends(0, read);
    w.restarts(0, tweak);
    let read = w.begins(0);
    assert!(read[0].contains(&letter.to_string()), "{read:?}");
    assert!(read[0].contains("Ottiri was started again"), "{read:?}");
    w.ends(0, read);
    w.hears_nothing(0, "it was told");
}

/// What the user types is theirs, also below a message that they have pasted. A command that another
/// agent gives is not: nobody hears of what comes of it.
#[test]
fn who_began_the_work() {
    let mut w = World::new(2, |_| {});
    let letter = w.sends(0, 1, "Please test it.");
    let read = w.looks(1, &[]);
    assert_eq!(read[0].0, letter);
    w.looks(1, &[letter]);
    let text = read[0].1.clone();
    for (message, asked) in [
        (text.clone(), false),
        (format!("{text} What is that?"), true),
    ] {
        let turn = TurnFacts {
            message: Some(message.clone()),
            ..Default::default()
        };
        w.hook(1, AgentStatus::Working, turn);
        w.ends(1, vec![message]);
        match asked {
            true => _ = w.finished(1),
            false => w.silence("an agent asked"),
        }
    }
    let had = w.told(1).0;
    let may = ClientMsg::TermRights {
        terminal: w.agents[0].id,
        change: RightsChange::Control { on: true },
    };
    w.desk(0).request(&may).unwrap();
    let command = AgentOp::Command {
        target: w.target(0, 1),
        command: AgentCommand::NewSession,
        keep: None,
    };
    let gives = std::thread::spawn(w.asking(0, command));
    let given = until("it is given the command", || {
        assert!(!gives.is_finished(), "refused");
        w.takes(1)
    });
    w.looks(1, &[given]);
    gives.join().unwrap().unwrap();
    w.hook(1, AgentStatus::Working, TurnFacts::default());
    w.ends(1, vec![]);
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(w.told(1).0, had);
}

/// The user asks one session, that one asks a second, which asks a third; the answers go back the same
/// way. The user hears it once, when all is over, and a restart in the middle changes nothing of that.
#[test]
fn the_user_hears_once_when_all_is_over() {
    let mut w = World::new(3, |_| {});
    // Its automatic title can be words of the conversation: nobody else hears them.
    w.updates(1, json!({ "title": "A secret" }));
    w.user_says(0, "Import the data.");
    let read = w.begins(0);
    w.sends(0, 1, "Please test it.");
    w.ends(0, read);
    for (meta, name) in [
        (json!({}), "Pi"),
        (json!({ "role": "programmer" }), "Programmer"),
        (json!({ "customTitle": "Tester" }), "Tester"),
    ] {
        w.updates(1, meta);
        until(name, || {
            (w.told(0).1?.who.name.as_deref() == Some(name)).then_some(())
        });
    }
    assert!(w.told(0).2, "an older device hears nothing yet");

    let read = w.begins(1);
    w.sends(1, 2, "Which file?");
    w.ends(1, read);
    w.silence("the third has not read its letter");
    let read = w.begins(2);
    w.sends(2, 1, "The first.");
    w.ends(2, read);
    let read = w.begins(1);
    w.sends(1, 0, "All is well.");
    w.ends(1, read);
    w.silence("the first has not read the answer");

    // Only an idle Host is restarted here: what a restart cuts off is the next test's.
    let read = w.begins(0);
    w.ends(0, read);
    let told = w.finished(0);
    assert_eq!((told.worked, told.why), (2, None));
    w.restarts(0, |_| {});
    assert_eq!(w.told(0).0, [told]);
}

/// A question is the user's at once, says for whose work it is, and goes with the answer. A session
/// that is closed in the middle is named at the end. What a restart cuts off has stopped.
#[test]
fn what_only_the_user_can_do_and_what_went_wrong() {
    let mut w = World::new(3, |_| {});
    w.renamed(0, "Import");
    w.renamed(1, "Tester");
    w.user_says(0, "Import the data.");
    let first = w.begins(0);
    w.sends(0, 1, "Please test it.");
    w.begins(1);
    // Pi asks for a right as every agent does.
    let request = AgentOp::Request {
        right: RequestedRight::Control,
        reason: None,
    };
    let asked = w.op(1, request).unwrap();
    let told = until("the user is asked", || w.told(1).0.pop());
    assert_eq!(told.kind, NoticeKind::Access);
    assert_eq!(json!(told.id), asked["request"]);
    let decline = RightsChange::Decline { request: told.id };
    let terminal = w.agents[1].id;
    let change = ClientMsg::TermRights {
        terminal,
        change: decline,
    };
    w.desk(0).request(&change).unwrap();
    until("it is answered", || w.kinds(1).is_empty().then_some(()));

    w.desk(0)
        .request(&ClientMsg::TermClose { terminal })
        .unwrap();
    until("it is closed", || {
        let list = w.listed(0);
        list.iter().all(|it| it.terminal != terminal).then_some(())
    });
    w.ends(0, first);
    w.agents.remove(1);
    let told = w.finished(0);
    assert_eq!(told.why, Some(NoticeWhy::Closed));
    assert_eq!(told.who.unwrap().name.as_deref(), Some("Tester"));

    w.user_says(0, "Once more.");
    w.begins(0);
    until("asking again ends that", || {
        w.kinds(0).is_empty().then_some(())
    });
    w.restarts(0, |_| {});
    let told = until("it has stopped", || w.told(0).0.pop());
    assert_eq!(told.kind, NoticeKind::Stopped);
    assert_eq!(told.why, Some(NoticeWhy::Restarted));
}

/// A message that the agent was given and that the end of its turn does not name is not read yet, be
/// it a letter or the user's own: nothing of it is over before a later end names it.
#[test]
fn what_no_end_has_named_is_open() {
    let mut w = World::new(2, |_| {});
    w.user_says(0, "Import the data.");
    let first = w.begins(0);
    w.user_says(0, "And the pictures.");
    let second = w.looks(0, &[]);
    w.looks(0, &[second[0].0]);
    w.ends(0, first);
    // The first request is over and told; the second is not.
    let told = w.finished(0);
    let second = vec![second[0].1.clone()];
    let turn = TurnFacts {
        message: Some(second[0].clone()),
        ..Default::default()
    };
    w.hook(0, AgentStatus::Working, turn);
    let letter = w.sends(0, 1, "Please test them.");
    w.ends(0, second);
    w.looks(1, &[]);
    w.looks(1, &[letter]);
    w.hook(1, AgentStatus::Working, TurnFacts::default());
    w.ends(1, vec![]);
    std::thread::sleep(Duration::from_secs(6));
    let now = w.told(0).0;
    assert_eq!(now, std::slice::from_ref(&told), "the letter was not named");
    w.hook(1, AgentStatus::Working, TurnFacts::default());
    w.ends(1, vec![]);
    until("the second request is over too", || {
        (w.told(0).0[0].id != told.id).then_some(())
    });
    w.finished(0);
}

/// What an agent needs the user for is told at once and stays until they answer or say that it is done.
/// Until then its turn has no end of its own, and the answer is no new request.
#[test]
fn what_an_agent_needs_stays_until_the_user_dealt_with_it() {
    let mut w = World::new(1, |_| {});
    for answers in [true, false] {
        w.user_says(0, "Build the app.");
        let read = w.begins(0);
        let text = "Please accept\nthe licence.\u{202e}";
        let told = w.notifies(0, NotifyKind::Needed, text).unwrap();
        assert_eq!(told, "user");
        let needed = until("the user is told", || w.told(0).0.pop());
        assert_eq!(needed.kind, NoticeKind::Needed);
        assert_eq!(needed.text.as_deref(), Some("Please accept the licence."));
        w.ends(0, read);
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(w.told(0).0, std::slice::from_ref(&needed));
        // Another thing hides nothing, and each goes with its own "Done". The answer takes both.
        w.notifies(0, NotifyKind::Needed, "And the phone.").unwrap();
        let both = until("both are told", || {
            Some(w.told(0).0).filter(|all| all.len() == 2)
        });
        assert_eq!(both[0], needed);
        let done = |notice: &Notice| ClientMsg::NoticeSeen {
            terminal: w.agents[0].id,
            notice: notice.id,
            done: true,
        };
        let (first, last) = (done(&needed), done(&both[1]));
        if !answers {
            w.desk(0).request(&first).unwrap();
            std::thread::sleep(Duration::from_secs(3));
            assert_eq!(w.told(0).0, both[1..]);
        }
        if answers {
            w.user_says(0, "Accepted.");
            let read = w.begins(0);
            until("the answer ends it", || w.kinds(0).is_empty().then_some(()));
            w.ends(0, read);
        } else {
            w.desk(0).request(&last).unwrap();
        }
        let told = w.finished(0);
        assert_eq!(told.text, None);
    }
}

/// An agent's own words stand for the end of its work: the row shows them at once, and the user is
/// told when all is over. With what came later they stand with their time.
#[test]
fn an_agents_own_words_are_told_at_the_end() {
    let mut w = World::new(2, |_| {});
    w.user_says(0, "Import the data.");
    let read = w.begins(0);
    w.sends(0, 1, "Please clean up.");
    let told = w.notifies(0, NotifyKind::Done, "The import is ready to try.");
    assert_eq!(told.unwrap(), "user-at-the-end");
    w.ends(0, read);
    let waits = until("it waits for the other", || w.told(0).1);
    let words = Some("The import is ready to try.");
    assert_eq!(waits.text.as_deref(), words);
    assert_eq!(w.kinds(0), []);
    let read = w.begins(1);
    // Only the first one asked for that, and reads the answer.
    let told = w.notifies(1, NotifyKind::Done, "It is clean.");
    assert_eq!(told.unwrap(), "asker");
    w.ends(1, read);
    let told = w.finished(0);
    assert_eq!(told.text.as_deref(), words);
    assert!(told.text_at.is_some_and(|at| at < told.at));

    w.user_says(0, "And now?");
    let read = w.begins(0);
    w.notifies(0, NotifyKind::Done, "Nothing is left.").unwrap();
    w.ends(0, read);
    let told = until("the second end", || {
        let all = w.told(0).0;
        all.into_iter().find(|it| it.id != told.id)
    });
    assert_eq!(told.text.as_deref(), Some("Nothing is left."));
    assert_eq!(told.text_at, None);

    let long = "ä".repeat(201);
    let said = w.notifies(0, NotifyKind::Done, &long).unwrap_err();
    assert!(said.starts_with("too_large"), "{said}");
    let many = (0..9).map(|_| w.notifies(0, NotifyKind::Done, &long[2..]));
    let said = many.filter_map(Result::err).next().expect("a limit");
    assert!(said.starts_with("rate_limited"), "{said}");
}

/// A dialog of a Pi extension is the user's while it is open. Gone, it has ended nothing: the request
/// goes on, and a letter that waits is still to be read.
#[test]
fn a_dialog_of_pi_is_a_question() {
    let mut w = World::new(1, |_| {});
    w.user_says(0, "Import the data.");
    let read = w.begins(0);
    for _ in 0..2 {
        w.hook(0, AgentStatus::NeedsYou, TurnFacts::default());
        let told = until("the user is asked", || w.told(0).0.pop());
        assert_eq!(told.kind, NoticeKind::Question);
        w.hook(0, AgentStatus::Working, TurnFacts::default());
        until("the question is gone", || {
            w.kinds(0).is_empty().then_some(())
        });
        w.silence("it works on");
    }
    w.ends(0, read);
    let over = w.finished(0);
    // In a Pi that does nothing, with a message that it did not read yet.
    w.looks(0, &[]);
    w.user_says(0, "And now?");
    w.hook(0, AgentStatus::NeedsYou, TurnFacts::default());
    until("the user is asked", || {
        w.kinds(0).contains(&NoticeKind::Question).then_some(())
    });
    w.hook(0, AgentStatus::Finished, TurnFacts::default());
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(w.told(0).0, std::slice::from_ref(&over), "nothing ended");
    let read = w.begins(0);
    w.ends(0, read);
    until("the end of the second", || {
        let told = w.told(0).0;
        let new = |it: &Notice| it.kind == NoticeKind::Finished && it.id != over.id;
        (told.len() == 1 && new(&told[0])).then_some(())
    });
}
