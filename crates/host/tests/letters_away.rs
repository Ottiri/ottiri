//! A request that goes on over other Hosts (ADR-0021): real Hosts in one Ring on a local workerd Relay
//! (`WORKERD` and `OTTIRI_ADOPTION_RELAY_DIR`, see `desktop/workerd.rs`), with scripted agents.

mod common;
#[path = "desktop/workerd.rs"]
#[allow(dead_code)]
mod workerd;
#[path = "common/world.rs"]
mod world;

use common::ring::*;
use common::*;
use ottiri_core::agent_status::AgentStatus;
use ottiri_host::server::{Config, TestHook, TestPoint};
use ottiri_protocol::agent_control::AgentOp;
use ottiri_protocol::msg::{ClientMsg, TurnFacts};
use ottiri_protocol::notice::{NoticeKind, NoticeWhy, NotifyKind};
use ottiri_protocol::projects::Manager;
use ottiri_protocol::ring::Role as RingRole;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use world::*;

fn tune(c: &mut Config) {
    fast(c);
    c.peer_dial_backoff = Duration::from_millis(100);
    c.manager_back = Duration::from_secs(1);
    c.receipts_every = Duration::from_secs(1);
    c.slow.gone = 5_000;
}

fn older(c: &mut Config) {
    c.hide_capabilities = vec![ottiri_protocol::cap::NOTICE.into()];
}

/// Three Hosts with one agent each, in this order.
fn three(tweak: impl Fn(usize, &mut Config)) -> (workerd::Relay, World) {
    let relay = workerd::Relay::start();
    let homes: Vec<TestHome> = (0..3).map(|_| TestHome::new()).collect();
    let mut ring = Ring::new(&relay.url(), &host_keys(&homes[0]));
    for home in &homes[1..] {
        ring.add(&host_keys(home), RingRole::Daemon);
    }
    homes.iter().for_each(|home| join(home, &ring.chain));
    let w = World::on(homes, &[0, 1, 2], |n, c| {
        tune(c);
        tweak(n, c);
    });
    for n in 0..3 {
        meets(&w, n);
    }
    (relay, w)
}

/// Host `n` is there for the others, and they for it.
fn meets(w: &World, n: usize) {
    let key = |n: usize| host_keys(&w.hosts[n].h).sign_key().to_b64();
    wait_until("the Hosts see each other", Duration::from_secs(20), || {
        let others = (0..w.hosts.len()).filter(|it| *it != n);
        others.into_iter().all(|it| {
            w.hosts[n].srv().peer_online(&key(it)) && w.hosts[it].srv().peer_online(&key(n))
        })
    });
}

/// The user asks the first agent, which asks the second, which asks the third.
fn asks_down(w: &mut World) {
    // Pi gets messages only while it asks for them.
    for a in 0..3 {
        assert_eq!(w.looks(a, &[]), []);
    }
    w.user_says(0, "Import the data.");
    let read = w.begins(0);
    w.sends(0, 1, "Please test it.");
    w.ends(0, read);
    // Which session that is it knows since it wrote to it.
    let waits = until("it waits", || w.told(0).1);
    assert_eq!(waits.who.terminal.unwrap().terminal, w.agents[1].id);
    let read = w.begins(1);
    w.sends(1, 2, "Which file?");
    w.ends(1, read);
}

fn waits_for(w: &World, who: usize) {
    until("the first waits for that one", || {
        let who = w.agents[who].id;
        let waits = w.told(0).1?.who.terminal?;
        (waits.terminal == who && waits.host.is_some()).then_some(())
    });
}

