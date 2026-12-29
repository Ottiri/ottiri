//! Agent access from the phone, against an in-process Daemon: the six rights changes reach
//! the Daemon as confirmed and show in every list, a request an agent makes (through the
//! agent surface) shows on the phone and is given or declined from it, and the fence sends
//! nothing that was confirmed against another state.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;

use common::*;
use ottiri_ffi::{
    FfiError, GrantorView, HostSession, RequestStateView, RequestedRightView, RightsBasis,
    RightsChangeView, RightsView, RingSnapshot, TerminalView,
};
use ottiri_protocol::agent_control::{
    AgentOp, Grantor, RequestedRight, RightsChange, TerminalRef, TerminalRights,
};
use ottiri_protocol::msg::{ClientMsg, TerminalInfo};
use ottiri_protocol::LaunchSpec;
use std::time::Duration;

fn ready(s: &RingSnapshot) -> bool {
    s.hosts
        .first()
        .is_some_and(|h| h.session == HostSession::Ready && !h.stale)
}

fn phone_on(w: &World) -> (Phone, String) {
    let phone = Phone::new();
    w.pair(&phone);
    phone.connect();
    let s = phone.rec.wait("ready", ready);
    let k = s.hosts[0].member.sign_key.clone();
    (phone, k)
}

/// The basis a change is confirmed against: what the core's snapshot shows now.
fn basis(phone: &Phone) -> RightsBasis {
    let h = &phone.h.snapshot().hosts[0];
    RightsBasis {
        session_epoch: h.session_epoch,
        rights_revision: h.rights_revision,
    }
}

fn change_on(
    phone: &Phone,
    host: &str,
    holder: &str,
    c: RightsChangeView,
    b: RightsBasis,
) -> Result<RightsView, FfiError> {
    let op = phone
        .h
        .begin_rights_change(host.into(), holder.into(), c.clone());
    block_on(phone.h.change_rights(host.into(), holder.into(), c, b, op))
}

/// A confirmation token for exactly `c` (the app's confirmation step).
fn token(phone: &Phone, host: &str, holder: &str, c: &RightsChangeView) -> u64 {
    phone
        .h
        .begin_rights_change(host.into(), holder.into(), c.clone())
}

fn change(
    phone: &Phone,
    host: &str,
    holder: &str,
    c: RightsChangeView,
) -> Result<RightsView, FfiError> {
    change_on(phone, host, holder, c, basis(phone))
}

/// Terminal `id` as the core's snapshot shows it now.
fn now(phone: &Phone, id: &str) -> TerminalView {
    phone.h.snapshot().hosts[0]
        .terminals
        .iter()
        .find(|t| t.id == id)
        .cloned()
        .unwrap_or_else(|| panic!("{id} not listed"))
}

fn rights_now(phone: &Phone, id: &str) -> Option<RightsView> {
    now(phone, id).rights
}

fn listed(phone: &Phone, what: &str, ids: &[&str]) -> RingSnapshot {
    phone.rec.wait(what, |s| {
        ready(s)
            && s.hosts[0].features.is_some_and(|f| f.rights_edit)
            && ids
                .iter()
                .all(|id| s.hosts[0].terminals.iter().any(|t| t.id == *id))
    })
}

fn desk_rights(l: &[TerminalInfo], id: &str) -> TerminalRights {
    l.iter()
        .find(|t| t.terminal.to_string() == id)
        .and_then(|t| t.rights.clone())
        .unwrap_or_default()
}

fn local(id: &str) -> TerminalRef {
    TerminalRef::local(id.parse().unwrap())
}

fn shell(desk: &mut Desk, w: &World) -> String {
    desk.open(
        LaunchSpec {
            shell_mode: Some("raw".into()),
            cwd: w.home.project("sh").to_string_lossy().into_owned(),
            ..Default::default()
        },
        "a shell",
    )
}

