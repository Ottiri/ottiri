//! Signed Rosters for tests. Every key a Roster names really consents, so the chains pass
//! the same checks as the ones devices make.

use super::membership::{
    consent_message, local_consent_context, pairing_consent_context, remove_unit, ConsentProof,
    Enrollment, EnrollmentKind, Membership, RosterChange,
};
use super::roster::FORMAT;
use super::{
    b64, DeviceKeys, Member, RingId, Role, Roster, RosterChain, SignKey, Signature, SignedRoster,
    Signer,
};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// One device: its members' names, roles and keys. A Desktop with a Daemon is a computer.
pub type Device<'a> = &'a [(&'a str, Role, &'a DeviceKeys)];

fn unit(version: u64, device: Device<'_>, at: u64) -> Enrollment {
    let mut id = Sha256::new();
    id.update(version.to_be_bytes());
    for (_, _, keys) in device {
        id.update(keys.sign_key().as_bytes());
    }
    Enrollment {
        id: b64::encode(&id.finalize()),
        kind: match device {
            [(_, Role::Daemon, _)] => EnrollmentKind::Daemon,
            [(_, Role::Mobile, _)] => EnrollmentKind::Mobile,
            _ => EnrollmentKind::Computer,
        },
        members: device.iter().map(|(_, _, k)| k.sign_key()).collect(),
        enrolled_at: at,
    }
}

fn members(device: Device<'_>, at: u64) -> impl Iterator<Item = Member> + '_ {
    device
        .iter()
        .map(move |(name, role, k)| Member::new(name, *role, k.sign_key(), k.noise_key(), at))
}

/// `roster` with the consent of every one of `keys` in its change.
pub fn consented(mut roster: Roster, keys: &[&DeviceKeys]) -> Roster {
    let context = match roster.membership.change {
        RosterChange::Enroll { .. } => pairing_consent_context(&roster, &[42; 32]),
        _ => local_consent_context(&roster),
    }
    .expect("a change that needs consent");
    let expires_at = roster.issued_at + 600;
    let message = consent_message(&roster, expires_at, &context).expect("consent");
    let proofs = keys
        .iter()
        .map(|k| ConsentProof {
            key: k.sign_key(),
            expires_at,
            context: context.clone(),
            signature: Signature::from_bytes(k.sign(&message).expect("sign")),
        })
        .collect();
    *roster.membership.proofs_mut().expect("proofs") = proofs;
    roster
}

/// Version 1 of a Ring of `devices`, signed by the first member of the first one (a
/// computer's Desktop).
pub fn genesis(url: &str, at: u64, devices: &[Device<'_>]) -> SignedRoster {
    let signer = devices[0][0].2;
    let all = devices.iter().flat_map(|d| d.iter());
    let keys: Vec<_> = all.map(|(_, _, k)| *k).collect();
    let roster = Roster {
        v: FORMAT,
        ring_id: RingId::derive(&signer.sign_key()),
        version: 1,
        prev: None,
        relay_url: url.into(),
        signed_by: signer.sign_key(),
        issued_at: at,
        members: devices.iter().flat_map(|d| members(d, at)).collect(),
        membership: Membership {
            enrollments: devices.iter().map(|d| unit(1, d, at)).collect(),
            retired: vec![],
            change: RosterChange::Genesis { proofs: vec![] },
        },
    };
    consented(roster, &keys).sign(signer).expect("genesis")
}

/// A new Ring with one computer.
pub fn computer(url: &str, at: u64, desktop: &DeviceKeys, daemon: &DeviceKeys) -> SignedRoster {
    let device: Device<'_> = &[
        ("desktop", Role::Desktop, desktop),
        ("daemon", Role::Daemon, daemon),
    ];
    genesis(url, at, &[device])
}

/// The unsigned next version of `head` that adds `device`, without its consent.
pub fn enroll_draft(head: &SignedRoster, signer: SignKey, at: u64, device: Device<'_>) -> Roster {
    let mut roster = head.roster().clone();
    roster.version += 1;
    roster.prev = Some(head.hash());
    roster.signed_by = signer;
    roster.issued_at = at;
    roster.members.extend(members(device, at));
    let unit = unit(roster.version, device, at);
    roster.membership.change = RosterChange::Enroll {
        enrollment_id: unit.id.clone(),
        proofs: vec![],
    };
    roster.membership.enrollments.push(unit);
    roster
}

/// Like [`enroll`], but nothing checks that `signer` may add `device`.
pub fn enroll_unchecked(
    head: &SignedRoster,
    signer: &DeviceKeys,
    at: u64,
    device: Device<'_>,
) -> SignedRoster {
    let keys: Vec<_> = device.iter().map(|(_, _, k)| *k).collect();
    let draft = enroll_draft(head, signer.sign_key(), at, device);
    consented(draft, &keys).sign(signer).expect("enroll")
}

/// The next version of `head`: `signer` adds `device`.
pub fn enroll(
    head: &SignedRoster,
    signer: &DeviceKeys,
    at: u64,
    device: Device<'_>,
) -> SignedRoster {
    let next = enroll_unchecked(head, signer, at, device);
    super::verify_successor(head, &next).expect("a valid enroll");
    next
}

/// The next version of `head`: `signer` adds a phone nobody uses.
pub fn enroll_other(head: &SignedRoster, signer: &DeviceKeys, at: u64) -> SignedRoster {
    let phone = DeviceKeys::generate().expect("randomness");
    enroll(head, signer, at, &[("another phone", Role::Mobile, &phone)])
}

/// The next version of `head`: `signer` removes the device that `key` belongs to.
pub fn remove(head: &SignedRoster, signer: &DeviceKeys, at: u64, key: &SignKey) -> SignedRoster {
    let unit = head.roster().membership.unit_for(key).expect("enrolled");
    remove_unit(head, signer, at, &unit.id).expect("remove")
}

/// Two computers, `one` and `two`: `one` adds a Host, then `two` removes `one`.
pub struct Chronology {
    pub one: DeviceKeys,
    pub two: Arc<DeviceKeys>,
    /// What an owner knows that heard nothing since the start.
    pub known: RosterChain,
    /// With the added Host and the removal.
    pub accepted: RosterChain,
}

impl Chronology {
    pub fn new(url: &str) -> Chronology {
        let new = || DeviceKeys::generate().expect("randomness");
        let (one, two) = (new(), new());
        let (daemon_one, daemon_two, host) = (new(), new(), new());
        let g = genesis(
            url,
            1000,
            &[
                &[
                    ("one", Role::Desktop, &one),
                    ("one's Daemon", Role::Daemon, &daemon_one),
                ],
                &[
                    ("two", Role::Desktop, &two),
                    ("two's Daemon", Role::Daemon, &daemon_two),
                ],
            ],
        );
        let enrolled = enroll(&g, &one, 1001, &[("host", Role::Daemon, &host)]);
        let removed = remove(&enrolled, &two, 1002, &one.sign_key());
        let known = RosterChain::from_chain(vec![g]).expect("chain");
        let (accepted, _) = known.extended(&[enrolled, removed]).expect("chain");
        Chronology {
            one,
            two: Arc::new(two),
            known,
            accepted,
        }
    }
}
