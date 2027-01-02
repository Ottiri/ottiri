//! Push notifications on the Mobile (Ottiri PUSH.md, RELAY.md sections 17 and 18,
//! ADR-0009). The app's side:
//!
//! - **Enrollment.** JavaScript gets the OS permission and the device token, registers with
//!   the Push Gateway (`POST /v2/register`, signed by [`crate::RingHandle::gateway_request`])
//!   and hands the push blob to
//!   [`crate::RingHandle::set_push_enrollment`], fenced to the Ring, identity and revision it
//!   started from. The blob is kept in `push-reg.json` ([`crate::store`]).
//! - **Seals.** A seal secret per enrollment (never the session `noiseKey`), wrapped by the
//!   seal vault ([`crate::vault::Purpose::Seal`]), kept in the push snapshot `push.json`
//!   ([`files`]) that the opener reads. A new one on a new identity, after 30 days (the
//!   previous one opens until every `push` Daemon took the new key, or 30 more days), and at
//!   once when the opener found the replay state lost (then under a new generation).
//! - **Registration.** On every session to a Daemon whose `hello` lists `push`, after Ready:
//!   `push.register {blob, sealKey, triggers}` ([`register_host`]); again on every Ready Host
//!   when the triggers, the blob or the seal change. Forget sends `push.unregister` to the
//!   Ready Hosts first (at most 2 s), then wipes.
//! - **The snapshot** lists the `daemon` members of the trusted head, rewritten on every
//!   Roster change, so a removed Host's pushes stop opening as from a member.
//! - **Opening** is [`open`] (the Android push service over JNI, the iOS extension over the C
//!   ABI): never JavaScript, never the store's lock.

pub mod files;
pub mod open;

#[cfg(any(target_os = "ios", test))]
pub mod cabi;
#[cfg(target_os = "android")]
pub mod jni;

use crate::channel::Channel;
use crate::error::FfiError;
use crate::hosts::now_ms;
use crate::ring::Core;
use crate::store::{PushReg, VaultBlob};
use crate::types::*;
use crate::vault::{seal_aad, SEAL_LEN};
use files::{random_id, DaemonEntry, PushDir, PushFile, Seal, SeenRead, Texts};
use ottiri_protocol::msg::{ClientMsg, PushTriggers};
use ottiri_protocol::ring::push::{blob_well_formed, seal_key_of};
use ottiri_protocol::ring::{b64, NoiseKey, Role, RosterChain, SignKey};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// How long the app waits for the push lock (the opener holds it for milliseconds).
pub(crate) const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a snapshot update that could not be written is tried again.
pub(crate) const REFRESH_RETRY: Duration = Duration::from_millis(500);
/// How long the opener waits for it: well under the iOS extension's budget.
pub const OPEN_LOCK_TIMEOUT: Duration = Duration::from_secs(3);
/// A seal is replaced once it is this old.
pub(crate) const ROTATE_AFTER_MS: u64 = 30 * 24 * 3600 * 1000;
/// The previous seal goes this long after the newest one was made, acknowledged or not.
pub(crate) const RETIRE_AFTER_MS: u64 = 30 * 24 * 3600 * 1000;
/// Forget waits at most this long for `push.unregister` answers.
pub(crate) const UNREGISTER_WAIT: Duration = Duration::from_secs(2);
/// A `push.register` waits this long for the Daemon.
pub(crate) const REGISTER_TIMEOUT: Duration = Duration::from_secs(15);
/// At most this many seals (the newest and the previous one).
pub(crate) const MAX_SEALS: usize = 2;

/// What the Ring core keeps about push in memory.
#[derive(Debug, Clone, Default)]
pub(crate) struct PushSt {
    /// `push-reg.json`.
    pub(crate) reg: Option<PushReg>,
    /// The newest seal key in the snapshot (what Hosts are registered with).
    pub(crate) seal_key: Option<String>,
    /// `(needs_you, finished, asks_access)`.
    pub(crate) triggers: (bool, bool, bool),
    /// A notification shows what an agent wrote.
    pub(crate) agent_words: bool,
}

/// The `daemon` members of a Roster, as the snapshot lists them.
pub(crate) fn daemons_of_members(m: &[(SignKey, NoiseKey, Role, &str)]) -> Vec<DaemonEntry> {
    m.iter()
        .filter(|(_, _, r, _)| *r == Role::Daemon)
        .map(|(s, n, _, name)| DaemonEntry {
            sign_key: s.to_b64(),
            noise_key: n.to_b64(),
            name: name.to_string(),
        })
        .collect()
}

