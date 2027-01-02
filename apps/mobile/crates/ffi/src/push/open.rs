//! The push opener: what the Android push service and the iOS Notification Service
//! Extension run for one sealed payload. It never runs JavaScript and never takes the store's
//! lock; it reads the push snapshot ([`super::files`]) and the seal vault only.
//!
//! In order (PUSH.md sections 2 and 3, ADR-0009):
//!
//! 1. The snapshot (`push.json`), else `not_enrolled`; no templates, `not_enrolled` too.
//! 2. Each seal, newest first: unwrap its secret, `push::open`. Else the opener's reason
//!    (`crypto`, `malformed`, `version`, `too_large`, `encoding`, `vault`).
//! 3. **Under the push lock** (bounded: `busy` past the timeout), the snapshot again: the
//!    same generation, the seal still there (else `retired` or `not_enrolled`), and the sender
//!    a `daemon` of the head as the snapshot has it now (`not_member`). A Forget or a removal
//!    that completed while the payload was being opened is seen here.
//! 4. The replay state (`seen.json`): missing, unreadable or of another generation means it
//!    is lost. Then every seal is dropped at once (`lost`), and nothing opens until the app
//!    commits a new seal under a new generation: `seen_lost`.
//! 5. `check_fresh` (`replayed`, `stale`), then the new highest `seq` is written (fsync)
//!    before anything is shown (`seen_unwritable`).
//! 6. A tap handle: a random id in the tap table, bound to the generation.
//! 7. The notification's text from the templates: only fields PUSH.md allows.
//!
//! A drop's reason is a fixed snake_case code, never content.

use super::files::{
    random_id, DaemonEntry, LockError, PushDir, PushFile, SeenFile, SeenRead, TapEntry, Texts,
    MAX_TAPS,
};
use crate::vault::{seal_aad, SeedVault, SEAL_LEN};
use ottiri_protocol::notice_text::{self, Words};
use ottiri_protocol::ring::b64;
use ottiri_protocol::ring::push::{
    check_fresh, collapse_id, open, seal_key_of, PushAgent, PushError, PushPayload, PushStatus,
    ELLIPSIS, MAX_SEALED_PAYLOAD,
};
use ottiri_protocol::ring::RingId;
use serde::Serialize;
use std::time::Duration;
use zeroize::Zeroizing;

/// The most characters a notification text has after its values are filled in (longer
/// values are shortened with `…`).
pub const MAX_TEXT: usize = 80;

/// What a notification shows. No conversation text beyond PUSH.md's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationView {
    /// `needs-you`, `finished` or `asks-access`.
    pub status: String,
    /// The Android channel id (`needs-you`, `finished`, `asks-access`) and its name.
    pub channel: String,
    pub channel_name: String,
    pub title: String,
    /// The Host's name (iOS subtitle, Android subText).
    pub subtitle: String,
    pub body: String,
    /// "N agents need you on Host", when two or more do.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<String>,
    /// The redacted version (Android lock screen): no agent, Project or Host.
    pub public_title: String,
    pub public_body: String,
    /// One notification per Host: the APNs thread / Android tag (`collapse_id`).
    pub thread_id: String,
    /// The tap handle; absent when the tap table could not be written (a tap then
    /// opens the app only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tap: Option<String>,
    /// The enrollment it was opened under: the poster checks it is still current.
    pub generation: String,
    /// What it tells: the notification goes once this was seen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    pub silent: bool,
}

/// What was seen on another device: a notification of `thread_id` that tells one of these goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Removal {
    pub thread_id: String,
    pub notices: Vec<String>,
}

/// Why a push shows nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    NotEnrolled,
    Vault,
    Crypto,
    Malformed,
    Version,
    TooLarge,
    Encoding,
    NotMember,
    Replayed,
    Stale,
    SeenLost,
    SeenUnwritable,
    Retired,
    Busy,
    Internal,
}

