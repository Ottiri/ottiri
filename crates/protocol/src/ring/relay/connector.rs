//! The Connector: keeps one device connected to its Ring's Relay. [`RingClient`] dials once
//! and stops at the first loss; the Connector dials again with the shared backoff
//! ([`crate::backoff`]) and says goodbye when it stops. The Daemon and the
//! Desktop use it as is; the Mobile can use it through UniFFI later.
//!
//! **One attempt at a time.** One thread owns the lifecycle and makes every connect attempt
//! itself, so an attempt never starts before the one it supersedes has ended. Every attempt
//! has a generation: callbacks of an attempt that was superseded or stopped are ignored.
//! [`Connector::stop`] waits for an attempt in flight (bounded by the client's connect
//! timeout) and then says goodbye on it if it authenticated, so a successor never connects
//! while an older socket could still come up.
//!
//! A Ring stays on the Relay its first version names, so the Connector always dials that one.

use super::super::chain::RosterChain;
use super::super::{RingError, RosterError, SignKey, SignedRoster};
use super::client::{MemberStatus, PushRequest, RingClient, RingClientConfig, RingEvents, Ticket};
use super::wire::{close, ByeReason, CloseReason, ErrorCode, MemberPresence};
use crate::backoff::Backoff;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct ConnectorConfig {
    /// The chain this device trusts, its signer, TLS and timeouts. The chain's head names
    /// the Relay.
    pub client: RingClientConfig,
    /// The backoff schedule's unit (1 s in production).
    pub backoff_unit: Duration,
    /// A connection up this long resets the backoff.
    pub stable_after: Duration,
}

impl ConnectorConfig {
    pub fn new(client: RingClientConfig) -> Self {
        ConnectorConfig {
            client,
            backoff_unit: Duration::from_secs(1),
            stable_after: Duration::from_secs(10),
        }
    }
}

/// Where the Relay connection stands.
#[derive(Debug, Clone, PartialEq)]
pub enum LinkState {
    /// Dialing; `attempt` counts the failures since the last stable connection.
    Connecting { attempt: u32 },
    /// Authenticated and synced. `limited`: a Hosted Relay without a Hosted entitlement.
    Connected { limited: bool },
    /// The last attempt failed or the connection dropped; the next attempt starts after
    /// `retry_in` (from when this state was entered).
    Waiting { retry_in: Duration, error: String },
    /// No more attempts: stopped by the owner (`error: None`), or this device is no longer
    /// in the Ring. A new chain ([`Connector::set_chain`]) starts it again.
    Stopped { error: Option<String> },
}

/// What a Connector reports. Called on the Connector's or the client's threads, never under
/// a Connector lock, and only for the current attempt.
pub trait ConnectorEvents: Send + Sync {
    fn state(&self, _state: &LinkState) {}
    /// A newer verified chain (from the Relay, or a version this device published). Persist
    /// all of it.
    fn roster(&self, _chain: &RosterChain) {}
    fn presence(&self, _key: SignKey, _presence: &MemberPresence) {}
    /// The Relay refused or closed this device's connection as removed / not a member, and
    /// the Connector stopped (once per stop, after the `Stopped` state report). The Relay is
    /// untrusted: the owner must verify a signed removal (for example with
    /// [`super::check_removal`]) before it acts, and [`Connector::kick`] it when the check
    /// says this device is still a member.
    fn removed(&self) {}
    /// An envelope from a member of the trusted head (its `from` is the Relay's word until a
    /// Noise session authenticates it).
    fn envelope(&self, _from: SignKey, _payload: Vec<u8>) {}
    /// An `error` the Relay sent that answers no request (`offline`, `unknown_recipient`,
    /// `entitlement_required`, …), `to` naming the envelope's addressee. Every `quota`
    /// refusal comes here too, also one that answers a request (an
    /// [`Connector::put_entitlement`], say): its caller gets the error as its result first,
    /// so one place can show the Ring's quota notice. Quota refusals come through
    /// [`ConnectorEvents::quota`], which by default passes them on here.
    fn error(&self, _code: &ErrorCode, _to: Option<SignKey>) {}
    /// A `quota` refusal on a connection to `relay` (the Relay the attempt dialed), `to` as
    /// for [`ConnectorEvents::error`]. A connect the Relay refused for quota and a close for
    /// quota ([`close::QUOTA`]) come here as `to: None`. Reported only while `relay` is the
    /// one the trusted head names. By default: [`ConnectorEvents::error`] with [`ErrorCode::Quota`].
    fn quota(&self, _relay: &str, to: Option<SignKey>) {
        self.error(&ErrorCode::Quota, to);
    }
    /// The Relay accepted a counted frame of the current connection (see
    /// [`RingEvents::accepted`]): it ends a run of `quota` refusals there.
    fn accepted(&self) {}
    /// The Relay's entitlement slot as this connection sees it: called after every
    /// `Connected` report (with the token from `welcome`, or the latest broadcast) and on
    /// every `entitlement` broadcast. Calls from the Connector's thread and the client's may
    /// cross, and the same token may come again: the live slot is [`Connector::entitlement`].
    /// A broadcast arrives on the client's IO thread, so this must not wait on the Relay
    /// (no [`Connector::put_entitlement`] from here).
    fn entitlement(&self, _token: Option<&str>) {}
}

pub(super) struct Stop {
    /// `None`: drop the connection without a goodbye.
    pub(super) reason: Option<ByeReason>,
}

/// A Relay that owes an answer for this long does not answer.
const SILENT: Duration = Duration::from_secs(2);

pub(super) struct St {
    pub(super) chain: RosterChain,
    /// The current attempt's generation. Bumped for every attempt and when an attempt is
    /// abandoned, so the callbacks of older ones are ignored.
    gen: u64,
    client: Option<Arc<RingClient>>,
    /// The current attempt's connection ended.
    closed: Option<CloseReason>,
    link: LinkState,
    /// `set_chain` since the worker last looked.
    dirty: bool,
    kick: bool,
    /// The wait for the next dial is one for quota.
    quota_wait: bool,
    /// Limited state changed (entitlement); the worker re-reports `Connected`.
    refresh: bool,
    pub(super) stop: Option<Stop>,
    /// The foreground state a Mobile last set: sent again on every new connection.
    foreground: Option<bool>,
}

pub(super) struct Inner {
    pub(super) st: Mutex<St>,
    pub(super) cv: Condvar,
    pub(super) events: Arc<dyn ConnectorEvents>,
    pub(super) base: RingClientConfig,
    backoff_unit: Duration,
    stable_after: Duration,
    /// Test hook: runs on the worker right before a quota report's fence.
    #[cfg(test)]
    before_quota: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// Test only: stands in for a connection to a Relay, and gets what is sent.
    #[cfg(test)]
    wire: Option<Wire>,
}

#[cfg(test)]
pub(super) type Wire = Box<dyn Fn(&SignKey, &[u8]) -> Result<(), RingError> + Send + Sync>;

