//! Ring changes from this phone: approving a Device Code (adding a
//! machine), removing a machine (this phone included), settling a change whose outcome is
//! open, learning this phone's own removal, setting a membership aside, and finishing this
//! phone's own interrupted join. The protocol work is ottiri-protocol's
//! (`relay::approve`, `relay::remove`, `relay::check_removal`); this module only keeps the
//! journals, fences the results and turns them into the snapshot.
//!
//! **One change at a time.** A change takes the reservation before it prepares
//! anything; a second one, or one while a change is still finishing (`pending-op.json`), is
//! `busy`. A change carries the generation and attachment it started in: a disconnect (the
//! app went to the background), a lock (`cancel_approval`), a forget or a new attachment
//! cancels it before it publishes, and a result of an older generation changes nothing.
//!
//! **Journals last.** The operation record is stored before anything is published and
//! removed only after the resulting chain is stored. A set-aside writes its marker first and
//! is finished at the next start when it was interrupted.

use super::*;
use crate::store::{AsideFile, PendingFile};
use ottiri_protocol::ring::device_code::DeviceCode;
use ottiri_protocol::ring::pairing::PairRefusal;
use ottiri_protocol::ring::relay::approve::{self, ApprovalOp, ApproveError, JoinCheck};
use ottiri_protocol::ring::relay::remove::{self, RemovalOp, RemoveError, Resume};
use ottiri_protocol::ring::relay::RemovalCheck;
use ottiri_protocol::ring::{SignedRoster, Signer};

/// How long a removal waits for the Relay's answer.
const PUBLISH_WAIT: Duration = Duration::from_secs(15);

/// The wait after a refusal at an unchanged signed head (see `removal_loop`).
#[derive(Default)]
pub(crate) struct Refusals {
    delay: Duration,
}

/// The reservation of the one running change.
pub(super) struct Mutation {
    cancel: Cancel,
}

/// What a change runs with, taken under the reservation.
struct Reserved {
    gen: u64,
    lease: u64,
    cancel: Cancel,
    connector: Arc<Connector>,
    keys: Arc<DeviceKeys>,
    chain: RosterChain,
}

/// Releases the reservation however the change ends.
struct Release<'a>(&'a Core);
impl Drop for Release<'_> {
    fn drop(&mut self) {
        *lk(&self.0.mutation) = None;
    }
}

const SIMULATED: &str = "simulated crash";

fn simulated() -> FfiError {
    FfiError::internal(SIMULATED)
}

pub(super) fn notice(aside: Option<&AsideFile>) -> Option<AsideNotice> {
    let a = aside?;
    let reason = match a.reason.as_str() {
        "removed" => AsideReason::Removed,
        _ => return None,
    };
    Some(AsideNotice {
        reason,
        ring_id: a.ring_id.clone(),
        at_ms: a.at_ms,
    })
}

/// The head's enrollment units as the app lists them.
pub(super) fn machines(
    head: &SignedRoster,
    me: Option<&SignKey>,
    presence: &dyn Fn(&SignKey) -> PresenceView,
) -> Vec<MachineView> {
    let m = &head.roster().membership;
    let role = |k: &SignKey, r: Role| head.member(k).is_some_and(|m| m.role == r);
    m.enrollments
        .iter()
        .map(|e| {
            let named = e
                .members
                .iter()
                .find(|k| role(k, Role::Desktop))
                .or(e.members.first());
            let seen = e
                .members
                .iter()
                .find(|k| role(k, Role::Daemon))
                .or(e.members.first());
            MachineView {
                enrollment_id: e.id.clone(),
                kind: (&e.kind).into(),
                name: named
                    .and_then(|k| head.member(k))
                    .map(|m| m.name.clone())
                    .unwrap_or_default(),
                member_keys: e.members.iter().map(|k| k.to_b64()).collect(),
                is_me: me.is_some_and(|k| e.members.contains(k)),
                presence: seen.map(presence).unwrap_or(PresenceView::Unknown),
            }
        })
        .collect()
}

pub(super) fn pending_view(p: &PendingFile) -> PendingOpView {
    PendingOpView {
        kind: if p.kind == "approve" {
            PendingOpKind::Approve
        } else {
            PendingOpKind::Remove
        },
        target_name: p.target_name.clone(),
        self_removal: p.self_removal,
    }
}

/// `check_device_code`: the words parse, or why not. Never echoes them.
pub(crate) fn check_device_code(text: &str) -> Result<DeviceCode, FfiError> {
    DeviceCode::parse(text).map_err(|e| {
        if e.to_string().contains("unknown device word") {
            FfiError::ring("unknown_word")
        } else {
            FfiError::ring("invalid_code")
        }
    })
}

