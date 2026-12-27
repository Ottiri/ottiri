//! Opened conversations (the Chat View): each [`crate::ChatHandle`] is a watch on one agent
//! Terminal of one Host, fed by the Daemon's session stream (capability `session.stream`)
//! over that Host's [`Channel`].
//!
//! **Subscriptions.** Watches on the same Terminal share one subscription (reference
//! counted): the first one subscribes, a later one subscribes again for a fresh page (every
//! watch gets the `Reset`), the last close unsubscribes. A close while the subscribe is in
//! flight unsubscribes once its answer is in, so the Daemon never keeps a subscription
//! nobody watches.
//!
//! **Fences.** Everything a request or a push brings is applied only if it belongs to the
//! subscription's current request (`seq`), to the current Host session (the channel's
//! token), to the current Ring generation and, for older pages, to the current reset
//! generation (`gen`). Events go to the app through one dispatcher thread; a closed or
//! revoked watch gets nothing more, also nothing already queued for it.
//!
//! **Memory only.** The conversation passes through; nothing is kept here but cursors, and
//! the left-in-input notice of each Terminal.
//!
//! **Left in input** (ADR-0012). An agent's message the Daemon left in a Terminal's input box
//! (`term.submit-state` with `from` and `leftInInput`, sent to every Mobile that sees the
//! Terminal, subscribed or not) is kept per Terminal and Host session while no Chat View
//! watches it, and every watch that opens gets it ([`ChatEvent::AgentSend`]). It ends with an
//! attributed message of that sender in the conversation, another state of that reply, the
//! Terminal starting to work (a list), the Terminal leaving the list, the end of that session,
//! or [`Chats::dismiss_left_in_input`]; each watch then gets the same event with
//! `left_in_input: false`.
//!
//! Lock order: this module's lock first, then the Core's state, then a channel's.

use crate::channel::{Channel, NotSent, Reply, RequestError, Unanswered};
use crate::ring::{lk, Core};
use crate::types::*;
use crate::ChatListener;
use ottiri_protocol::msg::{ChatEntry, ClientMsg, SessionPage};
use ottiri_protocol::ring::SignKey;
use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex, Weak};
use uuid::Uuid;

/// What a Host offers a watch right now (read under the Core's lock).
pub(crate) struct Target {
    /// The Host's session, while it is Ready.
    pub(crate) channel: Option<Channel>,
    /// The Host's Chat View feature (`session.stream`, [`crate::caps::HostFeatures`]).
    pub(crate) supported: bool,
    /// The Host's Terminals are from the current session.
    pub(crate) listed: bool,
    /// The Terminal is in the Host's newest list.
    pub(crate) has_terminal: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Remote {
    /// No subscription at the Daemon.
    Idle,
    /// `session.subscribe` request `seq` is in flight on session `token`.
    Subscribing { token: u64, seq: u64 },
    /// Subscribed on session `token`.
    Live { token: u64 },
}

struct Sub {
    /// Unique per subscription made here (never reused): content is fenced by it.
    instance: u64,
    /// The session whose conversation content is current for this subscription: set when
    /// a subscribe succeeds there, cleared when that session ends or the Terminal is gone.
    /// A re-subscribe on the same session (another watch opening) keeps it, so content
    /// already on its way is not lost while the fresh page is fetched.
    content: Option<u64>,
    /// The open watches; empty only while a close waits for the subscribe's answer.
    watchers: Vec<u64>,
    remote: Remote,
    state: ChatState,
    /// The subscription's reset generation.
    gen: u64,
    /// The cursor of the next older page; `None` at the start of the conversation.
    before: Option<u64>,
    /// A `session.page` in flight (its `seq`).
    older: Option<u64>,
}

struct Watch {
    host: SignKey,
    terminal: Uuid,
    listener: Arc<dyn ChatListener>,
}

/// A message left in a Terminal's input box, on Host session `token`.
#[derive(Clone)]
struct Left {
    token: u64,
    reply: Uuid,
    from: ChatSenderView,
    /// The Terminal was working when it was noted: only a new start of work ends it.
    working: bool,
}

struct St {
    next_watch: u64,
    next_instance: u64,
    next_seq: u64,
    watches: HashMap<u64, Watch>,
    subs: HashMap<(SignKey, Uuid), Sub>,
    left: HashMap<(SignKey, Uuid), Left>,
}

struct Inner {
    core: Weak<Core>,
    st: Mutex<St>,
    /// To the dispatcher: (watch, event).
    tx: Mutex<mpsc::Sender<Queued>>,
}

pub(crate) struct Chats {
    inner: Arc<Inner>,
}

impl Chats {
    /// The watches of `core`, with their dispatcher thread.
    pub(crate) fn new(core: Weak<Core>) -> Chats {
        let (tx, rx) = mpsc::channel::<Queued>();
        let inner = Arc::new(Inner {
            core,
            st: Mutex::new(St {
                next_watch: 1,
                next_instance: 1,
                next_seq: 1,
                watches: HashMap::new(),
                subs: HashMap::new(),
                left: HashMap::new(),
            }),
            tx: Mutex::new(tx),
        });
        let w = Arc::downgrade(&inner);
        let _ = std::thread::Builder::new()
            .name("ottiri-ffi-chat".into())
            .spawn(move || dispatch(w, rx));
        Chats { inner }
    }

