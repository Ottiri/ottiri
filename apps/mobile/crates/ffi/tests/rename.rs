//! Renaming a Terminal from the phone, against an in-process Daemon: every Desktop and the
//! phone see the name, clearing restores the automatic name, a bad name or an older Daemon
//! sends nothing.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;

use common::*;
use ottiri_ffi::{check_terminal_name, FfiError, HostSession, RingSnapshot};
use ottiri_protocol::msg::TerminalInfo;
use ottiri_protocol::terminal_meta::custom_title;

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

fn epoch(phone: &Phone) -> u64 {
    phone.rec.last().map_or(0, |s| s.hosts[0].session_epoch)
}

fn rename(phone: &Phone, host: &str, id: &str, name: Option<&str>) -> Result<(), FfiError> {
    block_on(
        phone
            .h
            .rename_terminal(host.into(), id.into(), name.map(String::from), epoch(phone)),
    )
}

fn named(l: &[TerminalInfo], id: &str, want: Option<&str>) -> bool {
    l.iter()
        .any(|t| t.terminal.to_string() == id && custom_title(&t.meta) == want)
}

fn wait_phone_name(phone: &Phone, what: &str, id: &str, want: Option<&str>) {
    phone.rec.wait(what, |s| {
        ready(s)
            && s.hosts[0]
                .terminals
                .iter()
                .any(|t| t.id == id && t.custom_title.as_deref() == want)
    });
}

#[test]
fn rename_and_clear_reach_every_viewer() {
    let w = World::new();
    let mut desk = w.desk();
    let id = desk.open_agent(&w.home.project("web"), "auto title");
    let (phone, host) = phone_on(&w);
    phone.rec.wait("listed, rename offered", |s| {
        ready(s)
            && s.hosts[0].features.is_some_and(|f| f.rename)
            && s.hosts[0].terminals.iter().any(|t| t.id == id)
    });

    rename(&phone, &host, &id, Some("  Review queue ")).expect("renames");
    desk.wait_terminals("the Desktop sees the name", |l| {
        named(l, &id, Some("Review queue"))
    });
    wait_phone_name(&phone, "the phone sees the name", &id, Some("Review queue"));
    let t = phone.rec.last().unwrap().hosts[0]
        .terminals
        .iter()
        .find(|t| t.id == id)
        .cloned()
        .unwrap();
    assert_eq!(
        t.title.as_deref(),
        Some("auto title"),
        "automatic title kept"
    );

    rename(&phone, &host, &id, None).expect("clears");
    desk.wait_terminals("the Desktop sees it cleared", |l| named(l, &id, None));
    wait_phone_name(&phone, "the phone sees it cleared", &id, None);
}

#[test]
fn bad_names_are_refused_before_sending() {
    assert!(matches!(
        check_terminal_name("  ".into()),
        Err(FfiError::InvalidName { reason, max_chars: 256 }) if reason == "blank"
    ));
    assert_eq!(check_terminal_name(" ok ".into()), Ok("ok".into()));

    let w = World::new();
    let mut desk = w.desk();
    let id = desk.open_agent(&w.home.project("web"), "auto");
    let (phone, host) = phone_on(&w);
    phone.rec.wait("listed", |s| {
        ready(s) && s.hosts[0].terminals.iter().any(|t| t.id == id)
    });
    for (name, reason) in [("", "blank"), ("a\nb", "controls")] {
        assert!(matches!(
            rename(&phone, &host, &id, Some(name)),
            Err(FfiError::InvalidName { reason: r, .. }) if r == reason
        ));
    }
    let long = "x".repeat(257);
    assert!(matches!(
        rename(&phone, &host, &id, Some(&long)),
        Err(FfiError::InvalidName { reason, .. }) if reason == "too-long"
    ));
    // Out-of-date session or Terminal: nothing sent.
    assert_eq!(
        block_on(phone.h.rename_terminal(
            host.clone(),
            id.clone(),
            Some("n".into()),
            epoch(&phone) + 1
        )),
        Err(FfiError::Stale {
            reason: "session".into()
        })
    );
    assert_eq!(
        rename(&phone, &host, &uuid::Uuid::new_v4().to_string(), Some("n")),
        Err(FfiError::Stale {
            reason: "terminal".into()
        })
    );
}

#[test]
fn an_older_daemon_is_not_asked() {
    let w = World::with_daemon(|c| {
        c.hide_capabilities = vec![ottiri_protocol::cap::TERM_CUSTOM_TITLE_MOBILE.into()];
    });
    let mut desk = w.desk();
    let id = desk.open_agent(&w.home.project("web"), "auto");
    let (phone, host) = phone_on(&w);
    let s = phone.rec.wait("listed", |s| {
        ready(s) && s.hosts[0].terminals.iter().any(|t| t.id == id)
    });
    assert!(!s.hosts[0].features.unwrap().rename);
    assert_eq!(
        rename(&phone, &host, &id, Some("n")),
        Err(FfiError::Unsupported {
            capability: "term.custom-title.mobile".into()
        })
    );
}
