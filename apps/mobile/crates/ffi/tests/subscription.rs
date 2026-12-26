//! Subscriptions seen from the phone: a Hosted Relay limits the Ring
//! until a Hosted entitlement token is put, the phone never downgrades the Relay's slot,
//! caches verified tokens (`entitlement.json`) and puts them on a connection that lacks them,
//! and shows the quota notice.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;

use common::*;
use ottiri_ffi::store::ENTITLEMENT_FILE;
use ottiri_ffi::{
    ApnsEnvironment, FfiError, GatewayPlatform, GatewayProof, GatewayRegistration, HostSession,
    Link, OwnEntitlement, PutOutcome, RelayNotice, RingSnapshot, StoreDates, Tier,
};
use ottiri_protocol::ring::entitlement::Tier as T2;

fn paired(w: &World, gw: Option<&Gateway>) -> Phone {
    let phone = Phone::new();
    if let Some(g) = gw {
        phone.h.set_gateway_keys(vec![g.x()]).unwrap();
    }
    w.pair(&phone);
    phone
}

fn put(p: &Phone, token: &str) -> PutOutcome {
    block_on(p.h.put_entitlement(token.to_string())).expect("put_entitlement")
}

fn limited(s: &RingSnapshot) -> bool {
    matches!(s.link, Link::Connected { limited: true })
}

fn unlimited(s: &RingSnapshot) -> bool {
    matches!(s.link, Link::Connected { limited: false })
}

fn slot_is(p: &Phone, token: &str) -> bool {
    p.h.snapshot().entitlement.is_some_and(|e| e.token == token)
}

#[test]
fn hosted_ring_limited_until_token_then_inbox_fills() {
    let gw = Gateway::new();
    let w = World::on(hosted_relay(Some(&gw), None));
    let cwd = w.home.project("p");
    let t1 = w.desk().open_agent(&cwd, "first");
    let phone = paired(&w, Some(&gw));
    phone.connect();
    let s = phone.rec.wait("limited", limited);
    assert!(s.relay_hosted, "a limited link is a Hosted Relay");
    assert!(s.entitlement.is_none());
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(
        phone
            .h
            .snapshot()
            .hosts
            .iter()
            .all(|h| h.session != HostSession::Ready),
        "no Host session while limited"
    );
    let tok = gw.token(&w.ring_id(), T2::Hosted, 3600);
    assert_eq!(put(&phone, &tok), PutOutcome::Stored);
    let s = phone
        .rec
        .wait("unlimited, the host ready with its terminal", |s| {
            unlimited(s)
                && s.hosts.first().is_some_and(|h| {
                    h.session == HostSession::Ready && h.terminals.iter().any(|t| t.id == t1)
                })
        });
    let e = s.entitlement.expect("the entitlement shows");
    assert_eq!(e.token, tok);
    assert_eq!(e.tier, Tier::Hosted);
    assert_eq!(e.purchase_ref, "ios:2000000000001");
    assert!(e.verified && !e.expired);
    assert_eq!(e.hosted_until, Some(e.expires_at));
    assert_eq!(s.ring_id.as_deref(), Some(w.ring_id().as_str()));
}

#[test]
fn second_phone_sees_token_without_buying() {
    let gw = Gateway::new();
    let w = World::on(hosted_relay(Some(&gw), None));
    let a = paired(&w, Some(&gw));
    a.connect();
    a.rec.wait("limited", limited);
    let tok = gw.token(&w.ring_id(), T2::Hosted, 3600);
    assert_eq!(put(&a, &tok), PutOutcome::Stored);
    let b = paired(&w, Some(&gw));
    b.connect();
    let s = b.rec.wait("b unlimited with the token", |s| {
        unlimited(s) && s.entitlement.as_ref().is_some_and(|e| e.token == tok)
    });
    let e = s.entitlement.unwrap();
    assert!(e.verified);
    assert_eq!(e.tier, Tier::Hosted);
    // B never bought, but it keeps the token (a refresh proof for later).
    assert!(b.path(ENTITLEMENT_FILE).exists());
}

#[test]
fn push_token_never_replaces_hosted_and_later_hosted_replaces() {
    let gw = Gateway::new();
    let w = World::on(hosted_relay(Some(&gw), None));
    let phone = paired(&w, Some(&gw));
    phone.connect();
    phone.rec.wait("limited", limited);
    let ring = w.ring_id();
    let hosted = gw.token(&ring, T2::Hosted, 3600);
    assert_eq!(put(&phone, &hosted), PutOutcome::Stored);
    phone
        .rec
        .wait("unlimited", |s| unlimited(s) && slot_is(&phone, &hosted));
    // A Push token that lasts longer is still worse.
    let push = gw.token(&ring, T2::Push, 7 * 24 * 3600);
    assert_eq!(put(&phone, &push), PutOutcome::KeptBetter);
    // So is an equal one.
    assert_eq!(put(&phone, &hosted), PutOutcome::KeptBetter);
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(unlimited(&phone.h.snapshot()));
    assert!(slot_is(&phone, &hosted));
    // A later Hosted one replaces it.
    let later = gw.token(&ring, T2::Hosted, 7200);
    assert_eq!(put(&phone, &later), PutOutcome::Stored);
    phone.rec.wait("the later token", |s| {
        s.entitlement.as_ref().is_some_and(|e| e.token == later)
    });
}