#[test]
fn links_and_control_from_the_phone() {
    let w = World::new();
    let mut desk = w.desk();
    let a = desk.open_agent(&w.home.project("a"), "a");
    let b = desk.open_agent(&w.home.project("b"), "b");
    let (phone, host) = phone_on(&w);
    listed(&phone, "listed, Agent access offered", &[&a, &b]);

    // A new Link: the answer is the holder's rights; the list came first.
    let r = change(
        &phone,
        &host,
        &a,
        RightsChangeView::LinkAdd {
            target: b.clone(),
            answer_prompts: false,
        },
    )
    .expect("link-add");
    assert_eq!(r.links.len(), 1);
    assert_eq!(r.links[0].target.terminal, b);
    assert_eq!(r.links[0].by, GrantorView::Mobile);
    assert!(!r.links[0].answer_prompts);
    assert_eq!(
        rights_now(&phone, &a),
        Some(r.clone()),
        "listed before the answer"
    );
    let inbound = rights_now(&phone, &b).expect("the target lists it");
    assert_eq!(inbound.inbound[0].holder.terminal, a);
    desk.wait_terminals("the Desktop sees the Link by mobile", |l| {
        desk_rights(l, &a)
            .links
            .first()
            .is_some_and(|k| k.target == local(&b) && k.by == Grantor::Mobile && !k.answer_prompts)
            && desk_rights(l, &b)
                .inbound
                .first()
                .is_some_and(|k| k.by == Grantor::Mobile)
    });

    // Answer prompts on, then off: the state moves each time.
    let r = change(
        &phone,
        &host,
        &a,
        RightsChangeView::LinkSetAnswer {
            target: b.clone(),
            answer_prompts: true,
        },
    )
    .expect("answer on");
    assert!(r.links[0].answer_prompts);
    desk.wait_terminals("answers on", |l| {
        desk_rights(l, &a)
            .links
            .first()
            .is_some_and(|k| k.answer_prompts)
            && desk_rights(l, &b)
                .inbound
                .first()
                .is_some_and(|k| k.answer_prompts)
    });
    let r = change(
        &phone,
        &host,
        &a,
        RightsChangeView::LinkSetAnswer {
            target: b.clone(),
            answer_prompts: false,
        },
    )
    .expect("answer off");
    assert!(!r.links[0].answer_prompts);

    // Removed: from both records.
    let r = change(
        &phone,
        &host,
        &a,
        RightsChangeView::LinkRemove { target: b.clone() },
    )
    .expect("link-remove");
    assert!(r.links.is_empty());
    desk.wait_terminals("the Link is gone", |l| {
        desk_rights(l, &a).links.is_empty() && desk_rights(l, &b).inbound.is_empty()
    });
    assert_eq!(rights_now(&phone, &b), None);

    // Control on and off.
    let r = change(&phone, &host, &a, RightsChangeView::Control { on: true }).expect("on");
    assert!(r.control);
    desk.wait_terminals("Control on", |l| desk_rights(l, &a).control);
    let r = change(&phone, &host, &a, RightsChangeView::Control { on: false }).expect("off");
    assert!(!r.control);
    desk.wait_terminals("Control off", |l| !desk_rights(l, &a).control);

    // An inbound Link is changed on its holder: B's Link to A, removed from A's view.
    change(
        &phone,
        &host,
        &b,
        RightsChangeView::LinkAdd {
            target: a.clone(),
            answer_prompts: false,
        },
    )
    .expect("b links a");
    assert_eq!(
        rights_now(&phone, &a).unwrap().inbound[0].holder.terminal,
        b
    );
    change(
        &phone,
        &host,
        &b,
        RightsChangeView::LinkRemove { target: a.clone() },
    )
    .expect("removed from the inbound side");
    assert_eq!(rights_now(&phone, &a), None);
}