pub(crate) fn daemons_of(chain: &RosterChain) -> Vec<DaemonEntry> {
    let members: Vec<(SignKey, NoiseKey, Role, &str)> = chain
        .head()
        .roster()
        .members
        .iter()
        .map(|m| (m.sign_key, m.noise_key, m.role, m.name.as_str()))
        .collect();
    daemons_of_members(&members)
}

/// What `core` keeps on disk about push, read at open.
pub(crate) fn load(core_store: &crate::store::Store, dir: &PushDir) -> PushSt {
    let snap = dir.load_push().ok().flatten();
    let prefs = core_store.load_prefs();
    PushSt {
        agent_words: prefs.push_agent_words.unwrap_or(true),
        reg: core_store.load_push_reg(),
        seal_key: snap
            .filter(|s| !s.lost)
            .and_then(|s| s.seals.first().map(|x| x.key.clone())),
        triggers: prefs.push_triggers(),
    }
}

// ---- Registration ---------------------------------------------------------------------------

/// Registers this phone with `key`'s Daemon over its Ready session `ch` (called by the Host
/// worker after `hello`, and again when the triggers, the blob or the seal change). Without
/// `push` at the Daemon, or without an enrollment, nothing is sent.
pub(crate) fn register_host(core: &Arc<Core>, key: SignKey, ch: &Channel) {
    let msg = {
        let mut st = core.st();
        let reg = st.push.reg.clone();
        let seal = st.push.seal_key.clone();
        let (needs_you, finished, asks_access) = st.push.triggers;
        let Some(h) = st.hosts.get_mut(&key) else {
            return;
        };
        if h.channel().map(|c| c.token()) != Some(ch.token()) || !h.features().push {
            return;
        }
        let (Some(reg), Some(seal)) = (reg, seal) else {
            h.set_push(PushHostState::Off);
            return;
        };
        h.set_push(PushHostState::Pending);
        (
            ClientMsg::PushRegister {
                blob: reg.blob,
                seal_key: seal.clone(),
                triggers: PushTriggers {
                    needs_you,
                    finished,
                    // Stored only because this phone's hello lists `push.asks-access`.
                    asks_access,
                },
            },
            seal,
        )
    };
    core.changed();
    let (msg, seal) = msg;
    let token = ch.token();
    let weak = Arc::downgrade(core);
    let sent = ch.request_then(&msg, REGISTER_TIMEOUT, move |r| {
        let Some(core) = weak.upgrade() else { return };
        let state = match r {
            Ok(Ok(_)) => PushHostState::Registered,
            Ok(Err(m)) => PushHostState::Failed { message: m },
            Err(e) => PushHostState::Failed {
                message: format!("{e:?}"),
            },
        };
        let ok = state == PushHostState::Registered;
        {
            let mut st = core.st();
            match st.hosts.get_mut(&key) {
                // A later session's answer, or a later registration on this one, wins.
                Some(h) if h.channel().map(|c| c.token()) == Some(token) => h.set_push(state),
                _ => return,
            }
        }
        core.changed();
        if ok {
            // On the operation queue: it writes the snapshot.
            drop(core.enqueue(move |c| note_ack(c, key, &seal)));
        }
    });
    if sent.is_err() {
        let mut st = core.st();
        if let Some(h) = st.hosts.get_mut(&key) {
            if h.channel().map(|c| c.token()) == Some(token) {
                h.set_push(PushHostState::Failed {
                    message: "not sent".into(),
                });
            }
        }
        drop(st);
        core.changed();
    }
}

/// Every Ready Host's current session, for a registration round.
fn ready_channels(core: &Core, push_only: bool) -> Vec<(SignKey, Channel)> {
    core.st()
        .hosts
        .iter()
        .filter(|(_, h)| !push_only || h.features().push)
        .filter_map(|(k, h)| h.channel().map(|c| (*k, c)))
        .collect()
}

/// Registers again with every Ready Host (the triggers, the blob or the seal changed).
pub(crate) fn reregister_all(core: &Arc<Core>) {
    for (k, ch) in ready_channels(core, true) {
        register_host(core, k, &ch);
    }
}