#[test]
fn token_for_other_ring_refused_locally() {
    let gw = Gateway::new();
    let w = World::on(hosted_relay(Some(&gw), None));
    let phone = paired(&w, Some(&gw));
    phone.connect();
    phone.rec.wait("limited", limited);
    let mine = gw.token(&w.ring_id(), T2::Hosted, 3600);
    assert_eq!(put(&phone, &mine), PutOutcome::Stored);
    phone.rec.wait("unlimited", unlimited);
    let other =
        ottiri_protocol::ring::RingId::parse("0therRingAbCdEfGhIjKlMnOpQrStUvWxYz0123456").unwrap();
    let foreign = gw.token(&other, T2::Hosted, 99_999);
    assert_eq!(
        put(&phone, &foreign),
        PutOutcome::Invalid {
            reason: "ring_mismatch".into()
        }
    );
    assert_eq!(
        put(&phone, "oet1.garbage"),
        PutOutcome::Invalid {
            reason: "malformed".into()
        }
    );
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(slot_is(&phone, &mine));
    assert!(unlimited(&phone.h.snapshot()));
}

#[test]
fn unknown_kid_token_put_unverified() {
    let gw = Gateway::new();
    let rogue = Gateway::new();
    let w = World::on(hosted_relay(Some(&gw), None));
    let phone = paired(&w, Some(&gw));
    phone.connect();
    phone.rec.wait("limited", limited);
    let bad = rogue.token(&w.ring_id(), T2::Hosted, 99_999);
    assert_eq!(
        put(&phone, &bad),
        PutOutcome::Refused {
            detail: "unknown_kid".into()
        }
    );
    // Never cached, never shown.
    assert!(phone.h.snapshot().entitlement.is_none());
    assert!(!phone.path(ENTITLEMENT_FILE).exists());
    // A phone that does not know the gateway's key shows a good token unverified.
    let good = gw.token(&w.ring_id(), T2::Hosted, 3600);
    assert_eq!(put(&phone, &good), PutOutcome::Stored);
    let b = paired(&w, None);
    b.connect();
    let s = b.rec.wait("b sees the slot", |s| s.entitlement.is_some());
    let e = s.entitlement.unwrap();
    assert!(!e.verified);
    // Unverified, it still tells when Hosted coverage ends.
    assert_eq!(e.hosted_until, Some(e.expires_at));
    assert!(!b.path(ENTITLEMENT_FILE).exists());
}

#[test]
fn expiry_limits_again_and_the_cache_survives_a_restart() {
    let gw = Gateway::new();
    let w = World::on(hosted_relay(Some(&gw), None));
    let phone = paired(&w, Some(&gw));
    phone.connect();
    phone.rec.wait("limited", limited);
    // Long enough for the Host session to be Ready on a loaded machine; the wait below runs
    // to the expiry itself.
    let exp = now_s() + 8;
    let tok = gw.token(&w.ring_id(), T2::Hosted, 8);
    assert_eq!(put(&phone, &tok), PutOutcome::Stored);
    let s = phone.rec.wait("ready", |s| {
        unlimited(s)
            && s.hosts
                .first()
                .is_some_and(|h| h.session == HostSession::Ready)
    });
    let host = s.hosts[0].member.sign_key.clone();
    wait_until(
        "the token expired",
        std::time::Duration::from_secs(20),
        || now_s() > exp,
    );
    // An envelope after the expiry is refused, and the link turns limited.
    let _ = block_on(phone.h.list_projects(host));
    let s = phone.rec.wait("limited again", limited);
    let e = phone
        .h
        .snapshot()
        .entitlement
        .expect("the expired token stays");
    assert_eq!(e.token, tok);
    assert!(e.expired && e.verified);
    drop(s);
    let phone = phone.restart(|_| {});
    phone.h.set_gateway_keys(vec![gw.x()]).unwrap();
    let e = phone
        .h
        .snapshot()
        .entitlement
        .expect("cached across a restart");
    assert_eq!(e.token, tok);
    assert!(e.expired);
}

