//! The Ring's routing pass on the Hosted Relay as this phone sees it (ADR-0010): which Push Gateway token counts, what the cache keeps, and when this phone puts
//! a token on the Relay. And this phone's own entitlement, which is not a token: what the
//! gateway answered for this identity in this Ring ([`own_view`]).
//!
//! Every comparison uses `better_entitlement` from ottiri-protocol (Hosted beats Push; within
//! a tier the later expiry wins). A token counts as **usable** when it verifies with a gateway
//! key this app knows, names this Ring, and has not expired. Tokens that do not verify
//! (unknown kid, bad signature) or have expired never displace a usable one: a Relay the
//! phone does not trust cannot poison the cache, and a lapsed Hosted token gives way to a
//! newer Push one.

use crate::store::{EntitlementCache, OwnRecord, OwnSubscription};
use crate::types::{EntitlementView, OwnEntitlement, StoreDates, Tier};
use ottiri_protocol::ring::entitlement::{
    better_entitlement, decode_entitlement, verify_entitlement, EntitlementClaims, GatewayKeys,
    Tier as ProtoTier,
};
use ottiri_protocol::ring::RingId;

/// A token of this Ring, decoded, and whether it verifies (at any time: expiry is separate).
#[derive(Debug, Clone)]
pub(crate) struct Checked {
    pub token: String,
    pub claims: EntitlementClaims,
    pub verified: bool,
}

/// Why a token is not one of this Ring's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotOurs {
    Malformed,
    RingMismatch,
}

impl NotOurs {
    pub fn as_str(self) -> &'static str {
        match self {
            NotOurs::Malformed => "malformed",
            NotOurs::RingMismatch => "ring_mismatch",
        }
    }
}

impl Checked {
    pub fn new(token: &str, ring: &RingId, keys: &GatewayKeys) -> Result<Checked, NotOurs> {
        let claims = decode_entitlement(token).map_err(|_| NotOurs::Malformed)?;
        if claims.ring_id != ring.as_str() {
            return Err(NotOurs::RingMismatch);
        }
        // `now = 0`: every check but the expiry, which `usable` makes on its own.
        let verified = verify_entitlement(token, ring, 0, keys, false).is_ok();
        Ok(Checked {
            token: token.to_string(),
            claims,
            verified,
        })
    }

    pub fn expired(&self, now: u64) -> bool {
        now >= self.claims.expires_at
    }

    pub fn usable(&self, now: u64) -> bool {
        self.verified && !self.expired(now)
    }

    /// `hosted_until`: from [`hosted_until`], over every token this phone knows.
    pub fn view(&self, now: u64, hosted_until: Option<u64>) -> EntitlementView {
        let c = &self.claims;
        EntitlementView {
            purchase_ref: c.purchase_ref.clone(),
            token: self.token.clone(),
            tier: match c.tier {
                ProtoTier::Push => Tier::Push,
                ProtoTier::Hosted => Tier::Hosted,
            },
            issued_at: c.issued_at,
            expires_at: c.expires_at,
            verified: self.verified,
            expired: self.expired(now),
            hosted_until,
        }
    }
}

fn check_opt(token: Option<&str>, ring: &RingId, keys: &GatewayKeys) -> Option<Checked> {
    token.and_then(|t| Checked::new(t, ring, keys).ok())
}

/// Takes `token` into the cache if it verifies: as the refresh proof when it is the newest
/// (issued last; a tie goes to the better one), as the install candidate when it is usable
/// and better than a usable candidate (or there is none). Returns whether anything changed.
pub(crate) fn consider(
    cache: &mut EntitlementCache,
    token: &str,
    ring: &RingId,
    keys: &GatewayKeys,
    now: u64,
) -> bool {
    let Ok(new) = Checked::new(token, ring, keys) else {
        return false;
    };
    if !new.verified {
        return false;
    }
    let mut changed = false;
    let refresh = check_opt(cache.refresh.as_deref(), ring, keys).filter(|c| c.verified);
    let newer = refresh.as_ref().is_none_or(|r| {
        r.token != new.token
            && (new.claims.issued_at > r.claims.issued_at
                || (new.claims.issued_at == r.claims.issued_at
                    && better_entitlement(&new.claims, &r.claims)))
    });
    if newer {
        cache.refresh = Some(new.token.clone());
        changed = true;
    }
    if new.usable(now) {
        let install = check_opt(cache.install.as_deref(), ring, keys).filter(|c| c.usable(now));
        if install
            .as_ref()
            .is_none_or(|i| better_entitlement(&new.claims, &i.claims))
        {
            cache.install = Some(new.token);
            changed = true;
        }
    }
    changed
}

