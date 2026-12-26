//! Which members of a Roster belong to one device, how that may change from one version to
//! the next, and who has to agree.
use super::{
    b64, verify, RingError, Role, Roster, RosterError, SignKey, Signature, SignedRoster, Signer,
    MAX_SAFE_INT,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub const CONSENT_CONTEXT: &str = "ottiri-computer-consent-v1\n";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EnrollmentKind {
    Computer,
    Daemon,
    Mobile,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Enrollment {
    pub id: String,
    pub kind: EnrollmentKind,
    pub members: Vec<SignKey>,
    pub enrolled_at: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConsentProof {
    pub key: SignKey,
    pub expires_at: u64,
    pub context: ConsentContext,
    pub signature: Signature,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConsentFlow {
    Pairing,
    LocalGenesis,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConsentContext {
    pub kind: ConsentFlow,
    pub hash: String,
}
impl ConsentFlow {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pairing => "pairing",
            Self::LocalGenesis => "localGenesis",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum RosterChange {
    Genesis {
        proofs: Vec<ConsentProof>,
    },
    Enroll {
        enrollment_id: String,
        proofs: Vec<ConsentProof>,
    },
    Remove {
        enrollment_id: String,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Membership {
    pub enrollments: Vec<Enrollment>,
    /// Cumulative tombstones make identity reuse fail even for a pinned-head successor check.
    pub retired: Vec<String>,
    pub change: RosterChange,
}
pub(crate) fn invalid(s: &str) -> RosterError {
    RosterError::Invalid(s.into())
}
fn id(s: &str) -> bool {
    b64::decode_array::<32>(s).is_ok()
}
impl Membership {
    /// The consents this change carries; `None` for a change that needs none.
    pub fn proofs(&self) -> Option<&Vec<ConsentProof>> {
        match &self.change {
            RosterChange::Genesis { proofs } | RosterChange::Enroll { proofs, .. } => Some(proofs),
            _ => None,
        }
    }
    /// [`Membership::proofs`] to fill in.
    pub fn proofs_mut(&mut self) -> Option<&mut Vec<ConsentProof>> {
        match &mut self.change {
            RosterChange::Genesis { proofs } | RosterChange::Enroll { proofs, .. } => Some(proofs),
            _ => None,
        }
    }
    pub fn unit(&self, id: &str) -> Option<&Enrollment> {
        self.enrollments.iter().find(|e| e.id == id)
    }
    pub fn unit_for(&self, key: &SignKey) -> Option<&Enrollment> {
        self.enrollments.iter().find(|e| e.members.contains(key))
    }
    pub fn validate(&self, r: &Roster) -> Result<(), RosterError> {
        if self.enrollments.len() > 64 || self.retired.len() > 4096 {
            return Err(invalid("membership bounds"));
        }
        if self.proofs().is_some_and(|ps| {
            ps.len() > 64
                || ps.iter().any(|p| {
                    p.expires_at > MAX_SAFE_INT || b64::decode_array::<32>(&p.context.hash).is_err()
                })
        }) {
            return Err(invalid("proof bounds"));
        }
        let mut ids = HashSet::new();
        for s in &self.retired {
            if !id(s) || !ids.insert(s) {
                return Err(invalid("retired ID"));
            }
        }
        let mut keys = HashSet::new();
        for e in &self.enrollments {
            if !id(&e.id) || !ids.insert(&e.id) || e.enrolled_at > r.issued_at {
                return Err(invalid("enrollment ID or time"));
            }
            let roles = e
                .members
                .iter()
                .map(|k| r.member(k).map(|m| m.role))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| invalid("unknown enrolled member"))?;
            let valid = match e.kind {
                EnrollmentKind::Computer => {
                    roles.len() == 2
                        && roles.contains(&Role::Desktop)
                        && roles.contains(&Role::Daemon)
                }
                EnrollmentKind::Daemon => roles == [Role::Daemon],
                EnrollmentKind::Mobile => roles == [Role::Mobile],
            };
            if !valid || e.members.iter().any(|k| !keys.insert(*k)) {
                return Err(invalid("unit roles or duplicate member"));
            }
        }
        if keys.len() != r.members.len() {
            return Err(invalid("unenrolled member"));
        }
        Ok(())
    }
}
fn same_ids(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().all(|x| b.contains(x))
}
fn retained(prev: &Roster, next: &Roster, removed: &[SignKey]) -> bool {
    prev.members
        .iter()
        .filter(|m| !removed.contains(&m.sign_key))
        .all(|m| next.member(&m.sign_key) == Some(m))
}
/// Deterministic, domain-separated possession/consent statement; no JSON canonicalization.
/// Both identities sign the complete proposed unit, predecessor and operation.
fn proposal_statement(r: &Roster) -> Result<Vec<u8>, RosterError> {
    let m = &r.membership;
    let mut lines = vec![
        CONSENT_CONTEXT.trim_end().to_string(),
        r.ring_id.to_string(),
        r.relay_url.clone(),
        r.prev.clone().unwrap_or_default(),
        r.version.to_string(),
        r.issued_at.to_string(),
        r.signed_by.to_string(),
    ];
    match &m.change {
        RosterChange::Genesis { .. } => lines.push("genesis".into()),
        RosterChange::Enroll { enrollment_id, .. } => {
            lines.extend(["enroll".into(), enrollment_id.clone()])
        }
        _ => return Err(invalid("no consent operation")),
    }
    let mut units = m.enrollments.clone();
    units.sort_by(|a, b| a.id.cmp(&b.id));
    for e in units {
        lines.push(format!(
            "{}:{}:{}",
            e.id,
            match e.kind {
                EnrollmentKind::Computer => "computer",
                EnrollmentKind::Daemon => "daemon",
                EnrollmentKind::Mobile => "mobile",
            },
            e.enrolled_at
        ));
        let mut keys = e.members;
        keys.sort_by_key(|k| k.to_string());
        for key in keys {
            let member = r.member(&key).ok_or_else(|| invalid("proof key"))?;
            lines.push(format!(
                "{}:{}:{}:{}:{}",
                key,
                member.noise_key,
                match member.role {
                    Role::Desktop => "desktop",
                    Role::Daemon => "daemon",
                    Role::Mobile => "mobile",
                },
                member.added_at,
                b64::encode(member.name.as_bytes())
            ));
        }
    }
    let mut retired = m.retired.clone();
    retired.sort();
    lines.extend(retired);
    Ok(lines.join("\n").into_bytes())
}
/// Digest of the exact proposal excluding proofs, signatures and context self-reference.
pub fn consent_proposal_hash(r: &Roster) -> Result<String, RosterError> {
    Ok(b64::encode(&Sha256::digest(proposal_statement(r)?)))
}
/// Creating a Ring has no Noise session: its transcript commits the exact proposal.
pub fn local_consent_context(r: &Roster) -> Result<ConsentContext, RosterError> {
    if !matches!(r.membership.change, RosterChange::Genesis { .. }) {
        return Err(invalid("not a local consent flow"));
    }
    let kind = ConsentFlow::LocalGenesis;
    let hash = b64::encode(&Sha256::digest(
        format!(
            "ottiri-local-consent-transcript-v1\n{}\n{}",
            kind.as_str(),
            consent_proposal_hash(r)?
        )
        .as_bytes(),
    ));
    Ok(ConsentContext { kind, hash })
}
/// Pairing callers must supply the actual authenticated Noise transcript hash and compare
/// this expected context before consent/signing. The roster verifier cannot infer that
/// unseen session. The runtime performs that comparison, not a second handshake here.
pub fn pairing_consent_context(
    r: &Roster,
    transcript_hash: &[u8; 32],
) -> Result<ConsentContext, RosterError> {
    if !matches!(r.membership.change, RosterChange::Enroll { .. }) {
        return Err(invalid("not a Pairing flow"));
    }
    Ok(ConsentContext {
        kind: ConsentFlow::Pairing,
        hash: b64::encode(&Sha256::digest(
            format!(
                "ottiri-pairing-consent-transcript-v1\n{}\n{}",
                b64::encode(transcript_hash),
                consent_proposal_hash(r)?
            )
            .as_bytes(),
        )),
    })
}
pub fn consent_message(
    r: &Roster,
    expires_at: u64,
    context: &ConsentContext,
) -> Result<Vec<u8>, RosterError> {
    Ok(format!(
        "{CONSENT_CONTEXT}{}\n{}\n{}\n{}",
        consent_proposal_hash(r)?,
        expires_at,
        context.kind.as_str(),
        context.hash
    )
    .into_bytes())
}
fn valid_context(r: &Roster, context: &ConsentContext) -> bool {
    if b64::decode_array::<32>(&context.hash).is_err() {
        return false;
    }
    if matches!(r.membership.change, RosterChange::Enroll { .. }) {
        context.kind == ConsentFlow::Pairing
    } else {
        local_consent_context(r).as_ref() == Ok(context)
    }
}
/// A consent expiry (stamped by the consenting machine) within the 600 s operation window
/// that starts at the proposal's issue time (stamped by the approver), allowing
/// [`super::MAX_CLOCK_SKEW_SECS`] between the two clocks either way.
fn consent_window(issued_at: u64, expires_at: u64) -> bool {
    expires_at.saturating_add(super::MAX_CLOCK_SKEW_SECS) >= issued_at
        && expires_at.saturating_sub(issued_at) <= 600 + super::MAX_CLOCK_SKEW_SECS
}
fn proofs(r: &Roster, required: &[SignKey], proofs: &[ConsentProof]) -> Result<(), RosterError> {
    if proofs.len() != required.len() {
        return Err(invalid("missing consent/possession"));
    }
    let mut seen = HashSet::new();
    for p in proofs {
        if !required.contains(&p.key)
            || !seen.insert(p.key)
            // `expires_at` is the consenting machine's stamp, `issued_at` the approver's.
            || !consent_window(r.issued_at, p.expires_at)
            || !valid_context(r, &p.context)
            || proofs
                .first()
                .is_some_and(|first| first.context != p.context)
            || !verify(
                &p.key,
                &consent_message(r, p.expires_at, &p.context)?,
                &p.signature,
            )
        {
            return Err(invalid("invalid consent/possession"));
        }
    }
    Ok(())
}
pub fn verify_genesis(r: &Roster) -> Result<(), RosterError> {
    verify_genesis_roster(r, false)
}
fn verify_genesis_roster(r: &Roster, unsigned: bool) -> Result<(), RosterError> {
    let m = &r.membership;
    let RosterChange::Genesis { proofs: ps } = &m.change else {
        return Err(invalid("genesis change"));
    };
    if !m.retired.is_empty() || m.enrollments.iter().any(|e| e.enrolled_at != r.issued_at) {
        return Err(invalid("invalid new unit"));
    }
    let creator = m
        .unit_for(&r.signed_by)
        .ok_or(RosterError::SignerNotMember)?;
    if creator.kind != EnrollmentKind::Computer {
        return Err(invalid("genesis requires Computer"));
    }
    if unsigned {
        return Ok(());
    }
    proofs(
        r,
        &r.members.iter().map(|m| m.sign_key).collect::<Vec<_>>(),
        ps,
    )
}
/// Checks the full allowed delta and the signer's authority under the previous head.
pub fn verify_transition(prev: &SignedRoster, next: &SignedRoster) -> Result<(), RosterError> {
    verify_transition_roster(prev, next.roster(), false)
}
fn verify_transition_roster(
    prev: &SignedRoster,
    n: &Roster,
    unsigned_proposal: bool,
) -> Result<(), RosterError> {
    let p = prev.roster();
    if p.relay_url != n.relay_url || n.issued_at < p.issued_at {
        return Err(invalid("Relay move or clock rollback"));
    }
    let m = &n.membership;
    let signer = p.member(&n.signed_by).ok_or(RosterError::SignerNotMember)?;
    let old = &p.membership;
    let own = old
        .unit_for(&n.signed_by)
        .ok_or(RosterError::SignerNotMember)?;
    let admin = signer.role == Role::Desktop || signer.role == Role::Mobile;
    let (removed, added, ps): (Vec<String>, Option<&Enrollment>, Option<&Vec<ConsentProof>>) =
        match &m.change {
            RosterChange::Enroll {
                enrollment_id,
                proofs,
            } if admin => (
                vec![],
                Some(
                    m.unit(enrollment_id)
                        .ok_or_else(|| invalid("new unit missing"))?,
                ),
                Some(proofs),
            ),
            RosterChange::Remove { enrollment_id } if admin || own.id == *enrollment_id => {
                (vec![enrollment_id.clone()], None, None)
            }
            _ => return Err(invalid("change outside signer scope")),
        };
    if removed.iter().collect::<HashSet<_>>().len() != removed.len()
        || removed.iter().any(|id| old.unit(id).is_none())
    {
        return Err(invalid("removal target"));
    }
    let mut retired = old.retired.clone();
    retired.extend(removed.clone());
    if !same_ids(&retired, &m.retired) {
        return Err(invalid("retired IDs changed"));
    }
    let survivors = old
        .enrollments
        .iter()
        .filter(|e| !removed.contains(&e.id))
        .collect::<Vec<_>>();
    if m.enrollments.len() != survivors.len() + usize::from(added.is_some())
        || survivors.iter().any(|e| m.unit(&e.id) != Some(*e))
    {
        return Err(invalid("immutable unit changed"));
    }
    let removed_keys = removed
        .iter()
        .flat_map(|id| old.unit(id).unwrap().members.clone())
        .collect::<Vec<_>>();
    if !retained(p, n, &removed_keys) {
        return Err(invalid("retained member changed"));
    }
    if let Some(e) = added {
        if old.unit(&e.id).is_some() || old.retired.contains(&e.id) || e.enrolled_at != n.issued_at
        {
            return Err(invalid("unsafe new unit"));
        }
        if e.members.iter().any(|k| p.member(k).is_some()) {
            return Err(invalid("member already enrolled"));
        }
        if !unsigned_proposal {
            proofs(n, &e.members, ps.unwrap())?;
        }
    }
    let expected_keys = survivors
        .iter()
        .flat_map(|e| e.members.iter())
        .chain(added.into_iter().flat_map(|e| e.members.iter()))
        .collect::<HashSet<_>>();
    if expected_keys.len() != n.members.len()
        || n.members
            .iter()
            .any(|m| !expected_keys.contains(&m.sign_key))
    {
        return Err(invalid("unexpected member delta"));
    }
    Ok(())
}
/// The typed successor of `prev` that removes the whole enrollment unit `enrollment_id`
/// (a Computer's Desktop and Daemon together, never half of it): every member of the unit
/// goes, its id joins `retired`, and the result must be a valid successor signed by `signer`
/// (so a Daemon signer removing another unit fails here, not at the Relay).
pub fn remove_unit(
    prev: &SignedRoster,
    signer: &dyn Signer,
    now: u64,
    enrollment_id: &str,
) -> Result<SignedRoster, RingError> {
    let p = prev.roster();
    let mut r = p.clone();
    let m = &mut r.membership;
    let unit = m
        .unit(enrollment_id)
        .cloned()
        .ok_or_else(|| invalid("removal target"))?;
    m.enrollments.retain(|e| e.id != unit.id);
    m.retired.push(unit.id.clone());
    m.change = RosterChange::Remove {
        enrollment_id: unit.id,
    };
    r.version = p.version + 1;
    r.prev = Some(prev.hash());
    r.signed_by = signer.sign_key();
    r.issued_at = now.max(p.issued_at);
    r.members.retain(|x| !unit.members.contains(&x.sign_key));
    let signed = r.sign(signer)?;
    super::chain::verify_successor(prev, &signed)?;
    Ok(signed)
}

pub(crate) fn verify_embedded_signatures(r: &Roster) -> Result<(), RosterError> {
    let m = &r.membership;
    if let Some(ps) = m.proofs() {
        for p in ps {
            if !verify(
                &p.key,
                &consent_message(r, p.expires_at, &p.context)?,
                &p.signature,
            ) {
                return Err(RosterError::BadSignature);
            }
        }
    }
    Ok(())
}

/// Structural verification of an honestly unsigned Enroll; this never verifies or creates
/// consent. Callers must verify final Noise context and obtain real proofs before signing.
/// The approver is a Computer's Desktop or a Mobile: a Daemon never approves a Device Code.
pub fn verify_enroll_proposal(prev: &SignedRoster, n: &Roster) -> Result<(), RosterError> {
    n.validate()?;
    if !matches!(&n.membership.change, RosterChange::Enroll { proofs, .. } if proofs.is_empty())
        || n.ring_id != *prev.ring_id()
        || n.version != prev.version() + 1
        || n.prev.as_deref() != Some(&prev.hash())
        || !enroll_approver(prev, &n.signed_by)
    {
        return Err(invalid("not an unsigned approver Enroll"));
    }
    verify_transition_roster(prev, n, true)
}

/// `key` may approve a Device Code on `head`: a computer's Desktop or a phone, never a
/// Daemon.
pub fn enroll_approver(head: &SignedRoster, key: &SignKey) -> bool {
    let unit = head.roster().membership.unit_for(key);
    matches!(
        (head.member(key).map(|m| m.role), unit.map(|u| &u.kind)),
        (Some(Role::Desktop), Some(EnrollmentKind::Computer))
            | (Some(Role::Mobile), Some(EnrollmentKind::Mobile))
    )
}

/// Checks a genesis that nobody consented to yet, with the same structural rules as the final
/// verifier. This creates no proof or membership authority.
pub fn verify_genesis_proposal(n: &Roster) -> Result<(), RosterError> {
    n.validate()?;
    if !matches!(&n.membership.change, RosterChange::Genesis { proofs } if proofs.is_empty()) {
        return Err(invalid("not an unsigned genesis"));
    }
    if n.version != 1 || n.prev.is_some() || n.ring_id != super::RingId::derive(&n.signed_by) {
        return Err(invalid("genesis identity or predecessor"));
    }
    if n.member(&n.signed_by)
        .is_none_or(|m| m.role != Role::Desktop)
    {
        return Err(RosterError::SignerNotDesktop);
    }
    verify_genesis_roster(n, true)
}

#[cfg(test)]
mod skew_tests {
    use super::*;

    /// A consent expiry (the joining machine's clock) and the proposal's issue time
    /// (the approver's clock) may be up to `MAX_CLOCK_SKEW_SECS` apart either way.
    #[test]
    fn consent_window_tolerates_bounded_clock_skew() {
        let skew = crate::ring::MAX_CLOCK_SKEW_SECS;
        let issued = 10_000;
        // Same clock: the intent expires within 600 s of the proposal.
        assert!(consent_window(issued, issued + 600));
        assert!(consent_window(issued, issued + 1));
        // Joiner 30 s ahead, approved at once: expiry 630 s after the proposal.
        assert!(consent_window(issued, issued + 630));
        // Approver ahead near the code's expiry: the expiry reads as passed.
        assert!(consent_window(issued, issued - 30));
        // The bound holds both ways.
        assert!(consent_window(issued, issued + 600 + skew));
        assert!(!consent_window(issued, issued + 600 + skew + 1));
        assert!(consent_window(issued, issued - skew));
        assert!(!consent_window(issued, issued - skew - 1));
    }
}
