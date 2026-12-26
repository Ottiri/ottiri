//! What a joining device checks: the offer it scanned, the chain it fetches and the pairing
//! pipe's limits.

use ottiri_protocol::ring::pairing::{PairError, PairSecret, PairingOffer};
use ottiri_protocol::ring::relay::contract::{self, TestRing};
use ottiri_protocol::ring::relay::pair::{PairOptions, PairPipe};
use ottiri_protocol::ring::relay::test_relay::{TestRelay, TestRelayOptions};
use ottiri_protocol::ring::relay::{ChainPin, RingClient, RingTimeouts};
use ottiri_protocol::ring::{testing, DeviceKeys, RingError, Role, Signer};
use std::sync::Arc;
use std::time::Duration;

fn opts() -> PairOptions {
    PairOptions {
        step: Duration::from_secs(5),
        ping_interval: Duration::from_millis(200),
        ring: RingTimeouts {
            connect: Duration::from_secs(5),
            ..RingTimeouts::default()
        },
        ..PairOptions::default()
    }
}

#[test]
fn fetch_chain_pins_head() {
    let r = TestRelay::start();
    let mut ring = TestRing::new(&r.url());
    let (desk, _) = contract::connect(&r.target(), &ring.chain, ring.desktop.clone());
    let me = contract::keys();
    let next = ring.add("phone", Role::Mobile, &me);
    desk.publish_roster(&next).unwrap();
    let signer: Arc<dyn Signer> = me.clone();
    let fetch = |pin: ChainPin| {
        RingClient::fetch_chain(
            &r.url(),
            &ring.ring_id(),
            signer.clone(),
            &pin,
            None,
            RingTimeouts::default(),
        )
    };
    let chain = fetch(ChainPin {
        version: 3,
        hash: next.hash(),
    })
    .unwrap();
    assert_eq!(chain, ring.chain);
    // Another hash for that version (a fork) fails the pin.
    assert!(matches!(
        fetch(ChainPin {
            version: 3,
            hash: ring.chain.get(2).unwrap().hash(),
        }),
        Err(RingError::Invalid(_))
    ));
    // A device not in the head is refused by the Relay.
    let stranger: Arc<dyn Signer> = contract::keys();
    assert!(RingClient::fetch_chain(
        &r.url(),
        &ring.ring_id(),
        stranger,
        &ChainPin {
            version: 3,
            hash: next.hash(),
        },
        None,
        RingTimeouts::default(),
    )
    .is_err());
}

#[test]
fn fetch_chain_refuses_hidden_head() {
    // The Desktop says it added the phone in version 4, but the Relay holds only version 3
    // (it hid the newer one, or never got it): the pin fails.
    let r = TestRelay::start();
    let mut ring = TestRing::new(&r.url());
    let (desk, _) = contract::connect(&r.target(), &ring.chain, ring.desktop.clone());
    let me = contract::keys();
    let v3 = ring.add("phone", Role::Mobile, &me);
    desk.publish_roster(&v3).unwrap();
    let v4 = ring.touch();
    let signer: Arc<dyn Signer> = me.clone();
    let r = RingClient::fetch_chain(
        &r.url(),
        &ring.ring_id(),
        signer,
        &ChainPin {
            version: 4,
            hash: v4.hash(),
        },
        None,
        RingTimeouts::default(),
    );
    assert!(matches!(r, Err(RingError::Invalid(_))), "{r:?}");
}

// Every anchor of a scanned offer is checked against an otherwise
// valid, structurally verified Mobile proposal before the phone consents.
mod offer_anchor {
    use super::*;
    use ottiri_protocol::ring::b64;
    use ottiri_protocol::ring::pairing::adoption::{
        enroll_proposal, AdoptionIntent, JoinTarget, PublicIdentity,
    };
    use ottiri_protocol::ring::pairing::OfferHead;
    use ottiri_protocol::ring::relay::pair::check_offer_anchor;
    use ottiri_protocol::ring::relay::proposal::ProposalHandle;
    use ottiri_protocol::ring::relay::VerifiedProposal;
    use ottiri_protocol::ring::RosterChain;

