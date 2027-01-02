//! What the Hosts tell the user about their sessions (ottiri-protocol `NOTICES.md`): the texts of
//! the app, and what the user saw on this phone.
//!
//! Something seen here counts at once ([`Kept::over`]) and is kept (`reads.json`) until a list of its
//! Host shows it: it is sent with `notice.seen` to the Host once per session that takes the request,
//! so nothing is lost without a connection or while many requests wait. A mark goes when its notice or
//! its Terminal is no longer listed.

use crate::ring::Core;
use crate::types::{NoticeView, TerminalView};
use ottiri_protocol::msg::{ClientMsg, TerminalInfo};
use ottiri_protocol::notice::NoticeKind;
use ottiri_protocol::notice_text;
use ottiri_protocol::ring::SignKey;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(15);
/// When a request that was not taken, or got no answer, goes again: later each time, up to the longest.
const AGAIN: Duration = Duration::from_millis(500);
const AGAIN_AT_MOST: Duration = Duration::from_secs(30);

/// A notice that the user saw here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    pub id: Uuid,
    /// What the agent needed is dealt with.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
    /// The session with the Host that took it last.
    #[serde(skip)]
    sent: Option<u64>,
}

/// The marks that no list shows yet, by Host and Terminal.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Kept(pub BTreeMap<(SignKey, String), Vec<Mark>>);

impl Kept {
    /// `false`: it was known.
    fn add(&mut self, host: SignKey, terminal: &str, id: Uuid, done: bool) -> bool {
        let marks = self.0.entry((host, terminal.to_owned())).or_default();
        match marks.iter_mut().find(|m| m.id == id) {
            Some(m) if m.done || !done => return false,
            Some(m) => (m.done, m.sent) = (true, None),
            None => marks.push(Mark {
                id,
                done,
                sent: None,
            }),
        }
        true
    }

    /// A list of `host`: what it shows, or no longer has, is not kept. `true`: something went.
    pub(crate) fn listed(&mut self, host: SignKey, list: &[TerminalView]) -> bool {
        let before = self.len();
        self.0.retain(|(h, terminal), marks| {
            if *h != host {
                return true;
            }
            let notices = list.iter().find(|t| t.id == *terminal).map(|t| &t.notices);
            marks.retain(|m| {
                let id = m.id.to_string();
                let listed = notices.and_then(|all| all.iter().find(|n| n.id == id));
                listed.is_some_and(|n| !n.seen || m.done)
            });
            !marks.is_empty()
        });
        self.len() != before
    }

    pub(crate) fn only(&mut self, hosts: impl Fn(&SignKey) -> bool) -> bool {
        let before = self.len();
        self.0.retain(|(host, _), _| hosts(host));
        self.len() != before
    }

    fn len(&self) -> usize {
        self.0.values().map(Vec::len).sum()
    }

    /// `t` of `host` with what was seen here.
    pub(crate) fn over(&self, host: SignKey, t: &mut TerminalView) {
        let Some(marks) = self.0.get(&(host, t.id.clone())) else {
            return;
        };
        for m in marks {
            let id = m.id.to_string();
            let done = |n: &NoticeView| n.id == id && m.done && n.kind == NEEDED;
            t.notices.retain(|n| !done(n));
            for n in t.notices.iter_mut().filter(|n| n.id == id) {
                n.seen = true;
            }
        }
    }

    /// What session `epoch` of `host` still has to send.
    fn due(&mut self, host: SignKey, epoch: u64) -> Vec<ClientMsg> {
        let of = self.0.iter_mut().filter(|((h, _), _)| *h == host);
        of.filter_map(|((_, t), marks)| Some((t.parse::<Uuid>().ok()?, marks)))
            .flat_map(|(terminal, marks)| {
                let due = marks.iter_mut().filter(|m| m.sent != Some(epoch));
                due.map(move |m| {
                    m.sent = Some(epoch);
                    ClientMsg::NoticeSeen {
                        terminal,
                        notice: m.id,
                        done: m.done,
                    }
                })
            })
            .collect()
    }