    fn core(&self) -> Option<Arc<Core>> {
        self.inner.core.upgrade()
    }

    /// Opens a watch on `terminal` of `host`; returns its id. Never blocks.
    pub(crate) fn open(
        &self,
        host: SignKey,
        terminal: Uuid,
        listener: Arc<dyn ChatListener>,
    ) -> u64 {
        let Some(core) = self.core() else {
            return 0;
        };
        let mut st = lk(&self.inner.st);
        let id = st.next_watch;
        st.next_watch += 1;
        st.watches.insert(
            id,
            Watch {
                host,
                terminal,
                listener,
            },
        );
        let key = (host, terminal);
        let instance = st.next_instance;
        let sub = st.subs.entry(key).or_insert_with(|| Sub {
            instance,
            content: None,
            watchers: vec![],
            remote: Remote::Idle,
            state: ChatState::Connecting,
            gen: 0,
            before: None,
            older: None,
        });
        let fresh = sub.instance == instance;
        sub.watchers.push(id);
        let state = sub.state.clone();
        let remote = sub.remote;
        if fresh {
            st.next_instance += 1;
        }
        self.emit(id, core.generation(), ChatEvent::State { state });
        // A message left in the input box while no Chat View watched (this session's only).
        let session = target_host(&core, &host).map(|c| c.token());
        if let Some(l) = st.left.get(&key).filter(|l| Some(l.token) == session) {
            let e = left_event(l, true);
            self.emit(id, core.generation(), e);
        }
        match remote {
            // The answer in flight resets every watch, this one too.
            Remote::Subscribing { .. } => {}
            // A fresh page for everyone (the new watch has nothing yet).
            Remote::Live { .. } | Remote::Idle => self.start(&core, &mut st, key),
        }
        id
    }

    /// Closes watch `id`: nothing more reaches its listener. Idempotent.
    pub(crate) fn close(&self, id: u64) {
        let core = self.core();
        let mut st = lk(&self.inner.st);
        let Some(w) = st.watches.remove(&id) else {
            return;
        };
        self.release(core.as_ref(), &mut st, (w.host, w.terminal), id);
    }

    /// Drops watch `id` from its subscription; the last one ends it.
    fn release(&self, core: Option<&Arc<Core>>, st: &mut St, key: (SignKey, Uuid), id: u64) {
        let Some(sub) = st.subs.get_mut(&key) else {
            return;
        };
        sub.watchers.retain(|w| *w != id);
        if !sub.watchers.is_empty() {
            return;
        }
        match sub.remote {
            // Unsubscribed when the answer comes.
            Remote::Subscribing { .. } => {}
            Remote::Live { token } => {
                if let Some(c) = core {
                    unsubscribe(c, key, token);
                }
                st.subs.remove(&key);
            }
            Remote::Idle => {
                st.subs.remove(&key);
            }
        }
    }

