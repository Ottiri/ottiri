//! The Desktop's side of Ring administration by agents (ADR-0012).
//!
//! This machine's own Daemon asks, on the Local Host link only, for an agent's Ring
//! operation ([`crate::manager::RingAdminCall`]). Before anything is done the request is
//! authenticated: signed by the Daemon key of this computer's own Computer Device in
//! the verified Roster, over the operation, the request, the Ring, the nonce this link
//! issued for it, and an expiry. Then it runs through the paths the UI uses:
//! [`DesktopRing::approve_device_code_for_agent`] (never a phone, never a replacement),
//! [`DesktopRing::remove_member_in`] (only after a person's grant, re-confirmed with the
//! Daemon right before publication).
//!
//! Device Code words are parsed into a zeroizing [`DeviceCode`] at once; no answer or log
//! line carries them, or the backend's error text.

use super::adoption::ApprovalOutcome;
use super::desktop::{
    DesktopRing, MemberView as RingMember, RingView, MEMBERSHIP_BUSY, REMOVE_CONFLICT,
    REMOVE_OFFLINE, REMOVE_UNCERTAIN,
};
use crate::manager::{Manager, RingAdminCall};
use crate::status::HostStatus;
use ottiri_protocol::ring::device_code::DeviceCode;
use ottiri_protocol::ring::membership::EnrollmentKind;
use ottiri_protocol::ring::{Role, SignKey, Signature};
use ottiri_protocol::ring_admin::{
    signed_bytes, wipe, Approved, DesktopSummary, MemberView, RelaySummary, RingAdminAuth,
    RingAdminOutcome, RingAdminRequest, RingStatusView, RingSummary, ThisHost, REQUEST_TTL_MS,
};
use std::collections::HashSet;
use std::sync::{Arc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

/// How far a request's expiry may lie in the future: the Daemon's limit plus clock slack.
const EXPIRY_SLACK_MS: u64 = 5_000;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn refused(code: &str) -> RingAdminOutcome {
    RingAdminOutcome::Refused {
        code: code.into(),
        detail: None,
    }
}

/// What a Ring host looks like to the update path: its configured Host id and its status.
#[derive(Clone, Debug)]
pub struct RingHost {
    pub id: String,
    pub daemon_key: SignKey,
    pub status: Option<HostStatus>,
}

/// Carries out agents' Ring operations in this Desktop.
pub struct RingAdmin {
    ring: Arc<DesktopRing>,
    manager: Weak<Manager>,
    desktop_version: String,
    /// Runs after a change of the Ring (an approval, a removal): refresh what the UI shows.
    after_change: Box<dyn Fn() + Send + Sync>,
}

impl RingAdmin {
    pub fn new(
        ring: Arc<DesktopRing>,
        manager: Weak<Manager>,
        desktop_version: String,
        after_change: Box<dyn Fn() + Send + Sync>,
    ) -> Self {
        RingAdmin {
            ring,
            manager,
            desktop_version,
            after_change,
        }
    }

    /// Answer `call` (blocking: run it on a thread of its own).
    pub fn handle(&self, call: RingAdminCall) {
        let outcome = self.outcome(&call);
        let code = match &outcome {
            RingAdminOutcome::Refused { code, .. } => code.as_str(),
            _ => "ok",
        };
        ottiri_protocol::diag!(
            "ottiri: ring-admin op={} kind={} outcome={code}",
            call.op,
            call.request.kind()
        );
        call.answer(outcome);
    }

    fn outcome(&self, call: &RingAdminCall) -> RingAdminOutcome {
        let view = self.ring.view();
        let own = self
            .ring
            .verified_own_daemon()
            .map(|(ring, key)| (ring.to_string(), key));
        if let Err(code) = authenticate(own, call.op, &call.request, &call.auth) {
            if code == "unauthenticated" {
                ottiri_protocol::diag!(
                    "ottiri: ring-admin op={}: refused a request this computer's Daemon did not sign",
                    call.op
                );
            }
            return refused(code);
        }
        if !self.ring.pairing_ipc_owner() {
            return refused("not_owner");
        }
        match &call.request {
            RingAdminRequest::Status => RingAdminOutcome::Status {
                status: Box::new(self.status(&view)),
            },
            RingAdminRequest::Approve { code, expect } => {
                let parsed = DeviceCode::parse(code.expose());
                let Ok(code) = parsed else {
                    return refused("bad_code");
                };
                let before: HashSet<SignKey> = view.members.iter().map(|m| m.sign_key).collect();
                let r = self
                    .ring
                    .approve_device_code_for_agent(&code, *expect, call.deadline());
                drop(code);
                match r {
                    Ok(outcome) => {
                        (self.after_change)();
                        RingAdminOutcome::Approved(approved(&before, &outcome))
                    }
                    Err(e) => refused(approve_code(&e)),
                }
            }
            RingAdminRequest::Remove {
                member,
                enrollment,
                ring,
            } => {
                let Ok(key) = SignKey::parse(member) else {
                    return refused("unknown_member");
                };
                let Some(ring_id) = view.ring_id.as_ref().filter(|r| r.to_string() == *ring) else {
                    return refused("member_changed");
                };
                let confirm = || call.check();
                match self.ring.remove_member_in(
                    &key,
                    enrollment,
                    ring_id,
                    call.deadline(),
                    &confirm,
                ) {
                    Ok(chain) => {
                        (self.after_change)();
                        RingAdminOutcome::Removed {
                            version: chain.head().version(),
                        }
                    }
                    Err(e) => refused(remove_code(&e)),
                }
            }
        }
    }

    /// The Ring hosts this Desktop knows: configured Hosts with a Daemon key, and status.
    fn hosts(&self) -> Vec<RingHost> {
        let Some(m) = self.manager.upgrade() else {
            return vec![];
        };
        let snaps = m.snapshot();
        m.available_hosts()
            .into_iter()
            .filter_map(|h| {
                let daemon_key = h.daemon_key?;
                let status = snaps
                    .iter()
                    .find(|s| s.status.host == h.id)
                    .map(|s| s.status.clone());
                Some(RingHost {
                    id: h.id,
                    daemon_key,
                    status,
                })
            })
            .collect()
    }

    fn status(&self, view: &RingView) -> RingStatusView {
        status_view(view, &self.hosts(), &self.desktop_version)
    }
}

/// The Ring and this computer's own Daemon key in the cached UI view (tests; the Desktop
/// authenticates against [`DesktopRing::verified_own_daemon`]).
#[cfg(test)]
pub(crate) fn own_of_view(view: &RingView) -> Result<(String, SignKey), &'static str> {
    let Some(ring) = view.ring_id.as_ref().filter(|_| view.enabled) else {
        return Err("not_in_ring");
    };
    let own = own_daemon_key(view).ok_or("unauthenticated")?;
    Ok((ring.to_string(), own))
}

