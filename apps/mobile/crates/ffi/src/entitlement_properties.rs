//! Which pass of the Ring counts, whatever a Relay hands over and in whatever order.

use super::*;
use ottiri_protocol::ring::entitlement::sign_entitlement;
use ottiri_protocol::ring::DeviceKeys;
use proptest::prelude::*;
use std::sync::OnceLock;

/// The gateway this phone trusts, and one it does not know.
fn gateways() -> &'static [DeviceKeys; 2] {
    static K: OnceLock<[DeviceKeys; 2]> = OnceLock::new();
    K.get_or_init(|| {
        [
            DeviceKeys::generate().unwrap(),
            DeviceKeys::generate().unwrap(),
        ]
    })
}

fn rings() -> [RingId; 2] {
    [
        RingId::parse("r1ngIdAbCdEfGhIjKlMnOpQrStUvWxYz0123456789").unwrap(),
        RingId::parse("0therRingAbCdEfGhIjKlMnOpQrStUvWxYz0123456").unwrap(),
    ]
}

#[derive(Debug, Clone)]
struct Pass {
    trusted: bool,
    ours: bool,
    hosted: bool,
    issued: u64,
    until: u64,
    text: String,
}

impl Pass {
    fn good(&self) -> bool {
        self.trusted && self.ours
    }
    fn usable(&self, now: u64) -> bool {
        self.good() && now < self.until
    }
    /// Hosted beats Push, then the later end.
    fn worth(&self) -> (bool, u64) {
        (self.hosted, self.until)
    }
}

fn pass() -> impl Strategy<Value = Pass> {
    (
        prop::bool::weighted(0.75),
        prop::bool::weighted(0.9),
        any::<bool>(),
        1..40u64,
        1..40u64,
    )
        .prop_map(|(trusted, ours, hosted, issued, lasts)| {
            let tier = if hosted {
                ProtoTier::Hosted
            } else {
                ProtoTier::Push
            };
            let until = issued + lasts;
            let text = sign_entitlement(
                &gateways()[usize::from(!trusted)],
                &rings()[usize::from(!ours)],
                tier,
                "ios:1",
                issued,
                until,
            )
            .unwrap();
            Pass {
                trusted,
                ours,
                hosted,
                issued,
                until,
                text,
            }
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(600))]

    // Bug: a pass this phone cannot check, or one that had ended, took the place of the good
    // one; the Relay then closed for the phone although it had access.
    // Bug: with an ended pass in the cache, the renewal in the Relay's slot was not seen, and
    // the app said that access had ended.
    #[test]
    fn the_best_usable_pass_counts(
        steps in prop::collection::vec((pass(), 0..8u64), 1..10),
        slot in prop::option::of(pass()),
    ) {
        let (ring, keys) = (&rings()[0], GatewayKeys::new(&[gateways()[0].sign_key()]));
        let mut cache = EntitlementCache::default();
        let (mut now, mut seen) = (0, Vec::<Pass>::new());
        for (p, wait) in steps {
            now += wait;
            let before = cached_usable(&cache, ring, &keys, now).map(|c| (c.claims.tier == ProtoTier::Hosted, c.claims.expires_at));
            let changed = consider(&mut cache, &p.text, ring, &keys, now);
            prop_assert!(p.good() || !changed);
            let after = cached_usable(&cache, ring, &keys, now).map(|c| (c.claims.tier == ProtoTier::Hosted, c.claims.expires_at));
            prop_assert!(after >= before, "a usable pass was given up");
            if p.usable(now) {
                prop_assert!(after >= Some(p.worth()));
            }
            if p.good() {
                seen.push(p);
            }
            // Kept for a renewal, and it still counts itself.
            if let Some(kept) = check_opt(cache.refresh.as_deref(), ring, &keys).filter(|c| c.usable(now)) {
                prop_assert!(after >= Some((kept.claims.tier == ProtoTier::Hosted, kept.claims.expires_at)));
            }
            // The proof for a renewal is the newest good one.
            let newest = seen.iter().map(|s| s.issued).max();
            let proof = cache.refresh.as_deref().map(|t| Checked::new(t, ring, &keys).unwrap());
            prop_assert_eq!(proof.map(|c| c.claims.issued_at), newest);
        }

        let slot_text = slot.as_ref().map(|s| s.text.as_str());
        let shown = best(slot_text, &cache, ring, &keys, now);
        let cached = cached_usable(&cache, ring, &keys, now);
        let usable = cached.is_some() || slot.as_ref().is_some_and(|s| s.usable(now));
        prop_assert_eq!(shown.as_ref().is_some_and(|c| c.usable(now)), usable);

        // The end that is announced: the latest of all Hosted ones known, checked or not.
        let kept = [cache.install.as_deref(), cache.refresh.as_deref()];
        let mut ends: Vec<u64> = seen
            .iter()
            .filter(|p| p.hosted && kept.contains(&Some(p.text.as_str())))
            .map(|p| p.until)
            .collect();
        ends.extend(slot.iter().filter(|s| s.ours && s.hosted).map(|s| s.until));
        prop_assert_eq!(hosted_until(slot_text, &cache, ring, &keys), ends.into_iter().max());

        // What goes to the Relay is usable, and better than what the Relay can use.
        let put = to_publish(slot_text, &cache, ring, &keys, now);
        if let Some(put) = &put {
            let put = Checked::new(put, ring, &keys).unwrap();
            prop_assert!(put.usable(now));
            if let Some(s) = slot.as_ref().filter(|s| s.usable(now)) {
                prop_assert!((put.claims.tier == ProtoTier::Hosted, put.claims.expires_at) > s.worth());
            }
        } else if let Some(c) = cached {
            // Held back only by one in the slot that is as good.
            let s = slot.as_ref().expect("an empty slot gets the pass");
            prop_assert!(s.usable(now) && s.worth() >= (c.claims.tier == ProtoTier::Hosted, c.claims.expires_at));
        }
    }

    // Bug: a Push pass that outlives the Hosted one was kept only as the proof for a renewal. When
    // the Hosted one had ended, a pass issued later that had ended too took its place, and the
    // phone had no pass although the Push one still ran.
    #[test]
    fn a_later_pass_never_costs_a_usable_one(passes in prop::collection::vec((pass(), 0..12u64), 1..12)) {
        let (ring, keys) = (&rings()[0], GatewayKeys::new(&[gateways()[0].sign_key()]));
        let mut cache = EntitlementCache::default();
        let mut now = 0;
        for (p, wait) in passes {
            now += wait;
            let before = cached_usable(&cache, ring, &keys, now).is_some();
            consider(&mut cache, &p.text, ring, &keys, now);
            prop_assert!(!before || cached_usable(&cache, ring, &keys, now).is_some(), "at {}", now);
        }
    }

    // Bug: after a Forget or a new Ring the phone showed the access of the one before.
    #[test]
    fn own_access_counts_for_its_ring_and_key_only(ring in 0..2usize, asked in 0..2usize, key in "[ab]", asker in "[ab]", hosted: bool, lifetime: bool, until: u64) {
        let e = OwnEntitlement {
            entitlement_ref: "ref".into(),
            tier: if hosted { Tier::Hosted } else { Tier::Push },
            entitled_until: until,
            lifetime,
            store_purchase: false,
            subscription: None,
        };
        let cache = EntitlementCache { phone: Some(own_record(&rings()[ring], &key, &e)), ..Default::default() };
        let same = ring == asked && key == asker;
        prop_assert_eq!(own_view(&cache, &rings()[asked], &asker), same.then_some(e));
    }
}