#[test]
fn not_connected_put_goes_on_the_next_connection() {
    let gw = Gateway::new();
    let w = World::on(hosted_relay(Some(&gw), None));
    let phone = paired(&w, Some(&gw));
    let tok = gw.token(&w.ring_id(), T2::Hosted, 3600);
    assert_eq!(put(&phone, &tok), PutOutcome::NotConnected);
    assert!(phone.path(ENTITLEMENT_FILE).exists());
    // Restarted (a Relay that never saw it, from this phone's view): the cached token goes
    // on the connection, which turns unlimited without another put.
    let phone = phone.restart(|_| {});
    phone.h.set_gateway_keys(vec![gw.x()]).unwrap();
    phone.connect();
    phone.rec.wait("unlimited from the cache", |s| {
        unlimited(s) && s.entitlement.as_ref().is_some_and(|e| e.token == tok)
    });
    // An equal token is not put again.
    assert_eq!(put(&phone, &tok), PutOutcome::KeptBetter);
}

#[test]
fn quota_notice_from_entitlement_put_refusals() {
    // A self-hosted Relay with a quota: well-formed tokens are stored unverified.
    let gw = Gateway::new();
    let w = World::on(hosted_relay(None, Some(400)));
    let phone = paired(&w, Some(&gw));
    phone.connect();
    phone.rec.wait("connected", unlimited);
    let ring = w.ring_id();
    let mut refused = None;
    for i in 0..2000 {
        // Each one later than the last, so none is held back.
        let tok = gw.token(&ring, T2::Push, 3600 + i);
        match put(&phone, &tok) {
            PutOutcome::Stored => {}
            // Once the Ring is out of quota the Relay closes connections that keep sending
            // (the Host sessions' traffic, too): put again once connected.
            PutOutcome::NotConnected => {
                phone.rec.wait("connected again", |s| {
                    matches!(s.link, Link::Connected { .. })
                });
            }
            other => {
                refused = Some(other);
                break;
            }
        }
    }
    assert_eq!(
        refused,
        Some(PutOutcome::Refused {
            detail: "quota".into()
        })
    );
    let s = phone.rec.wait("the quota notice", |s| s.notice.is_some());
    let Some(RelayNotice::Quota { reset_at }) = s.notice else {
        unreachable!()
    };
    assert_eq!(reset_at, (now_s() / 86_400 + 1) * 86_400);
}

#[test]
fn quota_notice_from_a_connect_refused_for_quota() {
    // Phone A pairs and stays offline while phone B joins: A's chain is behind the Relay's,
    // so its connect needs the Roster catch-up. B uses up the Ring's quota first.
    let w = World::on(hosted_relay(None, Some(400)));
    let a = paired(&w, None);
    let b = paired(&w, None);
    b.connect();
    b.rec.wait("connected", unlimited);
    let gw = Gateway::new();
    let ring = w.ring_id();
    let mut out = false;
    for i in 0..2000 {
        let tok = gw.token(&ring, T2::Push, 3600 + i);
        match put(&b, &tok) {
            PutOutcome::Stored => {}
            PutOutcome::NotConnected => {
                b.rec.wait("connected again", |s| {
                    matches!(s.link, Link::Connected { .. })
                });
            }
            _ => {
                out = true;
                break;
            }
        }
    }
    assert!(out, "the quota was never used up");
    a.connect();
    let s = a.rec.wait("the quota notice", |s| s.notice.is_some());
    assert!(
        !matches!(s.link, Link::Connected { .. }),
        "the connect was refused: {:?}",
        s.link
    );
    let Some(RelayNotice::Quota { reset_at }) = s.notice else {
        unreachable!()
    };
    assert_eq!(reset_at, (now_s() / 86_400 + 1) * 86_400);
}

#[test]
fn relay_hosted_flag() {
    let w = World::new();
    let phone = paired(&w, None);
    phone.connect();
    let s = phone.rec.wait("connected", unlimited);
    assert!(!s.relay_hosted, "a self-hosted Relay with no limit");
    phone.h.set_hosted_relay_url(w.relay.url());
    phone.rec.wait("hosted by its URL", |s| s.relay_hosted);
    phone
        .h
        .set_hosted_relay_url("wss://relay.example.org".into());
    phone.rec.wait("not hosted again", |s| !s.relay_hosted);
}

#[test]
fn forget_wipes_entitlement_cache() {
    let gw = Gateway::new();
    let w = World::on(hosted_relay(Some(&gw), None));
    let phone = paired(&w, Some(&gw));
    let tok = gw.token(&w.ring_id(), T2::Hosted, 3600);
    assert_eq!(put(&phone, &tok), PutOutcome::NotConnected);
    assert!(phone.path(ENTITLEMENT_FILE).exists());
    block_on(phone.h.forget()).unwrap();
    assert!(!phone.path(ENTITLEMENT_FILE).exists());
    let s = phone.h.snapshot();
    assert!(s.entitlement.is_none() && s.ring_id.is_none());
}