/// Sends `push.unregister` to every Ready `push` Host and waits at most `wait` for their
/// answers (best effort: a Host that was offline goes dormant on its next push instead).
pub(crate) fn unregister_all(core: &Core, wait: Duration) {
    let chans = ready_channels(core, true);
    let (tx, rx) = mpsc::channel::<()>();
    let mut n = 0;
    for (_, ch) in chans {
        let tx = tx.clone();
        if ch
            .request_then(&ClientMsg::PushUnregister, wait, move |_| {
                let _ = tx.send(());
            })
            .is_ok()
        {
            n += 1;
        }
    }
    drop(tx);
    let deadline = Instant::now() + wait;
    for _ in 0..n {
        let left = deadline.saturating_duration_since(Instant::now());
        if rx.recv_timeout(left).is_err() {
            break;
        }
    }
    let mut st = core.st();
    for h in st.hosts.values_mut() {
        h.set_push(PushHostState::Off);
    }
}

// ---- Seals and the snapshot -------------------------------------------------------------------

fn lock_err(e: files::LockError) -> FfiError {
    match e {
        files::LockError::Busy => FfiError::Busy,
        files::LockError::Io(e) => FfiError::storage(e),
    }
}

/// A new seal secret for `ring`, wrapped by the seal vault; never `own_noise` (the
/// session key).
fn new_seal(core: &Core, ring: &str, own_noise: Option<NoiseKey>) -> Result<Seal, FfiError> {
    loop {
        let mut secret = Zeroizing::new([0u8; SEAL_LEN]);
        getrandom::getrandom(&mut secret[..]).map_err(FfiError::internal)?;
        let key = seal_key_of(&secret).map_err(FfiError::internal)?;
        if Some(key) == own_noise {
            continue;
        }
        let key_b64 = key.to_b64();
        let w = core
            .cfg
            .seal_vault
            .wrap(&secret[..], &seal_aad(ring, &key_b64))
            .map_err(|e| FfiError::Keystore {
                message: e.to_string(),
            })?;
        return Ok(Seal {
            key: key_b64,
            vault: VaultBlob {
                alg: w.alg,
                blob: b64::encode(&w.blob),
            },
            created_at_ms: now_ms(),
            acked_by: vec![],
        });
    }
}

/// What [`ensure_seal`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SealChange {
    None,
    /// A new newest seal (the previous one kept).
    Rotated,
    /// A new generation with a new seal only (first enrollment, a new identity, a loss).
    Fresh,
}

/// Makes the snapshot hold a usable newest seal for the current Ring (on the operation
/// queue): a fresh generation when there is none, it is another Ring's, the opener found the
/// replay state lost, or `seen.json` is not this generation's; a rotation when the newest
/// seal is [`ROTATE_AFTER_MS`] old or `rotate`. `texts` replace the templates when given.
/// Only while enrolled. The replay state is written before the snapshot.
pub(crate) fn ensure_seal(
    core: &Core,
    texts: Option<Texts>,
    rotate: bool,
) -> Result<SealChange, FfiError> {
    seal_setup(core, texts, rotate, false)
}

