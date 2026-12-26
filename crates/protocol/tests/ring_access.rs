//! Requests to the access server, against the vectors it shares
//! (`services/push/test/vectors/ottiri-access-v1.json` is the same file).

use ottiri_protocol::ring::access::{
    access_message, sign_access, AccessCode, AccessError, AccessOp, ACCESS_CONTEXT,
};
use ottiri_protocol::ring::{
    b64, testing, verify, DeviceKeys, Role, RosterChain, Signature, Signer,
};
use serde_json::Value;

const T0: u64 = 1_767_225_600;
const RELAY: &str = "wss://relay.example.com";

fn keys(n: u8) -> DeviceKeys {
    DeviceKeys::from_seeds(&[n; 32], &[n.wrapping_add(100); 32])
}

fn hex(s: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap();
    }
    out
}

fn file() -> Value {
    serde_json::from_str(include_str!("../testdata/ring/ottiri-access-v1.json")).unwrap()
}

#[test]
fn the_shared_requests_hold() {
    let file = file();
    assert_eq!(file["context"], ACCESS_CONTEXT);
    for c in file["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let k = DeviceKeys::from_seeds(&hex(c["seed"].as_str().unwrap()), &[9; 32]);
        assert_eq!(k.sign_key().to_string(), c["signKey"], "{name}");
        let request = b64::encode(c["requestJson"].as_str().unwrap().as_bytes());
        assert_eq!(request, c["request"], "{name}");
        let message = access_message(&request);
        assert_eq!(b64::encode(&message), c["message"], "{name}");
        assert_eq!(b64::encode(&k.sign(&message).unwrap()), c["sig"], "{name}");
    }
}

#[test]
fn both_sides_read_a_code_the_same_way() {
    for c in file()["codes"].as_array().unwrap() {
        let typed = c["typed"].as_str().unwrap();
        let code = AccessCode::parse(typed);
        assert_eq!(
            code.map(|code| code.canonical()).as_deref(),
            c["canonical"].as_str(),
            "{typed:?}"
        );
    }
}

#[test]
fn only_a_desktop_of_the_newest_roster_signs() {
    let (a, m) = (keys(1), keys(4));
    let v1 = testing::computer(RELAY, T0, &a, &keys(2));
    let v2 = testing::enroll(&v1, &a, T0 + 1, &[("phone", Role::Mobile, &m)]);
    let chain = RosterChain::from_chain(vec![v1, v2]).unwrap();
    let signed = sign_access(&chain, &a, T0 + 5, &AccessOp::List).unwrap();
    assert_eq!(signed.rosters.len(), 2);
    let json = b64::decode(&signed.request).unwrap();
    let ring = chain.ring_id();
    let wanted = format!(
        r#"{{"v":1,"ringId":"{ring}","at":{},"op":{{"type":"list"}}}}"#,
        T0 + 5
    );
    assert_eq!(String::from_utf8(json).unwrap(), wanted);
    let sig = Signature::parse(&signed.sig).unwrap();
    assert!(verify(
        &a.sign_key(),
        &access_message(&signed.request),
        &sig
    ));
    for other in [&m, &keys(7)] {
        assert!(matches!(
            sign_access(&chain, other, T0, &AccessOp::Pass),
            Err(AccessError::NotADesktop)
        ));
    }
}