/// `Auth` is this computer's own Daemon's signature over the request, fresh. `own` is
/// the Ring and that Daemon's key in the effective verified membership, or why
/// there is none.
pub(crate) fn authenticate(
    own: Result<(String, SignKey), &'static str>,
    op: uuid::Uuid,
    req: &RingAdminRequest,
    auth: &RingAdminAuth,
) -> Result<(), &'static str> {
    let (ring, own) = own?;
    let now = now_ms();
    let fresh =
        auth.expires_at_ms > now && auth.expires_at_ms <= now + REQUEST_TTL_MS + EXPIRY_SLACK_MS;
    if auth.ring != ring || auth.key != own.to_string() || !fresh {
        return Err("unauthenticated");
    }
    let Ok(sig) = Signature::parse(&auth.sig) else {
        return Err("unauthenticated");
    };
    let mut bytes = signed_bytes(&op, req, &ring, &auth.nonce, auth.expires_at_ms);
    let ok = ottiri_protocol::ring::verify(&own, &bytes, &sig);
    wipe(&mut bytes);
    ok.then_some(()).ok_or("unauthenticated")
}

/// The Daemon key of this computer's own Computer Device in the verified Roster.
pub(crate) fn own_daemon_key(view: &RingView) -> Option<SignKey> {
    view.members
        .iter()
        .find(|m| m.this_app && m.kind == EnrollmentKind::Computer)
        .and_then(|m| m.daemon_key)
}