#[test]
fn gateway_keys_set_while_connected() {
    let gw = Gateway::new();
    let w = World::on(hosted_relay(Some(&gw), None));
    let phone = paired(&w, None);
    phone.connect();
    phone.rec.wait("limited", limited);
    let tok = gw.token(&w.ring_id(), T2::Hosted, 3600);
    assert_eq!(put(&phone, &tok), PutOutcome::Stored);
    let s = phone
        .rec
        .wait("unverified slot", |s| s.entitlement.is_some());
    assert!(!s.entitlement.unwrap().verified);
    // Connected, with a slot: setting the keys reads it again (and must not deadlock).
    let (tx, rx) = std::sync::mpsc::channel();
    let h = phone.h.clone();
    let x = gw.x();
    std::thread::spawn(move || {
        let _ = tx.send(h.set_gateway_keys(vec![x]));
    });
    rx.recv_timeout(T)
        .expect("set_gateway_keys returns")
        .unwrap();
    phone.rec.wait("verified now", |s| {
        s.entitlement.as_ref().is_some_and(|e| e.verified)
    });
    assert!(phone.path(ENTITLEMENT_FILE).exists());
}

// ---- ADR-0010: the signed registration and this phone's own entitlement ------------------

fn own(r: &str, tier: Tier, until: u64, store: bool) -> OwnEntitlement {
    OwnEntitlement {
        entitlement_ref: r.to_string(),
        tier,
        entitled_until: until,
        lifetime: false,
        store_purchase: store,
        subscription: store.then_some(StoreDates {
            expires_at: until,
            auto_renew: true,
        }),
    }
}

fn my_key(p: &Phone) -> String {
    p.h.snapshot().me.expect("paired").sign_key
}

fn sign(
    p: &Phone,
    ring: &str,
    platform: GatewayPlatform,
    token: Option<&str>,
    env: Option<ApnsEnvironment>,
    at: u64,
    proof: GatewayProof,
) -> Result<GatewayRegistration, FfiError> {
    block_on(p.h.gateway_request(
        ring.to_string(),
        platform,
        token.map(str::to_string),
        env,
        at,
        proof,
    ))
}

fn grant_request(p: &Phone, ring: &str) -> Result<GatewayRegistration, FfiError> {
    sign(
        p,
        ring,
        GatewayPlatform::Android,
        None,
        None,
        now_s(),
        GatewayProof::Grant,
    )
}

/// The FFI call's output for the inputs of every shared vector (the gateway's own file):
/// the request is the vector's, byte for byte, but for the Ring id; the signature verifies
/// over `register_message`; the chain is this phone's stored one, version 1 first.
#[test]
fn gateway_request_matches_the_gateway_vectors_and_verifies() {
    use ottiri_protocol::ring::gateway::{register_message, REGISTER_CONTEXT};
    use ottiri_protocol::ring::{b64, verify, SignKey, Signature};
    use serde_json::Value;
    let w = World::new();
    let phone = paired(&w, None);
    let ring = w.ring_id().as_str().to_string();
    let me = my_key(&phone);
    let file: Value = serde_json::from_str(include_str!("data/gateway-register-v2.json")).unwrap();
    assert_eq!(file["context"], REGISTER_CONTEXT);
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 4);
    let stored: Value =
        serde_json::from_slice(&std::fs::read(phone.path(ottiri_ffi::store::RING_FILE)).unwrap())
            .unwrap();
    let s = |v: &Value| v.as_str().unwrap().to_string();
    for c in cases {
        let name = c["name"].as_str().unwrap();
        let json = c["requestJson"].as_str().unwrap();
        let wire: Value = serde_json::from_str(json).unwrap();
        let p = &wire["proof"];
        let proof = match p["type"].as_str().unwrap() {
            "appstore" => GatewayProof::AppStore {
                signed_transaction: s(&p["signedTransaction"]),
            },
            "play" => GatewayProof::Play {
                purchase_token: s(&p["purchaseToken"]),
            },
            "grant" => GatewayProof::Grant,
            "hosted" => GatewayProof::Hosted {
                token: s(&p["token"]),
            },
            other => panic!("unknown proof {other}"),
        };
        let r = sign(
            &phone,
            &ring,
            if wire["platform"] == "ios" {
                GatewayPlatform::Ios
            } else {
                GatewayPlatform::Android
            },
            wire.get("deviceToken").and_then(Value::as_str),
            wire.get("apnsEnv").map(|e| {
                if e == "production" {
                    ApnsEnvironment::Production
                } else {
                    ApnsEnvironment::Development
                }
            }),
            wire["at"].as_u64().unwrap(),
            proof,
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(r.ring_id, ring, "{name}");
        assert_eq!(r.sign_key, me, "{name}");
        // The vector's request with this Ring's id in place of the vector's.
        let expected = json.replace(wire["ringId"].as_str().unwrap(), &ring);
        let sent = String::from_utf8(b64::decode(&r.request).unwrap()).unwrap();
        assert_eq!(sent, expected, "{name}");
        assert_eq!(
            b64::encode(sent.as_bytes()),
            r.request,
            "{name}: canonical b64u"
        );
        let sig = Signature::parse(&r.sig).unwrap();
        let key = SignKey::parse(&r.sign_key).unwrap();
        assert!(
            verify(&key, &register_message(&r.request), &sig),
            "{name}: the signature verifies"
        );
        assert!(
            !verify(&key, r.request.as_bytes(), &sig),
            "{name}: only with the context"
        );
        let tokens: Vec<String> = stored["tokens"].as_array().unwrap().iter().map(s).collect();
        assert!(!tokens.is_empty());
        assert_eq!(r.rosters, tokens, "{name}: the whole stored chain");
    }
    // An APNs environment without a device token, or on Android, is left out.
    let r = sign(
        &phone,
        &ring,
        GatewayPlatform::Android,
        Some("fcm:t"),
        Some(ApnsEnvironment::Development),
        7,
        GatewayProof::Grant,
    )
    .unwrap();
    let sent: Value = serde_json::from_slice(&b64::decode(&r.request).unwrap()).unwrap();
    assert!(sent.get("apnsEnv").is_none());
}