fn approve_error(e: &ApproveError) -> FfiError {
    FfiError::ring(e.as_code())
}

fn remove_error(e: &RemoveError) -> FfiError {
    FfiError::ring(match e {
        RemoveError::Offline => "offline",
        RemoveError::Conflict => "conflict",
        RemoveError::Uncertain => "uncertain",
        RemoveError::Refused(_) => "refused",
        RemoveError::NotAuthorized => "not_authorized",
        // The retry's record could not be stored (or the change was cancelled): nothing more
        // was sent and the original lost its slot.
        RemoveError::Journal(_) => "conflict",
        // Callers treat it as done before mapping.
        RemoveError::NotInRing => "refused",
    })
}

fn retired(chain: &RosterChain, id: &str) -> bool {
    chain
        .head()
        .roster()
        .membership
        .retired
        .iter()
        .any(|r| r == id)
}

impl Core {
    // ---- Start ---------------------------------------------------------------------------

    /// At open, before the app sees anything: an interrupted set-aside finishes, journals
    /// whose purpose is gone are dropped, and an interrupted join is reconciled.
    pub(super) fn recover_at_open(self: &Arc<Self>) -> Result<(), FfiError> {
        if self.store.aside_unfinished() {
            let marker = self.store.load_aside().unwrap_or(AsideFile {
                v: 1,
                reason: "self".into(),
                ring_id: String::new(),
                at_ms: hosts::now_ms(),
            });
            return self.finish_aside(&marker);
        }
        let (paired, joining, pending) = {
            let st = self.st();
            (
                st.chain.is_some(),
                st.joining.is_some(),
                st.pending.is_some(),
            )
        };
        if paired && joining {
            self.store.clear_join()?;
            self.st().joining = None;
        }
        if !paired && pending {
            self.store.clear_pending()?;
            self.st().pending = None;
        }
        if !paired && joining {
            self.reconcile_join();
        }
        Ok(())
    }

    // ---- Set-aside -----------------------------------------------------------------------

    /// Sets the membership aside now (on the operation queue, or at open): the marker, then
    /// `ring.json` kept aside, the rest of the membership wiped, the hardware key destroyed.
    /// The next pairing makes new keys: every set-aside rotates the identity.
    fn set_aside_now(self: &Arc<Self>, reason: &str, ring_id: String) -> Result<(), FfiError> {
        let marker = AsideFile {
            v: 1,
            reason: reason.into(),
            ring_id,
            at_ms: hosts::now_ms(),
        };
        self.store.begin_set_aside(&marker)?;
        if self.crash(Phase::AsideMarked) {
            return Err(simulated());
        }
        self.finish_aside(&marker)
    }

    fn finish_aside(self: &Arc<Self>, marker: &AsideFile) -> Result<(), FfiError> {
        // No unregistering: the Hosts no longer trust this phone, or cannot be reached.
        self.teardown(ByeReason::parse("reset").expect("a valid reason"));
        self.bump_push_revision();
        self.st().push = crate::push::PushSt {
            triggers: (true, true, true),
            agent_words: true,
            ..Default::default()
        };
        self.store.finish_set_aside(marker)?;
        crate::push::wipe(self)?;
        self.cfg.vault.destroy().map_err(|e| FfiError::Keystore {
            message: e.to_string(),
        })?;
        {
            let mut st = self.st();
            st.device = None;
            st.chain = None;
            st.keys_unavailable = false;
            st.hosts.clear();
            st.reads.clear();
            st.completion_reads.clear();
            st.carrier = Default::default();
            st.offered.clear();
            st.ent_cache = EntitlementCache::default();
            st.quota_until = None;
            st.pending = None;
            st.outcome = None;
            st.joining = None;
            st.join_not_done = None;
            st.aside = (marker.reason != "self").then(|| marker.clone());
        }
        lk(&self.pending_resumes).clear();
        self.changed();
        Ok(())
    }

    /// Whether `evidence` still says this phone (`key`) is removed from the chain stored now:
    /// the same identity, and the evidence extends the stored chain and no longer lists it.
    /// Delayed evidence about an earlier identity or Ring is discarded.
    fn removal_fenced(&self, key: &SignKey, evidence: &RosterChain) -> bool {
        let st = self.st();
        st.device.as_ref().is_some_and(|d| d.sign_key == *key)
            && st.chain.as_ref().is_some_and(|stored| {
                stored
                    .extended(evidence.versions())
                    .is_ok_and(|(merged, _)| merged.member(key).is_none())
            })
    }