fn approved(before: &HashSet<SignKey>, outcome: &ApprovalOutcome) -> Approved {
    let roster = outcome.chain.head().roster();
    Approved {
        names: roster
            .members
            .iter()
            .filter(|m| !before.contains(&m.sign_key))
            .map(|m| ottiri_protocol::ring::member_name(&m.name, "device"))
            .collect::<Vec<_>>()
            .into_iter()
            .fold(Vec::new(), |mut v, n| {
                if !v.contains(&n) {
                    v.push(n);
                }
                v
            }),
        version: roster.version,
    }
}

fn code_of(e: &str) -> &str {
    e.split_once(':').map(|(c, _)| c.trim()).unwrap_or(e.trim())
}

/// The refusal for an approval's error (`code: detail`; the detail is never passed on).
pub(crate) fn approve_code(e: &str) -> &'static str {
    match code_of(e) {
        "invalid_code" => "bad_code",
        "not_found" | "already_used" | "closed" | "expired" => "code_refused",
        "other_window" => "not_owner",
        "busy" | "finishing" => "busy",
        "offline" => "offline",
        "conflict" => "conflict",
        "uncertain" => "uncertain",
        "rate_limited" => "relay_busy",
        "wrong_kind" => "wrong_kind",
        "would_replace" => "would_replace",
        // Past the Daemon's wait: nothing published.
        "deadline" => "expired",
        _ => "failed",
    }
}

/// The refusal for a removal's error.
pub(crate) fn remove_code(e: &str) -> &'static str {
    let c = code_of(e);
    if e == REMOVE_OFFLINE || c == "remove_offline" {
        return "offline";
    }
    if e == REMOVE_CONFLICT || c == "remove_conflict" {
        return "conflict";
    }
    if e == REMOVE_UNCERTAIN || c == "remove_uncertain" {
        return "uncertain";
    }
    if e == MEMBERSHIP_BUSY {
        return "busy";
    }
    match c {
        "busy" => "busy",
        "other_window" => "not_owner",
        "member_changed" => "member_changed",
        "own_host" | "self" => "own_host",
        // The Daemon's answer to the pre-publication check.
        "expired" | "not_found" => "expired",
        "no_right" => "no_right",
        "caller_stale_run" => "caller_stale_run",
        _ => "failed",
    }
}

fn role_str(r: Role) -> &'static str {
    match r {
        Role::Desktop => "desktop",
        Role::Daemon => "daemon",
        Role::Mobile => "mobile",
    }
}

fn kind_str(m: &RingMember) -> &'static str {
    match m.kind {
        EnrollmentKind::Computer => "computer",
        EnrollmentKind::Daemon => "daemon",
        EnrollmentKind::Mobile => "mobile",
    }
}

/// The Daemon key a member's machine runs, if it has one.
fn machine_key(m: &RingMember) -> Option<SignKey> {
    match m.role {
        Role::Desktop => m.daemon_key,
        Role::Daemon => Some(m.sign_key),
        Role::Mobile => None,
    }
}