#[test]
fn gateway_request_is_only_for_the_current_ring() {
    let w = World::new();
    let other = World::new();
    let phone = paired(&w, None);
    let ring = w.ring_id().as_str().to_string();
    // Another Ring's id (a snapshot from before a new pairing): refused, nothing signed.
    assert!(matches!(
        grant_request(&phone, other.ring_id().as_str()),
        Err(FfiError::Stale { reason }) if reason == "ring-changed"
    ));
    assert!(grant_request(&phone, &ring).is_ok());
    // Forgotten: nothing to sign with.
    block_on(phone.h.forget()).unwrap();
    assert_eq!(grant_request(&phone, &ring), Err(FfiError::NotPaired));
    // Paired again, into the other Ring, with new keys: the old Ring is refused, the new
    // one is signed with the new key and carries the new chain.
    other.pair(&phone);
    assert!(matches!(
        grant_request(&phone, &ring),
        Err(FfiError::Stale { reason }) if reason == "ring-changed"
    ));
    let r = grant_request(&phone, other.ring_id().as_str()).unwrap();
    assert_eq!(r.ring_id, other.ring_id().as_str());
    assert_eq!(r.sign_key, my_key(&phone));
    // An unpaired phone has none.
    assert_eq!(
        grant_request(&Phone::new(), &ring),
        Err(FfiError::NotPaired)
    );
}

/// A phone whose registration pauses once its keys and chain are taken (`GatewaySigning`),
/// and which reports every invalidation (`Invalidated`: a Forget, a disconnect or a dispose
/// bumped the generation, on the caller's thread).
struct Paused {
    phone: Phone,
    ring: String,
    at_signing: std::sync::mpsc::Receiver<()>,
    go: std::sync::mpsc::Sender<()>,
    invalidated: std::sync::mpsc::Receiver<()>,
}

fn paused_at_signing(w: &World) -> Paused {
    use std::sync::mpsc::channel;
    use std::sync::{Arc, Mutex};
    let (at_tx, at_signing) = channel::<()>();
    let (go, go_rx) = channel::<()>();
    let (inv_tx, invalidated) = channel::<()>();
    let (at_tx, go_rx, inv_tx) = (Mutex::new(at_tx), Mutex::new(go_rx), Mutex::new(inv_tx));
    let phone = Phone::with(move |c| {
        c.hook = Some(Arc::new(move |p| match p {
            ottiri_ffi::Phase::GatewaySigning => {
                let _ = at_tx.lock().unwrap().send(());
                let _ = go_rx.lock().unwrap().recv_timeout(T);
            }
            ottiri_ffi::Phase::Invalidated => {
                let _ = inv_tx.lock().unwrap().send(());
            }
            _ => {}
        }));
    });
    w.pair(&phone);
    Paused {
        phone,
        ring: w.ring_id().as_str().to_string(),
        at_signing,
        go,
        invalidated,
    }
}

impl Paused {
    /// Starts a registration and waits until it holds its keys and chain.
    fn start(&self) -> std::thread::JoinHandle<Result<GatewayRegistration, FfiError>> {
        let (h, ring) = (self.phone.h.clone(), self.ring.clone());
        while self.invalidated.try_recv().is_ok() {}
        let t = std::thread::spawn(move || {
            block_on(h.gateway_request(
                ring,
                GatewayPlatform::Ios,
                None,
                None,
                now_s(),
                GatewayProof::Grant,
            ))
        });
        self.at_signing.recv_timeout(T).expect("the signing starts");
        t
    }
}

fn is_ring_changed<T: std::fmt::Debug>(r: &Result<T, FfiError>) -> bool {
    matches!(r, Err(FfiError::Stale { reason }) if reason == "ring-changed")
}