impl DropReason {
    pub fn code(self) -> &'static str {
        match self {
            DropReason::NotEnrolled => "not_enrolled",
            DropReason::Vault => "vault",
            DropReason::Crypto => "crypto",
            DropReason::Malformed => "malformed",
            DropReason::Version => "version",
            DropReason::TooLarge => "too_large",
            DropReason::Encoding => "encoding",
            DropReason::NotMember => "not_member",
            DropReason::Replayed => "replayed",
            DropReason::Stale => "stale",
            DropReason::SeenLost => "seen_lost",
            DropReason::SeenUnwritable => "seen_unwritable",
            DropReason::Retired => "retired",
            DropReason::Busy => "busy",
            DropReason::Internal => "internal",
        }
    }

    fn of(e: &PushError) -> DropReason {
        match e {
            PushError::TooLarge => DropReason::TooLarge,
            PushError::Encoding => DropReason::Encoding,
            PushError::Version => DropReason::Version,
            PushError::Crypto => DropReason::Crypto,
            PushError::Malformed(_) => DropReason::Malformed,
            PushError::Replayed => DropReason::Replayed,
            PushError::Stale => DropReason::Stale,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Show(Box<NotificationView>),
    /// Shows nothing. Only an app on Android gets such a push.
    Seen(Removal),
    /// The reason, and the neutral text the iOS extension shows when it must show something
    /// (`None` without templates).
    Drop(DropReason, Option<String>),
}

impl Outcome {
    /// `{"show": {…}}`, `{"seen": {…}}` or `{"drop": "<code>", "text"?: "…"}`: what the C ABI and JNI return.
    pub fn to_json(&self) -> String {
        match self {
            Outcome::Show(v) => serde_json::json!({ "show": v }).to_string(),
            Outcome::Seen(v) => serde_json::json!({ "seen": v }).to_string(),
            Outcome::Drop(r, text) => {
                let mut o = serde_json::json!({ "drop": r.code() });
                if let Some(t) = text {
                    o["text"] = serde_json::Value::String(t.clone());
                }
                o.to_string()
            }
        }
    }

    #[cfg(test)]
    pub fn reason(&self) -> Option<DropReason> {
        match self {
            Outcome::Drop(r, _) => Some(*r),
            Outcome::Show(_) | Outcome::Seen(_) => None,
        }
    }
}

/// `f`'s JSON, or a drop if it panicked (the C ABI and JNI never unwind into the caller).
pub fn guarded(f: impl FnOnce() -> Outcome) -> String {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or(Outcome::Drop(DropReason::Internal, None))
        .to_json()
}

/// Opens `sealed` (a push's `p`) at `now_ms`; waits at most `lock_timeout` for the push lock.
pub fn open_notification(
    dir: &PushDir,
    vault: &dyn SeedVault,
    sealed: &str,
    now_ms: u64,
    lock_timeout: Duration,
) -> Outcome {
    open_with(dir, vault, sealed, now_ms, lock_timeout, &|| {})
}

/// [`open_notification`] with a hook run after the payload opened and before the lock is
/// taken (tests: a Forget or a removal completes there).
pub fn open_with(
    dir: &PushDir,
    vault: &dyn SeedVault,
    sealed: &str,
    now_ms: u64,
    lock_timeout: Duration,
    before_commit: &dyn Fn(),
) -> Outcome {
    let drop = |r: DropReason, snap: Option<&PushFile>| {
        Outcome::Drop(
            r,
            snap.and_then(|s| s.texts.as_ref())
                .map(|t| t.dropped.clone())
                .filter(|t| !t.is_empty()),
        )
    };
    if sealed.len() > MAX_SEALED_PAYLOAD {
        return drop(DropReason::TooLarge, None);
    }
    // 1. The snapshot.
    let snap = match dir.load_push() {
        Ok(Some(s)) if !s.lost && !s.seals.is_empty() => s,
        Ok(Some(s)) => return drop(DropReason::NotEnrolled, Some(&s)),
        _ => return drop(DropReason::NotEnrolled, None),
    };
    let Some(texts) = snap.texts.clone() else {
        return drop(DropReason::NotEnrolled, Some(&snap));
    };
    let Ok(ring) = RingId::parse(&snap.ring_id) else {
        return drop(DropReason::NotEnrolled, Some(&snap));
    };
    // 2. Each seal, newest first.
    let mut reason = DropReason::Crypto;
    let mut opened = None;
    for seal in &snap.seals {
        let Ok(blob) = b64::decode(&seal.vault.blob) else {
            reason = DropReason::Vault;
            continue;
        };
        let secret = match vault.unwrap(&seal.vault.alg, &blob, &seal_aad(&snap.ring_id, &seal.key))
        {
            Ok(s) if s.len() == SEAL_LEN => {
                let mut k = Zeroizing::new([0u8; SEAL_LEN]);
                k.copy_from_slice(&s);
                k
            }
            _ => {
                reason = DropReason::Vault;
                continue;
            }
        };
        if seal_key_of(&secret).map(|k| k.to_b64()).ok().as_deref() != Some(seal.key.as_str()) {
            reason = DropReason::Vault;
            continue;
        }
        match open(&secret, &ring, sealed) {
            Ok((sender, p)) => {
                opened = Some((seal.key.clone(), sender, p));
                break;
            }
            Err(e) => {
                reason = DropReason::of(&e);
                // Not a matter of the seal: the next one gives the same.
                if !matches!(e, PushError::Crypto) {
                    break;
                }
            }
        }
    }
    let Some((seal_key, sender, p)) = opened else {
        return drop(reason, Some(&snap));
    };
    before_commit();
    // 3. Under the lock: the snapshot as it is now.
    let lock = match dir.lock(lock_timeout) {
        Ok(l) => l,
        Err(LockError::Busy) => return drop(DropReason::Busy, Some(&snap)),
        Err(LockError::Io(_)) => return drop(DropReason::Internal, Some(&snap)),
    };
    let mut now_snap = match dir.load_push() {
        Ok(Some(s)) if s.generation == snap.generation && !s.lost => s,
        Ok(Some(s)) => return drop(DropReason::NotEnrolled, Some(&s)),
        _ => return drop(DropReason::NotEnrolled, None),
    };
    if !now_snap.seals.iter().any(|s| s.key == seal_key) {
        return drop(DropReason::Retired, Some(&now_snap));
    }
    let host = p.host.to_b64();
    let is_sender = |d: &DaemonEntry| d.sign_key == host && d.noise_key == sender.to_b64();
    let Some(member) = now_snap.daemons.iter().find(|d| is_sender(d)).cloned() else {
        return drop(DropReason::NotMember, Some(&now_snap));
    };
    // The head as the app last published it, even while the snapshot's own update waits.
    if !dir.load_members().is_some_and(|m| m.iter().any(is_sender)) {
        return drop(DropReason::NotMember, Some(&now_snap));
    }
    // 4. The replay state.
    let mut seen = match dir.load_seen() {
        SeenRead::Ok(s) if s.generation == now_snap.generation => s,
        _ => {
            // Lost: every seal tied to the lost watermarks goes now, and nothing opens until
            // the app commits a new seal. A failed write still drops this push.
            now_snap.seals.clear();
            now_snap.lost = true;
            let _ = dir.save_push(&lock, &now_snap);
            return drop(DropReason::SeenLost, Some(&now_snap));
        }
    };
    // 5. Freshness, then the new watermark on disk before anything is shown.
    if let Err(e) = check_fresh(&p, now_ms, seen.highest.get(&host).copied()) {
        return drop(DropReason::of(&e), Some(&now_snap));
    }
    seen.highest.insert(host.clone(), p.seq);
    if dir.save_seen(&lock, &seen).is_err() {
        return drop(DropReason::SeenUnwritable, Some(&now_snap));
    }
    if p.status == PushStatus::Seen {
        return Outcome::Seen(removal(&p));
    }
    // 6. The tap handle.
    let tap = record_tap(dir, &lock, &now_snap.generation, &p, now_ms);
    drop_lock(lock);
    // 7. The text.
    Outcome::Show(Box::new(format(
        &texts,
        &member,
        &p,
        tap,
        &now_snap.generation,
        !now_snap.hide_words,
    )))
}

fn drop_lock(l: super::files::PushLock) {
    drop(l);
}

/// A new handle for `p`'s Terminal in the tap table (the newest [`MAX_TAPS`] are kept).
fn record_tap(
    dir: &PushDir,
    lock: &super::files::PushLock,
    generation: &str,
    p: &PushPayload,
    now_ms: u64,
) -> Option<String> {
    let mut t = dir.load_taps();
    if t.generation != generation {
        t = super::files::TapsFile {
            v: 1,
            generation: generation.to_string(),
            taps: Default::default(),
        };
    }
    let handle = random_id(16);
    t.taps.insert(
        handle.clone(),
        TapEntry {
            host: p.host.to_b64(),
            terminal: p.terminal.to_string(),
            at_ms: now_ms,
            status: status_name(p.status).into(),
            notice: p.notice.as_ref().map(|n| n.id.to_string()),
        },
    );
    while t.taps.len() > MAX_TAPS {
        let oldest = t
            .taps
            .iter()
            .min_by_key(|(_, e)| e.at_ms)
            .map(|(k, _)| k.clone());
        match oldest {
            Some(k) => {
                t.taps.remove(&k);
            }
            None => break,
        }
    }
    dir.save_taps(lock, &t).ok().map(|_| handle)
}

/// Whether `generation` is still the current enrollment: the poster's last check before it
/// shows a notification (a Forget in between wins).
pub fn is_current(dir: &PushDir, generation: &str) -> bool {
    matches!(dir.load_push(), Ok(Some(s)) if !s.lost && s.generation == generation && !s.seals.is_empty())
}

/// Runs `post` (showing the notification) only while `generation` is the current enrollment,
/// holding the push lock across the check and `post`: Forget's wipe takes the same lock, so
/// it is wholly before (nothing is posted) or wholly after (its cleanup removes what was
/// posted). `false`: not current, or the lock was not taken within `timeout`.
pub fn post_if_current(
    dir: &PushDir,
    generation: &str,
    timeout: Duration,
    post: impl FnOnce(),
) -> bool {
    let Ok(_lock) = dir.lock(timeout) else {
        return false;
    };
    if !is_current(dir, generation) {
        return false;
    }
    post();
    true
}

/// Takes tap `handle` from the table: its Host and Terminal, once, and only while its
/// generation is the current one. Under the lock.
pub fn take_tap(dir: &PushDir, handle: &str, lock_timeout: Duration) -> Option<TapEntry> {
    let lock = dir.lock(lock_timeout).ok()?;
    let snap = dir.load_push().ok().flatten()?;
    let mut t = dir.load_taps();
    if t.generation != snap.generation || snap.lost {
        return None;
    }
    let e = t.taps.remove(handle)?;
    let _ = dir.save_taps(&lock, &t);
    Some(e)
}

/// The last path segment of `project` (a leading `…` stays when it is the only segment).
pub fn project_name(project: &str) -> String {
    let trimmed = project.trim_end_matches(['/', '\\']);
    let seg = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    if seg.is_empty() {
        if trimmed.is_empty() {
            project.to_string()
        } else {
            trimmed.to_string()
        }
    } else if seg == ELLIPSIS {
        trimmed.to_string()
    } else {
        seg.to_string()
    }
}

/// `template` with each `{name}` replaced; at most [`MAX_TEXT`] characters, the longest
/// value shortened with `…` first.
pub fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut values: Vec<String> = vars.iter().map(|(_, v)| v.to_string()).collect();
    let render = |values: &[String]| {
        let mut s = template.to_string();
        for ((name, _), v) in vars.iter().zip(values) {
            s = s.replace(&format!("{{{name}}}"), v);
        }
        s
    };
    loop {
        let s = render(&values);
        let len = s.chars().count();
        if len <= MAX_TEXT {
            return s;
        }
        let over = len - MAX_TEXT;
        let longest = values
            .iter()
            .enumerate()
            .filter(|(_, v)| v.chars().count() > 1)
            .max_by_key(|(_, v)| v.chars().count())
            .map(|(i, _)| i);
        let Some(i) = longest else {
            let mut cut: String = s.chars().take(MAX_TEXT - 1).collect();
            cut.push_str(ELLIPSIS);
            return cut;
        };
        let v = values[i].trim_end_matches(ELLIPSIS).to_string();
        let keep = v.chars().count().saturating_sub(over.max(1)).max(1);
        let mut shorter: String = v.chars().take(keep).collect();
        if shorter.chars().count() >= v.chars().count() {
            // Nothing left to cut from this value.
            values[i] = shorter;
            let s = render(&values);
            let mut cut: String = s.chars().take(MAX_TEXT - 1).collect();
            cut.push_str(ELLIPSIS);
            return cut;
        }
        shorter.push_str(ELLIPSIS);
        values[i] = shorter;
    }
}