    fn keys(n: u8) -> DeviceKeys {
        DeviceKeys::from_seeds(&[n; 32], &[n + 100; 32])
    }
    fn fixture() -> (DeviceKeys, VerifiedProposal, PairingOffer) {
        let a = keys(1);
        let relay = "wss://relay.example.com";
        let g = testing::computer(relay, 101, &a, &keys(9));
        let chain = RosterChain::from_chain(vec![g]).unwrap();
        let phone = keys(2);
        let intent = AdoptionIntent {
            operation: b64::encode(&[7; 32]),
            expires_at: 400,
            target: JoinTarget::Mobile {
                phone: PublicIdentity {
                    sign_key: phone.sign_key(),
                    noise_key: phone.noise_key(),
                    name: "phone".into(),
                },
            },
        };
        let proposal = enroll_proposal(chain.head(), a.sign_key(), &intent, 102).unwrap();
        let handle = ProposalHandle {
            ring_id: chain.ring_id().clone(),
            relay_url: relay.into(),
            operation: intent.operation.clone(),
            head: chain.head().hash(),
            version: chain.head().version(),
            guest: phone.sign_key(),
            context: b64::encode(&[4; 32]),
            expires_at: 400,
            grant: b64::encode(&[5; 32]),
            resource: b64::encode(&[6; 32]),
        };
        let offer = PairingOffer {
            ring_id: chain.ring_id().clone(),
            relay_url: relay.into(),
            sign_key: a.sign_key(),
            noise_key: a.noise_key(),
            secret: PairSecret::from_bytes(&[3; 32]),
            expires_at: 400,
            head: OfferHead {
                version: chain.head().version(),
                hash: chain.head().hash(),
            },
        };
        (
            a,
            VerifiedProposal {
                chain,
                proposal,
                handle,
            },
            offer,
        )
    }

    #[test]
    fn each_mismatched_anchor_refuses_an_otherwise_valid_proposal() {
        let (_, verified, offer) = fixture();
        check_offer_anchor(&offer, &verified).unwrap();
        let other = keys(50);
        type Mutation = Box<dyn Fn(&mut PairingOffer)>;
        let mutations: Vec<(&str, Mutation)> = vec![
            ("head version", Box::new(|o| o.head.version += 1)),
            (
                "head hash",
                Box::new(|o| o.head.hash = b64::encode(&[8; 32])),
            ),
            (
                "ring",
                Box::new(|o| {
                    o.ring_id = ottiri_protocol::ring::RingId::derive(&keys(51).sign_key())
                }),
            ),
            (
                "relay",
                Box::new(|o| o.relay_url = "wss://other.example.com".into()),
            ),
            (
                "approver signing key",
                Box::new(move |o| o.sign_key = other.sign_key()),
            ),
            (
                "approver noise key",
                Box::new(|o| o.noise_key = keys(52).noise_key()),
            ),
        ];
        for (what, mutate) in mutations {
            let mut o = offer.clone();
            mutate(&mut o);
            assert_eq!(
                check_offer_anchor(&o, &verified),
                Err(PairError::Pin),
                "{what}"
            );
        }
    }
}

/// The Relay's HTTP 429 on a pairing open is its own outcome, not a relay failure, so
/// the joining apps can say "too many attempts" instead of "can't reach the service".
#[test]
fn pair_open_over_limit_is_rate_limited() {
    let r = TestRelay::start_with(TestRelayOptions {
        pair_opens_per_minute: Some(1),
        ..TestRelayOptions::default()
    });
    let first = ottiri_protocol::ring::device_code::DeviceCode::generate()
        .unwrap()
        .secret();
    let _held = PairPipe::open(&r.url(), &first.slot(), &opts()).unwrap();
    let second = ottiri_protocol::ring::device_code::DeviceCode::generate()
        .unwrap()
        .secret();
    match PairPipe::open(&r.url(), &second.slot(), &opts()) {
        Err(e @ PairError::RateLimited) => {
            assert_eq!(e.as_code(), "rate_limited");
            assert!(e.to_string().contains("too many pairing attempts"), "{e}");
        }
        Err(e) => panic!("expected RateLimited, got {e:?}"),
        Ok(_) => panic!("an open over the limit was upgraded"),
    }
    // An approver still reports it as offline (it could not reach the joiner's slot).
    assert!(matches!(
        ottiri_protocol::ring::relay::approve::pair_error(PairError::RateLimited, false),
        ottiri_protocol::ring::relay::approve::ApproveError::Offline
    ));
}