#[test]
fn requests_are_given_and_declined_from_the_phone() {
    let w = World::new();
    let mut desk = w.desk();
    let pa = w.home.project("a");
    let a = desk.open_agent(&pa, "a");
    let pb = w.home.project("b");
    let b = desk.open_agent(&pb, "b");
    let (phone, host) = phone_on(&w);
    listed(&phone, "listed", &[&a, &b]);

    // B asks, through the agent surface: a Link "to the api one" and Control.
    let claim = w.home.claim_of(&pb, &b);
    let mut agent = Desk::surface(w.srv.as_ref().unwrap());
    agent
        .agent_op(
            &claim,
            AgentOp::Request {
                right: RequestedRight::Link {
                    target: None,
                    target_hint: Some("the api one".into()),
                    answer_prompts: true,
                },
                reason: Some("run its tests".into()),
            },
        )
        .expect("link request");
    agent
        .agent_op(
            &claim,
            AgentOp::Request {
                right: RequestedRight::Control,
                reason: None,
            },
        )
        .expect("control request");
    let s = phone.rec.wait("the phone sees both requests", |s| {
        ready(s)
            && s.hosts[0]
                .terminals
                .iter()
                .any(|t| t.id == b && t.rights.as_ref().is_some_and(|r| r.requests.len() == 2))
    });
    let rq = s.hosts[0]
        .terminals
        .iter()
        .find(|t| t.id == b)
        .unwrap()
        .rights
        .clone()
        .unwrap()
        .requests;
    let link = rq
        .iter()
        .find(|q| matches!(q.right, RequestedRightView::Link { .. }))
        .unwrap();
    assert_eq!(
        link.right,
        RequestedRightView::Link {
            target: None,
            target_hint: Some("the api one".into()),
            answer_prompts: true
        }
    );
    assert_eq!(link.reason.as_deref(), Some("run its tests"));
    let control = rq
        .iter()
        .find(|q| q.right == RequestedRightView::Control)
        .unwrap();

    // "Pick one" without a pick: refused here, nothing sent.
    assert_eq!(
        change(
            &phone,
            &host,
            &b,
            RightsChangeView::Grant {
                request: link.id.clone(),
                target: None,
                answer_prompts: false
            }
        ),
        Err(FfiError::Stale {
            reason: "target".into()
        })
    );
    // Given to A, without answers (the person's choice replaces the request's).
    let r = change(
        &phone,
        &host,
        &b,
        RightsChangeView::Grant {
            request: link.id.clone(),
            target: Some(a.clone()),
            answer_prompts: false,
        },
    )
    .expect("grant");
    assert_eq!(r.links[0].target.terminal, a);
    assert!(!r.links[0].answer_prompts);
    assert_eq!(r.links[0].by, GrantorView::Mobile);
    assert!(r
        .answered
        .iter()
        .any(|x| x.id == link.id && x.state == RequestStateView::Given));
    // Control declined.
    let r = change(
        &phone,
        &host,
        &b,
        RightsChangeView::Decline {
            request: control.id.clone(),
        },
    )
    .expect("decline");
    assert!(r.requests.is_empty());
    assert!(!r.control);
    assert!(r
        .answered
        .iter()
        .any(|x| x.id == control.id && x.state == RequestStateView::Declined));
    desk.wait_terminals("the Desktop sees both answered", |l| {
        let r = desk_rights(l, &b);
        r.requests.is_empty() && r.answered.len() == 2 && r.links.len() == 1
    });
    // Answered once: the request is gone, the fence says so.
    assert_eq!(
        change(
            &phone,
            &host,
            &b,
            RightsChangeView::Decline {
                request: control.id.clone()
            }
        ),
        Err(FfiError::Stale {
            reason: "request".into()
        })
    );
}

#[test]
fn the_fence_sends_nothing_out_of_date() {
    let w = World::new();
    let mut desk = w.desk();
    let a = desk.open_agent(&w.home.project("a"), "a");
    let b = desk.open_agent(&w.home.project("b"), "b");
    let (phone, host) = phone_on(&w);
    listed(&phone, "listed", &[&a, &b]);
    let on = || RightsChangeView::Control { on: true };

    // Another session.
    let b0 = basis(&phone);
    assert_eq!(
        change_on(
            &phone,
            &host,
            &a,
            on(),
            RightsBasis {
                session_epoch: b0.session_epoch + 1,
                ..b0
            }
        ),
        Err(FfiError::Stale {
            reason: "session".into()
        })
    );
    // The rights moved after the confirmation (a Desktop gave B Control).
    let before = basis(&phone);
    desk.request(&ClientMsg::TermRights {
        terminal: b.parse().unwrap(),
        change: RightsChange::Control { on: true },
    })
    .expect("desktop control");
    phone.rec.wait("the phone sees it", |s| {
        s.hosts[0].rights_revision > before.rights_revision
    });
    assert_eq!(
        change_on(&phone, &host, &a, on(), before),
        Err(FfiError::Stale {
            reason: "rights".into()
        })
    );
    // An unknown holder; a shell holder (a phone is not even listed shells).
    let sh = shell(&mut desk, &w);
    w.desk().wait_terminals("the shell runs", |l| {
        l.iter().any(|t| t.terminal.to_string() == sh)
    });
    assert!(phone.h.snapshot().hosts[0]
        .terminals
        .iter()
        .all(|t| t.id != sh));
    for holder in [uuid::Uuid::new_v4().to_string(), sh.clone()] {
        assert_eq!(
            change(&phone, &host, &holder, on()),
            Err(FfiError::Stale {
                reason: "terminal".into()
            }),
            "{holder}"
        );
    }
    // A shell target.
    assert_eq!(
        change(
            &phone,
            &host,
            &a,
            RightsChangeView::LinkAdd {
                target: sh.clone(),
                answer_prompts: false
            }
        ),
        Err(FfiError::Stale {
            reason: "target".into()
        })
    );
    // Nothing of it reached the Daemon.
    w.desk().wait_terminals("A unchanged", |l| {
        desk_rights(l, &a) == TerminalRights::default()
    });
    assert_eq!(rights_now(&phone, &a), None);
}

