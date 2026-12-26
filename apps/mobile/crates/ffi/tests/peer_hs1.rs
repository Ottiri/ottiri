//! A Mobile never answers a Daemon's first handshake message (ADR-0012 "Daemons meet as
//! Peers": Peer sessions are Daemon to Daemon). The phone's Sessions have no Acceptor, so a
//! Daemon member's HS1 (v1 or v2) reaches it and gets no answer at all, not even v1's
//! refusal, and the phone stays connected.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;

use common::*;
use ottiri_ffi::store::Store;
use ottiri_ffi::Link;
use ottiri_protocol::ring::noise::{Header, Initiator, Kind, Sid};
use ottiri_protocol::ring::relay::contract;
use ottiri_protocol::ring::relay::{
    CloseReason, ErrorCode, MemberPresence, RingClient, RingClientConfig, RingEvents,
};
use ottiri_protocol::ring::{testing, Role, RosterChain, RosterError, SignKey, SignedRoster};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// What the fake Daemon's Relay connection hears.
#[derive(Default)]
struct Heard {
    from: Mutex<Vec<(SignKey, Vec<u8>)>>,
    errors: Mutex<Vec<String>>,
}

impl RingEvents for Heard {
    fn envelope(&self, from: SignKey, payload: Vec<u8>) {
        self.from.lock().unwrap().push((from, payload));
    }
    fn presence(&self, _: SignKey, _: MemberPresence) {}
    fn roster(&self, _: &SignedRoster) {}
    fn roster_rejected(&self, _: RosterError) {}
    fn error(&self, code: ErrorCode, to: Option<SignKey>, detail: Option<String>) {
        self.errors
            .lock()
            .unwrap()
            .push(format!("{code:?} to {to:?}: {detail:?}"));
    }
    fn closed(&self, _: CloseReason) {}
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

#[test]
fn a_mobile_never_answers_a_daemons_hs1() {
    let relay = Arc::new(relay());
    // A Daemon member whose keys this test holds (no ottiri-host behind it).
    let (desk, daemon) = (contract::keys(), contract::keys());
    let genesis = testing::computer(&relay.url(), now_ms() / 1000, &desk, &daemon);
    let chain = RosterChain::from_chain(vec![genesis]).unwrap();
    let desktop = Arc::new(Desktop::start(&relay, desk, &chain));
    let phone = Phone::new();
    let d = desktop.clone();
    phone
        .h
        .enroll_for_tests("Pixel test", move |keys| {
            d.enroll("Pixel test", Role::Mobile, keys)
        })
        .expect("enrolls");
    phone.connect();
    let chain = desktop.chain();
    let me = Store::new(phone.dir.path().to_path_buf())
        .load_device()
        .unwrap()
        .expect("device.json")
        .sign_key;
    let ring = chain.ring_id().clone();
    wait_until("the phone is online", T, || online(&relay, &ring, &me));

    let heard = Arc::new(Heard::default());
    let client = RingClient::connect(
        RingClientConfig::new(chain.clone(), daemon.clone()),
        heard.clone(),
    )
    .expect("the Daemon member connects");
    wait_until("the Daemon member is online", T, || {
        online(&relay, &ring, &daemon.sign_key())
    });
    let mobile = chain
        .head()
        .member(&me)
        .expect("the phone is listed")
        .clone();

    let mut sent: Vec<Sid> = Vec::new();
    for i in 0..2 {
        let (init, hs1) = Initiator::start(&daemon, &ring, &mobile, now_ms() + i).unwrap();
        sent.push(init.sid());
        client.send(&me, &hs1).expect("the Relay takes the HS1");
    }
    // Longer than the phone's handshake timeout and a Relay round trip.
    std::thread::sleep(Duration::from_secs(2));

    // The phone may open its own session to the Host it lists (an HS1 of its own); it never
    // sends anything else, and nothing under a session id this Daemon chose.
    let answers: Vec<String> = heard
        .from
        .lock()
        .unwrap()
        .iter()
        .filter(|(from, _)| *from == me)
        .filter_map(|(_, env)| {
            let (h, _) = Header::parse(env).ok()?;
            (h.kind != Kind::Hs1 || sent.contains(&h.sid)).then(|| format!("{h:?}"))
        })
        .collect();
    assert!(answers.is_empty(), "the phone answered: {answers:?}");
    // Delivered (no Relay error for the sends), and the phone is still connected.
    assert!(
        heard.errors.lock().unwrap().is_empty(),
        "{:?}",
        heard.errors.lock().unwrap()
    );
    assert!(online(&relay, &ring, &me));
    assert!(matches!(
        phone.rec.last().map(|s| s.link),
        Some(Link::Connected { .. })
    ));
    drop(client);
}