/// Keeps a device connected to its Ring's Relay; see the module docs.
pub struct Connector {
    inner: Arc<Inner>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// A bounded-admission local accepted-install transaction. The owner holds its own
/// lifecycle/cache locks before this guard and may take only its private file lock next.
/// No network, session/event callback, stop or worker join is allowed while it is held.
pub struct AcceptedChainGuard<'a> {
    connector: &'a Connector,
    state: MutexGuard<'a, St>,
}
/// The Connector's deferred wakeup, run only after the owner's installation locks end.
pub struct AcceptedChainCommit {
    inner: Arc<Inner>,
}
impl AcceptedChainCommit {
    pub fn finish(self) {
        self.inner.cv.notify_all();
    }
}
impl AcceptedChainGuard<'_> {
    pub fn current(&self) -> &RosterChain {
        &self.state.chain
    }

    /// This owner's chain with the versions `candidate` adds.
    pub fn extend(&self, candidate: &RosterChain) -> Result<RosterChain, RingError> {
        if self.state.stop.is_some() || candidate.ring_id() != self.state.chain.ring_id() {
            return Err(RingError::Invalid(
                "accepted-install owner ended or changed Ring".into(),
            ));
        }
        Ok(self.state.chain.extended(candidate.versions())?.0)
    }
    pub fn commit(mut self, chain: &RosterChain) -> Result<AcceptedChainCommit, RingError> {
        let effective = self.extend(chain)?;
        self.state.chain = effective;
        self.state.dirty = true;
        Ok(AcceptedChainCommit {
            inner: self.connector.inner.clone(),
        })
    }
}

pub(super) fn lock(m: &Mutex<St>) -> MutexGuard<'_, St> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The chain `theirs` makes of `ours` if it is newer and extends it.
pub(super) fn merge(ours: &RosterChain, theirs: &RosterChain) -> Option<RosterChain> {
    if theirs.ring_id() != ours.ring_id() || theirs.head().version() <= ours.head().version() {
        return None;
    }
    let newer = theirs.since(ours.head().version());
    ours.extended(newer).ok().map(|(chain, _)| chain)
}

/// A Device Code approver: a Computer's Desktop or a Mobile, never a Daemon.
fn approver_role(role: crate::ring::Role) -> bool {
    matches!(role, crate::ring::Role::Desktop | crate::ring::Role::Mobile)
}

/// Whether the Relay said this device is no longer in the Ring: no point in dialing again.
fn removed_close(why: &CloseReason) -> bool {
    match why {
        CloseReason::Relay { close_code, error } => {
            matches!(error, Some(ErrorCode::Removed) | Some(ErrorCode::NotMember))
                || *close_code == Some(close::REMOVED)
        }
        _ => false,
    }
}

/// Whether the Relay `c` is connected to holds exactly `next` (as far as `c` has seen).
fn holds(c: &RingClient, next: &SignedRoster) -> bool {
    c.chain()
        .get(next.version())
        .is_some_and(|r| r.token() == next.token())
}

/// Whether the Relay closed the connection because the Ring is over its daily quota. Only
/// the close code says so: a close's `error` is the last error of the connection, not why it
/// closed.
fn quota_close(why: &CloseReason) -> bool {
    matches!(
        why,
        CloseReason::Relay {
            close_code: Some(close::QUOTA),
            ..
        }
    )
}

/// Whether a connect failed because the Ring is over its Relay's daily quota.
pub(super) fn quota_error(e: &RingError) -> bool {
    match e {
        RingError::Relay { code, .. } => *code == ErrorCode::Quota,
        RingError::Closed(why) => quota_close(why),
        _ => false,
    }
}

fn removed_error(e: &RingError) -> bool {
    match e {
        RingError::Relay { code, .. } => matches!(code, ErrorCode::NotMember | ErrorCode::Removed),
        RingError::Closed(why) => removed_close(why),
        RingError::Invalid(m) => m.contains("not in its Roster"),
        _ => false,
    }
}

struct Attempt {
    inner: Weak<Inner>,
    gen: u64,
    /// The Relay this attempt dialed. Nothing about the quota is reported once the trusted
    /// head names another (the owner set another Ring since).
    dialed: String,
}

impl RingEvents for Attempt {
    fn envelope(&self, from: SignKey, payload: Vec<u8>) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        if inner.is_current(self.gen) {
            inner.events.envelope(from, payload);
        }
    }

    fn presence(&self, key: SignKey, presence: MemberPresence) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        if inner.is_current(self.gen) {
            inner.events.presence(key, &presence);
        }
    }

    fn roster(&self, _roster: &SignedRoster) {}

    fn chain(&self, chain: &RosterChain) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let merged = {
            let mut st = lock(&inner.st);
            if st.gen != self.gen || st.stop.is_some() {
                return;
            }
            let Some(m) = merge(&st.chain, chain) else {
                return;
            };
            st.chain = m.clone();
            inner.cv.notify_all();
            m
        };
        inner.events.roster(&merged);
    }

    fn roster_rejected(&self, _error: super::super::RosterError) {}

    fn error(&self, code: ErrorCode, to: Option<SignKey>, _detail: Option<String>) {
        if code == ErrorCode::EntitlementRequired {
            self.refresh();
        }
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        if code == ErrorCode::Quota {
            if inner.quota_current(self.gen, &self.dialed) {
                inner.events.quota(&self.dialed, to);
            }
            return;
        }
        if inner.is_current(self.gen) {
            inner.events.error(&code, to);
        }
    }

    fn accepted(&self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        if inner.quota_current(self.gen, &self.dialed) {
            inner.events.accepted();
        }
    }

    fn entitlement(&self, token: Option<&str>) {
        self.refresh();
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        if inner.is_current(self.gen) {
            inner.events.entitlement(token);
        }
    }

    fn closed(&self, why: CloseReason) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let mut st = lock(&inner.st);
        if st.gen == self.gen {
            st.closed = Some(why);
            inner.cv.notify_all();
        }
    }
}

impl Attempt {
    fn refresh(&self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let mut st = lock(&inner.st);
        if st.gen == self.gen {
            st.refresh = true;
            inner.cv.notify_all();
        }
    }
}

/// What ended a wait.
enum Woke {
    Stop,
    Dirty,
    Kick,
    Closed(CloseReason),
    Refresh,
    Timeout,
}

impl Inner {
    fn is_current(&self, gen: u64) -> bool {
        let st = lock(&self.st);
        st.gen == gen && st.stop.is_none()
    }

    /// Whether attempt `gen`, which dialed `dialed`, may report about the quota: it is
    /// current, no stop was asked for, and the trusted head still names that Relay.
    fn quota_current(&self, gen: u64, dialed: &str) -> bool {
        let st = lock(&self.st);
        st.gen == gen && st.stop.is_none() && st.chain.head().roster().relay_url == dialed
    }