#[test]
fn one_operation_sends_one_change() {
    let w = World::new();
    let mut desk = w.desk();
    let a = desk.open_agent(&w.home.project("a"), "a");
    let (phone, host) = phone_on(&w);
    listed(&phone, "listed", &[&a]);
    let b = basis(&phone);

    // Used once, then never again (two actions behind one confirmation).
    let op = token(&phone, &host, &a, &RightsChangeView::Control { on: true });
    let first = block_on(phone.h.change_rights(
        host.clone(),
        a.clone(),
        RightsChangeView::Control { on: true },
        b,
        op,
    ));
    assert!(first.unwrap().control);
    let b = basis(&phone);
    assert_eq!(
        block_on(phone.h.change_rights(
            host.clone(),
            a.clone(),
            RightsChangeView::Control { on: false },
            b,
            op,
        )),
        Err(FfiError::Stale {
            reason: "used".into()
        })
    );
    assert!(
        rights_now(&phone, &a).unwrap().control,
        "the second was not sent"
    );

    // Withdrawn before the call (the App lock): never sent.
    let off = RightsChangeView::Control { on: false };
    let op = token(&phone, &host, &a, &off);
    assert!(phone.h.cancel_rights_change(op));
    assert_eq!(
        block_on(phone.h.change_rights(
            host.clone(),
            a.clone(),
            RightsChangeView::Control { on: false },
            b,
            op,
        )),
        Err(FfiError::Stale {
            reason: "cancelled".into()
        })
    );
    // The app left the foreground: every operation not written yet is withdrawn.
    let op = token(&phone, &host, &a, &off);
    phone.h.set_foreground(false);
    phone.h.set_foreground(true);
    assert_eq!(
        block_on(phone.h.change_rights(
            host.clone(),
            a.clone(),
            RightsChangeView::Control { on: false },
            b,
            op,
        )),
        Err(FfiError::Stale {
            reason: "cancelled".into()
        })
    );
    assert!(rights_now(&phone, &a).unwrap().control);
    // A finished operation cannot be withdrawn; one never begun neither.
    assert!(!phone.h.cancel_rights_change(op));
    assert!(!phone.h.cancel_rights_change(9_999));

    // A token confirmed for one change sends no other: not another change, not another
    // holder, not another Host; it is used up by the refusal.
    let op = token(&phone, &host, &a, &off);
    assert_eq!(
        block_on(phone.h.change_rights(
            host.clone(),
            a.clone(),
            RightsChangeView::Control { on: true },
            b,
            op,
        )),
        Err(FfiError::Stale {
            reason: "mismatch".into()
        })
    );
    assert_eq!(
        block_on(
            phone
                .h
                .change_rights(host.clone(), a.clone(), off.clone(), b, op)
        ),
        Err(FfiError::Stale {
            reason: "used".into()
        })
    );
    let op = token(&phone, &host, "00000000-0000-0000-0000-000000000000", &off);
    assert_eq!(
        block_on(
            phone
                .h
                .change_rights(host.clone(), a.clone(), off.clone(), b, op)
        ),
        Err(FfiError::Stale {
            reason: "mismatch".into()
        })
    );
    assert!(rights_now(&phone, &a).unwrap().control, "nothing was sent");
}