/// [`ensure_seal`]; `enrolling`: for an enrollment not committed yet (its seal and snapshot
/// come first, the registration only once they are in place).
fn seal_setup(
    core: &Core,
    texts: Option<Texts>,
    rotate: bool,
    enrolling: bool,
) -> Result<SealChange, FfiError> {
    let (ring, daemons, own_noise, enrolled) = {
        let st = core.st();
        let Some(chain) = st.chain.as_ref() else {
            return Ok(SealChange::None);
        };
        (
            chain.head().ring_id().as_str().to_string(),
            daemons_of(chain),
            st.device.as_ref().map(|d| d.noise_key),
            enrolling || st.push.reg.is_some(),
        )
    };
    if !enrolled {
        return Ok(SealChange::None);
    }
    let dir = &core.push_dir;
    let lock = dir.lock(LOCK_TIMEOUT).map_err(lock_err)?;
    let snap = dir.load_push().ok().flatten();
    let seen_ok =
        |s: &PushFile| matches!(dir.load_seen(), SeenRead::Ok(x) if x.generation == s.generation);
    let usable = snap
        .as_ref()
        .filter(|s| s.ring_id == ring && !s.lost && !s.seals.is_empty() && seen_ok(s));
    let now = now_ms();
    let (mut snap, change) = match usable {
        None => {
            let generation = random_id(16);
            let seal = new_seal(core, &ring, own_noise)?;
            let texts = texts
                .clone()
                .or_else(|| snap.as_ref().and_then(|s| s.texts.clone()));
            open::reset_seen(dir, &lock, &generation, false).map_err(FfiError::storage)?;
            (
                PushFile {
                    v: 1,
                    ring_id: ring.clone(),
                    generation,
                    seals: vec![seal],
                    daemons: daemons.clone(),
                    texts,
                    lost: false,
                    hide_words: false,
                    other: Default::default(),
                },
                SealChange::Fresh,
            )
        }
        Some(s) => {
            let mut s = s.clone();
            let due = rotate || now >= s.seals[0].created_at_ms.saturating_add(ROTATE_AFTER_MS);
            if due {
                s.seals.insert(0, new_seal(core, &ring, own_noise)?);
                s.seals.truncate(MAX_SEALS);
                (s, SealChange::Rotated)
            } else {
                (s, SealChange::None)
            }
        }
    };
    if let Some(t) = texts {
        snap.texts = Some(t);
    }
    snap.hide_words = !core.st().push.agent_words;
    drop(daemons);
    core.hook(crate::ring::Phase::PushPublish);
    // The members are the head's as it is now, under the publication lock the Roster is
    // accepted under: a head taken meanwhile is never overwritten by the one seen earlier.
    {
        let _publish = crate::ring::lk(&core.push_publish);
        match current_head(core) {
            Some((r, d)) if r == ring => snap.daemons = d,
            _ => {
                return Err(FfiError::Stale {
                    reason: "ring".into(),
                })
            }
        }
        retire(core, &mut snap, now);
        if !dir.publish_members(&snap.daemons) {
            return Err(FfiError::storage("members.json"));
        }
        dir.save_push(&lock, &snap).map_err(FfiError::storage)?;
    }
    drop(lock);
    core.st().push.seal_key = snap.seals.first().map(|s| s.key.clone());
    Ok(change)
}

/// Drops the previous seal once every `push` Daemon of the head took the newest one (a
/// Host this phone saw without `push` does not count), or [`RETIRE_AFTER_MS`] after the
/// newest was made.
fn retire(core: &Core, snap: &mut PushFile, now: u64) {
    if snap.seals.len() < 2 {
        return;
    }
    let newest = &snap.seals[0];
    let st = core.st();
    let all_acked = snap.daemons.iter().all(|d| {
        if newest.acked_by.contains(&d.sign_key) {
            return true;
        }
        let known_without_push = SignKey::parse(&d.sign_key)
            .ok()
            .and_then(|k| st.hosts.get(&k))
            .is_some_and(|h| h.daemon_known() && !h.features().push);
        known_without_push
    });
    if all_acked || now >= newest.created_at_ms.saturating_add(RETIRE_AFTER_MS) {
        snap.seals.truncate(1);
    }
}

/// `host` took a registration with seal `key` (on the operation queue).
pub(crate) fn note_ack(core: &Core, host: SignKey, key: &str) {
    let dir = &core.push_dir;
    let Ok(lock) = dir.lock(LOCK_TIMEOUT) else {
        return;
    };
    let Ok(Some(mut snap)) = dir.load_push() else {
        return;
    };
    let host = host.to_b64();
    match snap.seals.first_mut() {
        Some(s) if s.key == key && !s.acked_by.contains(&host) => s.acked_by.push(host),
        _ => return,
    }
    retire(core, &mut snap, now_ms());
    let _ = dir.save_push(&lock, &snap);
}

