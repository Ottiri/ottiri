//! The letters that are on other Hosts ([`super::letters`]): this Host writes one down before it leaves,
//! and then asks the Host that got it what became of it, in one call for all letters there. A Host is
//! asked every [`super::Config::receipts_every`], and at once when it is back and for letters that were
//! only just learned of. An older Host is asked with `wait` instead.

use super::attribution::Print;
use super::letters::{asked, known_as, Letters, Sessions};
use super::registry::{now_ms, Daemon};
use super::rights_caller::Caller;
use super::role::{self, Role};
use super::terminal::Terminal;
use ottiri_core::letters::{Follow, To};
use ottiri_protocol::agent_control::{
    AgentError, AgentOp, ErrorCode, SendState, TerminalArg, TerminalRef, WaitOutcome, Waited,
};
use ottiri_protocol::msg::{AgentStatus, ClientMsg};
use ottiri_protocol::notice::{
    NoticeSession, NoticeWhy, Receipt, ReceiptState, Receipts, RECEIPTS_ASKED_MAX,
    RECEIPTS_MAX_BYTES,
};
use ottiri_protocol::ring::SignKey;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, Weak};
use std::time::{Duration, Instant};
use uuid::Uuid;

const ANSWERS_IN: Duration = Duration::from_secs(30);
/// How often it is looked whether a Host is back, while letters are there.
const LOOKS: Duration = Duration::from_secs(1);
/// A session that was opened with a message has begun to read it by then.
const BEGINS: u64 = 15_000;

impl Letters {
    /// `from` sends `letter` to another Host, to `session` there if it is known. In the file when this returns. `note` as in
    /// [`ottiri_core::letters::Book::sends`].
    pub fn leaves(
        &self,
        d: &Daemon,
        from: Uuid,
        letter: Uuid,
        (host, session): (&SignKey, Option<Uuid>),
        print: Print,
        note: bool,
    ) {
        let to = To::Host(host.to_b64());
        self.with(|st, now| {
            st.book.sends(from, letter, to, Some(print), note, now);
            if let Some(session) = session {
                st.book.is_for(letter, session);
            }
        });
        self.save(d);
    }

    /// What that Host said to it. `to`: the session there, when it was there before.
    pub fn left(
        &self,
        from: Uuid,
        letter: Uuid,
        to: Option<String>,
        answer: &Result<Value, AgentError>,
    ) {
        let text = |answer: &Value, field: &str| Some(answer.get(field)?.as_str()?.to_string());
        let id = |answer: &Value, field: &str| text(answer, field)?.parse::<Uuid>().ok();
        self.with(|st, now| match answer {
            Ok(it) if id(it, "letter") == Some(letter) => {
                // The one that was opened with it.
                if let Some(session) = id(it, "terminal") {
                    st.book.is_for(letter, session);
                }
                st.book.landed(letter, false);
                let state = it.get("state").cloned();
                let state = state.and_then(|it| serde_json::from_value(it).ok());
                if let Some(reply) = id(it, "reply").filter(|_| state == Some(SendState::Queued)) {
                    st.book.waits_there(letter, reply);
                }
            }
            Ok(it) => {
                let state = it.get("state").cloned();
                let state = state.and_then(|it| serde_json::from_value(it).ok());
                match to.or_else(|| text(it, "terminal")) {
                    Some(to) if state != Some(SendState::Returned) => {
                        let reply = id(it, "reply");
                        let follow = Follow {
                            from,
                            to,
                            reply,
                            at: now,
                        };
                        st.book.follows(letter, follow);
                    }
                    _ => st.book.landed(letter, true),
                }
            }
            Err(e) => {
                let unsure = [ErrorCode::Indeterminate, ErrorCode::ReplyLost];
                st.book.landed(letter, !unsure.contains(&e.code));
            }
        });
    }
}