/// The App lock or a trip to the background while the session's writer is stalled: the
/// confirmed change waiting in its queue is never written; past its send deadline neither.
#[test]
fn withdrawn_or_late_in_a_stalled_writer_never_goes_out() {
    use std::sync::{Arc, Mutex};
    let w = World::new();
    let mut desk = w.desk();
    let a = desk.open_agent(&w.home.project("a"), "a");
    let b = desk.open_agent(&w.home.project("b"), "b");
    let hold = Arc::new(Mutex::new(()));
    let phone = {
        let hold = hold.clone();
        Phone::with(move |c| c.channel_hold = Some(hold))
    };
    w.pair(&phone);
    phone.connect();
    let host = phone.rec.wait("ready", ready).hosts[0]
        .member
        .sign_key
        .clone();
    listed(&phone, "listed", &[&a, &b]);
    let bs = basis(&phone);
    let on = RightsChangeView::Control { on: true };
    let op = |holder: &str| token(&phone, &host, holder, &on);
    let start = |holder: &str, op: u64| {
        let h = phone.h.clone();
        let (host, holder) = (host.clone(), holder.to_string());
        std::thread::spawn(move || {
            block_on(h.change_rights(host, holder, RightsChangeView::Control { on: true }, bs, op))
        })
    };
    let held = hold.lock().unwrap();
    // B's change goes first and holds the writer.
    let blocker = start(&b, op(&b));
    std::thread::sleep(Duration::from_millis(200));
    // 1. The App lock withdraws it while it waits in the queue.
    let op1 = op(&a);
    let t = start(&a, op1);
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        phone.h.cancel_rights_change(op1),
        "withdrawn before the write"
    );
    assert_eq!(
        t.join().unwrap(),
        Err(FfiError::Stale {
            reason: "cancelled".into()
        })
    );
    // 2. The app goes to the background.
    let t = start(&a, op(&a));
    std::thread::sleep(Duration::from_millis(200));
    phone.h.set_foreground(false);
    assert_eq!(
        t.join().unwrap(),
        Err(FfiError::Stale {
            reason: "cancelled".into()
        })
    );
    phone.h.set_foreground(true);
    // 3. Past its send deadline: never written.
    assert_eq!(start(&a, op(&a)).join().unwrap(), Err(FfiError::Timeout));
    drop(held);
    // The writer goes on: B's change was written, none of A's.
    assert!(blocker.join().unwrap().expect("the blocker").control);
    let l = w.desk().wait_terminals("the list", |_| true);
    assert!(desk_rights(&l, &b).control);
    assert!(!desk_rights(&l, &a).control);
}

/// The list changes while the confirmed change waits behind a stalled writer: the Link it
/// removes is removed and made again on the Desktop. The fence runs again when the writer
/// reaches the frame, so the recreated Link (never confirmed) stays; a change whose state
/// still holds goes out.
#[test]
fn a_list_change_behind_a_stalled_writer_stops_the_change() {
    use std::sync::{Arc, Mutex};
    let w = World::new();
    let mut desk = w.desk();
    let a = desk.open_agent(&w.home.project("a"), "a");
    let b = desk.open_agent(&w.home.project("b"), "b");
    let t = desk.open_agent(&w.home.project("t"), "t");
    let link = |change: RightsChange| {
        w.desk()
            .request(&ClientMsg::TermRights {
                terminal: a.parse().unwrap(),
                change,
            })
            .expect("desktop rights");
    };
    link(RightsChange::LinkAdd {
        target: local(&t),
        answer_prompts: false,
    });
    let hold = Arc::new(Mutex::new(()));
    let phone = {
        let hold = hold.clone();
        Phone::with(move |c| c.channel_hold = Some(hold))
    };
    w.pair(&phone);
    phone.connect();
    let host = phone.rec.wait("ready", ready).hosts[0]
        .member
        .sign_key
        .clone();
    phone.rec.wait("the Link is shown", |s| {
        ready(s)
            && s.hosts[0]
                .terminals
                .iter()
                .any(|x| x.id == a && x.rights.as_ref().is_some_and(|r| r.links.len() == 1))
            && s.hosts[0].terminals.iter().any(|x| x.id == b)
    });
    let bs = basis(&phone);
    let run = |holder: &str, c: RightsChangeView| {
        let op = token(&phone, &host, holder, &c);
        let h = phone.h.clone();
        let (host, holder) = (host.clone(), holder.to_string());
        std::thread::spawn(move || block_on(h.change_rights(host, holder, c, bs, op)))
    };
    let held = hold.lock().unwrap();
    // B's change takes the writer and stalls in its write.
    let blocker = run(&b, RightsChangeView::Control { on: true });
    std::thread::sleep(Duration::from_millis(200));
    // The confirmed removal waits behind it.
    let removal = run(&a, RightsChangeView::LinkRemove { target: t.clone() });
    std::thread::sleep(Duration::from_millis(200));
    // The Desktop removes the Link and makes it again; the phone sees the new list.
    let rev = bs.rights_revision;
    link(RightsChange::LinkRemove { target: local(&t) });
    link(RightsChange::LinkAdd {
        target: local(&t),
        answer_prompts: true,
    });
    phone.rec.wait("the recreated Link", |s| {
        s.hosts[0].rights_revision != rev
            && s.hosts[0].terminals.iter().any(|x| {
                x.id == a
                    && x.rights
                        .as_ref()
                        .is_some_and(|r| r.links.len() == 1 && r.links[0].answer_prompts)
            })
    });
    drop(held);
    assert!(blocker.join().unwrap().expect("the blocker").control);
    assert_eq!(
        removal.join().unwrap(),
        Err(FfiError::Stale {
            reason: "rights".into()
        })
    );
    let l = w.desk().wait_terminals("the list", |_| true);
    assert_eq!(
        desk_rights(&l, &a).links.len(),
        1,
        "the recreated Link stays"
    );
}