/// `ring-status` from what Settings → Ring and Settings → Hosts show (pure).
pub fn status_view(view: &RingView, hosts: &[RingHost], desktop_version: &str) -> RingStatusView {
    let own = own_daemon_key(view);
    let this_app = view.members.iter().find(|m| m.this_app);
    let name = this_app.map(|m| m.name.clone()).unwrap_or_default();
    let in_ring = view.enabled && view.ring_id.is_some();
    let ring = view
        .ring_id
        .as_ref()
        .filter(|_| in_ring)
        .map(|id| RingSummary {
            id: id.to_string(),
            version: view.version.unwrap_or(0),
            relay: RelaySummary {
                url: view.relay_url.clone().unwrap_or_default(),
                hosted: view.relay_hosted,
                connection: match view.connection {
                    "connected" => "connected",
                    "connecting" | "waiting" => "connecting",
                    "off" | "stopped" => "offline",
                    _ => "unknown",
                }
                .into(),
            },
        });
    let members = view
        .members
        .iter()
        .map(|m| {
            let this = m.this_computer || (own.is_some() && machine_key(m) == own);
            let host = machine_key(m).and_then(|k| hosts.iter().find(|h| h.daemon_key == k));
            let status = host.and_then(|h| h.status.as_ref());
            MemberView {
                key: m.sign_key.to_string(),
                name: m.name.clone(),
                role: role_str(m.role).into(),
                kind: kind_str(m).into(),
                enrollment: m.enrollment_id.clone(),
                daemon_key: m.daemon_key.map(|k| k.to_string()),
                this_computer: this,
                presence: m.presence.kind.into(),
                presence_at_s: m.presence.at,
                version: status.and_then(|s| s.daemon_version.clone()),
            }
        })
        .collect();
    RingStatusView {
        in_ring,
        ring,
        desktop: DesktopSummary {
            name: name.clone(),
            version: desktop_version.into(),
        },
        this_host: ThisHost {
            key: own.map(|k| k.to_string()).unwrap_or_default(),
            name,
        },
        members,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ring::desktop::PresenceView;
    use crate::status::StatusKind;
    use ottiri_protocol::ring::{DeviceKeys, RingId, Signer};

    fn keys(seed: u8) -> DeviceKeys {
        DeviceKeys::from_seeds(&[seed; 32], &[seed.wrapping_add(100); 32])
    }

    fn member(name: &str, role: Role, key: SignKey) -> RingMember {
        RingMember {
            name: name.into(),
            role,
            sign_key: key,
            this_app: false,
            this_computer: false,
            host_id: None,
            presence: PresenceView {
                kind: "online",
                reason: None,
                at: Some(7),
            },
            enrollment_id: format!("e-{name}"),
            kind: match role {
                Role::Desktop => EnrollmentKind::Computer,
                Role::Daemon => EnrollmentKind::Daemon,
                Role::Mobile => EnrollmentKind::Mobile,
            },
            daemon_key: None,
            daemon_presence: None,
        }
    }

    fn ring_id() -> RingId {
        RingId::derive(&keys(1).sign_key())
    }

    /// This computer (Desktop key 1, Daemon key 2), another computer (3, Daemon 4), a
    /// standalone Daemon (5) and a phone (6).
    fn view() -> RingView {
        let mut me = member("me", Role::Desktop, keys(1).sign_key());
        me.this_app = true;
        me.this_computer = true;
        me.daemon_key = Some(keys(2).sign_key());
        let mut other = member("forge", Role::Desktop, keys(3).sign_key());
        other.daemon_key = Some(keys(4).sign_key());
        RingView {
            enabled: true,
            ring_id: Some(ring_id()),
            version: Some(9),
            relay_url: Some("ws://127.0.0.1:1".into()),
            hosted_relay_url: "wss://relay.example".into(),
            connection: "connected",
            retry_in: None,
            connection_error: None,
            limited: false,
            problem: None,
            problem_detail: None,
            members: vec![
                me,
                other,
                member("nas", Role::Daemon, keys(5).sign_key()),
                member("phone", Role::Mobile, keys(6).sign_key()),
            ],
            quota_reset_at: None,
            relay_hosted: false,
        }
    }

    fn status(host: &str) -> HostStatus {
        let mut s = HostStatus::initial(host, "1.6.0", 3);
        s.status = StatusKind::Connected;
        s.link_generation = 4;
        s.daemon_version = Some("1.5.0".into());
        s
    }

    fn hosts() -> Vec<RingHost> {
        vec![
            RingHost {
                id: crate::config::LOCAL_HOST_ID.into(),
                daemon_key: keys(2).sign_key(),
                status: Some(status(crate::config::LOCAL_HOST_ID)),
            },
            // An alias of this computer under another Host id.
            RingHost {
                id: "me-ssh".into(),
                daemon_key: keys(2).sign_key(),
                status: Some(status("me-ssh")),
            },
            RingHost {
                id: "forge".into(),
                daemon_key: keys(4).sign_key(),
                status: Some(status("forge")),
            },
            RingHost {
                id: "nas".into(),
                daemon_key: keys(5).sign_key(),
                status: Some(status("nas")),
            },
        ]
    }

    fn signed(
        req: &RingAdminRequest,
        op: uuid::Uuid,
        signer: &DeviceKeys,
        ring: &str,
    ) -> RingAdminAuth {
        let expires_at_ms = now_ms() + 30_000;
        let bytes = signed_bytes(&op, req, ring, "nonce-1", expires_at_ms);
        RingAdminAuth {
            ring: ring.into(),
            nonce: "nonce-1".into(),
            expires_at_ms,
            key: signer.sign_key().to_string(),
            sig: Signature::from_bytes(signer.sign(&bytes).unwrap()).to_string(),
        }
    }

    #[test]
    fn only_this_computers_daemon_signature_is_accepted() {
        let v = view();
        let ring = v.ring_id.as_ref().unwrap().to_string();
        let op = uuid::Uuid::new_v4();
        let req = RingAdminRequest::Status;
        assert_eq!(
            authenticate(
                own_of_view(&v),
                op,
                &req,
                &signed(&req, op, &keys(2), &ring)
            ),
            Ok(())
        );
        // Another member's Daemon, this computer's Desktop key, an outsider.
        for k in [4, 1, 9] {
            assert_eq!(
                authenticate(
                    own_of_view(&v),
                    op,
                    &req,
                    &signed(&req, op, &keys(k), &ring)
                ),
                Err("unauthenticated"),
                "{k}"
            );
        }
        // A forged key field with another signer.
        let mut a = signed(&req, op, &keys(9), &ring);
        a.key = keys(2).sign_key().to_string();
        assert_eq!(
            authenticate(own_of_view(&v), op, &req, &a),
            Err("unauthenticated")
        );
        // Bound to the op, the request, the nonce, the expiry and the Ring.
        let good = signed(&req, op, &keys(2), &ring);
        assert_eq!(
            authenticate(own_of_view(&v), uuid::Uuid::new_v4(), &req, &good),
            Err("unauthenticated")
        );
        let other = RingAdminRequest::Remove {
            member: "m".into(),
            enrollment: "e".into(),
            ring: ring.clone(),
        };
        assert_eq!(
            authenticate(own_of_view(&v), op, &other, &good),
            Err("unauthenticated")
        );
        let mut n = good.clone();
        n.nonce = "nonce-2".into();
        assert_eq!(
            authenticate(own_of_view(&v), op, &req, &n),
            Err("unauthenticated")
        );
        let mut e = good.clone();
        e.expires_at_ms += 1;
        assert_eq!(
            authenticate(own_of_view(&v), op, &req, &e),
            Err("unauthenticated")
        );
        let mut r = good.clone();
        r.ring = "B".repeat(43);
        assert_eq!(
            authenticate(own_of_view(&v), op, &req, &r),
            Err("unauthenticated")
        );
        // Expired, or too far ahead.
        let mut old = signed(&req, op, &keys(2), &ring);
        old.expires_at_ms = now_ms() - 1;
        old.sig = Signature::from_bytes(
            keys(2)
                .sign(&signed_bytes(
                    &op,
                    &req,
                    &ring,
                    "nonce-1",
                    old.expires_at_ms,
                ))
                .unwrap(),
        )
        .to_string();
        assert_eq!(
            authenticate(own_of_view(&v), op, &req, &old),
            Err("unauthenticated")
        );
        let far = now_ms() + REQUEST_TTL_MS + EXPIRY_SLACK_MS + 60_000;
        let mut f = good.clone();
        f.expires_at_ms = far;
        f.sig = Signature::from_bytes(
            keys(2)
                .sign(&signed_bytes(&op, &req, &ring, "nonce-1", far))
                .unwrap(),
        )
        .to_string();
        assert_eq!(
            authenticate(own_of_view(&v), op, &req, &f),
            Err("unauthenticated")
        );
        // Garbage signature.
        let mut g = good;
        g.sig = "not base64!".into();
        assert_eq!(
            authenticate(own_of_view(&v), op, &req, &g),
            Err("unauthenticated")
        );
        // Not in a Ring.
        let mut off = view();
        off.ring_id = None;
        assert_eq!(
            authenticate(
                own_of_view(&off),
                op,
                &req,
                &signed(&req, op, &keys(2), &ring)
            ),
            Err("not_in_ring")
        );
    }

    #[test]
    fn status_view_maps_units_presence_versions() {
        let s = status_view(&view(), &hosts(), "1.6.0");
        assert!(s.in_ring);
        assert_eq!(s.ring.as_ref().unwrap().version, 9);
        assert_eq!(s.ring.as_ref().unwrap().relay.connection, "connected");
        assert_eq!(s.this_host.key, keys(2).sign_key().to_string());
        let by = |n: &str| s.members.iter().find(|m| m.name == n).unwrap();
        assert!(by("me").this_computer);
        assert_eq!(by("me").version.as_deref(), Some("1.5.0"));
        let forge = by("forge");
        assert_eq!(
            (forge.kind.as_str(), forge.role.as_str()),
            ("computer", "desktop")
        );
        assert_eq!(
            forge.daemon_key.as_deref(),
            Some(keys(4).sign_key().to_string().as_str())
        );
        assert_eq!(forge.presence_at_s, Some(7));
        assert_eq!(by("phone").kind, "mobile");
        assert!(by("phone").version.is_none());
    }

    #[test]
    fn error_codes_never_pass_the_detail_and_map_as_the_agent_expects() {
        assert_eq!(
            approve_code("invalid_code: eight device words required"),
            "bad_code"
        );
        for c in ["not_found", "already_used", "closed", "expired"] {
            assert_eq!(approve_code(&format!("{c}: x")), "code_refused");
        }
        assert_eq!(approve_code("rate_limited: too many"), "relay_busy");
        assert_eq!(approve_code("other_window: x"), "not_owner");
        assert_eq!(approve_code("wrong_kind: a phone"), "wrong_kind");
        assert_eq!(approve_code("would_replace: x"), "would_replace");
        assert_eq!(approve_code("deadline: the wait ended"), "expired");
        assert_eq!(approve_code("something odd"), "failed");
        assert_eq!(remove_code(REMOVE_OFFLINE), "offline");
        assert_eq!(remove_code(REMOVE_CONFLICT), "conflict");
        assert_eq!(remove_code(REMOVE_UNCERTAIN), "uncertain");
        assert_eq!(remove_code(MEMBERSHIP_BUSY), "busy");
        assert_eq!(
            remove_code("member_changed: the device is no longer"),
            "member_changed"
        );
        assert_eq!(
            remove_code(super::super::desktop::REMOVE_OWN_HOST),
            "own_host"
        );
        assert_eq!(
            remove_code("no_right: the requester no longer holds Control"),
            "no_right"
        );
        assert_eq!(remove_code("expired: the link closed"), "expired");
    }

    #[test]
    fn calls_debug_without_the_words() {
        let req = RingAdminRequest::Approve {
            code: ottiri_protocol::ring_admin::DeviceCodeWords::new(
                "abacus abdomen abide ability able abrasion abreast abroad".into(),
            ),
            expect: None,
        };
        let call = RingAdminCall::for_test(
            uuid::Uuid::new_v4(),
            req.clone(),
            signed(&req, uuid::Uuid::nil(), &keys(2), "r"),
        );
        assert!(!format!("{call:?}").contains("abacus"));
    }
}
