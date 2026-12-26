//! Ring sessions end to end: an actual Daemon behind the production Relay on a local
//! workerd, reached by a Mobile, a Desktop and another Daemon. Each session carries the
//! Ottiri protocol with the peer's Roster role.
//! Needs `WORKERD` and `OTTIRI_ADOPTION_RELAY_DIR` (see `desktop/workerd.rs`).

mod common;
#[path = "desktop/workerd.rs"]
#[allow(dead_code)]
mod workerd;

use common::ring::*;
use common::*;
use ottiri_protocol::ring::relay::contract;
use ottiri_protocol::ring::Role as RingRole;
use serde_json::json;

const FORBIDDEN: &str = "forbidden for mobile";

#[test]
fn every_role_reaches_a_daemon_over_workerd() {
    let relay = workerd::Relay::start();
    let h = TestHome::new();
    let host = host_keys(&h);
    let daemon = host.sign_key();
    let mut ring = Ring::new(&relay.url(), &host);
    let (mobile, desk2, other_daemon) = (contract::keys(), contract::keys(), contract::keys());
    ring.add(&mobile, RingRole::Mobile);
    ring.add(&desk2, RingRole::Desktop);
    ring.add(&other_daemon, RingRole::Daemon);
    join(&h, &ring.chain);
    let _srv = start(&h, fast);
    let cwd = h.project("p").to_string_lossy().into_owned();

    // A Mobile opens one: a Mobile connection, with the Mobile's limits.
    let phone = Peer::on(&relay.target(), &ring.chain, &mobile);
    let s = phone.sessions.open(&daemon).expect("session opens");
    let mut c = Client::from_io(s.try_clone(), s);
    c.hello(range(1, 1));
    assert!(c.call("list_claude_projects", json!({})).is_ok());
    let e = c.call("list_dir", json!({ "path": cwd })).unwrap_err();
    assert!(e.starts_with(FORBIDDEN), "{e}");

    // A Desktop opens one: a Desktop connection.
    let desk = Peer::on(&relay.target(), &ring.chain, &desk2);
    let s = desk.sessions.open(&daemon).expect("session opens");
    let mut d = Client::from_io(s.try_clone(), s);
    d.hello(range(1, 1));
    assert!(d.call("list_dir", json!({ "path": cwd })).is_ok());

    // The Mobile's session is unaffected by it.
    assert!(c.call("list_claude_projects", json!({})).is_ok());

    // A Daemon-role member opens one (ADR-0012): the handshake succeeds, maps it
    // to `Daemon`, and the Daemon serves it as a Peer.
    let peer = Peer::on(&relay.target(), &ring.chain, &other_daemon);
    let (mut p, session) = peer_client(&peer.sessions, &daemon, &["agent.peer"]);
    assert_eq!(session.role(), RingRole::Daemon);
    let e = p
        .request(&ottiri_protocol::msg::ClientMsg::PeerOp {
            caller: None,
            write: None,
            op: ottiri_protocol::agent_control::AgentOp::Whoami,
        })
        .unwrap_err();
    // The user on another Host (`caller: null`) acts here only through listings.
    assert!(e.starts_with("person_only: "), "{e}");
    // A Peer may not `call`.
    let e = p.call("list_dir", json!({ "path": cwd })).unwrap_err();
    assert!(
        e.starts_with("unsupported: forbidden for peer: call"),
        "{e}"
    );
}