/// The answer to another Host that asks for `letters`.
pub(super) fn receipts(d: &Daemon, mut letters: Vec<Uuid>) -> Receipts {
    let mut had = HashSet::new();
    letters.retain(|it| had.insert(*it));
    letters.truncate(RECEIPTS_ASKED_MAX);
    // The phones of the other Host cannot know which sessions of this one they are not shown.
    let told = |t: &Arc<Terminal>| {
        let mut it = asked(d, t);
        it.name = it.name.filter(|_| role::sees(Role::Mobile, &t.spec()));
        it
    };
    let sessions = {
        let reg = d.reg.lock().unwrap_or_else(PoisonError::into_inner);
        Sessions {
            all: reg.terminals.values().map(|t| (t.id, told(t))).collect(),
            hosts: HashMap::new(),
        }
    };
    super::letters::listens(d);
    let mut receipts = d.letters.lock().book.answers_for(&letters, now_ms());
    let mut room = RECEIPTS_MAX_BYTES;
    let mut fits = 0;
    for it in &mut receipts {
        it.session = it.session.as_ref().map(|who| known_as(&sessions, who));
        let size = serde_json::to_vec(it).map_or(0, |it| it.len() + 1);
        if fits > 0 && size > room {
            break;
        }
        room = room.saturating_sub(size);
        fits += 1;
    }
    receipts.truncate(fits);
    Receipts { receipts }
}

/// What is known of asking one Host.
#[derive(Default)]
struct Asked {
    at: Option<Instant>,
    letters: HashSet<Uuid>,
    online: bool,
    busy: Arc<AtomicBool>,
}

/// What one Host is to be asked now.
#[derive(Default)]
struct Ask {
    letters: Vec<Uuid>,
    /// One of them was never asked for.
    new: bool,
    follow: Vec<(Uuid, Follow)>,
}

pub(crate) fn run(weak: Weak<Daemon>, letters: Arc<Letters>) {
    let mut hosts: HashMap<String, Asked> = HashMap::new();
    loop {
        {
            let mut st = letters.lock();
            while !st.stopped && !st.book.reaches_out() {
                hosts.clear();
                st = letters.cv.wait(st).unwrap_or_else(PoisonError::into_inner);
            }
            if st.stopped {
                return;
            }
        }
        let Some(d) = weak.upgrade() else { return };
        look(&d, &mut hosts);
        drop(d);
        std::thread::sleep(LOOKS);
    }
}

fn look(d: &Arc<Daemon>, hosts: &mut HashMap<String, Asked>) {
    let asks = {
        let st = d.letters.lock();
        let mut asks: BTreeMap<String, Ask> = BTreeMap::new();
        for (host, mut letters) in st.book.questions(now_ms()) {
            letters.truncate(RECEIPTS_ASKED_MAX);
            let before = hosts.get(&host).map(|it| &it.letters);
            let new = |id: &Uuid| st.book.is_new(id) && before.is_none_or(|it| !it.contains(id));
            let ask = asks.entry(host).or_default();
            (ask.new, ask.letters) = (letters.iter().any(new), letters);
        }
        for (letter, host, follow) in st.book.followed() {
            asks.entry(host).or_default().follow.push((letter, follow));
        }
        asks
    };
    hosts.retain(|host, it| asks.contains_key(host) || it.busy.load(Ordering::SeqCst));
    if asks.is_empty() {
        return;
    }
    let all = d.peers.hosts();
    for (host, ask) in asks {
        let there = all.iter().find(|it| it.key.to_b64() == host);
        let Some(there) = there else {
            let known = {
                let reg = d.reg.lock().unwrap_or_else(PoisonError::into_inner);
                reg.peer.member(&host)
            };
            if !known {
                d.letters.with(|st, now| st.book.misses(&host, now));
            }
            continue;
        };
        let it = hosts.entry(host).or_default();
        let back = there.online && !it.online;
        it.online = there.online;
        let due = it.at.is_none_or(|at| at.elapsed() >= d.cfg.receipts_every);
        if !there.online || !(due || back || ask.new) || it.busy.swap(true, Ordering::SeqCst) {
            continue;
        }
        it.at = Some(Instant::now());
        it.letters = ask.letters.iter().copied().collect();
        let (d, key, busy) = (d.clone(), there.key, it.busy.clone());
        let work = move || {
            self::ask(&d, &key, ask);
            busy.store(false, Ordering::SeqCst);
        };
        let name = "receipts".to_owned();
        if std::thread::Builder::new().name(name).spawn(work).is_err() {
            it.busy.store(false, Ordering::SeqCst);
        }
    }
}