#[test]
fn a_forget_during_signing_yields_no_registration() {
    let w = World::new();
    let p = paused_at_signing(&w);
    let signing = p.start();
    // The keys and the chain are taken. The Forget is asked for now: its invalidation is
    // immediate (the hook reports it), its work waits on the queue behind the signing.
    let h = p.phone.h.clone();
    let forgot = std::thread::spawn(move || block_on(h.forget()));
    p.invalidated
        .recv_timeout(T)
        .expect("the forget was asked for");
    assert!(!forgot.is_finished(), "the forget waits behind the signing");
    p.go.send(()).unwrap();
    let r = signing.join().unwrap();
    assert!(is_ring_changed(&r), "{r:?}");
    forgot.join().unwrap().unwrap();
    // A request queued behind the Forget finds no Ring.
    assert_eq!(grant_request(&p.phone, &p.ring), Err(FfiError::NotPaired));
}

#[test]
fn a_dispose_during_signing_yields_no_registration() {
    let w = World::new();
    let p = paused_at_signing(&w);
    let signing = p.start();
    // The app closes (or reloads) while the registration signs: the handle is invalid at
    // once, though the Ring, the keys and the chain stay as they are.
    p.phone.h.dispose();
    p.invalidated
        .recv_timeout(T)
        .expect("the dispose invalidated");
    p.go.send(()).unwrap();
    let r = signing.join().unwrap();
    assert!(is_ring_changed(&r), "{r:?}");
    // And nothing is signed through a disposed handle afterwards.
    let r = grant_request(&p.phone, &p.ring);
    assert!(is_ring_changed(&r), "{r:?}");
}

/// The dispose falls between the call's start and its queueing: after the generation was
/// taken, before the handle is checked. The call must not adopt the generation the dispose
/// left behind.
fn dispose_at(point: ottiri_ffi::Phase) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::channel;
    use std::sync::{Arc, Mutex};
    let w = World::new();
    let (at_tx, at_rx) = channel::<()>();
    let (go_tx, go_rx) = channel::<()>();
    let (at_tx, go_rx) = (Mutex::new(at_tx), Mutex::new(go_rx));
    let signed = Arc::new(AtomicBool::new(false));
    let signed2 = signed.clone();
    let phone = Phone::with(move |c| {
        c.hook = Some(Arc::new(move |p| match p {
            p if p == point => {
                let _ = at_tx.lock().unwrap().send(());
                let _ = go_rx.lock().unwrap().recv_timeout(T);
            }
            ottiri_ffi::Phase::GatewaySigning => signed2.store(true, Ordering::Release),
            _ => {}
        }));
    });
    w.pair(&phone);
    let (h, ring) = (phone.h.clone(), w.ring_id().as_str().to_string());
    let call = std::thread::spawn(move || {
        block_on(h.gateway_request(
            ring,
            GatewayPlatform::Ios,
            None,
            None,
            now_s(),
            GatewayProof::Grant,
        ))
    });
    at_rx.recv_timeout(T).expect("the call started");
    // The whole dispose runs here: the flag, the generation, everything.
    phone.h.dispose();
    go_tx.send(()).unwrap();
    let r = call.join().unwrap();
    assert!(is_ring_changed(&r), "{r:?}");
    assert!(
        !signed.load(Ordering::Acquire),
        "nothing reached the signer"
    );
}

/// After the generation was taken, before the handle's flag is read.
#[test]
fn a_dispose_before_the_handle_check_yields_no_registration() {
    dispose_at(ottiri_ffi::Phase::GatewayAdmitting);
}

/// After the flag was read as not disposed, before the work is queued: only the generation
/// the call took at its start tells. (Taken after this point it would be the dispose's own,
/// and the call would sign.)
#[test]
fn a_dispose_after_the_handle_check_yields_no_registration() {
    dispose_at(ottiri_ffi::Phase::GatewayAdmitted);
}

#[test]
fn a_disconnect_during_signing_yields_no_registration() {
    let w = World::new();
    let p = paused_at_signing(&w);
    let signing = p.start();
    // The app leaves the foreground (where it locks): what was asked before is void.
    let h = p.phone.h.clone();
    let gone = std::thread::spawn(move || block_on(h.disconnect()));
    p.invalidated
        .recv_timeout(T)
        .expect("the disconnect invalidated");
    p.go.send(()).unwrap();
    let r = signing.join().unwrap();
    assert!(is_ring_changed(&r), "{r:?}");
    gone.join().unwrap();
    // Asked again afterwards (back in front), it signs: the Ring is the same.
    let (h, ring) = (p.phone.h.clone(), p.ring.clone());
    let again = std::thread::spawn(move || {
        block_on(h.gateway_request(
            ring,
            GatewayPlatform::Ios,
            None,
            None,
            now_s(),
            GatewayProof::Grant,
        ))
    });
    p.at_signing.recv_timeout(T).expect("signs again");
    p.go.send(()).unwrap();
    assert!(again.join().unwrap().is_ok());
}

