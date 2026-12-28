//! Properties of agents' Ring operations that fixed bugs left behind.

use super::super::property_kit::{agent, bench, few, id, list, Bench};
use super::*;
use proptest::prelude::*;

fn member() -> RemovalMember {
    RemovalMember {
        key: "device-key".into(),
        name: "laptop".into(),
        role: "daemon".into(),
        kind: "daemon".into(),
    }
}

/// A Terminal with Control that asked to remove a device, `left_ms` before the time for it ends.
fn asked(left_ms: i64) -> (Bench, Arc<Terminal>) {
    let b = bench();
    let t = list(&b.d, id(0), agent("claude", None));
    let expires_at_ms = now_ms().saturating_add_signed(left_ms);
    let mut r = t.rights();
    r.control = true;
    r.requests.push(RightRequest {
        id: id(1),
        right: RequestedRight::RingRemove {
            member: member(),
            enrollment: "enrollment".into(),
            ring: "ring".into(),
            expires_at_ms,
            removal: id(2),
        },
        reason: None,
        at_ms: now_ms(),
    });
    t.set_rights(r);
    let removal = Removal {
        id: id(2),
        requester: id(0),
        run: t.run,
        request: id(1),
        member: member(),
        enrollment: "enrollment".into(),
        ring: "ring".into(),
        expires_at_ms,
        phase: RemovalPhase::Pending,
        version: None,
        error: None,
        op: None,
        commit_by_ms: 0,
        ended: None,
    };
    let table = &b.d.agent_ops.ring_admin.removals;
    table.lock().unwrap().insert(id(2), removal);
    (b, t)
}

fn grant(b: &Bench) -> Option<Claim> {
    let reg = b.d.reg.lock().unwrap();
    let c = RightsChange::Grant {
        request: id(1),
        target: None,
        answer_prompts: false,
    };
    removal_grant(
        &b.d,
        &reg,
        Role::Desktop,
        Ingress::InProcess,
        None,
        id(0),
        &c,
    )
}

/// What a person or the requester did before the grant, or between the grant and the removal.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Meanwhile {
    Nothing,
    ControlOff,
    Relaunched,
    Closing,
}

fn meanwhile() -> impl Strategy<Value = Meanwhile> {
    prop::sample::select(vec![
        Meanwhile::Nothing,
        Meanwhile::ControlOff,
        Meanwhile::Relaunched,
        Meanwhile::Closing,
    ])
}

fn happen(b: &Bench, t: &Arc<Terminal>, m: Meanwhile) {
    match m {
        Meanwhile::Nothing => {}
        Meanwhile::ControlOff => {
            let mut r = t.rights();
            r.control = false;
            t.set_rights(r);
        }
        Meanwhile::Relaunched => list(&b.d, id(0), agent("claude", None)).set_rights(t.rights()),
        Meanwhile::Closing => t.set_close_intent(true),
    }
}