    /// Asks for the page before everything shown. Ignored while one is in flight, at the
    /// start of the conversation, or without a live subscription.
    pub(crate) fn load_older(&self, id: u64) {
        let Some(core) = self.core() else {
            return;
        };
        let mut st = lk(&self.inner.st);
        let Some(key) = st.watches.get(&id).map(|w| (w.host, w.terminal)) else {
            return;
        };
        let seq = st.next_seq;
        let Some(sub) = st.subs.get_mut(&key) else {
            return;
        };
        let (Remote::Live { token }, Some(before), None) = (sub.remote, sub.before, sub.older)
        else {
            return;
        };
        let Some(ch) = target(&core, &key.0, &key.1).channel else {
            return;
        };
        if ch.token() != token {
            return;
        }
        let gen = sub.gen;
        let weak = Arc::downgrade(&self.inner);
        let ring_gen = ch.generation();
        let sent = ch.request_then(
            &ClientMsg::SessionPage {
                terminal: key.1,
                gen,
                before,
                // Steps fold into few lines, and each page is a message through the Relay.
                limit: Some(ottiri_protocol::msg::CHAT_PAGE_MAX),
            },
            core.cfg.chat_timeout,
            move |r| {
                if let Some(inner) = weak.upgrade() {
                    Chats { inner }.on_older(key, token, ring_gen, seq, gen, before, r);
                }
            },
        );
        if sent.is_ok() {
            sub.older = Some(seq);
            st.next_seq += 1;
        }
    }

    /// Subscribes `key` on the Host's current session, or says why not.
    fn start(&self, core: &Arc<Core>, st: &mut St, key: (SignKey, Uuid)) {
        let t = target(core, &key.0, &key.1);
        let g = t
            .channel
            .as_ref()
            .map_or(core.generation(), |c| c.generation());
        let seq = st.next_seq;
        let Some(sub) = st.subs.get_mut(&key) else {
            return;
        };
        sub.older = None;
        if t.listed && !t.has_terminal {
            sub.remote = Remote::Idle;
            sub.content = None;
            self.set_state(sub, g, ChatState::Gone);
            return;
        }
        let Some(ch) = t.channel else {
            sub.remote = Remote::Idle;
            self.set_state(sub, g, ChatState::Connecting);
            return;
        };
        if !t.supported {
            sub.remote = Remote::Idle;
            self.set_state(sub, g, ChatState::Unsupported);
            return;
        }
        let token = ch.token();
        let ring_gen = ch.generation();
        let weak = Arc::downgrade(&self.inner);
        let sent = ch.request_then(
            &ClientMsg::SessionSubscribe {
                terminal: key.1,
                limit: None,
            },
            core.cfg.chat_timeout,
            move |r| {
                if let Some(inner) = weak.upgrade() {
                    Chats { inner }.on_subscribed(key, token, ring_gen, seq, r);
                }
            },
        );
        match sent {
            Ok(_) => {
                st.next_seq += 1;
                if let Some(sub) = st.subs.get_mut(&key) {
                    sub.remote = Remote::Subscribing { token, seq };
                }
            }
            Err(NotSent::Encode(reason)) => {
                sub.remote = Remote::Idle;
                self.set_state(sub, g, ChatState::Unavailable { reason });
            }
            Err(NotSent::Busy) => {
                sub.remote = Remote::Idle;
                self.set_state(
                    sub,
                    g,
                    ChatState::Unavailable {
                        reason: "busy".into(),
                    },
                );
            }
            // The session just ended; the next one subscribes.
            Err(_) => {
                sub.remote = Remote::Idle;
                self.set_state(sub, g, ChatState::Connecting);
            }
        }
    }

    /// Whether a completion or a push of session `token` (Ring generation `ring_gen`) still
    /// counts.
    fn current(&self, core: &Core, ring_gen: u64) -> bool {
        core.generation() == ring_gen
    }