/// The best currently usable one of `tokens`.
fn best_usable(tokens: impl IntoIterator<Item = Option<Checked>>, now: u64) -> Option<Checked> {
    tokens
        .into_iter()
        .flatten()
        .filter(|c| c.usable(now))
        .reduce(|a, b| {
            if better_entitlement(&b.claims, &a.claims) {
                b
            } else {
                a
            }
        })
}

/// The best currently usable cached token: the install candidate, or the refresh proof when
/// it is the usable one (a Push token issued while a Hosted one was still valid, say).
fn cached_usable(
    cache: &EntitlementCache,
    ring: &RingId,
    keys: &GatewayKeys,
    now: u64,
) -> Option<Checked> {
    best_usable(
        [
            check_opt(cache.install.as_deref(), ring, keys),
            check_opt(cache.refresh.as_deref(), ring, keys),
        ],
        now,
    )
}

/// The token the app is shown (and refreshes with): the best usable one of the cache and
/// the Relay's slot; else the newest verified one (a refresh proof, expired); else the
/// slot's token as it is (unverified, or expired).
pub(crate) fn best(
    live: Option<&str>,
    cache: &EntitlementCache,
    ring: &RingId,
    keys: &GatewayKeys,
    now: u64,
) -> Option<Checked> {
    let live = check_opt(live, ring, keys);
    let usable = best_usable([cached_usable(cache, ring, keys, now), live.clone()], now);
    usable
        .or_else(|| check_opt(cache.refresh.as_deref(), ring, keys).filter(|c| c.verified))
        .or(live)
}

/// The latest expiry (Unix seconds) among the Hosted tokens of this Ring this phone knows:
/// the Relay's slot and the cached ones, verified or not, expired or not.
/// `best` can show an expired verified refresh proof while the slot holds an unverified
/// renewal; this still sees the renewal. `None`: no Hosted token known.
pub(crate) fn hosted_until(
    live: Option<&str>,
    cache: &EntitlementCache,
    ring: &RingId,
    keys: &GatewayKeys,
) -> Option<u64> {
    [live, cache.install.as_deref(), cache.refresh.as_deref()]
        .into_iter()
        .filter_map(|t| check_opt(t, ring, keys))
        .filter(|c| c.claims.tier == ProtoTier::Hosted)
        .map(|c| c.claims.expires_at)
        .max()
}

/// Whether a slot holding `slot` already has something at least as good as `new`: the slot
/// counts while unexpired, and when `new` verifies only if the slot's token does too (an
/// unverified token never holds back a verified one).
pub(crate) fn slot_holds(slot: Option<&Checked>, new: &Checked, now: u64) -> bool {
    slot.is_some_and(|s| {
        !s.expired(now)
            && (s.verified || !new.verified)
            && !better_entitlement(&new.claims, &s.claims)
    })
}

/// The best currently usable cached token, to put on the Relay when its slot (`live`) lacks
/// it.
pub(crate) fn to_publish(
    live: Option<&str>,
    cache: &EntitlementCache,
    ring: &RingId,
    keys: &GatewayKeys,
    now: u64,
) -> Option<String> {
    let install = cached_usable(cache, ring, keys, now)?;
    let slot = check_opt(live, ring, keys);
    if slot.as_ref().is_some_and(|s| s.token == install.token) {
        return None;
    }
    (!slot_holds(slot.as_ref(), &install, now)).then_some(install.token)
}