fn ask(d: &Arc<Daemon>, host: &SignKey, ask: Ask) {
    let (key, no) = (host.to_b64(), AtomicBool::new(false));
    let me = d.ring.sign_key_if_any().unwrap_or_default();
    let learns = |mut receipts: Vec<Receipt>| {
        for name in receipts.iter_mut().filter_map(|it| it.session.as_mut()) {
            name.name = name.name.as_deref().map(super::peer_ops::clean_name);
        }
        d.letters
            .with(|st, now| st.book.learns(&key, &me, receipts, now));
    };
    if !ask.letters.is_empty() {
        let msg = ClientMsg::PeerOp {
            caller: None,
            write: None,
            op: AgentOp::Receipts {
                letters: ask.letters.clone(),
            },
        };
        match d.peers.call(host, msg, ANSWERS_IN, &no) {
            Ok(answer) => {
                if let Ok(Receipts { receipts }) = serde_json::from_value(answer) {
                    learns(receipts);
                }
            }
            Err(e)
                if e.code == ErrorCode::BadRequest && e.message.starts_with("invalid peer.op") =>
            {
                d.letters
                    .with(|st, now| st.book.refuses(&key, &ask.letters, now));
            }
            Err(_) => {}
        }
    }
    for (letter, follow) in ask.follow {
        if let Some(receipt) = waits(d, host, letter, &follow, &no) {
            learns(vec![receipt]);
        }
    }
}

/// What `wait` says of a letter on an older Host. `None`: nothing now.
fn waits(
    d: &Arc<Daemon>,
    host: &SignKey,
    letter: Uuid,
    follow: &Follow,
    no: &AtomicBool,
) -> Option<Receipt> {
    let mut receipt = Receipt::new(letter, ReceiptState::Lost);
    // What that session passed on is not known, so this is the best that its end can say.
    receipt.why = Some(NoticeWhy::Unchecked);
    receipt.session = Some(NoticeSession {
        terminal: follow.to.parse().ok().map(|terminal| TerminalRef {
            host: Some(host.to_b64()),
            terminal,
        }),
        name: None,
    });
    let from = {
        let reg = d.reg.lock().unwrap_or_else(PoisonError::into_inner);
        reg.terminals.get(&follow.from).cloned()
    };
    let Some(t) = from else {
        return Some(receipt);
    };
    let wait = AgentOp::Wait {
        target: TerminalArg::new(follow.to.clone()),
        reply: follow.reply,
        after: None,
        run: None,
        timeout_s: Some(0),
    };
    let run = t.run;
    let waited = super::peer_forward::forward(d, &Caller::Terminal { t, run }, host, wait, no);
    let waited = match waited {
        Ok(it) => serde_json::from_value::<Waited>(it).ok()?,
        Err(e) => {
            let later = [
                ErrorCode::HostOffline,
                ErrorCode::LimitReached,
                ErrorCode::RateLimited,
                ErrorCode::ShuttingDown,
                ErrorCode::Failed,
            ];
            return (!later.contains(&e.code)).then_some(receipt);
        }
    };
    match waited.outcome {
        WaitOutcome::Returned => receipt.state = ReceiptState::Returned,
        WaitOutcome::NeedsYou => {
            (receipt.state, receipt.needs_you) = (ReceiptState::Reading, true);
        }
        WaitOutcome::Timeout => {
            let works = waited.agent_status == Some(AgentStatus::Working);
            (receipt.state, receipt.silent_ms) = match works {
                true => (ReceiptState::Reading, Some(0)),
                // No sign of life.
                false => (ReceiptState::Waiting, Some(u64::MAX)),
            };
        }
        WaitOutcome::Finished if follow.reply.is_none() && follow.at + BEGINS > now_ms() => {
            return None;
        }
        _ => {}
    }
    if receipt.state != ReceiptState::Lost {
        receipt.why = None;
    }
    Some(receipt)
}