    fn on_subscribed(
        &self,
        key: (SignKey, Uuid),
        token: u64,
        ring_gen: u64,
        seq: u64,
        r: Result<Reply, RequestError>,
    ) {
        let Some(core) = self.core() else { return };
        let mut st = lk(&self.inner.st);
        let Some(sub) = st.subs.get_mut(&key) else {
            return;
        };
        if sub.remote != (Remote::Subscribing { token, seq }) || !self.current(&core, ring_gen) {
            return;
        }
        if sub.watchers.is_empty() {
            // Closed while subscribing: unsubscribe unless the Daemon surely has nothing.
            if maybe_held(&r) || sub.content == Some(token) {
                unsubscribe(&core, key, token);
            }
            st.subs.remove(&key);
            return;
        }
        // A re-subscribe that did not succeed: the subscription of this session may still
        // be held at the Daemon (from before, or from this very request); end it for sure.
        // Content already on its way from this session stays current.
        if !matches!(r, Ok(Ok(_))) && (maybe_held(&r) || sub.content == Some(token)) {
            unsubscribe(&core, key, token);
        }
        match r {
            Ok(Ok(v)) => match serde_json::from_value::<SessionPage>(v) {
                Ok(page) => {
                    sub.remote = Remote::Live { token };
                    sub.content = Some(token);
                    sub.gen = page.gen;
                    sub.before = page.before;
                    sub.older = None;
                    let e = ChatEvent::Reset {
                        session: page.session,
                        entries: views(&page.items),
                        has_older: page.before.is_some(),
                    };
                    for w in &sub.watchers {
                        self.emit_content(*w, ring_gen, sub.instance, token, e.clone());
                    }
                    self.set_state(sub, ring_gen, ChatState::Live);
                }
                Err(e) => {
                    sub.remote = Remote::Idle;
                    self.set_state(
                        sub,
                        ring_gen,
                        ChatState::Unavailable {
                            reason: format!("bad page: {e}"),
                        },
                    );
                }
            },
            Ok(Err(reason)) => {
                sub.remote = Remote::Idle;
                self.set_state(sub, ring_gen, ChatState::Unavailable { reason });
            }
            Err(
                e @ (RequestError::NotSent(NotSent::TimedOut)
                | RequestError::Unanswered(Unanswered::TimedOut)),
            ) => {
                // Written but unanswered: the unsubscribe sent above (right behind it on
                // the same session, which the Daemon handles in order) ends it either way.
                let _ = e;
                sub.remote = Remote::Idle;
                self.set_state(
                    sub,
                    ring_gen,
                    ChatState::Unavailable {
                        reason: "timed out".into(),
                    },
                );
            }
            Err(RequestError::NotSent(NotSent::Encode(reason))) => {
                sub.remote = Remote::Idle;
                self.set_state(sub, ring_gen, ChatState::Unavailable { reason });
            }
            // The session ended; the next one subscribes again.
            Err(_) => {
                sub.remote = Remote::Idle;
                self.set_state(sub, ring_gen, ChatState::Connecting);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_older(
        &self,
        key: (SignKey, Uuid),
        token: u64,
        ring_gen: u64,
        seq: u64,
        gen: u64,
        asked: u64,
        r: Result<Reply, RequestError>,
    ) {
        let Some(core) = self.core() else { return };
        let mut st = lk(&self.inner.st);
        let Some(sub) = st.subs.get_mut(&key) else {
            return;
        };
        if sub.remote != (Remote::Live { token })
            || sub.older != Some(seq)
            || !self.current(&core, ring_gen)
        {
            return;
        }
        sub.older = None;
        // A reset since: its page replaced everything, this one is of the old generation.
        if sub.gen != gen {
            return;
        }
        let page = match r {
            Ok(Ok(v)) => serde_json::from_value::<SessionPage>(v).ok(),
            _ => None,
        };
        let e = match page {
            // A page that moved the cursor back (or reached the start).
            Some(p) if p.gen == gen && p.before.is_none_or(|b| b < asked) => {
                sub.before = p.before;
                ChatEvent::Older {
                    entries: views(&p.items),
                    has_older: p.before.is_some(),
                }
            }
            // Refused (`session changed`: a reset follows), failed, timed out, or no
            // progress: the app stops asking on its own and offers to try again.
            _ => ChatEvent::OlderFailed,
        };
        for w in &sub.watchers {
            self.emit_content(*w, ring_gen, sub.instance, token, e.clone());
        }
    }

    /// A `session.append` from session `token` of `host`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn append(
        &self,
        host: SignKey,
        ch: &Channel,
        terminal: Uuid,
        gen: u64,
        reset: bool,
        session: Option<String>,
        items: &[ChatEntry],
        before: Option<u64>,
    ) {
        let Some(core) = self.core() else { return };
        let mut st = lk(&self.inner.st);
        let Some(sub) = st.subs.get_mut(&(host, terminal)) else {
            return;
        };
        if sub.remote != (Remote::Live { token: ch.token() })
            || !self.current(&core, ch.generation())
        {
            return;
        }
        core.hook(crate::ring::Phase::ChatQueue);
        if !reset
            && st
                .left
                .get(&(host, terminal))
                .is_some_and(|l| l.ends_on_append(&views(items)))
        {
            self.end_left(&core, &mut st, (host, terminal));
        }
        let Some(sub) = st.subs.get_mut(&(host, terminal)) else {
            return;
        };
        let e = if reset {
            sub.gen = gen;
            sub.before = before;
            sub.older = None;
            ChatEvent::Reset {
                session,
                entries: views(items),
                has_older: before.is_some(),
            }
        } else if gen == sub.gen && !items.is_empty() {
            ChatEvent::Append {
                entries: views(items),
            }
        } else {
            return;
        };
        for w in &sub.watchers {
            self.emit_content(*w, ch.generation(), sub.instance, ch.token(), e.clone());
        }
        drop(st);
        core.hook(crate::ring::Phase::ChatQueued);
    }

    /// A `term.submit-state` with `from` (a message another agent sent) from
    /// session `ch` of `host`: to every watch of that Terminal subscribed on that session.
    /// Kept while no Chat View watches when it was left in the input box (module docs).
    pub(crate) fn agent_send(
        &self,
        host: SignKey,
        ch: &Channel,
        terminal: Uuid,
        reply: Uuid,
        from: ChatSenderView,
        left_in_input: bool,
    ) {
        let Some(core) = self.core() else { return };
        if !self.current(&core, ch.generation()) {
            return;
        }
        let mut st = lk(&self.inner.st);
        let key = (host, terminal);
        if left_in_input {
            let working = core.st().hosts.get(&host).is_some_and(|h| {
                h.current_terminal(&terminal.to_string())
                    .is_some_and(|t| t.agent_status == Some(AgentState::Working))
            });
            let l = Left {
                token: ch.token(),
                reply,
                from,
                working,
            };
            let e = left_event(&l, true);
            st.left.insert(key, l);
            self.tell(&core, &st, key, e);
        } else if st.left.get(&key).is_some_and(|l| l.reply == reply) {
            // Another state of that reply.
            self.end_left(&core, &mut st, key);
        } else {
            let e = ChatEvent::AgentSend {
                reply: reply.to_string(),
                from,
                left_in_input: false,
            };
            self.tell(&core, &st, key, e);
        }
    }

    /// The person dismissed the left-in-input notice of `terminal` of `host`.
    pub(crate) fn dismiss_left_in_input(&self, host: SignKey, terminal: Uuid) {
        let Some(core) = self.core() else { return };
        let mut st = lk(&self.inner.st);
        self.end_left(&core, &mut st, (host, terminal));
    }

    /// [`Chats::dismiss_left_in_input`] for the Terminal of watch `id`.
    pub(crate) fn dismiss_watch_left(&self, id: u64) {
        let key = lk(&self.inner.st)
            .watches
            .get(&id)
            .map(|w| (w.host, w.terminal));
        if let Some((host, terminal)) = key {
            self.dismiss_left_in_input(host, terminal);
        }
    }

    /// The left-in-input notice of `key` ends: every watch is told.
    fn end_left(&self, core: &Core, st: &mut St, key: (SignKey, Uuid)) {
        if let Some(l) = st.left.remove(&key) {
            self.tell(core, st, key, left_event(&l, false));
        }
    }

    /// Event `e` (a left-in-input change) to every watch of `key`.
    fn tell(&self, core: &Core, st: &St, key: (SignKey, Uuid), e: ChatEvent) {
        if let Some(sub) = st.subs.get(&key) {
            for w in &sub.watchers {
                self.emit(*w, core.generation(), e.clone());
            }
        }
    }

    /// `host`'s session is Ready: every watch of it subscribes (or learns it cannot).
    pub(crate) fn session_ready(&self, host: SignKey) {
        let Some(core) = self.core() else { return };
        let mut st = lk(&self.inner.st);
        let token = target_host(&core, &host).map(|c| c.token());
        let keys: Vec<(SignKey, Uuid)> = st.subs.keys().filter(|k| k.0 == host).copied().collect();
        for key in keys {
            let Some(sub) = st.subs.get(&key) else {
                continue;
            };
            let on_this = match sub.remote {
                Remote::Subscribing { token: t, .. } | Remote::Live { token: t } => {
                    Some(t) == token
                }
                Remote::Idle => false,
            };
            if sub.watchers.is_empty() {
                if !on_this {
                    st.subs.remove(&key);
                }
                continue;
            }
            if !on_this {
                self.start(&core, &mut st, key);
            }
        }
    }

    /// `host`'s session `token` ended: its watches wait for the next one, keeping what they
    /// show.
    pub(crate) fn session_ended(&self, host: SignKey, token: u64) {
        // The state now (a disconnect bumped the generation before the session ended).
        let ring_gen = self.core().map_or(0, |c| c.generation());
        let mut st = lk(&self.inner.st);
        // A notice is of its session.
        if let Some(core) = self.core() {
            let ended: Vec<(SignKey, Uuid)> = st
                .left
                .iter()
                .filter(|(k, l)| k.0 == host && l.token == token)
                .map(|(k, _)| *k)
                .collect();
            for k in ended {
                self.end_left(&core, &mut st, k);
            }
        }
        let keys: Vec<(SignKey, Uuid)> = st.subs.keys().filter(|k| k.0 == host).copied().collect();
        for key in keys {
            let Some(sub) = st.subs.get_mut(&key) else {
                continue;
            };
            let on_this = match sub.remote {
                Remote::Subscribing { token: t, .. } | Remote::Live { token: t } => t == token,
                Remote::Idle => true,
            };
            if !on_this {
                continue;
            }
            sub.remote = Remote::Idle;
            sub.older = None;
            if sub.content == Some(token) {
                sub.content = None;
            }
            if sub.watchers.is_empty() {
                st.subs.remove(&key);
                continue;
            }
            if sub.state != ChatState::Gone {
                self.set_state(sub, ring_gen, ChatState::Connecting);
            }
        }
    }

    /// `host`'s session listed its Terminals: a watched Terminal no longer there is gone (the
    /// Daemon dropped its subscription); one that is back subscribes again.
    pub(crate) fn listed(&self, host: SignKey) {
        let Some(core) = self.core() else { return };
        let mut st = lk(&self.inner.st);
        // A left-in-input notice ends when its Terminal starts working or leaves the list.
        let noted: Vec<(SignKey, Uuid)> = st.left.keys().filter(|k| k.0 == host).copied().collect();
        for k in noted {
            let now = core.st().hosts.get(&host).and_then(|h| {
                h.current_terminals().map(|l| {
                    l.iter()
                        .find(|t| t.id == k.1.to_string() && t.exit_code.is_none())
                        .map(|t| t.agent_status == Some(AgentState::Working))
                })
            });
            let ends = st.left.get_mut(&k).is_some_and(|l| l.ends_on_list(now));
            if ends {
                self.end_left(&core, &mut st, k);
            }
        }
        let keys: Vec<(SignKey, Uuid)> = st.subs.keys().filter(|k| k.0 == host).copied().collect();
        for key in keys {
            let t = target(&core, &key.0, &key.1);
            if !t.listed {
                continue;
            }
            let Some(sub) = st.subs.get_mut(&key) else {
                continue;
            };
            if sub.watchers.is_empty() {
                continue;
            }
            if !t.has_terminal && sub.state != ChatState::Gone {
                sub.remote = Remote::Idle;
                sub.older = None;
                sub.content = None;
                self.set_state(sub, core.generation(), ChatState::Gone);
            } else if t.has_terminal && sub.state == ChatState::Gone {
                self.start(&core, &mut st, key);
            }
        }
    }

    /// Revokes every watch of `host` (it refused this phone): nothing more reaches them,
    /// also nothing already queued.
    pub(crate) fn revoke_host(&self, host: SignKey) {
        self.revoke(|w| w.host == host);
    }

    /// Revokes every watch (forget, dispose, another attachment of the app).
    pub(crate) fn revoke_all(&self) {
        self.revoke(|_| true);
    }

    pub(crate) fn revoke_for_lease(&self, lease: u64) {
        // The predicate runs under the watch lock; a successor cannot insert a watch
        // between this lease check and removal. Retain Core before taking that lock.
        let core = self.core();
        self.revoke(|_| core.as_ref().is_some_and(|core| core.lease_is(lease)));
    }

    fn revoke(&self, pred: impl Fn(&Watch) -> bool) {
        let core = self.core();
        let mut st = lk(&self.inner.st);
        let ids: Vec<u64> = st
            .watches
            .iter()
            .filter(|(_, w)| pred(w))
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            if let Some(w) = st.watches.remove(&id) {
                self.release(core.as_ref(), &mut st, (w.host, w.terminal), id);
            }
        }
    }

    /// Sets the state, made under Ring generation `gen`, and tells every watch.
    fn set_state(&self, sub: &mut Sub, gen: u64, state: ChatState) {
        if sub.state == state {
            return;
        }
        sub.state = state.clone();
        for w in &sub.watchers {
            self.emit(
                *w,
                gen,
                ChatEvent::State {
                    state: state.clone(),
                },
            );
        }
    }

    /// Queues state event `e`, made under Ring generation `gen`, for watch `w` (never
    /// blocks, never calls out). It is delivered only while the watch is open and the Ring
    /// generation is still `gen`.
    fn emit(&self, w: u64, gen: u64, e: ChatEvent) {
        self.queue(Queued {
            watch: w,
            gen,
            content: None,
            event: e,
        });
    }

    /// Queues conversation content `e` from session `token` (Ring generation `gen`) of
    /// subscription `instance` for watch `w`: delivered only while, in addition, that
    /// subscription still exists and that session's content is still current for it.
    fn emit_content(&self, w: u64, gen: u64, instance: u64, token: u64, e: ChatEvent) {
        self.queue(Queued {
            watch: w,
            gen,
            content: Some((instance, token)),
            event: e,
        });
    }

    fn queue(&self, q: Queued) {
        let _ = lk(&self.inner.tx).send(q);
    }

    /// The listener for `q`, if it may still have it: the watch is open (a watch id is never
    /// reused, so it is the watch's epoch too), the Ring generation is the one `q` was made
    /// under, and content is still current for its subscription.
    fn deliverable(&self, q: &Queued) -> Option<Arc<dyn ChatListener>> {
        let core = self.core()?;
        let st = lk(&self.inner.st);
        let w = st.watches.get(&q.watch)?;
        if core.generation() != q.gen {
            return None;
        }
        if let Some((instance, token)) = q.content {
            let sub = st.subs.get(&(w.host, w.terminal))?;
            if sub.instance != instance || sub.content != Some(token) {
                return None;
            }
        }
        Some(w.listener.clone())
    }
}

/// Whether the Daemon may hold a subscription after this answer to a subscribe.
fn maybe_held(r: &Result<Reply, RequestError>) -> bool {
    matches!(
        r,
        Ok(Ok(_)) | Err(RequestError::Unanswered(Unanswered::TimedOut))
    )
}

/// Ends `key`'s subscription on session `token`, if that is still the Host's session.
/// Cleanup is always admitted (the channel's reserve); if even that is full the channel ends
/// the session, which ends the subscription at the Daemon too.
fn unsubscribe(core: &Core, key: (SignKey, Uuid), token: u64) {
    if let Some(ch) = target(core, &key.0, &key.1).channel {
        if ch.token() == token {
            let _ = ch.send_control(&ClientMsg::SessionUnsubscribe { terminal: key.1 });
        }
    }
}

impl Left {
    /// A list of the Host: `now` is `None` when it is not the current session's, `Some(None)`
    /// when the Terminal is gone or ended, else whether it works. True: the notice ends (the
    /// Terminal is gone, or started working since it was noted).
    fn ends_on_list(&mut self, now: Option<Option<bool>>) -> bool {
        match now {
            None => false,
            Some(None) => true,
            Some(Some(working)) => {
                let started = working && !self.working;
                self.working = working;
                started
            }
        }
    }