    /// Sets this phone's membership aside for its verified removal (`removed`, with the
    /// notice; `self`, a self-removal, without one), once `evidence` passes the fence. False:
    /// discarded.
    pub(super) fn set_aside_removed(
        self: &Arc<Self>,
        reason: &'static str,
        key: SignKey,
        evidence: RosterChain,
    ) -> bool {
        if !self.removal_fenced(&key, &evidence) {
            return false;
        }
        self.bump();
        self.chats.revoke_all();
        self.lives.revoke_all();
        self.replies.fail_all();
        self.artifacts.forget();
        drop(self.enqueue(move |core| {
            if !core.removal_fenced(&key, &evidence) {
                return;
            }
            let ring = evidence.ring_id().as_str().to_string();
            // A failure leaves the marker: the next start finishes it.
            let _ = core.set_aside_now(reason, ring);
        }));
        true
    }

    // ---- The reservation -------------------------------------------------------------------

    pub(super) fn cancel_change(&self) {
        if let Some(m) = lk(&self.mutation).as_ref() {
            m.cancel.store(true, Ordering::Release);
        }
    }

    /// Stops a Ring change before it publishes (the app locked, the screen left).
    pub(crate) fn cancel_approval(&self) {
        self.cancel_change();
    }

    fn reserve(&self) -> Result<Reserved, FfiError> {
        let _g = lk(&self.gate);
        let st = self.st();
        let Some(chain) = st.chain.clone() else {
            return Err(FfiError::NotPaired);
        };
        let mut mutation = lk(&self.mutation);
        if st.pairing || st.joining.is_some() || st.pending.is_some() || mutation.is_some() {
            return Err(FfiError::ring("busy"));
        }
        let gen = self.generation();
        // Not connected: nothing is sent and nothing is queued.
        let Some(live) = st
            .live
            .as_ref()
            .filter(|l| l.gen == gen && matches!(st.link, Link::Connected { .. }))
        else {
            return Err(FfiError::ring("offline"));
        };
        let cancel: Cancel = Arc::new(AtomicBool::new(false));
        *mutation = Some(Mutation {
            cancel: cancel.clone(),
        });
        Ok(Reserved {
            gen,
            lease: self.lease.load(Ordering::Acquire),
            cancel,
            connector: live.connector.clone(),
            keys: live.keys.clone(),
            chain,
        })
    }

    fn still(&self, r: &Reserved) -> bool {
        !r.cancel.load(Ordering::Acquire) && self.current(r.gen) && self.lease_is(r.lease)
    }

    /// Stores the operation record before anything is published, under the gate: a forget
    /// or a disconnect is wholly before it (nothing stored, `cancelled`) or after it.
    fn journal(&self, r: &Reserved, f: PendingFile) -> Result<(), FfiError> {
        {
            let _g = lk(&self.gate);
            if !self.still(r) {
                return Err(FfiError::ring("cancelled"));
            }
            self.store.save_pending(&f)?;
            self.st().pending = Some(f);
        }
        self.changed();
        Ok(())
    }

    /// The protocol's hook before a conflict retry is sent: the replacement record replaces
    /// the stored one first (durably, under the gate). Cancelled, locked away, superseded or
    /// not stored: `Err`, and the retry is not sent.
    fn rejournal(&self, r: &Reserved, op: serde_json::Value) -> Result<(), String> {
        let _g = lk(&self.gate);
        if !self.still(r) {
            return Err("cancelled".into());
        }
        let mut st = self.st();
        let Some(mut f) = st.pending.clone() else {
            return Err("no pending record".into());
        };
        f.op = op;
        self.store.save_pending(&f).map_err(|e| e.to_string())?;
        st.pending = Some(f);
        Ok(())
    }

    /// Nothing was published: the record goes (unless a newer generation owns the store).
    fn unjournal(&self, gen: u64) {
        {
            let _g = lk(&self.gate);
            if !self.current(gen) {
                return;
            }
            if self.store.clear_pending().is_ok() {
                self.st().pending = None;
            }
        }
        self.changed();
    }

    /// The change happened (or is settled): its chain is stored first, then its record goes.
    /// `Ok(true)`: durably completed. `Ok(false)`: superseded (another generation, or a
    /// replaced attachment): the record stays for the next resume. An error (a
    /// failed write) keeps the record too.
    fn finish_change(
        self: &Arc<Self>,
        gen: u64,
        lease: u64,
        chain: Option<&RosterChain>,
        outcome: Option<OpOutcome>,
    ) -> Result<bool, FfiError> {
        if !self.lease_is(lease) {
            return Ok(false);
        }
        if let Some(c) = chain {
            if !self.accept_chain(gen, c, true)? {
                return Ok(false);
            }
        }
        if self.crash(Phase::ChangeChainStored) {
            return Err(simulated());
        }
        {
            let _g = lk(&self.gate);
            if !self.current(gen) || !self.lease_is(lease) {
                return Ok(false);
            }
            self.store.clear_pending()?;
            let mut st = self.st();
            st.pending = None;
            if outcome.is_some() {
                st.outcome = outcome;
            }
        }
        self.changed();
        Ok(true)
    }