/// Whether an `asks-access` push opens as its own notification (the consumer of the
/// capability `push.asks-access` this app lists).
#[cfg(test)]
pub(crate) fn formats_asks_access() -> bool {
    let Ok(daemon) = ottiri_protocol::ring::DeviceKeys::generate() else {
        return false;
    };
    let p = PushPayload {
        host: daemon.sign_key(),
        terminal: uuid::Uuid::from_u128(1),
        status: PushStatus::AsksAccess,
        agent: PushAgent::Claude,
        project: "/p".into(),
        title: None,
        at: 1,
        seq: 1,
        needs_you: 0,
        notice: None,
        others: 0,
        seen: Vec::new(),
        silent: false,
    };
    let texts: Texts = serde_json::from_value(serde_json::json!({
        "needsYou": "", "finished": "", "body": "{project}", "bodyWithTitle": "",
        "moreNeedYou": "", "publicTitle": "", "publicBody": "", "dropped": "",
        "channelNeedsYou": "", "channelFinished": "", "agentClaude": "Claude Code",
        "agentCodex": "Codex"
    }))
    .unwrap_or_default();
    let member = DaemonEntry {
        sign_key: String::new(),
        noise_key: String::new(),
        name: "h".into(),
    };
    let n = format(&texts, &member, &p, None, "g", true);
    n.status == "asks-access"
        && n.channel == "asks-access"
        && n.title == "Claude Code asks for access"
}

/// What a push with the status `seen` takes away.
fn removal(p: &PushPayload) -> Removal {
    Removal {
        thread_id: collapse_id(&p.host),
        notices: p.seen.iter().map(ToString::to_string).collect(),
    }
}

/// Whether a push that says what was seen names it (the consumer of `push.seen`).
#[cfg(test)]
pub(crate) fn removes_what_was_seen() -> bool {
    let id = uuid::Uuid::new_v4();
    let p = serde_json::json!({
        "host": ottiri_protocol::ring::DeviceKeys::generate().unwrap().sign_key(),
        "terminal": uuid::Uuid::nil(), "status": "seen", "agent": "claude", "project": "/p",
        "at": 1, "seq": 1, "needsYou": 0, "seen": [id],
    });
    let p: PushPayload = serde_json::from_value(p).unwrap();
    p.status == PushStatus::Seen && removal(&p).notices == [id.to_string()]
}

/// Whether what a push tells is shown in its own words (the consumer of `push.notice`).
#[cfg(test)]
pub(crate) fn formats_a_notice() -> bool {
    let p = serde_json::json!({
        "host": ottiri_protocol::ring::DeviceKeys::generate().unwrap().sign_key(),
        "terminal": uuid::Uuid::nil(), "status": "needs-you", "agent": "claude", "project": "/p",
        "at": 1, "seq": 1, "needsYou": 1, "title": "Import",
        "notice": {"id": uuid::Uuid::nil(), "kind": "needed", "at": 1, "text": "Please look."},
    });
    let member = DaemonEntry {
        sign_key: String::new(),
        noise_key: String::new(),
        name: "h".into(),
    };
    let texts = Texts {
        body: "{project}".into(),
        ..Texts::default()
    };
    let p = serde_json::from_value(p).unwrap();
    let n = format(&texts, &member, &p, None, "g", true);
    (&*n.title, &*n.body) == ("Import needs you", "Please look.\np")
}

/// A push status as the notification and the tap name it.
pub fn status_name(s: PushStatus) -> &'static str {
    match s {
        PushStatus::NeedsYou => "needs-you",
        PushStatus::Finished => "finished",
        PushStatus::AsksAccess => "asks-access",
        PushStatus::Stopped => "stopped",
        PushStatus::Note => "note",
        PushStatus::Seen => "seen",
    }
}

/// The notification for `p` from `member`; `own`: with what an agent wrote.
pub fn format(
    texts: &Texts,
    member: &DaemonEntry,
    p: &PushPayload,
    tap: Option<String>,
    generation: &str,
    own: bool,
) -> NotificationView {
    let agent = match p.agent {
        PushAgent::Claude => texts.agent_claude.as_str(),
        PushAgent::Codex => texts.agent_codex.as_str(),
        PushAgent::Pi => "Pi",
    };
    let kind = match p.agent {
        PushAgent::Claude => "claude",
        PushAgent::Codex => "codex",
        PushAgent::Pi => "pi",
    };
    let (status, title, channel_name) = match p.status {
        PushStatus::NeedsYou => (
            "needs-you",
            fill(&texts.needs_you, &[("agent", agent)]),
            &texts.channel_needs_you,
        ),
        // The last three are sent only to an app that says it reads them (`cap::PUSH_NOTICE`).
        PushStatus::Finished | PushStatus::Stopped | PushStatus::Note | PushStatus::Seen => (
            "finished",
            fill(&texts.finished, &[("agent", agent)]),
            &texts.channel_finished,
        ),
        // A Terminal asks for a right: the tap opens its Agent access (no request id in it).
        PushStatus::AsksAccess => (
            "asks-access",
            fill(&texts.asks_access, &[("agent", agent)]),
            &texts.channel_asks_access,
        ),
    };
    let project = project_name(&p.project);
    let body = match p.title.as_deref().filter(|t| !t.trim().is_empty()) {
        Some(t) => fill(
            &texts.body_with_title,
            &[("project", &project), ("title", t)],
        ),
        None => fill(&texts.body, &[("project", &project)]),
    };
    let called = p.title.as_deref().filter(|t| !t.trim().is_empty());
    let words = p.notice.as_ref().map(|n| {
        let name = fill("{name}", &[("name", called.unwrap_or(agent))]);
        notice_text::words(n, (&name, Some(kind)), own, crate::notices::clock)
    });
    let (title, body) = match words {
        Some(Words { title, mut below }) => {
            below.push(fill(&texts.body, &[("project", &project)]));
            below.retain(|line| !line.is_empty());
            (title, below.join("\n"))
        }
        None => (title, body),
    };
    let more = (p.others > 0).then(|| {
        let count = p.others.to_string();
        fill(&texts.more, &[("count", &count), ("host", &member.name)])
    });
    let extra =
        (p.notice.is_none() && p.status == PushStatus::NeedsYou && p.needs_you >= 2).then(|| {
            fill(
                &texts.more_need_you,
                &[("count", &p.needs_you.to_string()), ("host", &member.name)],
            )
        });
    NotificationView {
        status: status.into(),
        channel: status.into(),
        channel_name: channel_name.clone(),
        title,
        subtitle: fill("{host}", &[("host", &member.name)]),
        body,
        extra: extra.or(more),
        public_title: fill(&texts.public_title, &[]),
        public_body: fill(&texts.public_body, &[]),
        thread_id: collapse_id(&p.host),
        tap,
        generation: generation.to_string(),
        notice: p.notice.as_ref().map(|n| n.id.to_string()),
        silent: p.silent || p.status == PushStatus::Note,
    }
}

