//! A Host session whose Daemon never sends its `hello` (it dropped the new session, or never
//! took it up) is closed after `Config::hello_timeout` and opened again with the backoff,
//! never left opening.
#![cfg(all(unix, not(any(target_os = "android", target_os = "ios"))))]

mod common;

use common::*;
use ottiri_ffi::HostSession;
use ottiri_host::server::{TestHook, TestPoint};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn a_host_that_never_says_hello_is_opened_again() {
    // While `stall` is set, the Daemon takes each new session from the Relay and then sits on
    // it before its `hello` (for at most 20 s each).
    let stall = Arc::new(AtomicBool::new(false));
    let accepted = Arc::new(AtomicUsize::new(0));
    let (s, a) = (stall.clone(), accepted.clone());
    let hook = TestHook(Arc::new(move |_, p| {
        if p == TestPoint::RelayHostAccepted {
            a.fetch_add(1, Ordering::AcqRel);
            let until = Instant::now() + Duration::from_secs(20);
            while s.load(Ordering::Acquire) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        false
    }));
    let w = World::with_daemon(move |c| c.test_hook = Some(hook.clone()));
    let phone = Phone::with(|c| c.hello_timeout = Duration::from_millis(700));
    w.pair(&phone);
    phone.connect();
    let s = phone.rec.wait("ready", |s| {
        s.hosts
            .first()
            .is_some_and(|h| h.session == HostSession::Ready)
    });
    let epoch = s.hosts[0].session_epoch;

    stall.store(true, Ordering::Release);
    let before = accepted.load(Ordering::Acquire);
    block_on(phone.h.disconnect());
    phone.connect();
    // The session without a `hello` fails: not stuck opening.
    phone.rec.wait("failed without a hello", |s| {
        s.hosts.first().is_some_and(
            |h| matches!(&h.session, HostSession::Failed { reason } if reason == "no hello"),
        )
    });
    // And it is opened again (a second session reaches the Daemon).
    wait_until("opened again", T, || {
        accepted.load(Ordering::Acquire) >= before + 2
    });
    // The Daemon answers again: Ready on a new session.
    stall.store(false, Ordering::Release);
    phone.rec.wait("ready again", |s| {
        s.hosts
            .first()
            .is_some_and(|h| h.session == HostSession::Ready && h.session_epoch > epoch)
    });
}