    /// A finished change whose completion was superseded or failed: it stays journaled and
    /// is settled by itself.
    fn finished_or_settle(self: &Arc<Self>, done: Result<bool, FfiError>) -> Result<(), FfiError> {
        match done {
            Ok(true) => Ok(()),
            Ok(false) => {
                self.settle_pending();
                Err(FfiError::ring("uncertain"))
            }
            // A simulated death (tests): nothing runs after it.
            Err(e) if matches!(&e, FfiError::Internal { message } if message == SIMULATED) => {
                Err(e)
            }
            Err(e) => {
                self.settle_pending();
                Err(e)
            }
        }
    }

    pub(crate) fn dismiss_outcome(&self) {
        self.st().outcome = None;
        self.changed();
    }

    // ---- Approve a Device Code -------------------------------------------------------------

    pub(crate) fn approve_device_code(
        self: &Arc<Self>,
        text: String,
    ) -> Result<futures_channel::oneshot::Receiver<Result<ApprovedView, FfiError>>, FfiError> {
        let code = {
            let text = Zeroizing::new(text);
            check_device_code(&text)?
        };
        let r = self.reserve()?;
        let (tx, rx) = futures_channel::oneshot::channel();
        let core = self.clone();
        std::thread::Builder::new()
            .name("ottiri-ffi-approve".into())
            .spawn(move || {
                let _release = Release(&core);
                let _ = tx.send(core.approve_job(&r, &code));
            })
            .map_err(FfiError::internal)?;
        Ok(rx)
    }

    fn approve_job(
        self: &Arc<Self>,
        r: &Reserved,
        code: &DeviceCode,
    ) -> Result<ApprovedView, FfiError> {
        let prepared = approve::prepare_approval(
            r.connector.clone(),
            r.keys.clone(),
            code,
            &self.cfg.pair,
            Some(&r.cancel),
        )
        .map_err(|e| approve_error(&e))?;
        // Dropping `prepared` from here on publishes nothing and ends the exchange.
        if self.crash(Phase::ChangePrepared) {
            return Err(simulated());
        }
        let op = prepared.op().clone();
        self.journal(
            r,
            PendingFile {
                v: 1,
                kind: "approve".into(),
                op: serde_json::to_value(&op).map_err(FfiError::internal)?,
                target_name: Some(op.target.principal().name.clone()),
                self_removal: false,
                started_at_ms: hosts::now_ms(),
            },
        )?;
        if self.crash(Phase::ChangeStored) {
            return Err(simulated());
        }
        if !self.still(r) {
            self.unjournal(r.gen);
            return Err(FfiError::ring("cancelled"));
        }
        let result = approve::publish_approval(prepared, &mut |next| {
            self.rejournal(r, serde_json::to_value(next).map_err(|e| e.to_string())?)
        });
        match result {
            Ok(device) => {
                if self.crash(Phase::ChangePublished) {
                    return Err(simulated());
                }
                let done = self.finish_change(r.gen, r.lease, Some(&device.chain), None);
                self.finished_or_settle(done)?;
                Ok(ApprovedView {
                    enrollment_id: device.enrollment_id.clone(),
                    kind: (&device.kind).into(),
                    names: device.names.clone(),
                    replaced_standalone: device.replaced.is_some(),
                })
            }
            Err(ApproveError::Uncertain) => {
                self.settle_pending();
                Err(FfiError::ring("uncertain"))
            }
            Err(e) => {
                // Nothing was enrolled; the machine's standalone unit may be gone already.
                let head = r.connector.chain();
                let lost = op
                    .replaced
                    .as_ref()
                    .is_some_and(|x| retired(&head, &x.enrollment_id));
                if lost {
                    let done = self.finish_change(
                        r.gen,
                        r.lease,
                        Some(&head),
                        Some(OpOutcome::NotDone {
                            kind: PendingOpKind::Approve,
                            standalone_removed: true,
                        }),
                    );
                    self.finished_or_settle(done)?;
                    return Err(FfiError::ring("not_done_standalone"));
                }
                self.unjournal(r.gen);
                if r.cancel.load(Ordering::Acquire) && !matches!(e, ApproveError::Cancelled) {
                    return Err(FfiError::ring("cancelled"));
                }
                Err(approve_error(&e))
            }
        }
    }