    /// The Relay refused attempt `gen` for quota (a connect or a close): reported with
    /// `to: None`, only while [`Inner::quota_current`].
    fn report_quota(&self, gen: u64, dialed: &str) {
        #[cfg(test)]
        if let Some(h) = self
            .before_quota
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            h();
        }
        if self.quota_current(gen, dialed) {
            self.events.quota(dialed, None);
        }
    }

    fn set_link(&self, link: LinkState) {
        lock(&self.st).link = link.clone();
        self.events.state(&link);
    }

    /// Reports `Connected` for `c`, then the slot it holds (only for the current attempt).
    fn connected(&self, c: &RingClient, gen: u64) {
        self.set_link(LinkState::Connected {
            limited: c.limited(),
        });
        if self.is_current(gen) {
            self.events.entitlement(c.entitlement().as_deref());
        }
    }

    /// Waits until something the worker must act on, or `until`. `closed` and `refresh`
    /// count only while connected.
    fn wait(&self, until: Option<Instant>, connected: bool) -> Woke {
        let mut st = lock(&self.st);
        loop {
            if st.stop.is_some() {
                return Woke::Stop;
            }
            if st.dirty {
                st.dirty = false;
                return Woke::Dirty;
            }
            if connected {
                if let Some(why) = st.closed.take() {
                    return Woke::Closed(why);
                }
                if std::mem::take(&mut st.refresh) {
                    return Woke::Refresh;
                }
            } else if std::mem::take(&mut st.kick) {
                return Woke::Kick;
            }
            match until {
                None => st = self.cv.wait(st).unwrap_or_else(|e| e.into_inner()),
                Some(t) => {
                    let left = t.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Woke::Timeout;
                    }
                    st = self
                        .cv
                        .wait_timeout(st, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
            }
        }
    }

    /// Ends the current attempt's connection without a goodbye and fences its callbacks.
    fn abandon(&self) {
        let c = {
            let mut st = lock(&self.st);
            st.gen += 1;
            st.closed = None;
            st.client.take()
        };
        drop(c);
    }

    /// Publishes every version of the trusted chain after `from` on `c`, oldest first.
    fn publish_since(&self, c: &RingClient, from: u64) -> Result<(), RingError> {
        let versions: Vec<SignedRoster> = lock(&self.st).chain.since(from).to_vec();
        for r in &versions {
            match c.publish_roster(r) {
                Ok(()) => {}
                // The Relay already holds it (another device published it first).
                Err(RingError::Roster(super::super::RosterError::Stale)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// The stop request: says goodbye on `c` if there is one.
    fn finish(&self, c: Option<Arc<RingClient>>) {
        let reason = {
            let mut st = lock(&self.st);
            st.gen += 1;
            st.client = None;
            st.stop.as_ref().and_then(|s| s.reason.clone())
        };
        if let (Some(c), Some(reason)) = (c, reason) {
            let _ = c.goodbye(reason);
        }
    }

    fn run(self: Arc<Self>) {
        let mut backoff = Backoff::default();
        'attempt: loop {
            // One attempt: what to dial, under a new generation.
            let (target, gen) = {
                let mut st = lock(&self.st);
                if st.stop.is_some() {
                    break;
                }
                st.dirty = false;
                st.kick = false;
                st.closed = None;
                st.refresh = false;
                st.gen += 1;
                (st.chain.clone(), st.gen)
            };
            self.set_link(LinkState::Connecting {
                attempt: backoff.failures,
            });
            // The Relay this attempt dials: the target head's, whatever the chain says later.
            let dialed = target.head().roster().relay_url.clone();
            let mut cfg = self.base.clone();
            cfg.chain = target;
            let events = Arc::new(Attempt {
                inner: Arc::downgrade(&self),
                gen,
                dialed: dialed.clone(),
            });
            let r = RingClient::connect(cfg, events);
            let c = {
                let mut st = lock(&self.st);
                match r {
                    Ok(c) => {
                        let c = Arc::new(c);
                        if st.stop.is_some() {
                            drop(st);
                            self.finish(Some(c));
                            break;
                        }
                        st.client = Some(c.clone());
                        if let Some(f) = st.foreground {
                            // Fire and forget, as every `state`.
                            let _ = c.set_foreground(f);
                        }
                        Ok(c)
                    }
                    Err(e) => {
                        if st.stop.is_some() {
                            drop(st);
                            self.finish(None);
                            break;
                        }
                        Err(e)
                    }
                }
            };
            let c = match c {
                Ok(c) => c,
                Err(e) if removed_error(&e) => {
                    self.set_link(LinkState::Stopped {
                        error: Some(e.to_string()),
                    });
                    self.events.removed();
                    match self.wait(None, false) {
                        Woke::Stop => {
                            self.finish(None);
                            break;
                        }
                        _ => continue,
                    }
                }
                Err(e) => {
                    let quota = quota_error(&e);
                    if quota {
                        self.report_quota(gen, &dialed);
                    }
                    let retry_in = backoff.failed(self.backoff_unit);
                    if self.backoff_wait(retry_in, e.to_string(), quota) {
                        break;
                    }
                    continue;
                }
            };
            let up_at = Instant::now();

            // Versions set while the connect ran.
            if c.chain().head().version() < lock(&self.st).chain.head().version() {
                let _ = self.sync(&c, &dialed);
            }
            self.connected(&c, gen);
            loop {
                match self.wait(None, true) {
                    Woke::Stop => {
                        self.finish(Some(c));
                        break 'attempt;
                    }
                    Woke::Refresh => self.connected(&c, gen),
                    Woke::Kick | Woke::Timeout => {}
                    Woke::Dirty => {
                        if !self.sync(&c, &dialed) {
                            // Another Ring: dial again, at once.
                            self.abandon();
                            continue 'attempt;
                        }
                    }
                    Woke::Closed(why) => {
                        let quota = quota_close(&why);
                        if quota {
                            // Before `abandon`, which fences this attempt off.
                            self.report_quota(gen, &dialed);
                        }
                        self.abandon();
                        if removed_close(&why) {
                            self.set_link(LinkState::Stopped {
                                error: Some(why.to_string()),
                            });
                            self.events.removed();
                            match self.wait(None, false) {
                                Woke::Stop => {
                                    self.finish(None);
                                    break 'attempt;
                                }
                                _ => continue 'attempt,
                            }
                        }
                        let up_for = up_at.elapsed();
                        let retry_in = self.retry_after(&mut backoff, &why, up_for);
                        if !retry_in.is_zero()
                            && self.backoff_wait(retry_in, why.to_string(), quota)
                        {
                            break 'attempt;
                        }
                        continue 'attempt;
                    }
                }
            }
        }
        self.set_link(LinkState::Stopped { error: None });
    }

    /// The wait before the next dial, after a connection that was up for `up_for` ended with
    /// `why`. A close for quota is a failure however long it was up: a busy Ring must not
    /// redial through its quota closes at once.
    fn retry_after(&self, backoff: &mut Backoff, why: &CloseReason, up_for: Duration) -> Duration {
        if quota_close(why) {
            backoff.failed(self.backoff_unit)
        } else {
            backoff.ended(up_for, self.stable_after, self.backoff_unit)
        }
    }

    /// Brings the Relay `c` is connected to up to the trusted chain. `false`: the chain is
    /// of another Ring or names another Relay, so `c` is the wrong connection.
    fn sync(&self, c: &RingClient, dialed: &str) -> bool {
        let ours = lock(&self.st).chain.clone();
        let theirs = c.chain();
        if ours.ring_id() != theirs.ring_id() || ours.head().roster().relay_url != dialed {
            return false;
        }
        let from = theirs.head().version();
        if ours.head().version() > from && self.publish_since(c, from).is_err() {
            // The next connect stages what the Relay lacks.
            return false;
        }
        true
    }

    /// Reports `Waiting` and waits out `retry_in`. `true`: stopped.
    fn backoff_wait(&self, retry_in: Duration, error: String, quota: bool) -> bool {
        lock(&self.st).quota_wait = quota;
        self.set_link(LinkState::Waiting { retry_in, error });
        match self.wait(Some(Instant::now() + retry_in), false) {
            Woke::Stop => {
                self.finish(None);
                true
            }
            _ => false,
        }
    }
}

/// What [`Connector::check`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Answers,
    /// No answer yet, behind much else on the line.
    Busy,
    /// There was no connection, or it was dead. The next one is dialed.
    Gone,
}

impl Connector {
    /// Starts connecting at once, on a thread of its own.
    pub fn start(
        cfg: ConnectorConfig,
        events: Arc<dyn ConnectorEvents>,
    ) -> std::io::Result<Connector> {
        Connector::launch(Connector::inner(cfg, events))
    }

    fn inner(cfg: ConnectorConfig, events: Arc<dyn ConnectorEvents>) -> Inner {
        Inner {
            st: Mutex::new(St {
                chain: cfg.client.chain.clone(),
                gen: 0,
                client: None,
                closed: None,
                link: LinkState::Connecting { attempt: 0 },
                dirty: false,
                kick: false,
                quota_wait: false,
                refresh: false,
                stop: None,
                foreground: None,
            }),
            cv: Condvar::new(),
            events,
            base: cfg.client,
            backoff_unit: cfg.backoff_unit,
            stable_after: cfg.stable_after,
            #[cfg(test)]
            before_quota: Mutex::new(None),
            #[cfg(test)]
            wire: None,
        }
    }

    /// Test only: a Connector that never dials, on `wire` as if it were connected.
    #[cfg(test)]
    pub(super) fn wired(
        cfg: ConnectorConfig,
        events: Arc<dyn ConnectorEvents>,
        wire: Option<Wire>,
    ) -> Connector {
        let mut inner = Connector::inner(cfg, events);
        inner.wire = wire;
        Connector {
            inner: Arc::new(inner),
            thread: Mutex::new(None),
        }
    }

    fn launch(inner: Inner) -> std::io::Result<Connector> {
        let inner = Arc::new(inner);
        let i = inner.clone();
        let thread = std::thread::Builder::new()
            .name("ring-connector".into())
            .spawn(move || i.run())?;
        Ok(Connector {
            inner,
            thread: Mutex::new(Some(thread)),
        })
    }

    /// Trust `chain` from now on (it replaces the one held). Versions the Relay lacks are
    /// published; another Ring makes the Connector dial again at once. A chain held already,
    /// or an older prefix of it (the owner persisting what the Connector reported), changes
    /// nothing. Never blocks, and reports nothing itself.
    pub fn set_chain(&self, chain: RosterChain) {
        let mut st = lock(&self.inner.st);
        // The chain held already, or an older prefix of it: an echo (the owner persisting
        // what it was told, perhaps after a newer version came in).
        let held = st
            .chain
            .get(chain.head().version())
            .is_some_and(|r| r.token() == chain.head().token());
        if st.chain.ring_id() == chain.ring_id() && held {
            return;
        }
        st.chain = chain;
        st.dirty = true;
        self.inner.cv.notify_all();
    }

    /// Uploads `next` on the current connection and waits for the Relay's answer. Best
    /// effort: `Err` when not connected (the next connect stages it anyway once it is in the
    /// chain given to [`Connector::set_chain`]). A caller that must know the Relay has it
    /// uses [`Connector::publish_until`].
    pub fn publish(&self, next: &SignedRoster) -> Result<(), RingError> {
        let c = lock(&self.inner.st).client.clone();
        match c {
            Some(c) if !c.is_closed() => c.publish_roster(next),
            _ => Err(RingError::Closed(CloseReason::Local)),
        }
    }

    /// Gets `next` to the Relay by `until`: done once the Relay holds exactly this version
    /// (same bytes), whether this call uploaded it or the worker's sync (or another device)
    /// did. Unlike [`Connector::publish`], it waits for a connection (kicking a Connector in
    /// backoff once), for the versions before `next` that the worker is still publishing
    /// (when `next` is in the trusted chain), and retries an upload the connection lost.
    /// Every wait, an unanswered upload included, ends at `until`, when the Connector stops,
    /// or when `cancel` is set (`Err(Closed)`). `Err` otherwise: the last error seen
    /// (`Closed` when never connected), or the Relay's refusal of different bytes.
    pub fn publish_until(
        &self,
        next: &SignedRoster,
        until: Instant,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), RingError> {
        self.publish_admitted_until(next, until, cancel, None)
    }

    /// [`Connector::publish_until`] where every enqueue also needs a fresh admission:
    /// `admit` runs before each upload attempt (the first and every retry after a lost
    /// connection), outside every lock, and answers until when an enqueue is allowed (or
    /// refuses, which ends the publication with its error). That moment is checked again
    /// under this Connector's state lock right before the enqueue; past it the attempt asks
    /// again. An agent's removal is admitted by its Daemon this way.
    pub fn publish_admitted_until(
        &self,
        next: &SignedRoster,
        until: Instant,
        cancel: Option<&AtomicBool>,
        admit: Option<&dyn Fn() -> Result<Instant, RingError>>,
    ) -> Result<(), RingError> {
        let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Acquire));
        let halted = || cancelled() || lock(&self.inner.st).stop.is_some();
        let closed = || RingError::Closed(CloseReason::Local);
        let mut kicked = false;
        let mut last: Option<RingError> = None;
        loop {
            if halted() {
                return Err(closed());
            }
            let c = lock(&self.inner.st)
                .client
                .clone()
                .filter(|c| !c.is_closed());
            match c {
                Some(c) if holds(&c, next) => {
                    // Recheck: a cancelled pairing does not report success.
                    return if halted() { Err(closed()) } else { Ok(()) };
                }
                Some(c) => {
                    if Instant::now() >= until {
                        return Err(last.unwrap_or_else(closed));
                    }
                    let lease = match admit {
                        Some(a) => Some(a()?.min(until)),
                        None => None,
                    };
                    let ticket = {
                        let _st = lock(&self.inner.st);
                        if lease.is_some_and(|l| Instant::now() >= l) {
                            // Admitted too long ago: ask again, nothing enqueued.
                            None
                        } else {
                            Some(c.publish_roster_start(next))
                        }
                    };
                    let Some(ticket) = ticket else {
                        continue;
                    };
                    let r = ticket.and_then(|t| t.wait_until(until, || halted() || c.is_closed()));
                    if halted() {
                        return Err(closed());
                    }
                    match r {
                        Ok(()) => return Ok(()),
                        Err(_) if holds(&c, next) => return Ok(()),
                        Err(e) if self.retryable(&e, next) => last = Some(e),
                        Err(e) => return Err(e),
                    }
                }
                None => {
                    if !kicked {
                        kicked = true;
                        self.kick();
                    }
                }
            }
            if Instant::now() >= until {
                return Err(last.unwrap_or_else(closed));
            }
            let left = until.saturating_duration_since(Instant::now());
            std::thread::sleep(left.min(Duration::from_millis(25)));
        }
    }

    /// Whether [`Connector::publish_until`] tries again after `e`: the connection was lost
    /// or the answer did not come, the Relay holds a newer version this client has not seen
    /// yet (the local check then decides), or the client lacks versions before `next` that
    /// the worker publishes in order (only when `next` is in the trusted chain).
    fn retryable(&self, e: &RingError, next: &SignedRoster) -> bool {
        match e {
            RingError::Closed(_) | RingError::Timeout => true,
            RingError::Relay {
                code: ErrorCode::RosterStale,
                ..
            } => true,
            RingError::Roster(RosterError::Gap) => lock(&self.inner.st)
                .chain
                .get(next.version())
                .is_some_and(|r| r.token() == next.token()),
            _ => false,
        }
    }

    /// Sends one envelope on the current connection. `Err(Backpressure)` when its queue is
    /// full, `Err(Closed)` when not connected. Delivery failures come back as
    /// [`ConnectorEvents::error`].
    pub fn send(&self, to: &SignKey, payload: &[u8]) -> Result<(), RingError> {
        #[cfg(test)]
        if let Some(wire) = &self.inner.wire {
            return wire(to, payload);
        }
        let c = lock(&self.inner.st).client.clone();
        match c {
            Some(c) if !c.is_closed() => c.send(to, payload),
            _ => Err(RingError::Closed(CloseReason::Local)),
        }
    }

    /// What the current connection's Relay lists in `welcome.caps`; `None` while not
    /// connected.
    pub fn relay_caps(&self) -> Option<Vec<String>> {
        let c = lock(&self.inner.st).client.clone()?;
        (!c.is_closed()).then(|| c.relay_caps())
    }

    /// The current connection's generation: it changes with every new connection. `None`
    /// while not connected.
    pub fn connection(&self) -> Option<u64> {
        let st = lock(&self.inner.st);
        st.client
            .as_ref()
            .filter(|c| !c.is_closed())
            .map(|_| st.gen)
    }

    /// A Mobile entering or leaving the foreground: sent now if connected, and again on
    /// every connection from now on. Never blocks.
    pub fn set_foreground(&self, foreground: bool) {
        let c = {
            let mut st = lock(&self.inner.st);
            st.foreground = Some(foreground);
            st.client.clone()
        };
        if let Some(c) = c.filter(|c| !c.is_closed()) {
            let _ = c.set_foreground(foreground);
        }
    }

    /// Asks the Relay to forward one push (see [`RingClient::push`]); `Err(Closed)` when not
    /// connected. Nothing is queued for a later connection.
    pub fn push(&self, req: &PushRequest, timeout: Duration) -> Result<(), RingError> {
        let c = lock(&self.inner.st).client.clone();
        match c {
            Some(c) if !c.is_closed() => c.push(req, timeout),
            _ => Err(RingError::Closed(CloseReason::Local)),
        }
    }

    /// [`Connector::push`] in two steps (see [`RingClient::push_start`]): never blocks.
    pub fn push_start(&self, req: &PushRequest) -> Result<Ticket, RingError> {
        let c = lock(&self.inner.st).client.clone();
        match c {
            Some(c) if !c.is_closed() => c.push_start(req),
            _ => Err(RingError::Closed(CloseReason::Local)),
        }
    }

    /// The token in the Relay's entitlement slot as the current connection last saw it (from
    /// `welcome` or a broadcast); `None` while not connected or when the slot is empty.
    pub fn entitlement(&self) -> Option<String> {
        let c = lock(&self.inner.st).client.clone()?;
        (!c.is_closed()).then(|| c.entitlement()).flatten()
    }

    /// Puts a Push Gateway entitlement token in the Ring's slot on the Relay and waits for
    /// its answer (see [`RingClient::put_entitlement`]). A Hosted Relay acknowledges a valid
    /// token that is not better than the one it holds without storing it (protocol section
    /// 12): the slot then stays as [`Connector::entitlement`] reports it. `Err(Closed)` when
    /// not connected; nothing is queued for a later connection.
    pub fn put_entitlement(&self, token: &str) -> Result<(), RingError> {
        let c = lock(&self.inner.st).client.clone();
        match c {
            Some(c) if !c.is_closed() => c.put_entitlement(token),
            _ => Err(RingError::Closed(CloseReason::Local)),
        }
    }

    /// [`Connector::put_entitlement`] in two steps: queues the `entitlement.put` on the
    /// current connection without blocking (so a caller can do it under its own locks, right
    /// after its last check) and returns the ticket its answer comes through. `Err(Closed)`
    /// when not connected.
    pub fn put_entitlement_start(&self, token: &str) -> Result<Ticket, RingError> {
        let c = lock(&self.inner.st).client.clone();
        match c {
            Some(c) if !c.is_closed() => c.put_entitlement_start(token),
            _ => Err(RingError::Closed(CloseReason::Local)),
        }
    }

    /// Probes the Relay with a counted frame without side effects (see
    /// [`RingClient::probe_start`]): `Ok` says the Relay accepts this Ring's traffic,
    /// `Err(Relay{quota})` that the Ring is over its daily quota. Never blocks; `Err(Closed)`
    /// when not connected.
    pub fn probe_start(&self) -> Result<Ticket, RingError> {
        let c = lock(&self.inner.st).client.clone();
        match c {
            Some(c) if !c.is_closed() => c.probe_start(),
            _ => Err(RingError::Closed(CloseReason::Local)),
        }
    }

    /// Whether the current connection is up and this Ring's envelopes are routed (not a
    /// limited session).
    pub fn routing(&self) -> bool {
        #[cfg(test)]
        if self.inner.wire.is_some() {
            return true;
        }
        let c = lock(&self.inner.st).client.clone();
        c.is_some_and(|c| !c.is_closed() && !c.limited())
    }

    /// Every member of the trusted head with what the Relay says about it; `None` while not
    /// connected.
    pub fn members(&self) -> Option<Vec<MemberStatus>> {
        let c = lock(&self.inner.st).client.clone()?;
        (!c.is_closed()).then(|| c.members())
    }

    pub fn chain(&self) -> RosterChain {
        lock(&self.inner.st).chain.clone()
    }

    /// Whether this device's own removal happened, after an attempt that got no clear answer:
    /// the Relay closes a removed device's connection at once, and its confirmation can be
    /// lost with it. `Some`: the signed history that retires the device. One new connection,
    /// so never call it under a lock.
    pub fn own_removal(&self) -> Option<RosterChain> {
        let base = &self.inner.base;
        let wait = base.timeouts.connect;
        match super::check_removal(&self.chain(), base.signer.clone(), base.tls.clone(), wait) {
            Ok(super::RemovalCheck::Removed(chain)) => Some(chain),
            _ => None,
        }
    }

    /// Nonblocking admission; the owner supplies its original deadline/cancellation.
    pub fn try_accepted_install(&self) -> Option<AcceptedChainGuard<'_>> {
        let state = match self.inner.st.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        Some(AcceptedChainGuard {
            connector: self,
            state,
        })
    }

    /// The chain held, for bounded owner queries: `None` while the state is locked.
    pub fn try_chain(&self) -> Option<RosterChain> {
        match self.inner.st.try_lock() {
            Ok(state) => Some(state.chain.clone()),
            Err(std::sync::TryLockError::Poisoned(error)) => Some(error.into_inner().chain.clone()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    pub fn state(&self) -> LinkState {
        lock(&self.inner.st).link.clone()
    }

    /// Retry now instead of waiting out the backoff (or a stop for removal). A live
    /// connection is left alone.
    pub fn kick(&self) {
        let mut st = lock(&self.inner.st);
        st.kick = true;
        self.inner.cv.notify_all();
    }

    /// Whether the Relay answers now. A connection that gives no answer within `within` is ended
    /// and dialed again at once, long before `dead_after` would notice; without a connection
    /// this is [`Connector::kick`]. A full line is not judged. Blocks for up to `within`.
    pub fn check(&self, within: Duration) -> Check {
        let Some(c) = lock(&self.inner.st).client.clone() else {
            self.kick();
            return Check::Gone;
        };
        let busy = c.is_busy();
        match c.probe_start().and_then(|t| t.wait(within)) {
            Err(RingError::Closed(_)) => {}
            Err(RingError::Backpressure) => return Check::Busy,
            Err(RingError::Timeout) if busy || c.is_busy() => return Check::Busy,
            Err(RingError::Timeout) => {}
            // A refusal is an answer too.
            _ => return Check::Answers,
        }
        let mut st = lock(&self.inner.st);
        if st.client.as_ref().is_some_and(|now| Arc::ptr_eq(now, &c)) {
            st.kick = true;
        }
        drop(st);
        c.give_up();
        Check::Gone
    }

    /// Ask the Relay every second for the next few seconds whether it answers, or once `now`.
    /// The Relay's runtime answers without waking its store.
    pub fn watch(&self, now: bool) {
        if let Some(c) = lock(&self.inner.st).client.clone() {
            c.watch(now);
        }
    }

    /// Whether an answer from another device may wait behind what else goes over this connection.
    pub fn is_full(&self) -> bool {
        let c = lock(&self.inner.st).client.clone();
        c.is_some_and(|c| c.is_full())
    }

    /// How long an answer of the Relay is overdue.
    pub fn unanswered(&self) -> Option<Duration> {
        let c = lock(&self.inner.st).client.clone();
        c.and_then(|c| c.unanswered())
    }

    /// Dial again now: a connection that does not answer is ended first, one that does is left
    /// alone, and so is a Connector that stopped or waits because the Ring is over its quota.
    pub fn redial(&self) {
        let mut st = lock(&self.inner.st);
        // A ping that is only on its way says nothing.
        let silent = st.client.clone();
        let silent = silent.filter(|c| c.unanswered().is_some_and(|it| it >= SILENT));
        let waits = matches!(st.link, LinkState::Waiting { .. }) && !st.quota_wait;
        if silent.is_some() || waits {
            st.kick = true;
            self.inner.cv.notify_all();
        }
        drop(st);
        if let Some(c) = silent {
            c.give_up();
        }
    }

    /// Whether so much is on the line now that an answer may only be late.
    pub fn is_busy(&self) -> bool {
        let c = lock(&self.inner.st).client.clone();
        c.is_some_and(|c| c.is_busy())
    }

    /// Stops for good: says goodbye with `reason` if connected, after waiting for an attempt in flight to finish (bounded by the connect
    /// timeout). Idempotent.
    pub fn stop(&self, reason: ByeReason) {
        self.stop_with(Some(reason));
    }

    /// Stops without a goodbye: the Relay reports this device unreachable.
    pub fn abandon(&self) {
        self.stop_with(None);
    }

    fn stop_with(&self, reason: Option<ByeReason>) {
        {
            let mut st = lock(&self.inner.st);
            if st.stop.is_none() {
                st.stop = Some(Stop { reason });
            }
            self.inner.cv.notify_all();
        }
        let Some(h) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        // The thread ends within the connect timeout (an attempt in flight) plus the
        // goodbye; past that it is left to finish on its own, fenced by the stop flag.
        let t = self.inner.base.timeouts;
        let deadline = Instant::now() + t.connect + t.bye + Duration::from_secs(1);
        while !h.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if h.is_finished() {
            let _ = h.join();
        }
    }
}

impl Drop for Connector {
    fn drop(&mut self) {
        let mut st = lock(&self.inner.st);
        if st.stop.is_none() {
            st.stop = Some(Stop { reason: None });
        }
        self.inner.cv.notify_all();
    }
}

#[cfg(all(test, feature = "test-relay"))]
mod tests {
    use super::*;
    use crate::ring::relay::contract::{config, connect, RawConn, TestRing, WAIT};
    use crate::ring::relay::test_relay::{TestRelay, TestRelayOptions};
    use crate::ring::relay::wire::{ClientFrame, RelayFrame};
    use std::sync::mpsc;

    use crate::ring::testing::Chronology;

    // The accepted chain is handed in, not read from the TestRelay, which only holds the socket.
    fn snapshot_owner(relay: &TestRelay, f: &Chronology) -> Connector {
        let client = RingClient::connect(
            config(&relay.target(), &f.known, f.two.clone()),
            super::super::contract::Recorder::new(),
        )
        .unwrap();
        let owner = Connector {
            inner: Arc::new(Connector::inner(
                ConnectorConfig::new(RingClientConfig::new(f.known.clone(), f.two.clone())),
                Arc::new(Errors::default()),
            )),
            thread: Mutex::new(None),
        };
        lock(&owner.inner.st).client = Some(Arc::new(client));
        owner
    }

    #[test]
    fn recovery_snapshot_replays_a_removal_after_its_signers_enroll() {
        let relay = TestRelay::start();
        let f = Chronology::new(&relay.url());
        let owner = snapshot_owner(&relay, &f);
        let pin = super::super::ChainPin {
            version: f.known.head().version(),
            hash: f.known.head().hash(),
        };
        let accepted = owner
            .read_accepted_chain_with(&pin, |_, captured| {
                assert_eq!(captured, &pin);
                assert_eq!(owner.chain().head(), f.known.head());
                assert!(
                    owner.inner.st.try_lock().is_ok(),
                    "no state lock across snapshot read"
                );
                Ok(f.accepted.clone())
            })
            .expect("a later removal must not forbid its earlier authorized signer");
        assert_eq!(accepted.head(), f.accepted.head());
        assert!(accepted.member(&f.one.sign_key()).is_none());
        assert_eq!(
            owner.chain().head(),
            f.known.head(),
            "snapshot remains read-only"
        );
    }

    #[test]
    fn recovery_snapshot_keeps_its_capture_fences() {
        let relay = TestRelay::start();
        let f = Chronology::new(&relay.url());
        let owner = snapshot_owner(&relay, &f);
        let pin = super::super::ChainPin {
            version: f.known.head().version(),
            hash: f.known.head().hash(),
        };
        let wrong_pin = super::super::ChainPin {
            version: pin.version,
            hash: crate::ring::b64::encode(&[99; 32]),
        };
        assert!(owner
            .read_accepted_chain_with(&wrong_pin, |_, _| Ok(f.accepted.clone()))
            .unwrap_err()
            .to_string()
            .contains("snapshot pin mismatch"));
        assert!(
            owner
                .read_accepted_chain_with(&pin, |_, _| {
                    lock(&owner.inner.st).gen += 1;
                    Ok(f.accepted.clone())
                })
                .is_err(),
            "stale generation must refuse even a verified chain"
        );
        assert!(
            owner
                .read_accepted_chain_with(&pin, |_, _| {
                    lock(&owner.inner.st).client = None;
                    Ok(f.accepted.clone())
                })
                .is_err(),
            "replaced socket must refuse even a verified chain"
        );
        assert_eq!(owner.chain().head(), f.known.head());
    }

    #[derive(Default)]
    struct Errors(Mutex<Vec<(ErrorCode, Option<SignKey>)>>);

    impl ConnectorEvents for Errors {
        fn error(&self, code: &ErrorCode, to: Option<SignKey>) {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((code.clone(), to));
        }
    }

    /// A stop asked for while a connect refused for quota is about to be reported: the
    /// report is fenced off, and nothing about the quota comes during the stop either.
    #[test]
    fn a_stop_while_a_quota_report_is_held_reports_nothing() {
        let r = TestRelay::start_with(TestRelayOptions {
            auth_timeout: Duration::from_millis(500),
            quota_frames_per_day: Some(8),
            ..TestRelayOptions::default()
        });
        let mut ring = TestRing::new(&r.url());
        // The Relay is ahead of the Daemon's chain, so its connect asks for version 3 …
        let (desk, _) = connect(&r.target(), &ring.chain, ring.desktop.clone());
        let v3 = ring.touch();
        desk.publish_roster(&v3).unwrap();
        // … and the Ring's quota is used up, so the Relay refuses that.
        let mut m = RawConn::login(&r.target(), &ring.chain, &*ring.mobile);
        let mut refused = false;
        for id in 1..=100 {
            m.send(&ClientFrame::RosterGet { id, since: 3 }.encode())
                .unwrap();
            if let Some(RelayFrame::Error {
                code: ErrorCode::Quota,
                ..
            }) = m.frame(WAIT)
            {
                refused = true;
                break;
            }
        }
        assert!(refused, "the quota was never reached");

        let (held_tx, held_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let mut cc = ConnectorConfig::new(config(&r.target(), &ring.up_to(2), ring.daemon.clone()));
        cc.backoff_unit = Duration::from_secs(30);
        let rec = Arc::new(Errors::default());
        let inner = Connector::inner(cc, rec.clone());
        *inner.before_quota.lock().unwrap() = Some(Box::new(move || {
            let _ = held_tx.send(());
            let _ = go_rx.recv_timeout(WAIT);
        }));
        let c = Connector::launch(inner).unwrap();
        held_rx
            .recv_timeout(WAIT)
            .expect("the worker reaches the quota report");
        // The stop is asked for while the worker is held right before the report.
        {
            let mut st = lock(&c.inner.st);
            st.stop = Some(Stop {
                reason: Some(ByeReason::quit()),
            });
            c.inner.cv.notify_all();
        }
        go_tx.send(()).unwrap();
        c.stop(ByeReason::quit());
        assert_eq!(c.state(), LinkState::Stopped { error: None });
        let errors = rec.0.lock().unwrap().clone();
        assert!(errors.is_empty(), "{errors:?}");
    }
}

/// A frozen proposal belongs to one authenticated creator connection. Unlike ordinary
/// Connector publication this lane never reconnects, rebases, or stages a candidate.
pub struct ProposalConnection {
    inner: Weak<Inner>,
    generation: u64,
    client: Arc<RingClient>,
    predecessor: SignedRoster,
    frozen: Mutex<Option<crate::ring::Roster>>,
    grant: Mutex<Option<super::proposal::ProposalHandle>>,
    created: std::sync::atomic::AtomicBool,
    published: std::sync::atomic::AtomicBool,
    published_token: Mutex<Option<String>>,
}

impl Connector {
    /// Read-only recovery on the normal owner's existing socket. Never stages a chain,
    /// creates a proposal, or opens a competing connection with the same identity.
    pub fn read_accepted_chain(&self, pin: &super::ChainPin) -> Result<RosterChain, RingError> {
        self.read_accepted_chain_with(pin, |client, pin| client.read_accepted_chain(pin))
    }

    fn read_accepted_chain_with(
        &self,
        pin: &super::ChainPin,
        read: impl FnOnce(&RingClient, &super::ChainPin) -> Result<RosterChain, RingError>,
    ) -> Result<RosterChain, RingError> {
        let (client, generation) = {
            let st = lock(&self.inner.st);
            if st.stop.is_some() {
                return Err(RingError::Closed(CloseReason::Local));
            }
            let client = st
                .client
                .as_ref()
                .filter(|c| !c.is_closed())
                .cloned()
                .ok_or(RingError::Closed(CloseReason::Local))?;
            (client, st.gen)
        };
        let accepted = read(&client, pin)?;
        let st = lock(&self.inner.st);
        if st.stop.is_some()
            || st.gen != generation
            || !st.client.as_ref().is_some_and(|c| Arc::ptr_eq(c, &client))
        {
            return Err(RingError::Closed(CloseReason::Local));
        }
        if accepted
            .get(pin.version)
            .is_none_or(|r| r.hash() != pin.hash)
        {
            return Err(RingError::Invalid("accepted snapshot pin mismatch".into()));
        }
        Ok(st.chain.extended(accepted.versions())?.0)
    }

    pub fn proposal_connection(&self) -> Result<ProposalConnection, RingError> {
        let st = lock(&self.inner.st);
        let client = st
            .client
            .as_ref()
            .filter(|c| !c.is_closed())
            .ok_or(RingError::Closed(CloseReason::Local))?;
        if st.stop.is_some()
            || client.roster().hash() != st.chain.head().hash()
            || !st
                .chain
                .member(&self.inner.base.signer.sign_key())
                .is_some_and(|m| approver_role(m.role))
        {
            return Err(RingError::Invalid(
                "proposal connection is not at the accepted head".into(),
            ));
        }
        Ok(ProposalConnection {
            inner: Arc::downgrade(&self.inner),
            generation: st.gen,
            client: client.clone(),
            predecessor: st.chain.head().clone(),
            frozen: Mutex::new(None),
            grant: Mutex::new(None),
            created: std::sync::atomic::AtomicBool::new(false),
            published: std::sync::atomic::AtomicBool::new(false),
            published_token: Mutex::new(None),
        })
    }
}

impl ProposalConnection {
    pub fn predecessor(&self) -> &SignedRoster {
        &self.predecessor
    }
    /// Read back this exact candidate on the captured creator socket after publication.
    /// A replacement connection or a different signed token is not a recovery anchor.
    pub fn read_accepted(&self, signed: &SignedRoster) -> Result<RosterChain, RingError> {
        let inner = self
            .inner
            .upgrade()
            .ok_or(RingError::Closed(CloseReason::Local))?;
        {
            let state = lock(&inner.st);
            if !self.published.load(std::sync::atomic::Ordering::Acquire)
                || state.stop.is_some()
                || state.gen != self.generation
                || !state
                    .client
                    .as_ref()
                    .is_some_and(|client| Arc::ptr_eq(client, &self.client))
                || self.client.is_closed()
            {
                return Err(RingError::Invalid(
                    "proposal creator connection ended; reconcile instead".into(),
                ));
            }
        }
        if self
            .published_token
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref()
            != Some(signed.token())
        {
            return Err(RingError::Invalid(
                "accepted read is not this exact published candidate".into(),
            ));
        }
        self.client.read_accepted_chain(&super::ChainPin {
            version: signed.version(),
            hash: signed.hash(),
        })
    }

    fn current(&self) -> Result<(), RingError> {
        let inner = self
            .inner
            .upgrade()
            .ok_or(RingError::Closed(CloseReason::Local))?;
        let st = lock(&inner.st);
        if st.stop.is_some()
            || st.gen != self.generation
            || self.client.is_closed()
            || !st
                .client
                .as_ref()
                .is_some_and(|c| Arc::ptr_eq(c, &self.client))
            || st.chain.head().hash() != self.predecessor.hash()
            || self.client.roster().hash() != self.predecessor.hash()
            || !st
                .chain
                .member(&inner.base.signer.sign_key())
                .is_some_and(|m| approver_role(m.role))
        {
            return Err(RingError::Invalid(
                "proposal creator connection or predecessor changed".into(),
            ));
        }
        Ok(())
    }

    /// Revalidate the captured creator/head after a local wait, before proof release.
    pub fn check_current(&self) -> Result<(), RingError> {
        self.current()
    }

    pub fn create(
        &self,
        intent: &crate::ring::pairing::adoption::AdoptionIntent,
        final_noise_hash: [u8; 32],
        proposal: &crate::ring::Roster,
    ) -> Result<super::proposal::ProposalHandle, RingError> {
        self.current()?;
        intent
            .validate()
            .map_err(|e| RingError::Invalid(e.to_string()))?;
        intent
            .target
            .matches_proposal(proposal)
            .map_err(|e| RingError::Invalid(e.to_string()))?;
        let inner = self
            .inner
            .upgrade()
            .ok_or(RingError::Closed(CloseReason::Local))?;
        if proposal.signed_by != inner.base.signer.sign_key() {
            return Err(RingError::Invalid(
                "proposal signer is not the captured creator".into(),
            ));
        }
        if self.created.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return Err(RingError::Invalid("proposal creation is one-shot".into()));
        }
        *self.frozen.lock().unwrap_or_else(|e| e.into_inner()) = Some(proposal.clone());
        let result = self.client.create_proposal(
            intent.operation.clone(),
            intent.target.principal().sign_key,
            final_noise_hash,
            intent.expires_at,
            proposal,
        );
        match result {
            Ok(handle) => {
                if let Err(error) = self.current() {
                    let _ = self.client.cancel_proposal(&handle);
                    return Err(error);
                }
                *self.grant.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle.clone());
                Ok(handle)
            }
            Err(error) => {
                // A lost create reply does not reveal a grant to cancel. Ending precisely
                // its creator connection invalidates it; never guess/retry another create.
                self.client.shutdown();
                Err(error)
            }
        }
    }

    pub fn cancel(&self, handle: &super::proposal::ProposalHandle) -> Result<(), RingError> {
        // Cleanup deliberately uses the old captured client, not a replacement connection.
        if self
            .grant
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            != Some(handle)
        {
            return Err(RingError::Invalid(
                "not this operation's proposal grant".into(),
            ));
        }
        self.client.cancel_proposal(handle)
    }

    pub fn publish_once(&self, next: &SignedRoster) -> Result<(), RingError> {
        self.publish_once_classified(next)
            .map_err(PublishFailure::into_error)
    }

    /// [`Self::publish_once`], telling whether a failure happened before the candidate could
    /// reach the Relay ([`PublishFailure::NotSent`]: proven nothing published by this call)
    /// or at/after the send boundary ([`PublishFailure::MaybeSent`]: outcome unknown).
    pub fn publish_once_classified(&self, next: &SignedRoster) -> Result<(), PublishFailure> {
        let not_sent = PublishFailure::NotSent;
        self.current().map_err(not_sent)?;
        if !self.created.load(std::sync::atomic::Ordering::Acquire)
            || next.roster().prev != Some(self.predecessor.hash())
            || next.version() != self.predecessor.version() + 1
        {
            return Err(not_sent(RingError::Invalid(
                "publication is not the frozen proposal successor".into(),
            )));
        }
        let mut unsigned = next.roster().clone();
        let crate::ring::membership::RosterChange::Enroll { proofs, .. } =
            &mut unsigned.membership.change
        else {
            return Err(not_sent(RingError::Invalid(
                "publication must be the frozen Enroll".into(),
            )));
        };
        proofs.clear();
        if self
            .frozen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            != Some(&unsigned)
        {
            return Err(not_sent(RingError::Invalid(
                "publication differs from frozen proposal".into(),
            )));
        }
        crate::ring::verify_successor(&self.predecessor, next).map_err(|e| not_sent(e.into()))?;
        if self
            .published
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            // An earlier call may already have sent it.
            return Err(PublishFailure::MaybeSent(RingError::Invalid(
                "proposal publication is one-shot; reconcile instead".into(),
            )));
        }
        *self
            .published_token
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(next.token().into());
        self.client
            .publish_roster(next)
            .map_err(PublishFailure::MaybeSent)
    }
}

/// Why [`ProposalConnection::publish_once_classified`] failed, relative to the send boundary.
#[derive(Debug)]
pub enum PublishFailure {
    /// Refused before the candidate was handed to the socket: nothing was sent.
    NotSent(RingError),
    /// The candidate was (or may have been) handed to the Relay: the outcome is unknown.
    MaybeSent(RingError),
}
impl PublishFailure {
    pub fn into_error(self) -> RingError {
        match self {
            Self::NotSent(e) | Self::MaybeSent(e) => e,
        }
    }
}

#[cfg(test)]
#[path = "connector_properties.rs"]
mod properties;