/// Publishes the head's `daemon` members for the opener (no lock: it never waits), then
/// rewrites the snapshot's Daemons under the lock and retires what that allows. `false`: not
/// everything was written; [`refresh_until_written`] tries again. Until then the opener
/// trusts only members both files list (a removed Host is in neither once `members.json`
/// is written, and nobody is trusted when that write failed).
pub(crate) fn refresh_snapshot(core: &Core) -> bool {
    let dir = &core.push_dir;
    if !matches!(dir.load_push(), Ok(Some(_))) {
        return true;
    }
    // The push lock first (bounded), then the publication lock; the head is read under both,
    // so this never writes a head older than one accepted meanwhile.
    let lock = dir.lock(core.cfg.push_lock_timeout).ok();
    let _publish = crate::ring::lk(&core.push_publish);
    let Some((ring, daemons)) = current_head(core) else {
        return true;
    };
    let Ok(Some(mut snap)) = dir.load_push() else {
        return true;
    };
    // Another identity's snapshot (Forget, pairing again) is not this head's to change.
    if snap.ring_id != ring || snap.lost {
        return true;
    }
    if !dir.publish_members(&daemons) {
        return false;
    }
    let Some(lock) = lock else {
        // The members are current; push.json waits for the lock (the retry).
        return false;
    };
    if snap.daemons == daemons {
        return true;
    }
    snap.daemons = daemons;
    retire(core, &mut snap, now_ms());
    dir.save_push(&lock, &snap).is_ok()
}

/// The current head's Ring id and `daemon` members.
pub(crate) fn current_head(core: &Core) -> Option<(String, Vec<DaemonEntry>)> {
    let st = core.st();
    let chain = st.chain.as_ref()?;
    Some((
        chain.head().ring_id().as_str().to_string(),
        daemons_of(chain),
    ))
}

/// Publishes `chain`'s members for the opener as the Roster is accepted (the caller holds
/// [`crate::ring::Core::push_publish`]); only over a snapshot of the same Ring.
pub(crate) fn publish_head(core: &Core, chain: &RosterChain) {
    let dir = &core.push_dir;
    if let Ok(Some(snap)) = dir.load_push() {
        if snap.ring_id == chain.head().ring_id().as_str() {
            let _ = dir.publish_members(&daemons_of(chain));
        }
    }
}