#[test]
fn own_entitlement_is_kept_for_this_identity_and_ring_only() {
    let gw = Gateway::new();
    let w = World::on(hosted_relay(Some(&gw), None));
    let other = World::new();
    let phone = paired(&w, Some(&gw));
    let ring = w.ring_id().as_str().to_string();
    let me = my_key(&phone);
    let s = phone.h.snapshot();
    assert!(s.own_entitlement.is_none());
    assert_eq!(s.support_id, Some(format!("{ring}.{me}")));
    let until = now_s() + 3600;
    let mine = own("play:root-a", Tier::Push, until, true);
    let note = |p: &Phone, ring: &str, key: &str, e: Option<OwnEntitlement>| {
        block_on(p.h.note_own_entitlement(ring.to_string(), key.to_string(), e))
    };
    // An answer for another Ring, or for another key, is dropped.
    assert!(matches!(
        note(&phone, other.ring_id().as_str(), &me, Some(mine.clone())),
        Err(FfiError::Stale { .. })
    ));
    let stranger = my_key(&paired(&w, None));
    assert!(matches!(
        note(&phone, &ring, &stranger, Some(mine.clone())),
        Err(FfiError::Stale { .. })
    ));
    assert!(phone.h.snapshot().own_entitlement.is_none());
    note(&phone, &ring, &me, Some(mine.clone())).unwrap();
    let s = phone
        .rec
        .wait("own Push, no Hosted", |s| s.own_entitlement.is_some());
    assert_eq!(s.own_entitlement, Some(mine.clone()));
    // This phone's Push says nothing about the Ring's Hosted time: no routing pass is known.
    assert!(s.entitlement.is_none());
    // The Ring's Hosted pass from another device shows beside it, and is not this phone's.
    let pass = gw.token(&w.ring_id(), T2::Hosted, 3600);
    assert_eq!(put(&phone, &pass), PutOutcome::NotConnected);
    let s = phone.h.snapshot();
    let e = s.entitlement.expect("the Ring's pass");
    assert_eq!(e.tier, Tier::Hosted);
    assert_ne!(e.purchase_ref, mine.entitlement_ref);
    assert_eq!(s.own_entitlement, Some(mine.clone()));
    // Kept across a restart.
    let phone = phone.restart(|_| {});
    assert_eq!(phone.h.snapshot().own_entitlement, Some(mine.clone()));
    // A grant replaces it; `None` (the gateway knows none) drops it.
    let granted = own(&format!("grant:phone:{me}"), Tier::Hosted, until, false);
    note(&phone, &ring, &me, Some(granted.clone())).unwrap();
    assert_eq!(phone.h.snapshot().own_entitlement, Some(granted.clone()));
    note(&phone, &ring, &me, None).unwrap();
    assert!(phone.h.snapshot().own_entitlement.is_none());
    note(&phone, &ring, &me, Some(granted)).unwrap();
    // Forget clears it; an answer that arrives afterwards is dropped, also once the phone
    // is in a Ring again (new keys).
    block_on(phone.h.forget()).unwrap();
    assert!(!phone.path(ENTITLEMENT_FILE).exists());
    assert_eq!(
        note(&phone, &ring, &me, Some(mine.clone())),
        Err(FfiError::NotPaired)
    );
    w.pair(&phone);
    let s = phone.h.snapshot();
    assert!(s.own_entitlement.is_none());
    assert_ne!(my_key(&phone), me);
    assert!(matches!(
        note(&phone, &ring, &me, Some(mine)),
        Err(FfiError::Stale { .. })
    ));
    assert!(phone.h.snapshot().own_entitlement.is_none());
}

#[test]
fn an_entitlement_file_of_an_earlier_version_still_loads() {
    use serde_json::{json, Value};
    let gw = Gateway::new();
    let w = World::on(hosted_relay(Some(&gw), None));
    let phone = paired(&w, Some(&gw));
    let tok = gw.token(&w.ring_id(), T2::Hosted, 3600);
    assert_eq!(put(&phone, &tok), PutOutcome::NotConnected);
    let path = phone.path(ENTITLEMENT_FILE);
    let mut f: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    f["own"] = json!(["ios:2000000000001"]);
    f["grantClaim"] = json!("c".repeat(43));
    // A record of this phone's entitlement this version cannot read costs only itself.
    f["phone"] = json!({ "ringId": 7 });
    std::fs::write(&path, serde_json::to_vec(&f).unwrap()).unwrap();
    let phone = phone.restart(|_| {});
    phone.h.set_gateway_keys(vec![gw.x()]).unwrap();
    let s = phone.h.snapshot();
    assert_eq!(s.entitlement.expect("the cached pass").token, tok);
    assert!(s.own_entitlement.is_none());
    // The next write drops the old fields.
    let ring = w.ring_id().as_str().to_string();
    let me = my_key(&phone);
    block_on(phone.h.note_own_entitlement(
        ring,
        me,
        Some(own("ios:1", Tier::Push, now_s() + 60, true)),
    ))
    .unwrap();
    let f: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(f.get("grantClaim").is_none() && f.get("own").is_none());
    assert_eq!(f["phone"]["ref"], "ios:1");
    assert_eq!(f["install"], tok);
}