/// The App lock while the confirmed change waits behind a stalled writer, against the
/// gate's own check: once withdrawn, the writer reaching the frame does not write it, and a
/// withdrawal after the write began reports that it went out.
#[test]
fn a_lock_behind_a_stalled_writer_stops_the_change_at_write_start() {
    use std::sync::{Arc, Mutex};
    let w = World::new();
    let mut desk = w.desk();
    let a = desk.open_agent(&w.home.project("a"), "a");
    let b = desk.open_agent(&w.home.project("b"), "b");
    let hold = Arc::new(Mutex::new(()));
    let phone = {
        let hold = hold.clone();
        Phone::with(move |c| c.channel_hold = Some(hold))
    };
    w.pair(&phone);
    phone.connect();
    let host = phone.rec.wait("ready", ready).hosts[0]
        .member
        .sign_key
        .clone();
    listed(&phone, "listed", &[&a, &b]);
    let bs = basis(&phone);
    let on = RightsChangeView::Control { on: true };
    let run = |holder: &str, op: u64| {
        let h = phone.h.clone();
        let (host, holder) = (host.clone(), holder.to_string());
        std::thread::spawn(move || {
            block_on(h.change_rights(host, holder, RightsChangeView::Control { on: true }, bs, op))
        })
    };
    let held = hold.lock().unwrap();
    let op_b = token(&phone, &host, &b, &on);
    let blocker = run(&b, op_b);
    std::thread::sleep(Duration::from_millis(200));
    // B's frame is being written: too late to withdraw, and it says so.
    assert!(!phone.h.cancel_rights_change(op_b), "B is being written");
    let op_a = token(&phone, &host, &a, &on);
    let queued = run(&a, op_a);
    std::thread::sleep(Duration::from_millis(200));
    // The App lock: every change not written yet is withdrawn.
    phone.h.set_foreground(false);
    phone.h.set_foreground(true);
    drop(held);
    assert_eq!(
        queued.join().unwrap(),
        Err(FfiError::Stale {
            reason: "cancelled".into()
        })
    );
    assert!(blocker.join().unwrap().expect("the blocker").control);
    let l = w.desk().wait_terminals("the list", |_| true);
    assert!(!desk_rights(&l, &a).control, "A never went out");
}