    // ---- Remove a machine ------------------------------------------------------------------

    pub(crate) fn remove_machine(
        self: &Arc<Self>,
        enrollment_id: String,
    ) -> Result<futures_channel::oneshot::Receiver<Result<(), FfiError>>, FfiError> {
        let r = self.reserve()?;
        let (tx, rx) = futures_channel::oneshot::channel();
        let core = self.clone();
        std::thread::Builder::new()
            .name("ottiri-ffi-remove".into())
            .spawn(move || {
                let _release = Release(&core);
                let _ = tx.send(core.remove_job(&r, &enrollment_id));
            })
            .map_err(FfiError::internal)?;
        Ok(rx)
    }

    fn remove_job(self: &Arc<Self>, r: &Reserved, id: &str) -> Result<(), FfiError> {
        let me = r.keys.sign_key();
        let head = r.chain.head();
        let unit = head.roster().membership.unit(id).cloned();
        let self_removal = unit.as_ref().is_some_and(|u| u.members.contains(&me));
        let op = match remove::prepare_removal(&r.connector, &*r.keys, id) {
            Ok(op) => op,
            // Already gone: done.
            Err(RemoveError::NotInRing) => return Ok(()),
            Err(e) => return Err(remove_error(&e)),
        };
        if self.crash(Phase::ChangePrepared) {
            return Err(simulated());
        }
        let name = machines(head, Some(&me), &|_| PresenceView::Unknown)
            .into_iter()
            .find(|m| m.enrollment_id == id)
            .map(|m| m.name);
        self.journal(
            r,
            PendingFile {
                v: 1,
                kind: "remove".into(),
                op: serde_json::to_value(&op).map_err(FfiError::internal)?,
                target_name: name,
                self_removal,
                started_at_ms: hosts::now_ms(),
            },
        )?;
        if self.crash(Phase::ChangeStored) {
            return Err(simulated());
        }
        if !self.still(r) {
            self.unjournal(r.gen);
            return Err(FfiError::ring("cancelled"));
        }
        let published = match remove::publish_removal(
            &r.connector,
            &*r.keys,
            &op,
            Instant::now() + PUBLISH_WAIT,
            &mut |fresh| self.rejournal(r, serde_json::to_value(fresh).map_err(|e| e.to_string())?),
        ) {
            Ok(chain) => chain,
            Err(RemoveError::NotInRing) => r.connector.chain(),
            Err(RemoveError::Uncertain) => {
                self.settle_pending();
                return Err(FfiError::ring("uncertain"));
            }
            Err(RemoveError::Journal(_)) if r.cancel.load(Ordering::Acquire) => {
                self.unjournal(r.gen);
                return Err(FfiError::ring("cancelled"));
            }
            Err(e) => {
                self.unjournal(r.gen);
                return Err(remove_error(&e));
            }
        };
        if self.crash(Phase::ChangePublished) {
            return Err(simulated());
        }
        if self_removal {
            // This phone is out: set aside (identity rotated), no notice. The journal goes
            // with the membership.
            if !self.set_aside_removed("self", me, published) {
                // The stored chain moved meanwhile: the removal check settles it.
                self.check_removal(r.gen);
            }
            return Ok(());
        }
        let done = self.finish_change(r.gen, r.lease, Some(&published), None);
        self.finished_or_settle(done)
    }

    // ---- Settling a pending change ----------------------------------------------------

    /// Reads, without publishing anything new, what became of the pending change: on every
    /// connection, on Try again ([`Core::check_pending`]) and with backoff while it is open.
    pub(super) fn settle_pending(self: &Arc<Self>) {
        if self.st().pending.is_none() {
            return;
        }
        self.settle_kick.store(true, Ordering::Release);
        if self.settling.swap(true, Ordering::AcqRel) {
            return;
        }
        let core = self.clone();
        let spawned = std::thread::Builder::new()
            .name("ottiri-ffi-settle".into())
            .spawn(move || loop {
                core.settle_loop();
                core.settling.store(false, Ordering::Release);
                // A kick that came after the loop's last look starts it again.
                if !(core.settle_kick.load(Ordering::Acquire)
                    && core.st().pending.is_some()
                    && core.connected_live().is_some()
                    && !core.settling.swap(true, Ordering::AcqRel))
                {
                    return;
                }
            });
        if spawned.is_err() {
            self.settling.store(false, Ordering::Release);
        }
    }

    fn connected_live(&self) -> Option<(u64, Arc<Connector>)> {
        let st = self.st();
        let gen = self.generation();
        st.live
            .as_ref()
            .filter(|l| l.gen == gen && matches!(st.link, Link::Connected { .. }))
            .map(|l| (gen, l.connector.clone()))
    }