#[test]
fn no_publication_after_forget() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{Arc, Mutex};
    let gw = Gateway::new();
    let w = World::on(hosted_relay(Some(&gw), None));
    // The publication waits at its hook; so does the forget's teardown once armed: the
    // generation is bumped, the old connection still runs.
    type Gate = (Mutex<Sender<()>>, Mutex<Receiver<()>>);
    let gate = || {
        let (at_tx, at_rx) = channel::<()>();
        let (go_tx, go_rx) = channel::<()>();
        ((Mutex::new(at_tx), Mutex::new(go_rx)), at_rx, go_tx)
    };
    let (publish, at_publish, go_publish): (Gate, _, _) = gate();
    let (teardown, at_teardown, go_teardown): (Gate, _, _) = gate();
    let armed = Arc::new(AtomicBool::new(false));
    let armed2 = armed.clone();
    let phone = Phone::with(move |c| {
        c.hook = Some(Arc::new(move |p| {
            let g = match p {
                ottiri_ffi::Phase::EntitlementPublish => &publish,
                ottiri_ffi::Phase::TearingDown if armed2.swap(false, Ordering::AcqRel) => &teardown,
                _ => return,
            };
            let _ = g.0.lock().unwrap().send(());
            let _ = g.1.lock().unwrap().recv_timeout(T);
        }));
    });
    phone.h.set_gateway_keys(vec![gw.x()]).unwrap();
    w.pair(&phone);
    let tok = gw.token(&w.ring_id(), T2::Hosted, 3600);
    assert_eq!(put(&phone, &tok), PutOutcome::NotConnected);
    phone.connect();
    at_publish.recv_timeout(T).expect("a publication starts");
    armed.store(true, Ordering::Release);
    let h = phone.h.clone();
    let forgot = std::thread::spawn(move || block_on(h.forget()));
    at_teardown
        .recv_timeout(T)
        .expect("the forget's teardown starts");
    // The connection is still up: only the generation check keeps the token back.
    go_publish.send(()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(500));
    go_teardown.send(()).unwrap();
    forgot.join().unwrap().unwrap();
    // Another phone of the Ring sees an empty slot: nothing went out after the forget.
    let b = paired(&w, None);
    b.connect();
    b.rec
        .wait("b connected", |s| matches!(s.link, Link::Connected { .. }));
    std::thread::sleep(std::time::Duration::from_millis(800));
    let s = b.h.snapshot();
    assert!(limited(&s), "the Ring stays limited");
    assert!(s.entitlement.is_none());
}

#[test]
fn publication_is_queued_before_an_invalidation() {
    use ottiri_ffi::Phase;
    use std::sync::mpsc::channel;
    use std::sync::{Arc, Mutex};
    let gw = Gateway::new();
    let w = World::on(hosted_relay(Some(&gw), None));
    // Every step in order; after its last check the publication pauses, so an invalidation
    // has every chance to come between the check and the queueing.
    let log = Arc::new(Mutex::new(Vec::<Phase>::new()));
    let (checked_tx, checked_rx) = channel::<()>();
    let checked_tx = Mutex::new(checked_tx);
    let log2 = log.clone();
    let phone = Phone::with(move |c| {
        c.hook = Some(Arc::new(move |p| {
            if matches!(
                p,
                Phase::EntitlementChecked | Phase::EntitlementQueued | Phase::Invalidated
            ) {
                log2.lock().unwrap().push(p);
            }
            if p == Phase::EntitlementChecked {
                let _ = checked_tx.lock().unwrap().send(());
                std::thread::sleep(std::time::Duration::from_millis(400));
            }
        }));
    });
    phone.h.set_gateway_keys(vec![gw.x()]).unwrap();
    w.pair(&phone);
    let tok = gw.token(&w.ring_id(), T2::Hosted, 3600);
    assert_eq!(put(&phone, &tok), PutOutcome::NotConnected);
    phone.connect();
    checked_rx
        .recv_timeout(T)
        .expect("a publication passes its check");
    let h = phone.h.clone();
    std::thread::spawn(move || block_on(h.forget()))
        .join()
        .unwrap()
        .unwrap();
    wait_until("the publication is queued", T, || {
        log.lock().unwrap().contains(&Phase::EntitlementQueued)
    });
    let log = log.lock().unwrap().clone();
    let at = |p: Phase| log.iter().position(|x| *x == p).expect("logged");
    assert!(
        at(Phase::EntitlementQueued) < at(Phase::Invalidated),
        "the invalidation came between the check and the queueing: {log:?}"
    );
}