    /// Appended conversation: true when it has a message attributed to the same sender.
    fn ends_on_append(&self, entries: &[ChatEntryView]) -> bool {
        entries
            .iter()
            .any(|e| matches!(&e.item, ChatItemView::User { from: Some(f), .. } if *f == self.from))
    }
}

fn left_event(l: &Left, left_in_input: bool) -> ChatEvent {
    ChatEvent::AgentSend {
        reply: l.reply.to_string(),
        from: l.from.clone(),
        left_in_input,
    }
}

fn views(items: &[ChatEntry]) -> Vec<ChatEntryView> {
    items.iter().map(ChatEntryView::from).collect()
}

fn target(core: &Core, host: &SignKey, terminal: &Uuid) -> Target {
    let st = core.st();
    match st.hosts.get(host) {
        Some(h) => h.chat_target(&terminal.to_string()),
        None => Target {
            channel: None,
            supported: false,
            listed: false,
            has_terminal: false,
        },
    }
}

fn target_host(core: &Core, host: &SignKey) -> Option<Channel> {
    core.st().hosts.get(host).and_then(|h| h.channel())
}

/// One event on its way to the app, with the identity it was made under.
struct Queued {
    watch: u64,
    /// The Ring generation it was made under (of the session it came from).
    gen: u64,
    /// Conversation content: the subscription and the session it came from.
    content: Option<(u64, u64)>,
    event: ChatEvent,
}

/// The dispatcher: calls each listener in order, never under a lock. Every event is checked
/// again right before its call ([`Chats::deliverable`]): one whose watch was closed or
/// revoked, whose Ring generation ended (disconnect, forget, dispose) or whose session is
/// no longer the subscription's is dropped, however long it waited. A listener that fails
/// (a stale JS runtime) is revoked.
fn dispatch(inner: Weak<Inner>, rx: mpsc::Receiver<Queued>) {
    while let Ok(q) = rx.recv() {
        let Some(i) = inner.upgrade() else { return };
        let chats = Chats { inner: i };
        let listener = chats.deliverable(&q);
        drop(chats);
        let Some(l) = listener else { continue };
        if l.on_chat(q.event).is_err() {
            if let Some(i) = inner.upgrade() {
                Chats { inner: i }.close(q.watch);
            }
        }
    }
}

#[cfg(test)]
mod left_tests {
    use super::*;