/// This phone's own entitlement as the record keeps it, for `ring` and `sign_key`.
pub(crate) fn own_record(ring: &RingId, sign_key: &str, e: &OwnEntitlement) -> OwnRecord {
    OwnRecord {
        ring_id: ring.as_str().to_string(),
        sign_key: sign_key.to_string(),
        entitlement_ref: e.entitlement_ref.clone(),
        tier: match e.tier {
            Tier::Push => "push",
            Tier::Hosted => "hosted",
        }
        .to_string(),
        entitled_until: e.entitled_until,
        lifetime: e.lifetime,
        store: e.store_purchase,
        subscription: e.subscription.as_ref().map(|s| OwnSubscription {
            expires_at: s.expires_at,
            auto_renew: s.auto_renew,
        }),
    }
}

/// The cached own entitlement, if it was answered for this very identity in this very Ring
/// (a record of another Ring or of earlier keys counts for nothing).
pub(crate) fn own_view(
    cache: &EntitlementCache,
    ring: &RingId,
    sign_key: &str,
) -> Option<OwnEntitlement> {
    let r = cache.phone.as_ref()?;
    if r.ring_id != ring.as_str() || r.sign_key != sign_key {
        return None;
    }
    Some(OwnEntitlement {
        entitlement_ref: r.entitlement_ref.clone(),
        tier: match r.tier.as_str() {
            "push" => Tier::Push,
            "hosted" => Tier::Hosted,
            _ => return None,
        },
        entitled_until: r.entitled_until,
        lifetime: r.lifetime,
        store_purchase: r.store,
        subscription: r.subscription.as_ref().map(|s| StoreDates {
            expires_at: s.expires_at,
            auto_renew: s.auto_renew,
        }),
    })
}

/// The next UTC midnight after `now` (Unix seconds): when a Relay's daily quota resets.
pub(crate) fn next_utc_midnight(now: u64) -> u64 {
    (now / 86_400 + 1) * 86_400
}