/// [`refresh_snapshot`] now, and again every [`REFRESH_RETRY`] on a thread of its own until
/// it was written (or the core is gone). One retry thread at a time.
pub(crate) fn refresh_until_written(core: &Arc<Core>) {
    if refresh_snapshot(core) {
        return;
    }
    if core
        .push_refresh_pending
        .swap(true, std::sync::atomic::Ordering::AcqRel)
    {
        return;
    }
    let weak = Arc::downgrade(core);
    let spawned = std::thread::Builder::new()
        .name("ottiri-ffi-push-refresh".into())
        .spawn(move || loop {
            std::thread::sleep(REFRESH_RETRY);
            let Some(core) = weak.upgrade() else { return };
            if refresh_snapshot(&core) {
                core.push_refresh_pending
                    .store(false, std::sync::atomic::Ordering::Release);
                // A change that came while this one was failing.
                if !refresh_snapshot(&core) {
                    continue;
                }
                return;
            }
        });
    if spawned.is_err() {
        core.push_refresh_pending
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Removes the snapshot, the replay state and the tap table under the lock, and the seal
/// vault's key (Forget, push turned off).
pub(crate) fn wipe(core: &Core) -> Result<(), FfiError> {
    {
        let dir = &core.push_dir;
        let lock = dir.lock(LOCK_TIMEOUT).map_err(lock_err)?;
        let _publish = crate::ring::lk(&core.push_publish);
        dir.wipe(&lock).map_err(FfiError::storage)?;
    }
    // Best effort: a leftover key wraps nothing that still exists, and the next enrollment
    // makes a new seal under a new generation.
    let _ = core.cfg.seal_vault.destroy();
    core.st().push.seal_key = None;
    Ok(())
}

// ---- The app's calls ------------------------------------------------------------------------

/// What a push sync starts from.
pub(crate) fn state(core: &Core) -> PushStateView {
    let st = core.st();
    let (needs_you, finished, asks_access) = st.push.triggers;
    PushStateView {
        ring_id: st
            .chain
            .as_ref()
            .map(|c| c.head().ring_id().as_str().to_string()),
        identity: st.device.as_ref().map(|d| d.sign_key.to_b64()),
        revision: core.push_revision(),
        enrollment: st.push.reg.as_ref().map(|r| PushEnrollmentView {
            registered_at_ms: r.registered_at_ms,
            expires_at_s: r.expires_at_s,
            token_digest: r.token_digest.clone(),
        }),
        triggers: PushTriggersView {
            needs_you,
            finished,
            asks_access,
        },
        agent_words: st.push.agent_words,
    }
}

/// The sync that captured (`ring_id`, `identity`, `revision`) may still commit.
fn fenced(core: &Core, ring_id: &str, identity: &str, revision: u64) -> Result<(), FfiError> {
    let st = core.st();
    let ring_ok = st
        .chain
        .as_ref()
        .is_some_and(|c| c.head().ring_id().as_str() == ring_id);
    let id_ok = st
        .device
        .as_ref()
        .is_some_and(|d| d.sign_key.to_b64() == identity);
    if !ring_ok || !id_ok || core.push_revision() != revision {
        return Err(FfiError::Stale {
            reason: "enrollment".into(),
        });
    }
    Ok(())
}

/// Commits a gateway registration (on the operation queue). Refused (`Stale`
/// `enrollment`,
/// nothing written) unless the Ring, the identity and the revision are still the ones the
/// sync started from.
#[allow(clippy::too_many_arguments)]
pub(crate) fn set_enrollment(
    core: &Arc<Core>,
    ring_id: &str,
    identity: &str,
    revision: u64,
    blob: String,
    expires_at_s: u64,
    token_digest: String,
    texts: PushTexts,
) -> Result<(), FfiError> {
    fenced(core, ring_id, identity, revision)?;
    if !blob_well_formed(&blob) {
        return Err(FfiError::internal("not a push blob"));
    }
    let reg = PushReg {
        blob,
        expires_at_s,
        token_digest,
        registered_at_ms: now_ms(),
    };
    // The seal and the snapshot first: a setup that fails commits nothing, so the app's next
    // sync (no registration, or the old one with another token) tries again.
    seal_setup(core, Some(texts.into()), false, true)?;
    core.store.save_push_reg(&reg)?;
    core.st().push.reg = Some(reg);
    core.bump_push_revision();
    reregister_all(core);
    core.changed();
    Ok(())
}

/// Turns push off on this phone (the OS permission was denied or revoked): unregisters from
/// the Ready Hosts, drops the registration, the snapshot and the seals (on the operation
/// queue).
pub(crate) fn clear_enrollment(core: &Arc<Core>) -> Result<(), FfiError> {
    unregister_all(core, UNREGISTER_WAIT);
    core.store.remove_push_reg()?;
    core.st().push.reg = None;
    core.bump_push_revision();
    wipe(core)?;
    core.changed();
    Ok(())
}

/// Stores the triggers and registers again with every Ready Host (on the operation queue).
pub(crate) fn set_triggers(
    core: &Arc<Core>,
    needs_you: bool,
    finished: bool,
    asks_access: bool,
) -> Result<(), FfiError> {
    if core.st().chain.is_none() {
        return Err(FfiError::NotPaired);
    }
    let mut p = core.store.load_prefs();
    p.push_needs_you = Some(needs_you);
    p.push_finished = Some(finished);
    p.push_asks_access = Some(asks_access);
    core.store.save_prefs(&p)?;
    core.st().push.triggers = (needs_you, finished, asks_access);
    reregister_all(core);
    core.changed();
    Ok(())
}

/// Stores whether a notification shows what an agent wrote (on the operation queue).
pub(crate) fn set_agent_words(core: &Core, on: bool) -> Result<(), FfiError> {
    if core.st().chain.is_none() {
        return Err(FfiError::NotPaired);
    }
    let dir = &core.push_dir;
    let lock = dir.lock(LOCK_TIMEOUT).map_err(lock_err)?;
    // The opener's first: a switch that shows "off" hides them.
    if let Ok(Some(mut snap)) = dir.load_push() {
        snap.hide_words = !on;
        dir.save_push(&lock, &snap).map_err(FfiError::storage)?;
    }
    let mut p = core.store.load_prefs();
    p.push_agent_words = Some(on);
    core.store.save_prefs(&p)?;
    core.st().push.agent_words = on;
    core.changed();
    Ok(())
}

/// Takes the tap behind `handle`, once.
/// A tap says that the user saw it.
pub(crate) fn take_tap(core: &Arc<Core>, handle: &str) -> Option<PushTapView> {
    if handle.is_empty() || handle.len() > 64 {
        return None;
    }
    let e = open::take_tap(&core.push_dir, handle, LOCK_TIMEOUT)?;
    if let Some(notice) = &e.notice {
        crate::notices::seen(core, &e.host, &e.terminal, notice, false);
    }
    Some(PushTapView {
        host: e.host,
        terminal: e.terminal,
        status: e.status,
    })
}