proptest! {
    #![proptest_config(few(64))]
    /// Bug: a removal could be granted twice, after its time, or for an agent that had lost
    /// Control or been started again since it asked.
    #[test]
    fn a_removal_is_granted_once_in_time_and_for_the_one_that_asked(
        late: bool, before in meanwhile(), again in 1usize..4,
    ) {
        let (b, t) = asked(if late { -5 } else { 60_000 });
        happen(&b, &t, before);
        let first = grant(&b).expect("a removal");
        prop_assert_eq!(first.is_ok(), !late && before == Meanwhile::Nothing);
        for _ in 0..again {
            prop_assert!(!grant(&b).is_some_and(|c| c.is_ok()));
        }
        let r = b.d.reg.lock().unwrap().terminals[&id(0)].rights();
        prop_assert!(r.requests.is_empty());
        let end = r.answered.last().unwrap();
        prop_assert_eq!(end.state == RequestState::Given, first.is_ok());
        // A refusal says what came of it, unless its time was over.
        prop_assert_eq!(end.outcome.is_some(), first.is_err() && !late);
    }

    /// Bug: the app removed a device after the person's approval had run out, or after Control had
    /// been taken away. Right before it acts it asks, and the answer never lasts past the approval.
    #[test]
    fn the_last_check_never_outlasts_the_approval(
        left_ms in -3_000i64..6_000, meantime in meanwhile(), same_window: bool,
    ) {
        let (b, t) = asked(600_000);
        prop_assert!(grant(&b).unwrap().is_ok());
        let op = id(3);
        let ra = &b.d.agent_ops.ring_admin;
        ra.register(op, 4, Want::Answer("removed"));
        let end = now_ms().saturating_add_signed(left_ms);
        {
            let mut table = ra.removals.lock().unwrap();
            let r = table.get_mut(&id(2)).unwrap();
            (r.op, r.commit_by_ms) = (Some(op), end);
        }
        happen(&b, &t, meantime);
        let lease = check(&b.d, if same_window { 4 } else { 5 }, op);
        let now = now_ms();
        match lease {
            Ok(ms) => {
                prop_assert!(same_window && meantime == Meanwhile::Nothing && left_ms > 0);
                prop_assert!(ms <= CHECK_LEASE_MS && ms <= left_ms as u64);
            }
            Err(_) => prop_assert!(!same_window || meantime != Meanwhile::Nothing || now >= end),
        }
    }

    /// Bug: an answer of another window, of another kind or a second one was taken as the answer
    /// to an operation.
    #[test]
    fn an_answer_counts_once_from_the_window_that_was_asked(
        wants_nonce: bool,
        steps in prop::collection::vec((0u64..3, 0usize..3, 0usize..2, prop::bool::weighted(0.15)), 1..12),
    ) {
        let b = bench();
        let ra = &b.d.agent_ops.ring_admin;
        ra.register(id(0), 1, if wants_nonce { Want::Nonce } else { Want::Answer("removed") });
        let (mut taken, mut gone) = (None, false);
        for (conn, kind, op, ends) in steps {
            if ends {
                closed(&b.d, conn);
                gone |= conn == 1;
                continue;
            }
            let answer = match kind {
                0 => RingAdminOutcome::Nonce { nonce: "n".into() },
                1 => RingAdminOutcome::Removed { version: 3 },
                _ => RingAdminOutcome::Refused { code: "busy".into(), detail: None },
            };
            let fits = if wants_nonce { kind == 0 } else { kind > 0 };
            let ok = result(&b.d, conn, id(op), answer.clone()).is_ok();
            prop_assert_eq!(ok, conn == 1 && op == 0 && fits && taken.is_none() && !gone);
            if ok {
                taken = Some(answer);
            }
        }
        match ra.wait(id(0), Instant::now(), &AtomicBool::new(false)) {
            Waited::Outcome(o) => prop_assert_eq!(Some(o), taken),
            Waited::Gone => prop_assert!(gone && taken.is_none()),
            Waited::Timeout => prop_assert!(!gone && taken.is_none()),
        }
    }

    /// Bug: two requests to remove a device, made at the same time, both waited for the person.
    #[test]
    fn a_terminal_has_one_removal_waiting(tries in 1usize..4, other in 0usize..5) {
        let b = bench();
        let t = list(&b.d, id(0), agent("claude", None));
        // The thread that ends old removals is not needed here.
        b.d.agent_ops.ring_admin.expiry.store(true, Ordering::SeqCst);
        let mut r = t.rights();
        for n in 0..other {
            let right = RequestedRight::Control;
            r.requests.push(RightRequest { id: id(10 + n), right, reason: None, at_ms: now_ms() });
        }
        t.set_rights(r);
        let reg = b.d.reg.lock().unwrap();
        for n in 0..tries {
            let res = Resolved { member: member(), enrollment: "e".into(), ring: "r".into() };
            let done = request_removal(&b.d, &reg, &t, t.run, res, None);
            let room = other < ottiri_protocol::agent_control::REQUESTS_MAX;
            prop_assert_eq!(done.is_ok(), n == 0 && room);
        }
    }
}

proptest! {
    /// Bug: what the app answered was passed on and logged as it was, and it could hold the words of
    /// a Device Code. Only known codes are named, and none of the app's own words.
    #[test]
    fn a_refusal_of_the_app_is_never_quoted(code in "[a-z]{4,8}( [a-z]{4,8}){1,7}|secret_[a-z]{5}") {
        prop_assert_eq!(desktop_code(&code), "other");
        prop_assert!(!refused(&code).wire().contains(&code));
    }

    /// Bug: wrong Device Codes could be tried without end, and one agent's tries did not count for
    /// the Daemon. Another approval also ran while one was under way.
    #[test]
    fn wrong_codes_are_limited_per_terminal_and_per_daemon(
        tries in prop::collection::vec((prop::option::of(0usize..3), any::<bool>()), 1..12),
    ) {
        let ra = RingAdmin::default();
        let mut wrong = Vec::new();
        for (who, refused) in tries {
            let key = who.map(id);
            let own = wrong.iter().filter(|w| **w == who).count();
            match ra.admit_approve(key) {
                Ok(_slot) => {
                    prop_assert!(wrong.len() < APPROVE_FAILURES_PER_DAEMON_MINUTE as usize);
                    prop_assert!(who.is_none() || own < APPROVE_FAILURES_PER_TERMINAL as usize);
                    prop_assert!(ra.admit_approve(Some(id(9))).is_err());
                }
                Err(e) => {
                    prop_assert_eq!(e.code, ErrorCode::RateLimited);
                    prop_assert!(wrong.len() >= APPROVE_FAILURES_PER_DAEMON_MINUTE as usize);
                    continue;
                }
            }
            if refused {
                ra.approve_failed(key);
                wrong.push(who);
            }
        }
    }

    /// Bug: a removal whose outcome was not known was shown as failed.
    #[test]
    fn an_unknown_outcome_is_shown_as_unknown(code in prop::sample::select(DESKTOP_CODES.to_vec())) {
        let e = refused(code);
        let out = outcome_of(Err(&e));
        prop_assert_eq!(out.state == OutcomeState::Uncertain, code == "uncertain");
        prop_assert_ne!(out.state, OutcomeState::Removed);
    }
}