    fn settle_loop(self: &Arc<Self>) {
        let mut wait = self.cfg.backoff_unit * 2;
        loop {
            self.settle_kick.store(false, Ordering::Release);
            let Some(p) = self.st().pending.clone() else {
                return;
            };
            // Not connected: the next connection settles it.
            let Some((gen, connector)) = self.connected_live() else {
                return;
            };
            let lease = self.lease.load(Ordering::Acquire);
            let settled = match p.kind.as_str() {
                "approve" => self.settle_approval(gen, lease, &connector, &p),
                _ => self.settle_removal(gen, lease, &connector, &p),
            };
            if settled {
                return;
            }
            if !self.wait_kick(&self.settle_kick, wait, gen) {
                return;
            }
            wait = (wait * 2).min(self.cfg.backoff_unit * 60);
        }
    }

    /// True: settled and durably completed (or nothing more to do here); false: try again.
    fn settle_approval(
        self: &Arc<Self>,
        gen: u64,
        lease: u64,
        connector: &Connector,
        p: &PendingFile,
    ) -> bool {
        let Ok(op) = serde_json::from_value::<ApprovalOp>(p.op.clone()) else {
            self.unjournal(gen);
            return true;
        };
        match approve::resume_approval(connector, &op) {
            Resume::Done(device) => {
                if self.crash(Phase::ChangePublished) {
                    return true;
                }
                matches!(
                    self.finish_change(
                        gen,
                        lease,
                        Some(&device.chain),
                        Some(OpOutcome::Done {
                            kind: PendingOpKind::Approve,
                            names: device.names.clone(),
                        }),
                    ),
                    Ok(true)
                )
            }
            Resume::NotDone { standalone_removed } => matches!(
                self.finish_change(
                    gen,
                    lease,
                    None,
                    Some(OpOutcome::NotDone {
                        kind: PendingOpKind::Approve,
                        standalone_removed,
                    }),
                ),
                Ok(true)
            ),
            Resume::Retry => false,
        }
    }

    fn settle_removal(
        self: &Arc<Self>,
        gen: u64,
        lease: u64,
        connector: &Connector,
        p: &PendingFile,
    ) -> bool {
        let Ok(op) = serde_json::from_value::<RemovalOp>(p.op.clone()) else {
            self.unjournal(gen);
            return true;
        };
        match remove::resume_removal(connector, &op) {
            Resume::Done(chain) => {
                if self.crash(Phase::ChangePublished) {
                    return true;
                }
                if p.self_removal {
                    let Some(me) = self.st().device.as_ref().map(|d| d.sign_key) else {
                        return true;
                    };
                    if !self.set_aside_removed("self", me, chain) {
                        self.check_removal(gen);
                    }
                    return true;
                }
                matches!(
                    self.finish_change(
                        gen,
                        lease,
                        Some(&chain),
                        Some(OpOutcome::Done {
                            kind: PendingOpKind::Remove,
                            names: vec![],
                        }),
                    ),
                    Ok(true)
                )
            }
            Resume::NotDone { .. } => matches!(
                self.finish_change(
                    gen,
                    lease,
                    None,
                    Some(OpOutcome::NotDone {
                        kind: PendingOpKind::Remove,
                        standalone_removed: false,
                    }),
                ),
                Ok(true)
            ),
            Resume::Retry => false,
        }
    }