    fn sender(name: &str) -> ChatSenderView {
        ChatSenderView::User {
            host_name: name.into(),
        }
    }

    fn left(working: bool) -> Left {
        Left {
            token: 1,
            reply: Uuid::from_u128(5),
            from: sender("box"),
            working,
        }
    }

    fn user(from: Option<ChatSenderView>) -> ChatEntryView {
        ChatEntryView {
            id: "e".into(),
            at_ms: None,
            item: ChatItemView::User {
                text: "x".into(),
                truncated: false,
                from,
                uncertain: false,
            },
        }
    }

    /// The left-in-input notice ends when its Terminal starts working (not while it keeps
    /// working), when it leaves the list or ends; a list of another session says nothing.
    #[test]
    fn left_in_input_ends_on_a_start_of_work_or_the_end() {
        let mut l = left(false);
        assert!(!l.ends_on_list(None));
        assert!(!l.ends_on_list(Some(Some(false))));
        assert!(l.ends_on_list(Some(Some(true))), "started working");
        let mut l = left(true);
        assert!(!l.ends_on_list(Some(Some(true))), "still the same work");
        assert!(!l.ends_on_list(Some(Some(false))));
        assert!(l.ends_on_list(Some(Some(true))), "a new start");
        assert!(left(false).ends_on_list(Some(None)), "gone or ended");
    }

    /// It ends with a message attributed to the same sender; not with another sender's, a
    /// person's or an unattributed one.
    #[test]
    fn left_in_input_ends_on_a_message_of_its_sender() {
        let l = left(false);
        assert!(l.ends_on_append(&[user(None), user(Some(sender("box")))]));
        assert!(!l.ends_on_append(&[user(None), user(Some(sender("other")))]));
        assert!(!l.ends_on_append(&[]));
        let e = left_event(&l, false);
        assert_eq!(
            e,
            ChatEvent::AgentSend {
                reply: Uuid::from_u128(5).to_string(),
                from: sender("box"),
                left_in_input: false
            }
        );
    }
}