/// Starts a new enrollment generation's replay state (the app, before it writes the
/// snapshot): `keep` carries the watermarks over (a routine rotation), else they start empty.
pub fn reset_seen(
    dir: &PushDir,
    lock: &super::files::PushLock,
    generation: &str,
    keep: bool,
) -> std::io::Result<()> {
    let highest = match (keep, dir.load_seen()) {
        (true, SeenRead::Ok(s)) => s.highest,
        _ => Default::default(),
    };
    dir.save_seen(
        lock,
        &SeenFile {
            v: 1,
            generation: generation.to_string(),
            highest,
            other: Default::default(),
        },
    )
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
pub(crate) mod tests {
    use super::*;
    use crate::push::files::{Seal, LOCK_FILE, PUSH_FILE, SEEN_FILE, TAPS_FILE};
    use crate::store::VaultBlob;
    use crate::vault::soft::SoftVault;
    use ottiri_protocol::ring::push::seal;
    use ottiri_protocol::ring::{DeviceKeys, NoiseKey};
    use std::sync::Arc;

    pub(crate) const NOW: u64 = 1_800_000_000_000;

    #[test]
    fn opens_and_formats_asks_access() {
        assert!(super::formats_asks_access());
        // An older snapshot has no asks-access texts: the English defaults.
        let old: Texts = serde_json::from_value(serde_json::json!({
            "needsYou": "n", "finished": "f", "body": "{project}", "bodyWithTitle": "b",
            "moreNeedYou": "m", "publicTitle": "p", "publicBody": "pb", "dropped": "d",
            "channelNeedsYou": "c", "channelFinished": "cf", "agentClaude": "Claude Code",
            "agentCodex": "Codex"
        }))
        .unwrap();
        assert_eq!(old.asks_access, "{agent} asks for access");
        assert_eq!(old.channel_asks_access, "Access requests");
        let mut t = texts();
        t.asks_access = "{agent} wants in".into();
        t.channel_asks_access = "Asks".into();
        let member = DaemonEntry {
            sign_key: String::new(),
            noise_key: String::new(),
            name: "box".into(),
        };
        let daemon = DeviceKeys::generate().unwrap();
        let p = PushPayload {
            host: daemon.sign_key(),
            terminal: uuid::Uuid::from_u128(7),
            status: PushStatus::AsksAccess,
            agent: PushAgent::Codex,
            project: "/w/api".into(),
            title: Some("t".into()),
            at: 1,
            seq: 1,
            needs_you: 3,
            notice: None,
            others: 0,
            seen: Vec::new(),
            silent: false,
        };
        let n = format(&t, &member, &p, None, "g", true);
        assert_eq!(n.status, "asks-access");
        assert_eq!(n.channel, "asks-access");
        assert_eq!(n.channel_name, "Asks");
        assert_eq!(n.title, "Codex wants in");
        // "N agents need you" is for needs-you only.
        assert_eq!(n.extra, None);
    }

    pub(crate) fn texts() -> Texts {
        Texts {
            needs_you: "{agent} needs you".into(),
            finished: "{agent} finished its turn".into(),
            body: "{project}".into(),
            body_with_title: "{project} · {title}".into(),
            more_need_you: "{count} agents need you on {host}".into(),
            more: "{count} more on {host}".into(),
            public_title: "Ottiri".into(),
            public_body: "Open the app to check for updates.".into(),
            dropped: "Couldn't show the notification details.".into(),
            channel_needs_you: "Requests".into(),
            channel_finished: "Finished turns".into(),
            asks_access: "{agent} asks for access".into(),
            channel_asks_access: "Access requests".into(),
            agent_claude: "Claude Code".into(),
            agent_codex: "Codex".into(),
        }
    }

    /// A phone's push directory with one or more seals, and the Daemons that push to it.
    pub(crate) struct Fixture {
        pub(crate) _tmp: tempfile::TempDir,
        pub(crate) dir: PushDir,
        pub(crate) vault: Arc<SoftVault>,
        pub(crate) ring: RingId,
        /// Newest first, as in the snapshot.
        pub(crate) seals: Vec<NoiseKey>,
        pub(crate) daemon: DeviceKeys,
        pub(crate) other: DeviceKeys,
        pub(crate) generation: String,
    }

    impl Fixture {
        pub(crate) fn new() -> Fixture {
            let tmp = tempfile::tempdir().unwrap();
            let dir = PushDir::new(tmp.path().join("push"));
            dir.ensure().unwrap();
            let vault = Arc::new(SoftVault::new(dir.path().join("soft-seal.key")));
            let daemon = DeviceKeys::generate().unwrap();
            let ring = RingId::derive(&daemon.sign_key());
            let mut f = Fixture {
                _tmp: tmp,
                dir,
                vault,
                ring,
                seals: vec![],
                daemon,
                other: DeviceKeys::generate().unwrap(),
                generation: "gen-1".into(),
            };
            f.add_seal();
            f
        }

        /// A new newest seal (the previous ones stay).
        pub(crate) fn add_seal(&mut self) -> NoiseKey {
            let mut secret = [0u8; 32];
            getrandom::getrandom(&mut secret).unwrap();
            let key = seal_key_of(&secret).unwrap();
            let w = self
                .vault
                .wrap(&secret, &seal_aad(self.ring.as_str(), &key.to_b64()))
                .unwrap();
            let mut snap = self.dir.load_push().unwrap().unwrap_or(PushFile {
                v: 1,
                ring_id: self.ring.as_str().to_string(),
                generation: self.generation.clone(),
                seals: vec![],
                daemons: vec![DaemonEntry {
                    sign_key: self.daemon.sign_key().to_b64(),
                    noise_key: self.daemon.noise_key().to_b64(),
                    name: "Studio".into(),
                }],
                texts: Some(texts()),
                lost: false,
                hide_words: false,
                other: Default::default(),
            });
            snap.seals.insert(
                0,
                Seal {
                    key: key.to_b64(),
                    vault: VaultBlob {
                        alg: w.alg,
                        blob: b64::encode(&w.blob),
                    },
                    created_at_ms: NOW,
                    acked_by: vec![],
                },
            );
            let l = self.dir.lock(Duration::from_secs(5)).unwrap();
            if matches!(self.dir.load_seen(), SeenRead::Missing) {
                reset_seen(&self.dir, &l, &self.generation, false).unwrap();
            }
            self.dir.save_push(&l, &snap).unwrap();
            assert!(self.dir.publish_members(&snap.daemons));
            self.seals.insert(0, key);
            key
        }

        pub(crate) fn edit(&self, f: impl FnOnce(&mut PushFile)) {
            let l = self.dir.lock(Duration::from_secs(5)).unwrap();
            let mut s = self.dir.load_push().unwrap().unwrap();
            f(&mut s);
            self.dir.save_push(&l, &s).unwrap();
        }

        pub(crate) fn payload(&self, status: PushStatus, seq: u64, at: u64) -> PushPayload {
            PushPayload {
                host: self.daemon.sign_key(),
                terminal: uuid::Uuid::from_u128(7),
                status,
                agent: PushAgent::Claude,
                project: "/home/me/src/web".into(),
                title: Some("Fix the login".into()),
                at,
                seq,
                needs_you: 1,
                notice: None,
                others: 0,
                seen: Vec::new(),
                silent: false,
            }
        }

        /// `p` sealed by `from` to seal `to` of this phone's Ring.
        pub(crate) fn seal_from(
            &self,
            from: &DeviceKeys,
            to: &NoiseKey,
            p: &PushPayload,
        ) -> String {
            seal(from, &self.ring, to, p).unwrap()
        }

        pub(crate) fn sealed(&self, p: &PushPayload) -> String {
            self.seal_from(&self.daemon, &self.seals[0], p)
        }

        pub(crate) fn open(&self, sealed: &str) -> Outcome {
            self.open_at(sealed, NOW)
        }

        pub(crate) fn open_at(&self, sealed: &str, now: u64) -> Outcome {
            open_notification(
                &self.dir,
                self.vault.as_ref(),
                sealed,
                now,
                Duration::from_secs(2),
            )
        }
    }

    fn shown(o: Outcome) -> NotificationView {
        match o {
            Outcome::Show(v) => *v,
            o => panic!("not shown: {o:?}"),
        }
    }

    #[test]
    fn opens_and_formats_needs_you() {
        let f = Fixture::new();
        let v = shown(f.open(&f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW))));
        assert_eq!(v.status, "needs-you");
        assert_eq!(v.channel, "needs-you");
        assert_eq!(v.channel_name, "Requests");
        assert_eq!(v.title, "Claude Code needs you");
        assert_eq!(v.subtitle, "Studio");
        assert_eq!(v.body, "web · Fix the login");
        assert_eq!(v.extra, None);
        assert_eq!(v.thread_id, collapse_id(&f.daemon.sign_key()));
        assert_eq!(v.generation, f.generation);
        assert!(v.tap.is_some());
        // Only these fields: no Terminal id, no Host key, no path in what the poster gets.
        let json: serde_json::Value =
            serde_json::from_str(&Outcome::Show(Box::new(v.clone())).to_json()).unwrap();
        let keys: Vec<&str> = json["show"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let mut keys = keys;
        keys.sort();
        assert_eq!(
            keys,
            [
                "body",
                "channel",
                "channelName",
                "generation",
                "publicBody",
                "publicTitle",
                "silent",
                "status",
                "subtitle",
                "tap",
                "threadId",
                "title"
            ]
        );
        let s = json.to_string();
        assert!(!s.contains("/home/me"), "{s}");
        assert!(!s.contains(&f.daemon.sign_key().to_b64()), "{s}");
    }

    /// What a Host tells is shown in its words, without the agent's when the user wants that. A tap
    /// says which notice was seen. A push that only removes shows nothing, and is as fresh as any.
    #[test]
    fn a_notice_is_shown_in_its_words_and_goes_when_it_was_seen() {
        let f = Fixture::new();
        let id = uuid::Uuid::from_u128(9);
        let mut p = f.payload(PushStatus::NeedsYou, 1, NOW);
        let notice =
            serde_json::json!({"id": id, "kind": "needed", "at": NOW, "text": "Please look."});
        p.notice = serde_json::from_value(notice).unwrap();
        p.others = 2;
        let v = shown(f.open(&f.sealed(&p)));
        assert_eq!(v.title, "Fix the login needs you");
        assert_eq!(v.body, "Please look.\nweb");
        assert_eq!(v.extra.as_deref(), Some("2 more on Studio"));
        assert_eq!((v.notice, v.silent), (Some(id.to_string()), false));
        let tap = take_tap(&f.dir, &v.tap.unwrap(), Duration::from_secs(2)).unwrap();
        assert_eq!(tap.notice, Some(id.to_string()));

        f.edit(|s| s.hide_words = true);
        (p.seq, p.title, p.others, p.silent) = (2, None, 0, true);
        let v = shown(f.open(&f.sealed(&p)));
        assert_eq!((&*v.title, &*v.body), ("Claude Code needs you", "web"));
        assert_eq!((v.extra, v.silent), (None, true));

        (p.seq, p.status, p.notice, p.seen) = (3, PushStatus::Seen, None, vec![id]);
        let sealed = f.sealed(&p);
        let gone = Removal {
            thread_id: collapse_id(&f.daemon.sign_key()),
            notices: vec![id.to_string()],
        };
        assert_eq!(f.open(&sealed), Outcome::Seen(gone));
        assert_eq!(f.open(&sealed).reason(), Some(DropReason::Replayed));
    }

    #[test]
    fn opens_and_formats_finished() {
        let f = Fixture::new();
        let mut p = f.payload(PushStatus::Finished, 1, NOW);
        p.agent = PushAgent::Codex;
        p.title = None;
        p.needs_you = 3;
        let v = shown(f.open(&f.sealed(&p)));
        assert_eq!(
            (v.title.as_str(), v.body.as_str(), v.channel.as_str()),
            ("Codex finished its turn", "web", "finished")
        );
        assert_eq!(v.channel_name, "Finished turns");
        // The extra line is for needs-you only.
        assert_eq!(v.extra, None);
    }

    #[test]
    fn more_need_you_line_only_when_two_or_more() {
        let f = Fixture::new();
        let mut p = f.payload(PushStatus::NeedsYou, 1, NOW);
        p.needs_you = 1;
        assert_eq!(shown(f.open(&f.sealed(&p))).extra, None);
        p.needs_you = 2;
        p.seq = 2;
        assert_eq!(
            shown(f.open(&f.sealed(&p))).extra.as_deref(),
            Some("2 agents need you on Studio")
        );
        p.needs_you = 0;
        p.seq = 3;
        assert_eq!(shown(f.open(&f.sealed(&p))).extra, None);
    }

    #[test]
    fn project_basename_keeps_ellipsis() {
        assert_eq!(project_name("/home/me/src/web"), "web");
        assert_eq!(project_name("/home/me/src/web/"), "web");
        assert_eq!(project_name("C:\\src\\api"), "api");
        assert_eq!(project_name("…ng/path/web"), "web");
        assert_eq!(project_name("…verylongname"), "…verylongname");
        assert_eq!(project_name("…"), "…");
        assert_eq!(project_name("/"), "/");
        assert_eq!(project_name(""), "");
    }

    #[test]
    fn fill_shortens_values_to_the_limit() {
        assert_eq!(
            fill("{agent} needs you", &[("agent", "Codex")]),
            "Codex needs you"
        );
        let long = "x".repeat(200);
        let s = fill(
            "{project} · {title}",
            &[("project", "web"), ("title", &long)],
        );
        assert_eq!(s.chars().count(), MAX_TEXT);
        assert!(s.starts_with("web · xxx") && s.ends_with('…'), "{s}");
        let s = fill(
            "{project} · {title}",
            &[("project", &"p".repeat(100)), ("title", &"t".repeat(100))],
        );
        assert!(s.chars().count() <= MAX_TEXT, "{s}");
        assert!(s.contains(" · "), "{s}");
        // A template that is too long by itself is cut.
        let s = fill(&"a".repeat(100), &[]);
        assert_eq!(s.chars().count(), MAX_TEXT);
        // Multi-byte values are cut on characters.
        let s = fill("{t}", &[("t", &"é".repeat(100))]);
        assert_eq!(s.chars().count(), MAX_TEXT);
    }

    #[test]
    fn title_included_only_in_private_body() {
        let f = Fixture::new();
        let v = shown(f.open(&f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW))));
        assert!(v.body.contains("Fix the login"));
        assert_eq!(v.public_title, "Ottiri");
        assert_eq!(v.public_body, "Open the app to check for updates.");
        for s in [&v.public_title, &v.public_body] {
            assert!(!s.contains("Fix") && !s.contains("web") && !s.contains("Studio"));
            assert!(!s.contains("Claude"));
        }
    }

    #[test]
    fn wrong_ring_prologue_drops_crypto() {
        let f = Fixture::new();
        let other_ring = RingId::derive(&f.other.sign_key());
        let p = f.payload(PushStatus::NeedsYou, 1, NOW);
        let sealed = seal(&f.daemon, &other_ring, &f.seals[0], &p).unwrap();
        assert_eq!(f.open(&sealed).reason(), Some(DropReason::Crypto));
    }

    #[test]
    fn sender_not_in_head_drops_not_member() {
        let f = Fixture::new();
        let mut p = f.payload(PushStatus::NeedsYou, 1, NOW);
        p.host = f.other.sign_key();
        let sealed = f.seal_from(&f.other, &f.seals[0], &p);
        assert_eq!(f.open(&sealed).reason(), Some(DropReason::NotMember));
    }

    #[test]
    fn sender_noise_key_mismatch_drops() {
        let f = Fixture::new();
        // Another key seals a payload that names the member Daemon as its host.
        let p = f.payload(PushStatus::NeedsYou, 1, NOW);
        let sealed = f.seal_from(&f.other, &f.seals[0], &p);
        assert_eq!(f.open(&sealed).reason(), Some(DropReason::NotMember));
    }

    #[test]
    fn desktop_or_mobile_member_drops() {
        // The snapshot holds only `daemon` members (refresh writes it from the head); a
        // Desktop or Mobile key is not in it, so its pushes do not open as from a member.
        let f = Fixture::new();
        let desk = DeviceKeys::generate().unwrap();
        let mut p = f.payload(PushStatus::NeedsYou, 1, NOW);
        p.host = desk.sign_key();
        let sealed = f.seal_from(&desk, &f.seals[0], &p);
        assert_eq!(f.open(&sealed).reason(), Some(DropReason::NotMember));
        let daemons = crate::push::daemons_of_members(&[
            (
                desk.sign_key(),
                desk.noise_key(),
                ottiri_protocol::ring::Role::Desktop,
                "d",
            ),
            (
                f.other.sign_key(),
                f.other.noise_key(),
                ottiri_protocol::ring::Role::Mobile,
                "m",
            ),
            (
                f.daemon.sign_key(),
                f.daemon.noise_key(),
                ottiri_protocol::ring::Role::Daemon,
                "Studio",
            ),
        ]);
        assert_eq!(daemons.len(), 1);
        assert_eq!(daemons[0].sign_key, f.daemon.sign_key().to_b64());
    }

    #[test]
    fn replay_same_seq_drops_replayed() {
        let f = Fixture::new();
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 5, NOW));
        shown(f.open(&s));
        assert_eq!(f.open(&s).reason(), Some(DropReason::Replayed));
    }

    #[test]
    fn lower_seq_drops() {
        let f = Fixture::new();
        shown(f.open(&f.sealed(&f.payload(PushStatus::NeedsYou, 5, NOW))));
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 4, NOW));
        assert_eq!(f.open(&s).reason(), Some(DropReason::Replayed));
        shown(f.open(&f.sealed(&f.payload(PushStatus::NeedsYou, 6, NOW))));
    }

    #[test]
    fn seq_persists_across_reopen() {
        let f = Fixture::new();
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 9, NOW));
        shown(f.open(&s));
        // Another process (the extension) with its own PushDir and vault instance.
        let dir2 = PushDir::new(f.dir.path());
        let vault2 = SoftVault::new(f.dir.path().join("soft-seal.key"));
        let o = open_notification(&dir2, &vault2, &s, NOW, Duration::from_secs(2));
        assert_eq!(o.reason(), Some(DropReason::Replayed));
    }

    #[test]
    fn at_older_than_24h_drops_stale() {
        let f = Fixture::new();
        let day = 24 * 3600 * 1000;
        // Exactly 24 h passes.
        shown(f.open(&f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW - day))));
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 2, NOW - day - 1));
        assert_eq!(f.open(&s).reason(), Some(DropReason::Stale));
    }

    #[test]
    fn at_6min_ahead_drops_stale() {
        let f = Fixture::new();
        let min5 = 5 * 60 * 1000;
        shown(f.open(&f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW + min5))));
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 2, NOW + min5 + 60_000));
        assert_eq!(f.open(&s).reason(), Some(DropReason::Stale));
    }

    #[test]
    fn drop_does_not_raise_seq() {
        let f = Fixture::new();
        let stale = f.sealed(&f.payload(PushStatus::NeedsYou, 100, NOW - 25 * 3600 * 1000));
        assert_eq!(f.open(&stale).reason(), Some(DropReason::Stale));
        shown(f.open(&f.sealed(&f.payload(PushStatus::NeedsYou, 2, NOW))));
    }

    #[test]
    fn previous_seal_opens_until_retired() {
        let mut f = Fixture::new();
        let old = f.seals[0];
        f.add_seal();
        let s = f.seal_from(&f.daemon, &old, &f.payload(PushStatus::NeedsYou, 1, NOW));
        shown(f.open(&s));
        let s2 = f.sealed(&f.payload(PushStatus::NeedsYou, 2, NOW));
        shown(f.open(&s2));
    }

    #[test]
    fn retired_seal_no_longer_opens() {
        let mut f = Fixture::new();
        let old = f.seals[0];
        f.add_seal();
        f.edit(|s| s.seals.truncate(1));
        let s = f.seal_from(&f.daemon, &old, &f.payload(PushStatus::NeedsYou, 1, NOW));
        assert_eq!(f.open(&s).reason(), Some(DropReason::Crypto));
    }

    #[test]
    fn no_push_json_drops_not_enrolled() {
        let f = Fixture::new();
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW));
        let l = f.dir.lock(Duration::from_secs(1)).unwrap();
        f.dir.wipe(&l).unwrap();
        drop(l);
        assert_eq!(f.open(&s), Outcome::Drop(DropReason::NotEnrolled, None));
    }

    #[test]
    fn no_texts_drops_not_enrolled() {
        let f = Fixture::new();
        f.edit(|s| s.texts = None);
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW));
        assert_eq!(f.open(&s).reason(), Some(DropReason::NotEnrolled));
    }

    #[test]
    fn oversize_and_noncanonical_drop() {
        let f = Fixture::new();
        let big = "A".repeat(MAX_SEALED_PAYLOAD + 1);
        assert_eq!(f.open(&big).reason(), Some(DropReason::TooLarge));
        assert_eq!(f.open("not b64u!").reason(), Some(DropReason::Encoding));
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW));
        // A flipped bit in the body: the AEAD tag fails.
        let mut bytes = b64::decode(&s).unwrap();
        let n = bytes.len();
        bytes[n - 20] ^= 1;
        assert_eq!(
            f.open(&b64::encode(&bytes)).reason(),
            Some(DropReason::Crypto)
        );
        // A wrong version byte.
        bytes[0] = 2;
        assert_eq!(
            f.open(&b64::encode(&bytes)).reason(),
            Some(DropReason::Version)
        );
        // Non-canonical b64u (a trailing padding character).
        assert_eq!(
            f.open(&format!("{s}=")).reason(),
            Some(DropReason::Encoding)
        );
    }

    #[test]
    fn a_drop_carries_the_neutral_text() {
        let f = Fixture::new();
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW));
        shown(f.open(&s));
        let json: serde_json::Value = serde_json::from_str(&f.open(&s).to_json()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"drop": "replayed", "text": "Couldn't show the notification details."})
        );
    }

    // ---- Replay state loss ---------------------------------------------------------

    #[test]
    fn deleted_seen_fails_closed_and_drops_every_seal() {
        let mut f = Fixture::new();
        let old = f.seals[0];
        f.add_seal();
        let accepted = f.sealed(&f.payload(PushStatus::NeedsYou, 5, NOW));
        shown(f.open(&accepted));
        std::fs::remove_file(f.dir.path().join(SEEN_FILE)).unwrap();
        // The previously accepted ciphertext is not shown again...
        assert_eq!(f.open(&accepted).reason(), Some(DropReason::SeenLost));
        let snap = f.dir.load_push().unwrap().unwrap();
        assert!(snap.lost && snap.seals.is_empty(), "every seal is dropped");
        // ...nor anything else, fresh or through the previous seal: fail closed.
        let fresh = f.sealed(&f.payload(PushStatus::NeedsYou, 6, NOW));
        assert_eq!(f.open(&fresh).reason(), Some(DropReason::NotEnrolled));
        let via_old = f.seal_from(&f.daemon, &old, &f.payload(PushStatus::NeedsYou, 7, NOW));
        assert_eq!(f.open(&via_old).reason(), Some(DropReason::NotEnrolled));
    }

    #[test]
    fn corrupt_seen_fails_closed() {
        let f = Fixture::new();
        let accepted = f.sealed(&f.payload(PushStatus::NeedsYou, 5, NOW));
        shown(f.open(&accepted));
        std::fs::write(f.dir.path().join(SEEN_FILE), "{broken").unwrap();
        assert_eq!(f.open(&accepted).reason(), Some(DropReason::SeenLost));
        // Even a valid seen.json written back later (a restore) does not revive the seals.
        let l = f.dir.lock(Duration::from_secs(1)).unwrap();
        reset_seen(&f.dir, &l, &f.generation, false).unwrap();
        drop(l);
        assert_eq!(f.open(&accepted).reason(), Some(DropReason::NotEnrolled));
    }

    #[test]
    fn seen_of_another_generation_is_lost() {
        let f = Fixture::new();
        let l = f.dir.lock(Duration::from_secs(1)).unwrap();
        reset_seen(&f.dir, &l, "gen-older", false).unwrap();
        drop(l);
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW));
        assert_eq!(f.open(&s).reason(), Some(DropReason::SeenLost));
    }

    // ---- Commits under the lock --------------------------------------------------------

    #[test]
    fn removal_while_opening_drops_not_member() {
        let f = Fixture::new();
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW));
        let o = open_with(
            &f.dir,
            f.vault.as_ref(),
            &s,
            NOW,
            Duration::from_secs(2),
            &|| {
                // The Host leaves the head after the payload opened.
                f.edit(|s| s.daemons.clear());
            },
        );
        assert_eq!(o.reason(), Some(DropReason::NotMember));
        // Nothing was committed: the watermark did not move.
        let SeenRead::Ok(seen) = f.dir.load_seen() else {
            panic!()
        };
        assert!(seen.highest.is_empty());
    }

    #[test]
    fn forget_while_opening_drops_not_enrolled() {
        let f = Fixture::new();
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW));
        let o = open_with(
            &f.dir,
            f.vault.as_ref(),
            &s,
            NOW,
            Duration::from_secs(2),
            &|| {
                let l = f.dir.lock(Duration::from_secs(1)).unwrap();
                f.dir.wipe(&l).unwrap();
            },
        );
        assert_eq!(o, Outcome::Drop(DropReason::NotEnrolled, None));
        assert!(!f.dir.path().join(SEEN_FILE).exists());
        assert!(!f.dir.path().join(TAPS_FILE).exists());
        assert!(f.dir.path().join(LOCK_FILE).exists());
    }

    #[test]
    fn stalled_lock_is_bounded() {
        let f = Fixture::new();
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW));
        let held = f.dir.lock(Duration::from_secs(1)).unwrap();
        let t = std::time::Instant::now();
        let o = open_notification(
            &f.dir,
            f.vault.as_ref(),
            &s,
            NOW,
            Duration::from_millis(200),
        );
        assert_eq!(o.reason(), Some(DropReason::Busy));
        assert!(t.elapsed() < Duration::from_secs(2));
        drop(held);
        // Not committed: it opens once the lock is free.
        shown(f.open(&s));
    }

    #[test]
    fn poster_generation_check_sees_forget() {
        let f = Fixture::new();
        let v = shown(f.open(&f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW))));
        assert!(is_current(&f.dir, &v.generation));
        let l = f.dir.lock(Duration::from_secs(1)).unwrap();
        f.dir.wipe(&l).unwrap();
        drop(l);
        assert!(!is_current(&f.dir, &v.generation));
    }

    /// A Forget that starts while a post is between its check and the
    /// system call waits for it (and then clears it); one that completed first leaves nothing
    /// to post.
    #[test]
    fn forget_cannot_land_between_the_check_and_the_post() {
        let f = Fixture::new();
        let v = shown(f.open(&f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW))));
        let (checked_tx, checked) = std::sync::mpsc::channel();
        let (go_tx, go) = std::sync::mpsc::channel::<()>();
        let posted = Arc::new(std::sync::Mutex::new(Vec::<&str>::new()));
        let events = posted.clone();
        let dir = PushDir::new(f.dir.path());
        let generation = v.generation.clone();
        let poster = std::thread::spawn(move || {
            post_if_current(&dir, &generation, Duration::from_secs(5), || {
                checked_tx.send(()).unwrap();
                go.recv().unwrap();
                events.lock().unwrap().push("posted");
            })
        });
        checked.recv().unwrap();
        // Forget runs now, from another thread: its wipe takes the push lock.
        let dir2 = PushDir::new(f.dir.path());
        let events = posted.clone();
        let forget = std::thread::spawn(move || {
            let l = dir2.lock(Duration::from_secs(5)).unwrap();
            dir2.wipe(&l).unwrap();
            events.lock().unwrap().push("forgotten");
        });
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            posted.lock().unwrap().is_empty(),
            "Forget waits for the post"
        );
        go_tx.send(()).unwrap();
        assert!(poster.join().unwrap());
        forget.join().unwrap();
        assert_eq!(*posted.lock().unwrap(), ["posted", "forgotten"]);
        // After Forget: nothing is posted.
        let mut n = 0;
        assert!(!post_if_current(
            &f.dir,
            &v.generation,
            Duration::from_secs(1),
            || n += 1
        ));
        assert_eq!(n, 0);
    }

    // ---- The members file (a pending snapshot update fails closed) ----------------------

    #[test]
    fn a_sender_missing_from_the_members_file_is_refused() {
        let f = Fixture::new();
        // The head no longer lists the Host; push.json's update is still pending.
        assert!(f.dir.publish_members(&[]));
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW));
        assert_eq!(f.open(&s).reason(), Some(DropReason::NotMember));
        // No members file at all (its write failed): nobody is trusted.
        std::fs::remove_file(f.dir.path().join(crate::push::files::MEMBERS_FILE)).unwrap();
        assert_eq!(f.open(&s).reason(), Some(DropReason::NotMember));
        // Published again: trusted.
        let snap = f.dir.load_push().unwrap().unwrap();
        assert!(f.dir.publish_members(&snap.daemons));
        shown(f.open(&s));
    }

    #[test]
    fn a_failed_members_write_trusts_nobody() {
        let f = Fixture::new();
        // A non-empty directory where the file goes: the rename fails, and so does removal.
        let m = f.dir.path().join(crate::push::files::MEMBERS_FILE);
        std::fs::remove_file(&m).unwrap();
        std::fs::create_dir_all(m.join("x")).unwrap();
        assert!(!f.dir.publish_members(&[]));
        assert_eq!(f.dir.load_members(), None);
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW));
        assert_eq!(f.open(&s).reason(), Some(DropReason::NotMember));
        // No temporary file is left behind.
        let left: Vec<_> = std::fs::read_dir(f.dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(left.is_empty());
        std::fs::remove_dir_all(&m).unwrap();
    }

    /// This test binary runs [`child_opener`] as a second process; the
    /// child opens a push, signals, and waits; the parent completes a Forget (lock, wipe)
    /// meanwhile; the child's commit then sees it.
    #[test]
    fn forget_in_another_process_while_opening() {
        let f = Fixture::new();
        let s = f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW));
        let sync = f._tmp.path().join("sync");
        std::fs::create_dir_all(&sync).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "push::open::tests::child_opener",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("OTTIRI_CHILD_PUSH_DIR", f.dir.path())
            .env("OTTIRI_CHILD_SYNC", &sync)
            .env("OTTIRI_CHILD_SEALED", &s)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !sync.join("opened").exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the child never opened"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let l = f.dir.lock(Duration::from_secs(1)).unwrap();
        f.dir.wipe(&l).unwrap();
        drop(l);
        std::fs::write(sync.join("go"), "").unwrap();
        assert!(child.wait().unwrap().success());
        let out = std::fs::read_to_string(sync.join("outcome")).unwrap();
        assert_eq!(out, r#"{"drop":"not_enrolled"}"#);
    }

    /// The child of [`forget_in_another_process_while_opening`]; does nothing on its own.
    #[test]
    #[ignore]
    fn child_opener() {
        let (Ok(dir), Ok(sync), Ok(sealed)) = (
            std::env::var("OTTIRI_CHILD_PUSH_DIR"),
            std::env::var("OTTIRI_CHILD_SYNC"),
            std::env::var("OTTIRI_CHILD_SEALED"),
        ) else {
            return;
        };
        let sync = std::path::PathBuf::from(sync);
        let pd = PushDir::new(&dir);
        let vault = SoftVault::new(std::path::Path::new(&dir).join("soft-seal.key"));
        let o = open_with(&pd, &vault, &sealed, NOW, Duration::from_secs(5), &|| {
            std::fs::write(sync.join("opened"), "").unwrap();
            while !sync.join("go").exists() {
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        std::fs::write(sync.join("outcome"), o.to_json()).unwrap();
    }

    // ---- Taps ----------------------------------------------------------------------

    /// A sealed asks-access push opened against an older snapshot of the app (no
    /// asks-access texts in it): shown with the English defaults on its own channel, and its
    /// tap says asks-access (it opens Agent access).
    #[test]
    fn an_asks_access_push_opens_against_an_old_snapshot() {
        let f = Fixture::new();
        let path = f.dir.path().join(PUSH_FILE);
        let mut old: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let texts = old["texts"].as_object_mut().unwrap();
        assert!(texts.remove("asksAccess").is_some());
        assert!(texts.remove("channelAsksAccess").is_some());
        std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let v = shown(f.open(&f.sealed(&f.payload(PushStatus::AsksAccess, 1, NOW))));
        assert_eq!(v.status, "asks-access");
        assert_eq!(v.channel, "asks-access");
        assert_eq!(v.channel_name, "Access requests");
        assert_eq!(v.title, "Claude Code asks for access");
        assert_eq!(v.extra, None);
        let e = take_tap(&f.dir, &v.tap.unwrap(), Duration::from_secs(1)).unwrap();
        assert_eq!(e.status, "asks-access");
        // A needs-you tap keeps its own status; a table from before has none (the Chat View).
        let v = shown(f.open(&f.sealed(&f.payload(PushStatus::NeedsYou, 2, NOW))));
        let e = take_tap(&f.dir, &v.tap.unwrap(), Duration::from_secs(1)).unwrap();
        assert_eq!(e.status, "needs-you");
        let old_tap: TapEntry =
            serde_json::from_value(serde_json::json!({"host": "h", "terminal": "t", "atMs": 1}))
                .unwrap();
        assert_eq!(old_tap.status, "");
    }

    #[test]
    fn tap_handle_resolves_once_and_only_in_its_generation() {
        let f = Fixture::new();
        let v = shown(f.open(&f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW))));
        let h = v.tap.unwrap();
        let e = take_tap(&f.dir, &h, Duration::from_secs(1)).unwrap();
        assert_eq!(e.host, f.daemon.sign_key().to_b64());
        assert_eq!(e.terminal, uuid::Uuid::from_u128(7).to_string());
        assert_eq!(take_tap(&f.dir, &h, Duration::from_secs(1)), None, "once");
        // A forged handle.
        assert_eq!(take_tap(&f.dir, "00ff", Duration::from_secs(1)), None);
        // Another generation (a new enrollment): the old handles are void.
        let v = shown(f.open(&f.sealed(&f.payload(PushStatus::NeedsYou, 2, NOW))));
        f.edit(|s| s.generation = "gen-2".into());
        assert_eq!(
            take_tap(&f.dir, &v.tap.unwrap(), Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn tap_table_is_bounded() {
        let f = Fixture::new();
        let mut first = None;
        for seq in 1..=(MAX_TAPS as u64 + 3) {
            let mut p = f.payload(PushStatus::NeedsYou, seq, NOW);
            p.at = NOW - 1000 + seq;
            let v = shown(f.open_at(&f.sealed(&p), NOW + seq));
            first.get_or_insert(v.tap.unwrap());
        }
        assert_eq!(f.dir.load_taps().taps.len(), MAX_TAPS);
        assert_eq!(
            take_tap(&f.dir, &first.unwrap(), Duration::from_secs(1)),
            None
        );
        let _ = PUSH_FILE;
    }
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
#[path = "open_properties.rs"]
mod properties;
