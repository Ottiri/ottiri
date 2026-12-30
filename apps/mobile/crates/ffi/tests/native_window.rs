//! The phone's side of `apps/desktop/tests/ring.py phone`: the app's own Ring code pairs with
//! the code a native Ottiri window shows, uses an agent session there and is then removed.
//! `OTTIRI_PHONE_DIR` is the folder both sides write their steps to; without it the test is
//! ignored. `OTTIRI_LOCAL_RELAY` is the one of the window.
#![cfg(any(target_os = "linux", windows))]

mod common;

use common::*;
use ottiri_ffi::{AgentState, LiveTerminal, StopOutcome};
use ottiri_ffi::{AsideReason, DeviceStatus, FfiError, PutOutcome};
use ottiri_ffi::{HostSession, LiveEvent, LiveListener, LiveState};
use ottiri_protocol::ring::relay::transport;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(60);

#[derive(Default)]
struct View(Mutex<Vec<LiveState>>);
impl LiveListener for View {
    fn on_event(&self, event: LiveEvent) -> Result<(), FfiError> {
        if let LiveEvent::State { state } = event {
            self.0.lock().unwrap().push(state);
        }
        Ok(())
    }
}

/// The agent works on something slow; the Stop of the phone ends that turn.
fn stops(phone: &Phone, live: &LiveTerminal, host: &str, id: &str, epoch: u64) {
    let status = || {
        let last = phone.rec.last()?;
        let host = last.hosts.iter().find(|h| h.member.sign_key == host)?;
        let t = host.terminals.iter().find(|t| t.id == id)?;
        Some((t.agent_status?, t.status_at_ms?))
    };
    let is = |s: AgentState| status().is_some_and(|it| it.0 == s);
    let stop = |at| block_on(phone.h.stop_agent(host.into(), id.into(), at, epoch)).unwrap();
    wait_until("the first answer", WAIT, || is(AgentState::Finished));
    let idle = status().unwrap().1;
    assert_eq!(stop(idle), StopOutcome::NotWorking);
    assert!(live.input("slow, from the phone".into(), None, epoch));
    std::thread::sleep(Duration::from_millis(600));
    assert!(live.input("\r".into(), None, epoch));
    wait_until("work", WAIT, || is(AgentState::Working));
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(stop(idle), StopOutcome::NotWorking);
    assert_eq!(stop(status().unwrap().1), StopOutcome::Asked);
    wait_until("the end of the work", Duration::from_secs(3), || {
        is(AgentState::Finished)
    });
}

#[test]
#[ignore = "needs OTTIRI_PHONE_DIR and a native window"]
fn a_phone_joins_through_the_window_uses_an_agent_and_is_removed() {
    let dir = std::env::var_os("OTTIRI_PHONE_DIR").expect("OTTIRI_PHONE_DIR");
    let dir = std::path::PathBuf::from(dir);
    let relay = std::env::var_os(transport::LOCAL_RELAY_ENV).expect("OTTIRI_LOCAL_RELAY");
    transport::restrict_to_local_relay(&relay).unwrap();
    let step = |name: &str| std::fs::write(dir.join(name), "").unwrap();
    let offer = std::fs::read_to_string(dir.join("offer")).unwrap();
    let phone = Phone::new();
    phone.pair(offer.trim()).expect("pairs");
    phone.connect();
    step("paired");
    // What a purchase in the app brings.
    if let Ok(token) = std::fs::read_to_string(dir.join("subscription")) {
        wait_until("the subscription is accepted", WAIT, || {
            let put = block_on(phone.h.put_entitlement(token.clone())).unwrap();
            put == PutOutcome::Stored
        });
    }

    let ready = |h: &&ottiri_ffi::HostView| {
        h.session == HostSession::Ready && !h.stale && !h.terminals.is_empty()
    };
    wait_until("the window's Host lists its agent", WAIT, || {
        let last = phone.rec.last();
        last.is_some_and(|s| s.hosts.iter().any(|h| ready(&h)))
    });
    let last = phone.rec.last().unwrap();
    let host = last.hosts.iter().find(ready).unwrap();
    let view = Arc::new(View::default());
    let live = phone
        .h
        .open_live(
            host.member.sign_key.clone(),
            host.terminals[0].id.clone(),
            view.clone(),
        )
        .expect("open_live");
    wait_until("live", WAIT, || {
        view.0.lock().unwrap().contains(&LiveState::Live)
    });
    assert!(live.input("asked from the phone".into(), None, host.session_epoch));
    std::thread::sleep(Duration::from_millis(600));
    assert!(live.input("\r".into(), None, host.session_epoch));
    step("typed");
    if dir.join("stop").exists() {
        let (key, id) = (&host.member.sign_key, &host.terminals[0].id);
        stops(&phone, &live, key, id, host.session_epoch);
        step("stopped");
    }

    wait_until("the phone was removed", WAIT, || {
        let status = phone.h.status();
        let notice = match &status {
            DeviceStatus::Unpaired { notice, .. } => notice.as_ref(),
            _ => None,
        };
        notice.is_some_and(|n| n.reason == AsideReason::Removed)
    });
    step("removed");
}