/// A refusal of the Daemon reaches the app with its code: a holder at its Link limit.
#[test]
fn daemon_refusals_carry_their_code() {
    let w = World::new();
    let mut desk = w.desk();
    let a = desk.open_agent(&w.home.project("a"), "a");
    let targets: Vec<String> = (0..=ottiri_protocol::agent_control::LINKS_MAX)
        .map(|i| desk.open_agent(&w.home.project(&format!("t{i}")), "t"))
        .collect();
    for t in &targets[..ottiri_protocol::agent_control::LINKS_MAX] {
        desk.request(&ClientMsg::TermRights {
            terminal: a.parse().unwrap(),
            change: RightsChange::LinkAdd {
                target: local(t),
                answer_prompts: false,
            },
        })
        .expect("desktop link");
    }
    let (phone, host) = phone_on(&w);
    let last = targets.last().unwrap().clone();
    phone.rec.wait("the phone sees the full holder", |s| {
        ready(s)
            && s.hosts[0].terminals.iter().any(|t| t.id == last)
            && s.hosts[0].terminals.iter().any(|t| {
                t.id == a
                    && t.rights
                        .as_ref()
                        .is_some_and(|r| r.links.len() == ottiri_protocol::agent_control::LINKS_MAX)
            })
    });
    match change(
        &phone,
        &host,
        &a,
        RightsChangeView::LinkAdd {
            target: last,
            answer_prompts: false,
        },
    ) {
        Err(FfiError::Rights { code, .. }) => assert_eq!(code, "limit_reached"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_older_daemon_is_not_asked() {
    let w = World::with_daemon(|c| {
        c.hide_capabilities = vec![ottiri_protocol::cap::TERM_RIGHTS_MOBILE.into()];
    });
    let mut desk = w.desk();
    let a = desk.open_agent(&w.home.project("a"), "a");
    let (phone, host) = phone_on(&w);
    let s = phone.rec.wait("listed", |s| {
        ready(s) && s.hosts[0].terminals.iter().any(|t| t.id == a)
    });
    let f = s.hosts[0].features.unwrap();
    assert!(f.rights && !f.rights_edit);
    assert_eq!(
        change(&phone, &host, &a, RightsChangeView::Control { on: true }),
        Err(FfiError::Unsupported {
            capability: ottiri_protocol::cap::TERM_RIGHTS_MOBILE.into()
        })
    );
    w.desk()
        .wait_terminals("nothing changed", |l| !desk_rights(l, &a).control);
    // Rights from a Daemon that does not project them for a Mobile are not shown at all.
    let lists = phone.h.snapshot().hosts[0].list_revision;
    desk.request(&ClientMsg::TermRights {
        terminal: a.parse().unwrap(),
        change: RightsChange::Control { on: true },
    })
    .expect("desktop control");
    let s = phone
        .rec
        .wait("the next list", |s| s.hosts[0].list_revision > lists);
    assert!(s.hosts[0].terminals.iter().all(|t| t.rights.is_none()));
}

/// Dismissing the notice of an Artifact only takes the notice away, on every device; the Artifact
/// goes only when the user deletes it.
#[test]
fn dismissing_an_artifact_never_deletes_it() {
    let w = World::new();
    let mut desk = w.desk();
    let dir = w.home.project("web");
    let id = desk.open_agent(&dir, "maker");
    let phone = Phone::new();
    w.pair(&phone);
    phone.connect();
    let page = dir.join("page.html");
    std::fs::write(&page, "<h1>one</h1>").unwrap();
    let claim = w.home.claim_of(&dir, &id);
    let made = Desk::surface(w.srv.as_ref().unwrap())
        .agent_op(
            &claim,
            AgentOp::ArtifactPublish {
                path: page.to_string_lossy().into_owned(),
                title: Some("Report".into()),
                artifact: None,
            },
        )
        .expect("publishes");
    let artifact = made["artifact"].as_str().unwrap().to_string();
    let shown = |s: &RingSnapshot| {
        ready(s).then(|| {
            let of = |t: &ottiri_ffi::TerminalView| t.id == id;
            let t = s.hosts[0].terminals.iter().find(|t| of(t));
            t.map_or(vec![], |t| {
                t.artifacts
                    .iter()
                    .map(|a| (a.id.clone(), a.unseen))
                    .collect()
            })
        })
    };
    let s = phone.rec.wait("the phone sees the notice", |s| {
        shown(s) == Some(vec![(artifact.clone(), true)])
    });
    let host = s.hosts[0].member.sign_key.clone();
    block_on(phone.h.dismiss_artifact(host.clone(), artifact.clone(), 1)).expect("dismisses");
    phone
        .rec
        .wait("the notice is gone, the Artifact is not", |s| {
            shown(s) == Some(vec![(artifact.clone(), false)])
        });
    block_on(phone.h.delete_artifact(host, artifact)).expect("deletes");
    phone
        .rec
        .wait("the Artifact is gone", |s| shown(s) == Some(vec![]));
}