pub(crate) fn now_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod tests {
    use super::*;
    use ottiri_protocol::ring::entitlement::sign_entitlement;
    use ottiri_protocol::ring::DeviceKeys;

    struct Gw {
        k: DeviceKeys,
    }

    impl Gw {
        fn new() -> Gw {
            Gw {
                k: DeviceKeys::generate().unwrap(),
            }
        }
        fn keys(&self) -> GatewayKeys {
            GatewayKeys::new(&[self.k.sign_key()])
        }
        fn tok(&self, ring: &RingId, tier: ProtoTier, iat: u64, exp: u64) -> String {
            sign_entitlement(&self.k, ring, tier, "ios:1", iat, exp).unwrap()
        }
    }

    fn ring() -> RingId {
        RingId::parse("r1ngIdAbCdEfGhIjKlMnOpQrStUvWxYz0123456789").unwrap()
    }

    const NOW: u64 = 1_800_000_000;

    #[test]
    fn unknown_kid_far_future_never_poisons_the_cache() {
        let (gw, rogue, r) = (Gw::new(), Gw::new(), ring());
        let keys = gw.keys();
        let good = gw.tok(&r, ProtoTier::Push, NOW, NOW + 3600);
        let bad = rogue.tok(&r, ProtoTier::Hosted, NOW + 10, NOW + 10_000_000);
        let mut c = EntitlementCache::default();
        assert!(consider(&mut c, &good, &r, &keys, NOW));
        assert!(!consider(&mut c, &bad, &r, &keys, NOW));
        assert_eq!(c.install.as_deref(), Some(good.as_str()));
        assert_eq!(c.refresh.as_deref(), Some(good.as_str()));
        // Shown: the usable verified one, not the Relay's far-future unverified one.
        let b = best(Some(&bad), &c, &r, &keys, NOW).unwrap();
        assert_eq!(b.token, good);
        // And it is put on that Relay, whose slot holds only an unverified token.
        assert_eq!(to_publish(Some(&bad), &c, &r, &keys, NOW), Some(good));
    }

    #[test]
    fn hosted_to_push_after_expiry() {
        let (gw, r) = (Gw::new(), ring());
        let keys = gw.keys();
        let hosted = gw.tok(&r, ProtoTier::Hosted, NOW, NOW + 100);
        let push = gw.tok(&r, ProtoTier::Push, NOW + 50, NOW + 1000);
        let mut c = EntitlementCache::default();
        consider(&mut c, &hosted, &r, &keys, NOW);
        // While Hosted is usable, Push is not the install candidate (only the refresh proof).
        consider(&mut c, &push, &r, &keys, NOW + 60);
        assert_eq!(c.install.as_deref(), Some(hosted.as_str()));
        assert_eq!(c.refresh.as_deref(), Some(push.as_str()));
        // Hosted expired: Push takes its place.
        let push2 = gw.tok(&r, ProtoTier::Push, NOW + 200, NOW + 2000);
        assert!(consider(&mut c, &push2, &r, &keys, NOW + 200));
        assert_eq!(c.install.as_deref(), Some(push2.as_str()));
        assert_eq!(best(None, &c, &r, &keys, NOW + 200).unwrap().token, push2);
    }

    #[test]
    fn expired_token_is_a_refresh_proof_only() {
        let (gw, r) = (Gw::new(), ring());
        let keys = gw.keys();
        let t = gw.tok(&r, ProtoTier::Hosted, NOW - 1000, NOW - 1);
        let mut c = EntitlementCache::default();
        assert!(consider(&mut c, &t, &r, &keys, NOW));
        assert_eq!(c.install, None);
        let b = best(None, &c, &r, &keys, NOW).unwrap();
        assert!(b.verified && b.expired(NOW));
        assert_eq!(to_publish(None, &c, &r, &keys, NOW), None);
    }

    #[test]
    fn other_ring_and_malformed_are_not_ours() {
        let (gw, r) = (Gw::new(), ring());
        let other = RingId::parse("0therRingAbCdEfGhIjKlMnOpQrStUvWxYz0123456").unwrap();
        let t = gw.tok(&other, ProtoTier::Hosted, NOW, NOW + 10);
        assert_eq!(
            Checked::new(&t, &r, &gw.keys()).unwrap_err(),
            NotOurs::RingMismatch
        );
        assert_eq!(
            Checked::new("oet1.nope", &r, &gw.keys()).unwrap_err(),
            NotOurs::Malformed
        );
        let mut c = EntitlementCache::default();
        assert!(!consider(&mut c, &t, &r, &gw.keys(), NOW));
    }

    #[test]
    fn equal_tokens_are_not_published_again() {
        let (gw, r) = (Gw::new(), ring());
        let keys = gw.keys();
        let a = gw.tok(&r, ProtoTier::Hosted, NOW, NOW + 100);
        // Same tier and expiry, another issue time: neither is better.
        let b = gw.tok(&r, ProtoTier::Hosted, NOW + 1, NOW + 100);
        let mut c = EntitlementCache::default();
        consider(&mut c, &a, &r, &keys, NOW);
        assert_eq!(to_publish(Some(&b), &c, &r, &keys, NOW), None);
        assert_eq!(to_publish(Some(&a), &c, &r, &keys, NOW), None);
        assert_eq!(to_publish(None, &c, &r, &keys, NOW), Some(a));
    }

    #[test]
    fn a_usable_refresh_token_is_published_when_the_install_one_expired() {
        let (gw, r) = (Gw::new(), ring());
        let keys = gw.keys();
        let hosted = gw.tok(&r, ProtoTier::Hosted, NOW, NOW + 100);
        // Issued while Hosted was still valid: only the refresh proof.
        let push = gw.tok(&r, ProtoTier::Push, NOW + 10, NOW + 10_000);
        let mut c = EntitlementCache::default();
        consider(&mut c, &hosted, &r, &keys, NOW);
        consider(&mut c, &push, &r, &keys, NOW + 10);
        assert_eq!(c.install.as_deref(), Some(hosted.as_str()));
        // Hosted expired: Push goes to an empty slot, and is what the app is shown.
        assert_eq!(
            to_publish(None, &c, &r, &keys, NOW + 200),
            Some(push.clone())
        );
        assert_eq!(best(None, &c, &r, &keys, NOW + 200).unwrap().token, push);
    }

    #[test]
    fn own_entitlement_counts_only_for_its_ring_and_identity() {
        let r = ring();
        let other = RingId::parse("0therRingAbCdEfGhIjKlMnOpQrStUvWxYz0123456").unwrap();
        let e = OwnEntitlement {
            entitlement_ref: "play:root-a".into(),
            tier: Tier::Push,
            entitled_until: NOW + 10,
            lifetime: true,
            store_purchase: true,
            subscription: Some(StoreDates {
                expires_at: NOW + 10,
                auto_renew: true,
            }),
        };
        let c = EntitlementCache {
            phone: Some(own_record(&r, "key-a", &e)),
            ..Default::default()
        };
        assert_eq!(own_view(&c, &r, "key-a"), Some(e));
        assert_eq!(own_view(&c, &other, "key-a"), None);
        assert_eq!(own_view(&c, &r, "key-b"), None);
        assert_eq!(own_view(&EntitlementCache::default(), &r, "key-a"), None);
    }

    #[test]
    fn hosted_until_sees_a_renewal_behind_an_expired_verified_proof() {
        // The refresh proof is an expired verified Hosted token; the Relay's
        // slot holds the renewal, which this phone cannot verify (a key it does not know yet).
        // `best` still prefers the verified proof, but the renewal covers the Ring.
        let (gw, newer_gw, r) = (Gw::new(), Gw::new(), ring());
        let keys = gw.keys();
        let old = gw.tok(&r, ProtoTier::Hosted, NOW - 1000, NOW - 1);
        let renewal = newer_gw.tok(&r, ProtoTier::Hosted, NOW - 10, NOW + 3600);
        let mut c = EntitlementCache::default();
        assert!(consider(&mut c, &old, &r, &keys, NOW));
        let b = best(Some(&renewal), &c, &r, &keys, NOW).unwrap();
        assert_eq!(b.token, old, "best is unchanged: the verified proof");
        assert_eq!(
            hosted_until(Some(&renewal), &c, &r, &keys),
            Some(NOW + 3600)
        );
        assert_eq!(
            b.view(NOW, hosted_until(Some(&renewal), &c, &r, &keys))
                .hosted_until,
            Some(NOW + 3600)
        );
    }

    #[test]
    fn hosted_until_is_the_latest_hosted_expiry_only() {
        let (gw, r) = (Gw::new(), ring());
        let keys = gw.keys();
        let mut c = EntitlementCache::default();
        assert_eq!(hosted_until(None, &c, &r, &keys), None);
        let push = gw.tok(&r, ProtoTier::Push, NOW, NOW + 10_000);
        consider(&mut c, &push, &r, &keys, NOW);
        assert_eq!(
            hosted_until(Some(&push), &c, &r, &keys),
            None,
            "Push never covers"
        );
        let hosted = gw.tok(&r, ProtoTier::Hosted, NOW - 100, NOW + 50);
        assert_eq!(hosted_until(Some(&hosted), &c, &r, &keys), Some(NOW + 50));
        // An expired Hosted token in the cache still counts as known (its expiry passed).
        let mut c = EntitlementCache::default();
        let lapsed = gw.tok(&r, ProtoTier::Hosted, NOW - 1000, NOW - 1);
        consider(&mut c, &lapsed, &r, &keys, NOW);
        assert_eq!(hosted_until(Some(&push), &c, &r, &keys), Some(NOW - 1));
        // Another Ring's or a malformed token is ignored.
        let other = RingId::parse("0therRingAbCdEfGhIjKlMnOpQrStUvWxYz0123456").unwrap();
        let theirs = gw.tok(&other, ProtoTier::Hosted, NOW, NOW + 99_999);
        assert_eq!(hosted_until(Some(&theirs), &c, &r, &keys), Some(NOW - 1));
        assert_eq!(
            hosted_until(Some("oet1.nope"), &c, &r, &keys),
            Some(NOW - 1)
        );
    }

    #[test]
    fn midnight() {
        assert_eq!(next_utc_midnight(0), 86_400);
        assert_eq!(next_utc_midnight(86_399), 86_400);
        assert_eq!(next_utc_midnight(86_400), 172_800);
    }
}