    /// Waits up to `d`; false once generation `gen` is over. A kick ends it early.
    fn wait_kick(&self, kick: &AtomicBool, d: Duration, gen: u64) -> bool {
        let until = Instant::now() + d;
        while Instant::now() < until {
            if !self.current(gen) {
                return false;
            }
            if kick.load(Ordering::Acquire) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20).min(d));
        }
        self.current(gen)
    }

    /// Try again: settle the pending change now, reconcile an interrupted join now, and
    /// look again at a removal or a waiting connection.
    pub(crate) fn check_pending(self: &Arc<Self>) {
        let (joining, gen, connector, removed) = {
            let st = self.st();
            let gen = self.generation();
            (
                st.joining.is_some(),
                gen,
                st.live
                    .as_ref()
                    .filter(|l| l.gen == gen)
                    .map(|l| l.connector.clone()),
                matches!(st.link, Link::Removed { .. }),
            )
        };
        if joining {
            self.join_kick.store(true, Ordering::Release);
            self.reconcile_join();
        }
        self.settle_pending();
        if removed {
            self.check_removal(gen);
        } else if let Some(c) = connector {
            c.kick();
        }
    }

    // ---- Learning this phone's removal -----------------------------------------------------

    /// The Relay refused or closed this phone's connection as removed. Single flight, on a
    /// thread of its own: the Relay's signed history (as a former member) decides. Removed:
    /// set aside with the notice (or none, for a pending self-removal). Still a member: the
    /// newer chain is kept and the Connector restarted. Unreachable: tried again with
    /// backoff while the connection stays stopped.
    pub(super) fn check_removal(self: &Arc<Self>, gen: u64) {
        if !self.current(gen) || self.checking_removal.swap(true, Ordering::AcqRel) {
            return;
        }
        let core = self.clone();
        let spawned = std::thread::Builder::new()
            .name("ottiri-ffi-removal".into())
            .spawn(move || {
                let kick = core.removal_loop(gen);
                // Released before the Connector dials again: its next refusal checks anew.
                core.checking_removal.store(false, Ordering::Release);
                match kick {
                    Some(c) => c.kick(),
                    // The Relay can have said it while this check ended.
                    None => core.check_if_removed(gen),
                }
            });
        if spawned.is_err() {
            self.checking_removal.store(false, Ordering::Release);
        }
    }

    /// [`Self::check_removal`], if the Relay closed the connection `gen` as removed and that is
    /// still to be decided.
    pub(super) fn check_if_removed(self: &Arc<Self>, gen: u64) {
        let open = {
            let st = self.st();
            st.live.as_ref().is_some_and(|l| l.gen == gen)
                && matches!(st.link, Link::Removed { .. })
                && st.device.is_some()
                && st.chain.is_some()
        };
        if open {
            self.check_removal(gen);
        }
    }

    /// `Some`: the Connector to dial again once this check is released.
    fn removal_loop(self: &Arc<Self>, gen: u64) -> Option<Arc<Connector>> {
        let mut wait = self.cfg.backoff_unit * 5;
        let mut first = true;
        loop {
            let (key, chain, keys, connector, self_removal) = {
                let st = self.st();
                let live = st.live.as_ref().filter(|l| l.gen == gen)?;
                if !self.current(gen) || (!first && !matches!(st.link, Link::Removed { .. })) {
                    return None;
                }
                let (Some(d), Some(c)) = (st.device.as_ref(), st.chain.as_ref()) else {
                    return None;
                };
                (
                    d.sign_key,
                    c.clone(),
                    live.keys.clone(),
                    live.connector.clone(),
                    st.pending
                        .as_ref()
                        .is_some_and(|p| p.kind == "remove" && p.self_removal),
                )
            };
            first = false;
            let signer: Arc<dyn Signer> = keys;
            match ottiri_protocol::ring::relay::check_removal(
                &chain,
                signer,
                None,
                self.cfg.timeouts.connect,
            ) {
                Ok(RemovalCheck::Removed(evidence)) => {
                    let reason = if self_removal { "self" } else { "removed" };
                    if self.set_aside_removed(reason, key, evidence) {
                        return None;
                    }
                    // The stored chain changed meanwhile: look again.
                }
                Ok(RemovalCheck::Member(newer)) => {
                    // A refusal without evidence never costs the membership.
                    let same = newer.head() == chain.head();
                    if newer.head().version() > chain.head().version() {
                        let _ = self.accept_chain(gen, &newer, false);
                        connector.set_chain(newer);
                    }
                    if !same {
                        *lk(&self.refusals) = Refusals::default();
                        return Some(connector);
                    }
                    // Refused although the signed head did not move: dial again with backoff,
                    // never in a tight loop.
                    let delay = {
                        let mut r = lk(&self.refusals);
                        let delay = r.delay.max(self.cfg.backoff_unit * 5);
                        r.delay = (delay * 2).min(self.cfg.backoff_unit * 300);
                        delay
                    };
                    let never = AtomicBool::new(false);
                    return self.wait_kick(&never, delay, gen).then_some(connector);
                }
                Err(_) => {}
            }
            let never = AtomicBool::new(false);
            if !self.wait_kick(&never, wait, gen) {
                return None;
            }
            wait = (wait * 2).min(self.cfg.backoff_unit * 300);
        }
    }

    // ---- This phone's own interrupted join --------------------------------------------

    /// A pairing failed or was cut after its join record was stored: the proofs may have
    /// left. A refusal that proves nothing was committed drops the record; otherwise the
    /// join is reconciled against the Relay by itself.
    /// `definitive`: the approver proved nothing was committed (see [`refusal_definitive`]).
    pub(super) fn after_failed_join(
        self: &Arc<Self>,
        gen: u64,
        record: Option<JoinRecord>,
        definitive: bool,
    ) {
        let Some(record) = record else {
            return;
        };
        if definitive {
            let _ = self.store.clear_join();
            return;
        }
        if !self.current(gen) {
            // A forget wipes it; a reload reconciles it at the next open.
            return;
        }
        self.st().joining = Some(record);
        self.changed();
        self.reconcile_join();
    }

    /// Single flight, with backoff: asks the Relay, as this phone, whether the join
    /// happened. Enrolled: the chain is installed (paired). Not enrolled once the code
    /// expired: the record goes (back to Pair).
    pub(super) fn reconcile_join(self: &Arc<Self>) {
        if self.reconciling_join.swap(true, Ordering::AcqRel) {
            return;
        }
        let core = self.clone();
        let spawned = std::thread::Builder::new()
            .name("ottiri-ffi-join".into())
            .spawn(move || {
                core.join_loop();
                core.reconciling_join.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            self.reconciling_join.store(false, Ordering::Release);
        }
    }

    fn join_loop(self: &Arc<Self>) {
        let mut wait = self.cfg.backoff_unit * 2;
        loop {
            self.join_kick.store(false, Ordering::Release);
            let gen = self.generation();
            let (record, device, paired) = {
                let st = self.st();
                (st.joining.clone(), st.device.clone(), st.chain.is_some())
            };
            let Some(record) = record else {
                return;
            };
            if paired && self.drop_join(gen) {
                return;
            }
            if device.is_none() && self.drop_join(gen) {
                // No keys: it cannot have joined under them.
                return;
            }
            let (false, Some(device)) = (paired, device) else {
                if !self.wait_kick(&self.join_kick, wait, gen) {
                    return;
                }
                continue;
            };
            let Ok(keys) = self.unwrap_keys(&device) else {
                return;
            };
            // Ends only once it is durably settled; a failed install, a failed write or the
            // pairing that started it still running are tried again (with backoff).
            match approve::check_join(keys, &record, None, self.cfg.timeouts) {
                JoinCheck::Enrolled(chain) => {
                    if matches!(self.install_joined(gen, &chain), Ok(true)) {
                        return;
                    }
                }
                JoinCheck::NotEnrolled if ent::now_s() >= record.expires_at => {
                    // Known not to have happened: back to Pair, saying so (never silently).
                    if self.drop_join_not_done(gen, &record) {
                        return;
                    }
                }
                JoinCheck::NotEnrolled | JoinCheck::Retry => {}
            }
            if !self.wait_kick(&self.join_kick, wait, gen) {
                return;
            }
            wait = (wait * 2).min(self.cfg.backoff_unit * 60);
        }
    }

    /// [`Core::drop_join`] for a join known not to have happened: the notice stays until
    /// the next pairing.
    fn drop_join_not_done(&self, gen: u64, record: &JoinRecord) -> bool {
        if !self.drop_join(gen) {
            return false;
        }
        if self.current(gen) {
            self.st().join_not_done = Some(AsideNotice {
                reason: AsideReason::JoinNotDone,
                ring_id: record.ring_id.as_str().to_string(),
                at_ms: hosts::now_ms(),
            });
            self.changed();
        }
        true
    }

    /// True: the record is gone (or another generation owns the store now).
    fn drop_join(&self, gen: u64) -> bool {
        {
            let _g = lk(&self.gate);
            if !self.current(gen) {
                return true;
            }
            if self.store.clear_join().is_err() {
                return false;
            }
            self.st().joining = None;
        }
        self.changed();
        true
    }

    /// The reconciled join: the verified chain is put in place (under the gate, fenced by
    /// the generation), then the record goes. `Ok(true)`: installed (or nothing left to do
    /// for this generation); `Ok(false)`: the pairing that wrote the record is still
    /// running: try again.
    fn install_joined(&self, gen: u64, chain: &RosterChain) -> Result<bool, FfiError> {
        let staged = self.store.stage_chain(chain)?;
        {
            let _g = lk(&self.gate);
            let mut st = self.st();
            if !self.current(gen) || st.chain.is_some() {
                return Ok(true);
            }
            if st.pairing {
                return Ok(false);
            }
            if st.device.is_none() {
                return Ok(false);
            }
            staged.commit().map_err(FfiError::storage)?;
            st.chain = Some(chain.clone());
            st.keys_unavailable = false;
            st.joining = None;
            // The journal goes last; a leftover one is dropped at the next start.
            let _ = self.store.clear_join();
        }
        self.changed();
        Ok(true)
    }
}

/// A pairing refusal that proves nothing naming this phone was committed.
pub(super) fn refusal_definitive(e: &PairError) -> bool {
    matches!(e, PairError::Refused(r) if *r != PairRefusal::PublicationUncertain)
}