/// What a second computer passes on to a third holds the request open, also while the second starts
/// again. What that one was in the middle of is named at the end, and also a letter that had to wait
/// and lost its sender meanwhile.
#[test]
fn a_request_goes_on_over_a_chain_of_hosts() {
    let (_relay, mut w) = three(|_, _| {});
    asks_down(&mut w);
    waits_for(&w, 2);
    assert_eq!(w.told(0).1.unwrap().who.name.as_deref(), Some("Pi"));
    let read = w.begins(2);
    w.restarts(1, tune);
    meets(&w, 1);
    w.silence("the third is still busy with it");
    w.sends(2, 0, "The first.");
    w.ends(2, read);
    w.silence("the first has not read the answer");
    let read = w.begins(0);
    w.ends(0, read);
    let told = w.finished(0);
    assert_eq!((told.worked, told.why), (2, None));

    w.user_says(0, "Once more.");
    let read = w.begins(0);
    assert_eq!(w.looks(1, &[]), []);
    w.sends(0, 1, "Please test it again.");
    w.ends(0, read);
    w.begins(1);
    w.restarts(1, tune);
    let told = until("the second end", || {
        let all = w.told(0).0;
        all.into_iter().find(|it| it.id != told.id)
    });
    assert_eq!(told.why, Some(NoticeWhy::Restarted));
    assert_eq!(told.who.unwrap().terminal.unwrap().terminal, w.agents[1].id);

    asks_down(&mut w);
    waits_for(&w, 2);
    w.hosts[1].stops();
    let told = until("the third end", || {
        assert_eq!(
            w.looks(2, &[]),
            [],
            "what a Host sent goes with its connection"
        );
        let all = w.told(0).0;
        all.into_iter().find(|it| it.id != told.id)
    });
    assert_eq!(told.why, Some(NoticeWhy::Unchecked));
    assert_eq!(told.who.unwrap().terminal.unwrap().terminal, w.agents[2].id);
}

/// A sender that does not hear that its message arrived waits for what comes of it all the same. One
/// that did not arrive holds nothing open.
#[test]
fn a_lost_answer_loses_nothing() {
    let lose = Arc::new(AtomicBool::new(false));
    let hook = {
        let lose = lose.clone();
        let hook = move |_, point| {
            matches!(point, TestPoint::LetterAnswered) && lose.swap(false, Ordering::SeqCst)
        };
        TestHook(Arc::new(hook))
    };
    let (_relay, mut w) = three(|n, c| {
        if n == 0 {
            c.test_hook = Some(hook.clone());
        }
    });
    w.user_says(0, "Import the data.");
    let read = w.begins(0);
    lose.store(true, Ordering::SeqCst);
    let send = AgentOp::Send {
        target: w.target(0, 1),
        text: "Please test it.".into(),
        letter: None,
    };
    let said = w.op(0, send).unwrap_err();
    assert!(said.starts_with("indeterminate"), "{said}");
    w.ends(0, read);
    waits_for(&w, 1);
    w.silence("the second has not read its letter");
    let read = w.begins(1);
    w.ends(1, read);
    let told = w.finished(0);
    assert_eq!((told.worked, told.why), (1, None));

    w.user_says(0, "Once more.");
    let read = w.begins(0);
    w.hosts[2].stops();
    let send = AgentOp::Send {
        target: w.target(0, 2),
        text: "Please test it.".into(),
        letter: None,
    };
    w.op(0, send).unwrap_err();
    w.ends(0, read);
    let told = until("the second end", || {
        let all = w.told(0).0;
        all.into_iter().find(|it| it.id != told.id)
    });
    assert_eq!((told.kind, told.why), (NoticeKind::Finished, None));
}

/// A message that waited on another Host and came back is told by the Host of its sender, and the user's
/// request goes on with that. One that found it out is not told.
#[test]
fn the_sender_elsewhere_hears_what_came_back() {
    let (_relay, mut w) = three(|_, _| {});
    w.user_says(0, "Import the data.");
    let read = w.begins(0);
    assert_eq!(w.looks(1, &[]), []);
    let letter = w.sends(0, 1, "Please test it.");
    w.ends(0, read);
    w.starts_again(1);
    let read = w.begins(0);
    let to = w.target(0, 1);
    let id = format!("({}:{})", to.host.unwrap(), to.terminal);
    for part in [letter.to_string(), id, "Nothing was typed there".into()] {
        assert!(read[0].contains(&part), "{read:?}");
    }
    assert_eq!(w.kinds(0), [], "the user's request goes on");
    w.ends(0, read);
    let told = w.finished(0);
    assert_eq!((told.worked, told.why), (0, None));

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
}

/// An older Host keeps no receipts. Its sender waits for the turn that reads the letter, tells the Host
/// of the request about it, and the user hears that more could not be checked. `old` is the one.
fn with_an_older_host(old: usize) {
    let (_relay, mut w) = three(|n, c| {
        if n == old {
            older(c);
        }
    });
    asks_down(&mut w);
    if old == 2 {
        waits_for(&w, 2);
        w.silence("the third has not read its letter");
        let read = w.begins(2);
        w.ends(2, read);
    }
    let told = w.finished(0);
    assert_eq!(told.why, Some(NoticeWhy::Unchecked));
    let who = told.who.unwrap();
    assert_eq!(who.terminal.unwrap().terminal, w.agents[old].id);
    assert!(who.name.is_some_and(|it| !it.is_empty()));
}