    /// Session `epoch` of `host` did not take `notice`, or did not answer.
    fn not_sent(&mut self, host: SignKey, epoch: u64, notice: Uuid) {
        let of = self.0.iter_mut().filter(|((h, _), _)| *h == host);
        for mark in of.flat_map(|(_, marks)| marks) {
            if mark.id == notice && mark.sent == Some(epoch) {
                mark.sent = None;
            }
        }
    }

    fn waits(&self, host: SignKey, epoch: u64) -> bool {
        let mut of = self.0.iter().filter(|((h, _), _)| *h == host);
        of.any(|(_, marks)| marks.iter().any(|m| m.sent != Some(epoch)))
    }
}

/// The user saw `notice`; `done`: what the agent needed is dealt with.
pub(crate) fn seen(core: &Arc<Core>, host: &str, terminal: &str, notice: &str, done: bool) {
    let (Ok(host), Ok(id)) = (SignKey::parse(host), notice.parse()) else {
        return;
    };
    {
        let mut st = core.st();
        let known = st.chain.as_ref().and_then(|c| c.head().member(&host));
        if known.is_none() || terminal.is_empty() || !st.notices.add(host, terminal, id, done) {
            return;
        }
    }
    core.save_reads();
    core.changed();
    send(core, host);
}

/// Sends what is kept for `host`, if it listed its Terminals in the session it has now.
pub(crate) fn send(core: &Arc<Core>, host: SignKey) {
    let (channel, epoch, due) = {
        let mut st = core.st();
        let st = &mut *st;
        let Some(h) = st.hosts.get(&host) else { return };
        let Some(channel) = h.channel() else { return };
        if h.current_terminals().is_none() || !h.features().notices {
            return;
        }
        let epoch = h.epoch();
        (channel, epoch, st.notices.due(host, epoch))
    };
    for msg in due {
        let ClientMsg::NoticeSeen { notice, .. } = msg else {
            continue;
        };
        let weak = Arc::downgrade(core);
        let sent = channel.request_then(&msg, TIMEOUT, move |answer| {
            // The next list shows what the Host did with it.
            if let (Err(_), Some(core)) = (answer, weak.upgrade()) {
                again(&core, host, epoch, notice);
            }
        });
        if sent.is_err() {
            again(core, host, epoch, notice);
        }
    }
}

/// `notice` goes to `host` again, soon, while session `epoch` lasts. The next one sends it anyway.
fn again(core: &Arc<Core>, host: SignKey, epoch: u64, notice: Uuid) {
    {
        let mut st = core.st();
        st.notices.not_sent(host, epoch, notice);
        if !st.notices_again.insert(host) {
            return;
        }
    }
    let weak = Arc::downgrade(core);
    let run = move || {
        let mut wait = AGAIN;
        loop {
            std::thread::sleep(wait);
            wait = (wait * 2).min(AGAIN_AT_MOST);
            let Some(core) = weak.upgrade() else { return };
            send(&core, host);
            let mut st = core.st();
            let st = &mut *st;
            let now = st.hosts.get(&host).filter(|h| h.channel().is_some());
            if !now.is_some_and(|h| st.notices.waits(host, h.epoch())) {
                st.notices_again.remove(&host);
                return;
            }
        }
    };
    let thread = std::thread::Builder::new().name("notices".into());
    if thread.spawn(run).is_err() {
        core.st().notices_again.remove(&host);
    }
}

/// [`NoticeKind::Needed`] in a [`NoticeView`].
const NEEDED: &str = "needed";

fn kind(kind: NoticeKind) -> &'static str {
    match kind {
        NoticeKind::Question => "question",
        NoticeKind::Access => "access",
        NoticeKind::Needed => NEEDED,
        NoticeKind::Finished => "finished",
        NoticeKind::Stopped => "stopped",
        NoticeKind::NoNews => "no-news",
        NoticeKind::StillGoing => "still-going",
    }
}

