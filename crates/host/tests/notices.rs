//! What the user is told about a session, on all their devices.

mod common;

use common::*;
use ottiri_host::server::Role;
use ottiri_protocol::cap;
use ottiri_protocol::msg::ClientMsg;
use serde_json::{json, Value};
use uuid::Uuid;

/// A notice that was seen on one device is seen on each, and stays so when the Host lists it again.
/// Seen takes away no question; "Done" ends what the agent needed. It clears no other notice, and
/// one that is gone is no error.
#[test]
fn seen_on_one_device_is_seen_on_all() {
    let h = TestHome::new();
    let srv = start(&h, |c| c.test_notices = true);
    let mut desktop = Client::in_process_raw(&srv, Role::Desktop);
    let (hello, _) = desktop.hello(range(1, 1));
    assert!(hello.capabilities.iter().any(|c| c == cap::NOTICE));
    let t = Uuid::new_v4();
    desktop.open(t, claude_spec(&h.project("p"), None));
    let mut phone = Client::in_process(&srv, Role::Mobile);

    let (needed, end) = (Uuid::new_v4(), Uuid::new_v4());
    let list = json!([
        {"id": needed, "kind": "needed", "at": 1, "text": "Accept the licence."},
        {"id": end, "kind": "finished", "at": 2},
    ]);
    let put = json!({"terminal": t, "notices": list, "waitsFor": {"name": "Tester"}});
    desktop.call("test_notices", put.clone()).unwrap();
    // Each notice that is listed: seen or not.
    let wait = |c: &mut Client, want: &[(Uuid, bool)]| {
        c.terminals_where(|l| {
            let all = l.iter().find(|i| i.terminal == t).map(|i| &i.notices);
            all.is_some_and(|all| all.iter().map(|n| (n.id, n.seen)).eq(want.iter().copied()))
        });
    };
    let seen = |notice: Uuid, done: bool| ClientMsg::NoticeSeen {
        terminal: t,
        notice,
        done,
    };
    wait(&mut phone, &[(needed, false), (end, false)]);
    assert_eq!(phone.request(&seen(end, false)), Ok(Value::Null));
    wait(&mut desktop, &[(needed, false), (end, true)]);
    desktop.call("test_notices", put).unwrap();
    desktop.request(&seen(needed, false)).unwrap();
    wait(&mut phone, &[(needed, true), (end, true)]);
    phone.request(&seen(needed, true)).unwrap();
    wait(&mut desktop, &[(end, true)]);
    desktop.request(&seen(needed, true)).unwrap();
    let other = ClientMsg::NoticeSeen {
        terminal: Uuid::new_v4(),
        notice: end,
        done: false,
    };
    assert!(phone.request(&other).is_err());
}