#[test]
fn an_older_host_at_the_end_of_the_chain() {
    with_an_older_host(2);
}

#[test]
fn an_older_host_in_the_middle_of_the_chain() {
    with_an_older_host(1);
}

/// A project manager opens a session on another computer. What Ottiri tells it of the end there is
/// part of the request: the user hears the end when the project manager has read that.
#[test]
fn the_note_to_a_project_manager_elsewhere_holds_the_request_open() {
    let (_relay, mut w) = three(|_, _| {});
    let mut list = project();
    let manager = Manager {
        host: Some(host_keys(&w.hosts[0].h).sign_key().to_b64()),
        key: w.agents[0].id.to_string(),
    };
    list.set_manager("one", Some(manager), 3).unwrap();
    w.knows(&list);
    // It is told of its role.
    let read = w.begins(0);
    w.ends(0, read);

    w.user_says(0, "Import the data.");
    let read = w.begins(0);
    w.opens_on(0, 1, "Please test it.");
    w.ends(0, read);
    let new = w.agents.len() - 1;
    w.hook(new, AgentStatus::Working, TurnFacts::default());
    waits_for(&w, new);
    let told = w.notifies(new, NotifyKind::Done, "All green.");
    assert_eq!(told.unwrap(), "manager");
    // It names nothing that it read.
    w.hook(new, AgentStatus::Finished, TurnFacts::default());
    let read = w.begins(0);
    assert!(read[0].contains("finished its turn"), "{read:?}");
    assert!(read[0].contains("It says: \"All green.\""), "{read:?}");
    w.silence("the project manager is still reading it");
    w.ends(0, read);
    let told = w.finished(0);
    assert_eq!((told.worked, told.why), (1, None));

    // It says nothing the next time, and what it had said is not told again.
    w.hook(new, AgentStatus::Working, TurnFacts::default());
    w.hook(new, AgentStatus::Finished, TurnFacts::default());
    let read = w.begins(0);
    assert!(read[0].contains("finished its turn"), "{read:?}");
    assert!(!read[0].contains("It says"), "{read:?}");
    w.ends(0, read);

    // Nor when the next turn is over before the project manager was told.
    w.hook(new, AgentStatus::Working, TurnFacts::default());
    w.notifies(new, NotifyKind::Done, "All red.").unwrap();
    for status in [
        AgentStatus::Finished,
        AgentStatus::Working,
        AgentStatus::Finished,
    ] {
        w.hook(new, status, TurnFacts::default());
    }
    let read = w.begins(0);
    assert!(!read[0].contains("It says"), "{read:?}");
    w.ends(0, read);

    // It knows what comes of a message that waits for one that it closes.
    w.opens_on(0, 2, "Please test that, too.");
    let other = w.agents.len() - 1;
    assert_eq!(w.looks(other, &[]), []);
    w.sends(0, other, "Stop after the first error.");
    w.sends(1, other, "And tell me its line.");
    let terminal = w.target(0, other);
    w.op(0, AgentOp::Close { terminal }).unwrap();
    let read = w.begins(1);
    assert!(read[0].contains("Nothing was typed there"), "{read:?}");
    w.ends(1, read);
    w.hears_nothing(0, "it did that itself");

    // What the user asked that one themselves ends once, though its project manager is gone.
    let close = ClientMsg::TermClose {
        terminal: w.agents[0].id,
    };
    w.desk(0).request(&close).unwrap();
    let asks = TurnFacts {
        message: Some("Show me the failures.".into()),
        ..TurnFacts::default()
    };
    w.hook(new, AgentStatus::Working, asks);
    w.hook(new, AgentStatus::Finished, TurnFacts::default());
    let told = until("the user hears the end", || w.told(new).0.pop());
    let end = Instant::now() + Duration::from_secs(7);
    while Instant::now() < end {
        let all = w.told(new).0;
        assert_eq!(all.iter().map(|it| it.id).collect::<Vec<_>>(), [told.id]);
        std::thread::sleep(Duration::from_millis(100));
    }
}