/// The notices of `t`, a session that the user calls `name`.
pub(crate) fn views(t: &TerminalInfo, name: &str) -> Vec<NoticeView> {
    let view = |n: &ottiri_protocol::notice::Notice| {
        let words = notice_text::words(n, (name, t.spec.direct_agent()), true, clock);
        NoticeView {
            id: n.id.to_string(),
            kind: kind(n.kind).into(),
            at_ms: n.at,
            seen: n.seen,
            title: beside_its_name(words.title, name),
            below: words.below,
            text: notice_text::line(n, true, clock),
            gap: n.kind == NoticeKind::Finished && n.why.is_some(),
        }
    };
    t.notices.iter().map(view).collect()
}

/// The app shows a notice where the name of its session already stands: "Import: work finished" is
/// "Work finished" there.
fn beside_its_name(title: String, name: &str) -> String {
    let rest = title
        .strip_prefix(name)
        .and_then(|it| it.strip_prefix(": "));
    let Some(rest) = rest else { return title };
    let mut rest = rest.chars();
    let first = rest.next().into_iter().flat_map(char::to_uppercase);
    first.chain(rest).collect()
}

/// `at` (Unix ms) as the phone's clock showed it: "14:30".
pub(crate) fn clock(at: u64) -> String {
    let s = (at / 1000) as i64;
    #[cfg(unix)]
    let (h, m) = {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let s = s as libc::time_t;
        // SAFETY: both point to values of this frame; an error leaves the zeros.
        unsafe { libc::localtime_r(&s, &mut tm) };
        (tm.tm_hour, tm.tm_min)
    };
    #[cfg(not(unix))]
    let (h, m) = (s / 3600 % 24, s / 60 % 60);
    format!("{h:02}:{m:02}")
}

/// What an agent is called where its session has no name.
pub(crate) fn agent_name(agent: Option<&str>) -> &str {
    match agent {
        Some("claude") => "Claude Code",
        Some("codex") => "Codex",
        Some("pi") => "Pi",
        Some(other) => other,
        None => "Terminal",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(notices: &[(u128, &str, bool)]) -> Vec<TerminalView> {
        let notices: Vec<_> = notices
            .iter()
            .map(|(id, kind, seen)| {
                let id = Uuid::from_u128(*id);
                serde_json::json!({"id": id, "kind": kind, "at": 1, "seen": seen})
            })
            .collect();
        let info = serde_json::json!({
            "terminal": Uuid::nil(), "spec": {"agent": "claude", "cwd": "/p"}, "createdAtMs": 1, "meta": {},
            "notices": notices,
        });
        vec![TerminalView::from(
            &serde_json::from_value::<TerminalInfo>(info).unwrap(),
        )]
    }

    /// What was seen here counts at once, goes to the Host once per session until a list shows it,
    /// and is then forgotten.
    #[test]
    fn a_mark_is_sent_until_the_host_lists_it() {
        let host = ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key();
        let terminal = Uuid::nil().to_string();
        let (end, needed) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut kept = Kept::default();
        assert!(kept.add(host, &terminal, end, false));
        assert!(!kept.add(host, &terminal, end, false));
        assert!(kept.add(host, &terminal, needed, true));
        let now = list(&[
            (1, "finished", false),
            (2, "needed", false),
            (3, "finished", false),
        ]);
        let mut shown = now[0].clone();
        kept.over(host, &mut shown);
        let shown: Vec<_> = shown.notices.iter().map(|n| (&*n.id, n.seen)).collect();
        let (one, three) = (end.to_string(), Uuid::from_u128(3).to_string());
        assert_eq!(shown, [(&*one, true), (&*three, false)]);

        assert!(!kept.listed(host, &now), "the Host does not know yet");
        assert_eq!(kept.due(host, 1).len(), 2);
        assert!(kept.due(host, 1).is_empty(), "once per session");
        kept.not_sent(host, 1, needed);
        assert!(kept.waits(host, 1));
        assert_eq!(kept.due(host, 1).len(), 1, "it was not taken");
        assert_eq!(kept.due(host, 2).len(), 2, "again in the next one");
        // Seen is not done.
        assert!(kept.listed(host, &list(&[(1, "finished", true), (2, "needed", true)])));
        assert_eq!(kept.len(), 1);
        assert!(kept.listed(host, &list(&[])));
        assert_eq!(kept, Kept::default());
    }
}
