//! One connection: handshake, then a read loop that applies each message its [`Role`] allows.
//! Every handler is non-blocking (PTY writes go through input threads, calls get their own
//! thread). Losing a connection detaches it everywhere and ends nothing.

use super::agent;
use super::calls::spawn_call;
use super::inbox::Letter;
use super::outbox::{writer_loop, Outbox, PaceCfg};
use super::prompt_cell::InputCarry;
use super::registry::SaveError;
use super::registry::{frame, now_ms, Daemon, Registry};
use super::relaunch;
use super::replies;
use super::role::{self, Role};
use super::terminal::{self, SessionHold, Terminal};
use super::transport::Stream;
use super::{ConnId, TestPoint};
use ottiri_protocol::agent_control::InboxAct;
use ottiri_protocol::frame::{read_frame, Frame, MAX_FRAME_LEN};
use ottiri_protocol::msg::{
    decode_inbound, encode_res, submit_reply, ClientMsg, DecodeError, Hello, Inbound, OpenReply,
    OpenSpec, ReplyState, ReplyStatusEntry, ServerMsg, SubmitAccepted, SESSION_CLOSING,
    SESSION_OPEN, STOP_NOT_NOW, SUBMIT_STATUS_MAX, SUBMIT_STATUS_TOO_MANY, SUBMIT_UNSUPPORTED,
};
use ottiri_protocol::negotiate::negotiate;
use ottiri_protocol::ring::Member;
use ottiri_protocol::{
    cap::{AGENT_UPDATES, HOST_PLATFORM, HOST_UPDATE},
    CAPABILITIES, OPEN_INDETERMINATE,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::BufReader;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// How long a `term.stop` waits for an agent that takes it from its inbox.
const STOP_WAIT: Duration = Duration::from_secs(7);

pub(crate) fn reply(ob: &Outbox, id: Option<u64>, r: Result<Value, String>) {
    if let Some(id) = id {
        ob.push_control(Arc::from(encode_res(id, r)));
    }
}

/// Whether `hello` offers capability `c`: not hidden by a test, and Chat View replies
/// (with files) only where this Host takes them.
pub(super) fn offered(cfg: &super::Config, c: &str) -> bool {
    let off = match c {
        "term.submit" => !cfg.submit,
        // Its key is typed the way a reply is.
        ottiri_protocol::cap::TERM_STOP => !cfg.submit,
        "term.submit-files" => !cfg.submit || !cfg.submit_files,
        // A Mobile rename is a custom-name update: never without the base capability.
        "term.custom-title.mobile" => !offered(cfg, ottiri_protocol::cap::TERM_CUSTOM_TITLE),
        // A Mobile's rights change is a rights change: never without the base capability.
        ottiri_protocol::cap::TERM_RIGHTS_MOBILE => {
            !offered(cfg, ottiri_protocol::cap::AGENT_CONTROL)
        }
        _ => false,
    };
    !off && !cfg.hide_capabilities.iter().any(|h| h == c)
}

pub(crate) fn push_error(ob: &Outbox, code: &str, message: String) {
    if let Some(f) = frame(&ServerMsg::Error {
        code: code.into(),
        message,
    }) {
        ob.push_control(f);
    }
}

/// Assigned by the accepting server, never decoded from a Host request. The user socket
/// is also the SSH bridge and is deliberately not evidence of GUI confirmation authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ingress {
    /// The local socket from a process of this machine that is not the SSH bridge (this
    /// machine's own Desktop, or an agent's command).
    Local,
    /// The local socket from `ottirid connect` (a remote Desktop over SSH), or from a process
    /// that cannot be identified ([`super::peer`]).
    Bridged,
    Relay,
    InProcess,
}

struct Conn {
    d: Arc<Daemon>,
    id: ConnId,
    /// Set by the transport; no message changes it.
    role: Role,
    /// The Ring member a Relay session came from, as the head listed it; `None` for the
    /// local socket and SSH.
    peer: Option<Member>,
    ingress: Ingress,
    ob: Arc<Outbox>,
    /// Terminals this connection attached to or sized; all are released on disconnect.
    touched: HashSet<Uuid>,
    inflight: Arc<AtomicUsize>,
    /// Per Terminal: whether this connection's last input ended inside an escape sequence.
    carry: HashMap<Uuid, InputCarry>,
    /// The process at the other end of a local connection, direct or bridged (for an
    /// in-process one, the pid its transport reported): who [`super::rights_person`] checks.
    peer_pid: Option<u32>,
    /// A Mobile whose hello lists `push.asks-access`: its app reads that push status.
    reads: super::push::Reads,
    /// A Mobile that negotiated `term.rights.mobile` (offered here, listed in its hello):
    /// only then may it change rights.
    rights_mobile: bool,
}

pub(crate) fn handle(
    d: Arc<Daemon>,
    sock: Stream,
    id: ConnId,
    role: Role,
    peer: Option<Member>,
    ingress: Ingress,
) {
    let pid = client_pid(&sock, ingress);
    handle_from(d, sock, id, role, peer, ingress, pid)
}

/// The process at the other end of a local connection (`SO_PEERCRED`). `None` for the Relay, the SSH bridge and in-process connections.
fn client_pid(sock: &Stream, ingress: Ingress) -> Option<u32> {
    if ingress != Ingress::Local {
        return None;
    }
    super::peer::peer_pid(sock)
}

pub(crate) fn handle_from(
    d: Arc<Daemon>,
    sock: Stream,
    id: ConnId,
    role: Role,
    peer: Option<Member>,
    ingress: Ingress,
    pid: Option<u32>,
) {
    if (ingress == Ingress::Relay) != peer.is_some() {
        return;
    }
    // A Peer is another Daemon's Relay session, authenticated against the trusted head
    // (ADR-0012): no other transport may claim it.
    if role == Role::Peer
        && (ingress != Ingress::Relay
            || !peer
                .as_ref()
                .is_some_and(|m| m.role == ottiri_protocol::ring::Role::Daemon))
    {
        return;
    }
    let (wsock, asock) = match (sock.try_clone(), sock.try_clone()) {
        (Ok(w), Ok(a)) => (w, a),
        _ => return,
    };
    // Output that travels the Relay is paced: there every write is a message the Relay counts
    // (and Cloudflare bills). A Mobile gets it slower than a Desktop. Local and SSH: unpaced.
    let pace = if role == Role::Mobile {
        Some(PaceCfg {
            idle: d.cfg.mobile_frame_idle,
            burst: d.cfg.mobile_frame_burst,
            window: d.cfg.mobile_burst_window,
        })
    } else if ingress == Ingress::Relay {
        Some(PaceCfg {
            idle: d.cfg.relay_frame_idle,
            burst: d.cfg.relay_frame_burst,
            window: d.cfg.relay_burst_window,
        })
    } else {
        None
    };
    let ob = Outbox::with_pace(
        d.cfg.conn_output_cap,
        d.cfg.conn_total_cap,
        Some(asock),
        pace,
        role == Role::Mobile,
    );
    let (obw, stall) = (ob.clone(), d.cfg.write_stall_timeout);
    if std::thread::Builder::new()
        .name(format!("conn-{id}-w"))
        .spawn({
            let d = Arc::downgrade(&d);
            move || {
                writer_loop(obw.clone(), wsock, stall, |ids| {
                    if let Some(d) = d.upgrade() {
                        d.catch_up(&obw, ids);
                    }
                })
            }
        })
        .is_err()
    {
        return;
    }
    if let Some(f) = frame(&ServerMsg::Hello(Hello {
        protocol: d.cfg.protocol,
        version: env!("CARGO_PKG_VERSION").into(),
        capabilities: CAPABILITIES
            .iter()
            .filter(|c| offered(&d.cfg, c))
            .copied()
            .chain(super::host_update::enabled().then_some(HOST_UPDATE))
            .chain(super::agent_updates::enabled().then_some(AGENT_UPDATES))
            .map(str::to_string)
            .chain([format!("{HOST_PLATFORM}{}", ottiri_pair::PLATFORM)])
            .collect(),
        build: crate::build_id::BUILD.clone(),
    })) {
        ob.push_control(f);
    }

    let mut reader = BufReader::new(&sock);
    let _ = sock.set_read_timeout(Some(d.cfg.hello_timeout));
    // A Peer's first frame is its hello, capped like the initiator's; its later frames at
    // PEER_FRAME_MAX.
    let max = if role == Role::Peer {
        ottiri_protocol::peer::PEER_HELLO_MAX as u32
    } else {
        MAX_FRAME_LEN
    };
    let theirs = match read_frame(&mut reader, max) {
        Ok(Some(Frame::Json(j))) => match decode_inbound(&j) {
            Ok(Inbound {
                msg: ClientMsg::Hello(h),
                ..
            }) => Some(h),
            _ => None,
        },
        _ => None,
    };
    let Some(theirs) = theirs else {
        push_error(
            &ob,
            "expected_hello",
            "the first message must be hello".into(),
        );
        ob.close();
        return;
    };
    if let Err(m) = negotiate(d.cfg.protocol, theirs.protocol) {
        push_error(&ob, "protocol_mismatch", m.to_string());
        ob.close();
        return;
    }
    let _ = sock.set_read_timeout(None);
    // A Peer (ADR-0012), decided by the authenticated session before any capability is
    // looked at: served on its own, never registered, sent no `terminals` and no
    // broadcast. It must speak the Peer protocol.
    if role == Role::Peer {
        let Some(member) = peer else {
            ob.close();
            return;
        };
        let speaks = theirs
            .capabilities
            .iter()
            .any(|c| c == ottiri_protocol::cap::AGENT_PEER);
        if !speaks || !offered(&d.cfg, ottiri_protocol::cap::AGENT_PEER) {
            let why = if speaks {
                "this Host does not serve Peers"
            } else {
                "a Peer connection must list agent.peer; the calling Host needs an update"
            };
            push_error(&ob, "needs_update", format!("needs_update: {why}"));
            ob.close();
            return;
        }
        if d.reg.lock().unwrap().closed {
            push_error(&ob, "shutting_down", "ottirid is exiting".into());
            ob.close();
            return;
        }
        let poll = d.cfg.peer_idle_responder.min(Duration::from_secs(1));
        let _ = sock.set_read_timeout(Some(poll.max(Duration::from_millis(10))));
        super::peer_serve::PeerServe {
            d: d.clone(),
            ob: ob.clone(),
            conn: id,
            member,
        }
        .serve(&mut reader);
        ob.close();
        return;
    }
    // Through the SSH bridge: it says so in the hello it relays.
    let through_bridge = theirs
        .capabilities
        .iter()
        .any(|c| c == ottiri_protocol::cap::LINK_BRIDGED);
    let ingress = if through_bridge && ingress == Ingress::Local {
        Ingress::Bridged
    } else {
        ingress
    };
    // The agent surface (ADR-0012): served on its own, never registered as a client.
    if theirs
        .capabilities
        .iter()
        .any(|c| c == ottiri_protocol::cap::AGENT_SURFACE)
    {
        let given = pid;
        let pid = match ingress {
            Ingress::Local | Ingress::Bridged => super::peer::peer_pid(&sock),
            Ingress::InProcess | Ingress::Relay => given,
        };
        let local = !through_bridge
            && role == Role::Desktop
            && matches!(ingress, Ingress::Local | Ingress::InProcess);
        d.agent_ops.opened(id, &ob);
        if d.reg.lock().unwrap().closed {
            ob.close();
        }
        let _ = sock.set_read_timeout(Some(d.cfg.surface_idle.min(Duration::from_secs(5))));
        super::rights_ops::Surface {
            d: d.clone(),
            ob: ob.clone(),
            conn: id,
            local,
            pid,
            embedded: ingress == Ingress::InProcess && given.is_none(),
        }
        .serve(&mut reader);
        d.agent_ops.closed(id);
        ob.close();
        return;
    }
    // A Desktop that asks for `term.size` notices gets them, while this Daemon offers them.
    if role == Role::Desktop
        && offered(&d.cfg, ottiri_protocol::cap::TERM_SIZE_DESKTOP)
        && theirs
            .capabilities
            .iter()
            .any(|c| c == ottiri_protocol::cap::TERM_SIZE_DESKTOP)
    {
        ob.want_sizes();
    }
    let peer_pid = match ingress {
        Ingress::Local | Ingress::Bridged => super::peer::peer_pid(&sock),
        Ingress::InProcess => pid,
        Ingress::Relay => None,
    };
    {
        let mut reg = d.reg.lock().unwrap();
        if reg.closed {
            drop(reg);
            push_error(&ob, "shutting_down", "ottirid is exiting".into());
            ob.close();
            return;
        }
        let ring_admin = role == Role::Desktop
            && theirs
                .capabilities
                .iter()
                .any(|c| c == ottiri_protocol::cap::RING_ADMIN)
            && super::ring_admin::eligible(&reg, ingress, peer_pid, &sock);
        reg.conns.insert(
            id,
            super::registry::Peer {
                ob: ob.clone(),
                role,
                open_url: theirs
                    .capabilities
                    .iter()
                    .any(|c| c == ottiri_protocol::cap::TERM_OPEN_URL),
                ring_admin,
            },
        );
        d.touch_idle(&mut reg);
        if let Some(f) = d.terminals_frame(&reg, role) {
            ob.push_terminals(f);
        }
    }

    // Only an app that says it reads `asks-access` may turn it on, in its `push.register`
    //; a hello alone changes no registration.
    let reads = super::push::Reads::of(&theirs.capabilities);
    let rights_mobile = role == Role::Mobile
        && offered(&d.cfg, ottiri_protocol::cap::TERM_RIGHTS_MOBILE)
        && theirs
            .capabilities
            .iter()
            .any(|c| c == ottiri_protocol::cap::TERM_RIGHTS_MOBILE);
    let mut c = Conn {
        d: d.clone(),
        id,
        role,
        peer,
        reads,
        rights_mobile,
        ingress,
        ob: ob.clone(),
        touched: HashSet::new(),
        inflight: Arc::new(AtomicUsize::new(0)),
        carry: HashMap::new(),
        peer_pid,
    };
    // A clean EOF lets queued replies drain; a protocol error drops them.
    let mut clean = false;
    loop {
        match read_frame(&mut reader, MAX_FRAME_LEN) {
            Ok(Some(Frame::Json(j))) => match decode_inbound(&j) {
                Ok(m) => c.on_msg(m),
                Err(DecodeError::Malformed(e)) => {
                    crate::log!("INFO", "conn {id}: malformed message ({e}); closing");
                    break;
                }
                Err(
                    e @ (DecodeError::UnknownType { id, .. } | DecodeError::Invalid { id, .. }),
                ) => reply(&ob, id, Err(e.to_string())),
            },
            Ok(Some(Frame::Output { .. })) => {
                crate::log!("INFO", "conn {id}: output frame from a Desktop; closing");
                break;
            }
            Ok(Some(Frame::Unknown { kind, .. })) => {
                crate::log!("INFO", "conn {id}: skipping frame of unknown kind {kind}");
            }
            Ok(None) => {
                clean = true;
                break;
            }
            Err(e) => {
                crate::log!("INFO", "conn {id}: {e}; closing");
                break;
            }
        }
        if !ob.is_open() {
            break;
        }
    }

    // Cleanup: detach everywhere, deregister. Terminals are never touched. Under the registry
    // lock, like every attach and detach, so a Relaunch never hands this connection over.
    {
        let mut reg = d.reg.lock().unwrap();
        reg.conns.remove(&id);
        d.touch_idle(&mut reg);
        for t in c.touched.iter().filter_map(|t| reg.terminals.get(t)) {
            // The size went back to a Desktop: persist it like a resize.
            if t.detach(id) {
                t.schedule_persist(&d);
            }
        }
    }
    // After the connection left the registry: no stream result is queued for it from now on.
    d.session_streams.drop_conn(id);
    // An agent's Ring operation asked of it ends without its answer.
    super::ring_admin::closed(&d, id);
    // What a person attended on it is attended no longer: pushes for it go out again.
    d.push.drop_conn(id);
    if clean {
        ob.close();
    } else {
        ob.abort();
    }
}

/// Refuse a `term.open` whose Terminal started but is not kept: it is ended, and the
/// refusal is sent once its processes are gone. If that cannot be confirmed in time (or not
/// waited for at all), the error says the outcome is open ([`OPEN_INDETERMINATE`]).
fn refuse_after_end(
    d: &Arc<Daemon>,
    ob: &Arc<Outbox>,
    id: Option<u64>,
    t: Arc<Terminal>,
    e: String,
) {
    let wait = d
        .cfg
        .refused_open_wait
        .unwrap_or(d.cfg.kill_grace + Duration::from_secs(1));
    let (grace, ob2, d2, t2) = (d.cfg.kill_grace, ob.clone(), d.clone(), t.clone());
    let r = std::thread::Builder::new()
        .name("refused-open".into())
        .spawn(move || {
            d2.test_point(t2.id, TestPoint::RefusedOpen);
            let gone = t2.end_and_wait(grace, Instant::now() + wait);
            let msg = if gone {
                e
            } else {
                format!("{OPEN_INDETERMINATE} {e}")
            };
            reply(&ob2, id, Err(msg));
        });
    if r.is_err() {
        t.kill(d.cfg.kill_grace);
        reply(
            ob,
            id,
            Err(format!(
                "{OPEN_INDETERMINATE} cannot wait for the terminal to end"
            )),
        );
    }
}

impl Conn {
    /// Who asks, for the checks at an update's effects.
    fn requester(&self) -> super::host_update::Requester {
        super::host_update::Requester {
            conn: self.id,
            peer: self
                .peer
                .as_ref()
                .filter(|_| self.ingress == Ingress::Relay)
                .map(|p| p.sign_key),
            ingress: self.ingress,
            pid: self.peer_pid,
        }
    }

    /// Run `f` on the Terminal listed under `id`, if this connection's role may act on it,
    /// with the registry still locked. Attach, detach and resize go through here: a Relaunch
    /// moves the attached connections and the size arbiter to the replacement under the same
    /// lock, so none of them lands on the Terminal it replaced.
    fn with_listed<R>(&self, id: &Uuid, f: impl FnOnce(&Arc<Terminal>) -> R) -> Result<R, String> {
        let reg = self.d.reg.lock().unwrap();
        role::listed(&reg, self.role, id).map(f)
    }

    /// The Terminal listed under `id`, if this connection's role may act on it. The caller
    /// keeps using this instance rather than looking the UUID up again.
    fn terminal(&self, id: &Uuid) -> Result<Arc<Terminal>, String> {
        self.with_listed(id, Arc::clone)
    }

    /// A `term.submit` to Pi, which takes it through its extension (`super::inbox`).
    fn to_pi(
        &self,
        t: &Terminal,
        rid: Uuid,
        text: &str,
        files: &[String],
    ) -> Result<Value, String> {
        let accepted =
            |state| serde_json::to_value(SubmitAccepted { state }).map_err(|e| e.to_string());
        // A known id is answered whatever it carries, also after Pi has ended.
        if let Some(state) = self.d.inbox.state(t.id, rid, Instant::now()) {
            return accepted(state);
        }
        let text = submit_reply(text, files.len()).map_err(|e| e.to_string())?;
        let mut letter = self.d.inbox.read(t.id, text.unwrap_or_default())?;
        if !files.is_empty() {
            let (_, held) = self.d.drops.reserve(&self.d.ctx, files)?;
            letter.files = held.paths();
            letter.hold = Some(replies::hold(held));
        }
        if t.is_exited() {
            return Err("terminal has exited".into());
        }
        if files.is_empty() && super::letters::is_message(&letter.text) {
            self.d
                .letters
                .user_sends(rid, self.d.attribution.print(&letter.text));
        }
        let state = self
            .d
            .inbox
            .submit(t.id, t.run, rid, letter, Instant::now())
            .inspect_err(|_| self.d.letters.returned(rid))?;
        self.d.agent_ops.waits.notify();
        accepted(state)
    }

    /// A `term.stop` to an agent with an inbox, answered when the agent has it.
    fn stop_by_inbox(&self, id: Option<u64>, t: Arc<Terminal>, status_at: u64) {
        let (d, ob) = (self.d.clone(), self.ob.clone());
        let stop = Uuid::new_v4();
        let given = t.in_turn(status_at).and_then(|()| {
            let letter = Letter {
                turn: Some(status_at),
                ..Letter::act(InboxAct::Stop, "")
            };
            d.inbox.submit(t.id, t.run, stop, letter, Instant::now())
        });
        if let Err(e) = given {
            return reply(&ob, id, Err(e));
        }
        d.agent_ops.waits.notify();
        let asked = std::thread::Builder::new()
            .name("stop".into())
            .spawn(move || {
                let until = Instant::now() + STOP_WAIT;
                let r = loop {
                    let late = Instant::now() >= until;
                    if late {
                        d.inbox.cancel(t.id, stop);
                    }
                    match d.inbox.state(t.id, stop, Instant::now()) {
                        Some(ReplyState::Sent) => break Ok(Value::Null),
                        Some(ReplyState::Queued | ReplyState::Typing) if !late => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        _ => break t.in_turn(status_at).and(Err(STOP_NOT_NOW.into())),
                    }
                };
                reply(&ob, id, r);
            });
        if let Err(e) = asked {
            reply(&self.ob, id, Err(e.to_string()));
        }
    }

    /// Whether this connection may ask about the replies to Terminal `id`: `Ok(true)` when
    /// it sees the Terminal listed under it, `Ok(false)` when none is listed (every reply
    /// is then `unknown`, whatever the queue still remembers).
    fn reply_queue(&self, id: &Uuid) -> Result<bool, String> {
        let reg = self.d.reg.lock().unwrap();
        match role::listed(&reg, self.role, id) {
            Ok(_) => Ok(true),
            Err(_) if !reg.terminals.contains_key(id) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// The answer to a `term.open` whose agent session `owner` already holds (registry
    /// locked): `owner` itself when the client asked for it and may see it, else a refusal.
    /// Nothing is started, saved or broadcast.
    fn open_existing(
        &self,
        spec: &OpenSpec,
        owner: &Arc<Terminal>,
        hold: SessionHold,
    ) -> Result<Value, String> {
        if hold == SessionHold::Closing {
            return Err(SESSION_CLOSING.into());
        }
        let visible = role::sees(self.role, &owner.spec());
        if spec.adopt_existing && visible && spec.first_message.is_none() {
            let r = OpenReply {
                pid: owner.info().pid,
                terminal: Some(owner.id),
                existed: true,
                save_uncertain: false,
            };
            return Ok(json!(r));
        }
        // A client never learns the UUID of a Terminal it may not see.
        Err(if visible {
            format!("{SESSION_OPEN}: {}", owner.id)
        } else {
            SESSION_OPEN.into()
        })
    }

    fn on_msg(&mut self, m: Inbound) {
        let id = m.id;
        let d = self.d.clone();
        // Before any lock or in-flight slot is taken; a refusal without `id` is dropped.
        if let Err(e) = role::check(self.role, &d.ctx, &m.msg) {
            reply(&self.ob, id, Err(e));
            return;
        }
        let confirmed = matches!(m.msg, ClientMsg::TermEndPersistent { .. });
        match m.msg {
            ClientMsg::Hello(_) => reply(&self.ob, id, Err("already said hello".into())),
            ClientMsg::Call { method, params } => {
                let who = (self.role, self.requester());
                spawn_call(&d, &self.ob, &self.inflight, who, id, method, params)
            }
            ClientMsg::TermOpen { mut spec } => {
                // Reserved on both roles, including null, before adoption or spawning.
                if spec
                    .meta
                    .contains_key(ottiri_protocol::terminal_meta::CUSTOM_TITLE_KEY)
                {
                    reply(
                        &self.ob,
                        id,
                        Err("customTitle is reserved for term.update".into()),
                    );
                    return;
                }
                if spec
                    .meta
                    .contains_key(ottiri_protocol::terminal_meta::PERSISTENT_KEY)
                {
                    let e = "persistent is reserved for term.update";
                    reply(&self.ob, id, Err(e.into()));
                    return;
                }
                let own = ottiri_protocol::projects::HOST_ONLY;
                spec.meta.retain(|key, _| !own.contains(&key.as_str()));
                if let Err(e) = ottiri_protocol::projects::check_patch(&spec.meta)
                    .and_then(|_| ottiri_protocol::roles::check_patch(&spec.meta))
                {
                    reply(&self.ob, id, Err(e.into()));
                    return;
                }
                // The Project names its project manager; nothing in `meta` does.
                let key = ottiri_protocol::roles::META;
                let manager = ottiri_protocol::roles::chosen(&spec.meta)
                    == Some(ottiri_protocol::roles::MANAGER);
                if manager {
                    spec.meta.remove(key);
                }
                let mut person = true;
                let ours = [
                    ottiri_protocol::projects::META,
                    ottiri_protocol::roles::META,
                ];
                spec.meta
                    .retain(|key, it| !ours.contains(&key.as_str()) || !it.is_null());
                // A first message is checked for every role, after the role's own checks and
                // before the registry is locked: a refusal here starts nothing.
                if let Some(msg) = spec.first_message.as_deref() {
                    if let Err(e) = ottiri_core::first_message_args(&d.ctx, &spec.launch, msg) {
                        reply(&self.ob, id, Err(e));
                        return;
                    }
                }
                // The agent session this open resumes. Looking for its holder and starting the
                // Terminal are one step under one registry lock: two opens of one session at
                // once start one agent (capability `term.open-existing`).
                let session = spec
                    .launch
                    .agent_session()
                    .map(|(a, s)| (a.to_string(), s.to_string()));
                d.test_point(spec.terminal, TestPoint::OpenDecide);
                let mut reg = d.reg.lock().unwrap();
                if !reg.frozen && !reg.terminals.contains_key(&spec.terminal) {
                    if let Some((agent, sid)) = &session {
                        if let Some((owner, hold)) =
                            d.session_owner(&reg, agent, sid, &spec.launch.cwd)
                        {
                            let r = self.open_existing(&spec, &owner, hold);
                            drop(reg);
                            reply(&self.ob, id, r);
                            return;
                        }
                        d.test_point(spec.terminal, TestPoint::OpenLooked);
                        // P-8: a session that has stored settings starts with them, whatever
                        // the request carries; a new chat with what it carries. The planner
                        // checks the effective spec.
                        let stored = d
                            .session_settings
                            .lock()
                            .unwrap()
                            .get(agent, sid, &spec.launch.cwd)
                            .cloned();
                        if let Some(e) = stored {
                            spec.launch.skip_permissions = e.skip_permissions.then_some(true);
                            spec.launch.startup_parameters =
                                (!e.startup_parameters.is_empty()).then_some(e.startup_parameters);
                            if let Some(project) = e.project {
                                let key = ottiri_protocol::projects::META.to_owned();
                                spec.meta.entry(key).or_insert(project.into());
                            }
                            if let Some(role) = e.role {
                                let key = ottiri_protocol::roles::META.to_owned();
                                spec.meta.entry(key).or_insert(role.into());
                            }
                            if let Some(started) = e.started {
                                let key = ottiri_protocol::projects::STARTED.to_owned();
                                spec.meta.insert(key, json!(started));
                            }
                            if let Some(by) = e.started_by {
                                let key = ottiri_protocol::projects::STARTED_BY.to_owned();
                                spec.meta.insert(key, by.into());
                            }
                            // One Terminal is the project manager: the one it was goes on with
                            // another session, if it is still there.
                            let free = |it: &String| {
                                reg.terminals.values().all(|t| t.manager_key() != *it)
                            };
                            if let Some(was) = e.manager_key.filter(free) {
                                let key = ottiri_protocol::projects::MANAGER_KEY.to_owned();
                                spec.meta.insert(key, was.into());
                            }
                        }
                    }
                }
                // An agent that speaks this protocol does not choose who works together: what it
                // starts has no Project and no role (ADR-0019). It has its own tools for that.
                if super::rights_person::check(&reg, self.ingress, self.peer_pid).is_err() {
                    person = false;
                    spec.meta.remove(ottiri_protocol::roles::META);
                    spec.meta.remove(ottiri_protocol::projects::MANAGER_KEY);
                    spec.meta.remove(ottiri_protocol::projects::STARTED_BY);
                    let key = ottiri_protocol::projects::META.to_owned();
                    spec.meta.insert(key, "".into());
                }
                spec.launch.startup_parameters =
                    ottiri_core::startup_params::normalize(spec.launch.startup_parameters);
                let r = if reg.frozen {
                    Err(("ottirid is upgrading or shutting down".to_string(), None))
                } else if reg.terminals.contains_key(&spec.terminal) {
                    Err((format!("terminal {} already exists", spec.terminal), None))
                } else if let Err(e) = d.check_budget(&reg, spec.terminal, &spec.launch, &spec.meta)
                {
                    Err((e, None))
                } else {
                    terminal::spawn_with(
                        &d,
                        spec.terminal,
                        spec.launch,
                        spec.meta,
                        (spec.cols, spec.rows),
                        now_ms(),
                        spec.first_message.as_deref(),
                        |_| {},
                    )
                    .map_err(|e| (e.message, e.started))
                };
                match r {
                    Ok(t) => {
                        let pid = t.info().pid;
                        reg.terminals.insert(t.id, t.clone());
                        // The open succeeds only once the Terminal is in the state file, so
                        // a client that got OK can rely on it surviving a Daemon restart.
                        // Otherwise it is ended unlisted (its exit is then not published).
                        // Its session's settings are saved with it.
                        let mut staged = d.stage_settings();
                        let (spec, meta) = t.record();
                        staged.remember_in(&spec, &meta, t.id);
                        // Put in place but not confirmed durable: the record may start at
                        // the next boot, so the Terminal stays listed and the reply says so
                        // (never reported as failed).
                        let save_uncertain = match d.commit_staged(&reg, None, staged) {
                            Ok(()) => false,
                            Err(SaveError::Uncertain(e)) => {
                                crate::log!(
                                    "WARN",
                                    "terminal {} opened, but its save is not confirmed durable: {e}",
                                    t.id
                                );
                                true
                            }
                            Err(e @ SaveError::NotSaved(_)) => {
                                reg.terminals.remove(&t.id);
                                drop(reg);
                                refuse_after_end(&d, &self.ob, id, t, e.into());
                                return;
                            }
                        };
                        d.touch_idle(&mut reg);
                        d.broadcast_terminals(&reg);
                        drop(reg);
                        if manager && person {
                            if let Err(e) = d.projects.starts_as_manager(&d, &t) {
                                crate::log!("WARN", "{} is no project manager: {e}", t.id);
                            }
                        }
                        d.last_lines.request(t.id);
                        let r = OpenReply {
                            pid,
                            terminal: Some(t.id),
                            existed: false,
                            save_uncertain,
                        };
                        reply(&self.ob, id, Ok(json!(r)));
                    }
                    // The process started but its threads did not: it is being ended.
                    Err((e, Some(t))) => {
                        drop(reg);
                        refuse_after_end(&d, &self.ob, id, t, e);
                    }
                    Err((e, None)) => {
                        drop(reg);
                        reply(&self.ob, id, Err(e));
                    }
                }
            }
            ClientMsg::TermAttach { terminal } => {
                d.test_point(terminal, TestPoint::AttachDecide);
                let r = self.with_listed(&terminal, |t| t.attach(self.id, &self.ob, id));
                match r {
                    Ok(()) => {
                        self.touched.insert(terminal);
                    }
                    Err(e) => reply(&self.ob, id, Err(e)),
                }
            }
            ClientMsg::TermDetach { terminal } => {
                let r = self.with_listed(&terminal, |t| {
                    if t.detach(self.id) {
                        t.schedule_persist(&d);
                    }
                    Value::Null
                });
                reply(&self.ob, id, r);
            }
            ClientMsg::TermInput {
                terminal,
                data,
                handled_completion_id,
                typed,
            } => {
                self.touched.insert(terminal);
                // Not under the registry lock: input is the hot path. Input that reaches a
                // Terminal a Relaunch is replacing is dropped like input to an ended one.
                let may_answer = self
                    .carry
                    .entry(terminal)
                    .or_default()
                    .may_answer(data.as_bytes());
                let r = self.terminal(&terminal).and_then(|t| {
                    // A Mobile's echo comes back faster for a while.
                    self.ob.note_input();
                    // Queued (and the prompt it may answer spent) before the Agent Status
                    // follows it: a status change unlists the prompt, which must already be
                    // recorded as typed at for the recheck.
                    let mobile = self.role == Role::Mobile;
                    let observed = offered(&d.cfg, ottiri_protocol::cap::TERM_COMPLETION_ATTENTION)
                        .then_some(handled_completion_id)
                        .flatten();
                    let typed = typed.filter(|_| offered(&d.cfg, ottiri_protocol::cap::TYPED));
                    let written =
                        t.write_input(&d, self.id, data, mobile, may_answer, observed, typed);
                    // Typing can hand the size to this connection; persist it like a resize.
                    if written? {
                        t.schedule_persist(&d);
                    }
                    Ok(Value::Null)
                });
                reply(&self.ob, id, r);
            }
            ClientMsg::TermTyped { terminal, writer } => {
                let r = if offered(&d.cfg, ottiri_protocol::cap::TYPED) {
                    self.terminal(&terminal).and_then(|t| {
                        serde_json::to_value(t.arrived(writer, self.id)).map_err(|e| e.to_string())
                    })
                } else {
                    Err("term.typed unsupported".into())
                };
                reply(&self.ob, id, r);
            }
            ClientMsg::TermInputHandled {
                terminal,
                completion_id,
            } => {
                let r = if !offered(&d.cfg, ottiri_protocol::cap::TERM_COMPLETION_ATTENTION) {
                    Err("completion attention unsupported".into())
                } else {
                    // Listed instance/config/run and role visibility stay fenced during CAS.
                    self.with_listed(&terminal, |t| {
                        t.handle_completion(completion_id)
                            .map(|changed| (t.clone(), changed))
                    })
                    .and_then(|r| r)
                    .map(|(t, changed)| {
                        if changed {
                            agent::changed(&d, &t);
                        }
                        Value::Null
                    })
                };
                reply(&self.ob, id, r);
            }
            ClientMsg::TermAttended {
                terminals,
                ttl_ms,
                attendant,
            } => {
                let r = if !offered(&d.cfg, ottiri_protocol::cap::TERM_ATTENDED) {
                    Err("term.attended unsupported".into())
                } else {
                    // Never blocks: one short lock of the push state, no I/O under it.
                    d.push
                        .attend(self.id, self.role, attendant, &terminals, ttl_ms);
                    Ok(Value::Null)
                };
                reply(&self.ob, id, r);
            }
            ClientMsg::TermResize {
                terminal,
                cols,
                rows,
            } => {
                self.touched.insert(terminal);
                // A Desktop over the Relay is paced: the redraw its resize causes comes fast.
                if self.role != Role::Mobile {
                    self.ob.note_input();
                }
                let r = self
                    .with_listed(&terminal, |t| {
                        t.resize(self.id, cols, rows, self.role == Role::Mobile)
                            .map(|changed| (t.clone(), changed))
                    })
                    .and_then(|r| r)
                    .map(|(t, changed)| {
                        if changed {
                            t.schedule_persist(&d);
                        }
                        Value::Null
                    });
                reply(&self.ob, id, r);
            }
            // One way to end a Terminal; only the confirmation differs.
            ClientMsg::TermClose { terminal } | ClientMsg::TermEndPersistent { terminal } => {
                let mut reg = d.reg.lock().unwrap();
                let person = if confirmed {
                    super::rights_person::check(&reg, self.ingress, self.peer_pid)
                } else {
                    Ok(())
                };
                if let Err(e) = person {
                    drop(reg);
                    reply(&self.ob, id, Err(e.wire()));
                    return;
                }
                // No Close is acknowledged that a restart could undo: once the registry is
                // frozen (its last state saved) every Close is refused, and an accepted
                // Close is in the state file before it is acknowledged.
                let r = match role::listed(&reg, self.role, &terminal).cloned() {
                    Err(e) => Err(e),
                    Ok(_) if reg.frozen => Err("ottirid is upgrading or shutting down".to_string()),
                    // Closed before a restart that could not confirm its process gone: it
                    // stays a cleanup record (leader kept, its session held) until a start
                    // confirms it; another Close changes nothing.
                    Ok(t) if t.is_unresolved() && t.close_intent() => Ok(Value::Null),
                    Ok(t) => close_listed(&d, &mut reg, t.clone(), confirmed)
                        .inspect(|_| super::started::closed(&d, &t, "the user")),
                };
                drop(reg);
                reply(&self.ob, id, r);
            }
            ClientMsg::TermUpdate {
                terminal,
                session_id,
                mut meta,
            } => {
                // `role::check` let a Mobile's rename through; a Daemon told to hide the
                // capability refuses it as before.
                debug_assert!(
                    self.role != Role::Mobile
                        || ottiri_protocol::terminal_meta::is_mobile_custom_title_update(
                            session_id.as_deref(),
                            meta.as_ref(),
                        )
                        || ottiri_protocol::terminal_meta::is_mobile_persistent_update(
                            session_id.as_deref(),
                            meta.as_ref(),
                        )
                        || ottiri_protocol::projects::is_mobile_update(
                            session_id.as_deref(),
                            meta.as_ref(),
                        )
                        || ottiri_protocol::roles::is_mobile_update(
                            session_id.as_deref(),
                            meta.as_ref(),
                        ),
                    "role::check admits only a Mobile rename or mark"
                );
                if let Some(meta) = &mut meta {
                    let own = ottiri_protocol::projects::HOST_ONLY;
                    meta.retain(|key, _| !own.contains(&key.as_str()));
                }
                let marked = match meta
                    .as_mut()
                    .map(ottiri_protocol::terminal_meta::normalize_persistent_patch)
                    .transpose()
                {
                    Ok(marked) => marked.unwrap_or(false),
                    Err(e) => {
                        reply(&self.ob, id, Err(e.into()));
                        return;
                    }
                };
                if marked && !offered(&d.cfg, ottiri_protocol::cap::TERM_PERSISTENT) {
                    let e = "this Host does not know persistent sessions; update it first";
                    reply(&self.ob, id, Err(e.into()));
                    return;
                }
                let moved = match meta.as_ref().map(ottiri_protocol::projects::check_patch) {
                    None => false,
                    Some(Ok(moved)) => moved,
                    Some(Err(e)) => {
                        reply(&self.ob, id, Err(e.into()));
                        return;
                    }
                };
                let role = match meta.as_ref().map(ottiri_protocol::roles::check_patch) {
                    None => false,
                    Some(Ok(role)) => role,
                    Some(Err(e)) => {
                        reply(&self.ob, id, Err(e.into()));
                        return;
                    }
                };
                let manager = meta.as_ref().and_then(ottiri_protocol::roles::chosen)
                    == Some(ottiri_protocol::roles::MANAGER);
                if let Some(meta) = meta.as_mut().filter(|_| manager) {
                    let t = self.terminal(&terminal).ok();
                    if t.is_some_and(|t| d.projects.name_of(&t).is_none()) {
                        let e = "a project manager needs a project; move the session to one first";
                        reply(&self.ob, id, Err(e.into()));
                        return;
                    }
                    meta.insert(ottiri_protocol::roles::META.into(), Value::Null);
                }
                if role && !offered(&d.cfg, ottiri_protocol::cap::ROLES) {
                    let e = "this Host does not know roles; update it first";
                    reply(&self.ob, id, Err(e.into()));
                    return;
                }
                if moved && !offered(&d.cfg, ottiri_protocol::cap::PROJECTS) {
                    let e = "this Host does not know projects; update it first";
                    reply(&self.ob, id, Err(e.into()));
                    return;
                }
                if self.role == Role::Mobile
                    && !marked
                    && !moved
                    && !role
                    && !offered(&d.cfg, ottiri_protocol::cap::TERM_CUSTOM_TITLE_MOBILE)
                {
                    reply(&self.ob, id, Err(role::forbidden("term.update")));
                    return;
                }
                let touched = match meta
                    .as_mut()
                    .map(ottiri_protocol::terminal_meta::normalize_custom_title_patch)
                    .transpose()
                {
                    Ok(t) => t.unwrap_or(false),
                    Err(e) => {
                        reply(&self.ob, id, Err(e.to_string()));
                        return;
                    }
                };
                let reg = d.reg.lock().unwrap();
                // Not an agent's: it could end the Terminal after that, or join a Project, or
                // give itself a role.
                let person = match marked || moved || role {
                    true => super::rights_person::check(&reg, self.ingress, self.peer_pid),
                    false => Ok(()),
                };
                let refused = person.err().map(|e| e.wire());
                // Lookup and visibility on one lock: the instance judged is the one updated.
                let r = match role::listed(&reg, self.role, &terminal) {
                    Err(e) => Err(e),
                    Ok(_) if refused.is_some() => Err(refused.unwrap_or_default()),
                    Ok(t) => match (session_id.as_deref(), t.agent_session()) {
                        // The agent's own report wins: an update naming another session is
                        // refused as a whole, its metadata (a wrong session's title) too.
                        (Some(s), Some(a)) if s != a => Err(format!(
                            "cannot link this chat to another session: its agent reported session {a}"
                        )),
                        _ => {
                            let (spec, meta) = t.updated(session_id, meta);
                            d.apply_record_update(&reg, t, spec, meta, touched)
                                .map(|()| Value::Null)
                                .map_err(String::from)
                        }
                    },
                };
                let t = reg.terminals.get(&terminal).filter(|_| role).cloned();
                drop(reg);
                let r = match t {
                    Some(t) if r.is_ok() => {
                        let done = d.projects.set_manager(&d, &t, manager);
                        done.map(|()| Value::Null)
                    }
                    _ => r,
                };
                reply(&self.ob, id, r);
            }
            ClientMsg::TermRelaunch {
                terminal,
                skip_permissions,
                startup_parameters,
            } => {
                let ob = self.ob.clone();
                relaunch::start(
                    &d,
                    terminal,
                    ottiri_core::RelaunchChange {
                        skip_permissions,
                        startup_parameters,
                    },
                    self.role,
                    None,
                    Box::new(move |r| reply(&ob, id, r)),
                )
            }
            // Not typing: no burst of output pacing, no size claim, nothing touched.
            ClientMsg::TermAnswer {
                terminal,
                prompt,
                option,
            } => {
                let r = self
                    .terminal(&terminal)
                    .and_then(|t| t.answer(&d, prompt, option))
                    .map(|()| Value::Null);
                reply(&self.ob, id, r);
            }
            // As an answer: not typing at the Terminal View.
            ClientMsg::TermStop {
                terminal,
                status_at_ms,
            } => {
                let r = if offered(&d.cfg, ottiri_protocol::cap::TERM_STOP) {
                    let t = self.terminal(&terminal);
                    if let Ok(t) = &t {
                        if ottiri_core::chat::inbox_agent(&t.spec()).is_some() {
                            return self.stop_by_inbox(id, t.clone(), status_at_ms);
                        }
                    }
                    t.and_then(|t| t.stop_turn(&d, status_at_ms))
                        .map(|()| Value::Null)
                } else {
                    Err("stopping an agent is unsupported".into())
                };
                reply(&self.ob, id, r);
            }
            ClientMsg::NoticeSeen {
                terminal,
                notice,
                done,
            } => {
                // An agent does not say for the user that they saw it. A Mobile has its own way in.
                let person = {
                    let reg = d.reg.lock().unwrap();
                    super::rights_person::check(&reg, self.ingress, self.peer_pid)
                };
                let t = person.map_err(|e| e.wire());
                let t = t.and_then(|()| self.terminal(&terminal));
                let r = t.map(|t| {
                    super::notices::seen(&d, t.id, notice, done);
                    Value::Null
                });
                reply(&self.ob, id, r);
            }
            ClientMsg::TermCommands { terminal } => match self.terminal(&terminal) {
                Ok(t) if ottiri_core::chat::inbox_agent(&t.spec()).is_some() => {
                    let list = serde_json::to_value(d.inbox.commands(terminal));
                    reply(&self.ob, id, list.map_err(|e| e.to_string()));
                }
                Ok(t) => super::calls::spawn_commands(&d, &self.ob, &self.inflight, id, t.spec()),
                Err(e) => reply(&self.ob, id, Err(e)),
            },
            // A reply from the Chat View. Not typing at the Terminal View: no size
            // claim, no burst of output pacing, nothing to release on disconnect. Admitted to
            // the Terminal's reply queue (answered `queued`) or refused here; a reply id the
            // queue knows is answered with its state, and nothing else happens.
            ClientMsg::TermSubmit {
                terminal,
                reply: rid,
                text,
                files,
                handled_completion_id,
            } => {
                // Every admission is answered: without a request id nothing is queued.
                if id.is_none() {
                    crate::log!("WARN", "term.submit without a request id: ignored");
                    return;
                }
                let t = match self.terminal(&terminal) {
                    Ok(t) => t,
                    Err(e) => return reply(&self.ob, id, Err(e)),
                };
                if ottiri_core::chat::inbox_agent(&t.spec()).is_some() {
                    return reply(&self.ob, id, self.to_pi(&t, rid, &text, &files));
                }
                // Checked after the dedup lookup: a known id is answered whatever it carries.
                let check = || -> Result<replies::Payload, String> {
                    let text = submit_reply(&text, files.len()).map_err(|e| e.to_string())?;
                    if !files.is_empty() && !d.cfg.submit_files {
                        return Err(SUBMIT_UNSUPPORTED.to_string());
                    }
                    // Checked and held in one step: the sweep keeps them from now until the
                    // grace after the reply's final state.
                    let (paths, held) = d.drops.reserve(&d.ctx, &files)?;
                    let typing = terminal::Typing::reply(&paths, text.as_deref());
                    // With a file the agent names another text than this: its hook says which.
                    let message = text.as_deref().filter(|it| super::letters::is_message(it));
                    if let Some(text) = message.filter(|_| files.is_empty()) {
                        d.letters.user_sends(rid, d.attribution.print(text));
                    }
                    let observed = offered(&d.cfg, ottiri_protocol::cap::TERM_COMPLETION_ATTENTION)
                        .then_some(handled_completion_id)
                        .flatten();
                    Ok(replies::Payload {
                        typing,
                        handled: observed,
                        hold: Some(replies::hold(held)),
                        expect: replies::Expect::of(
                            text.as_deref(),
                            files.len(),
                            ottiri_core::chat::chat_agent(&t.spec()),
                        ),
                    })
                };
                let mobile = role::sees(Role::Mobile, &t.spec());
                let ob = self.ob.clone();
                let letters = d.letters.clone();
                d.replies.submit(&d, &t, rid, mobile, check, move |r| {
                    if r.is_err() {
                        letters.returned(rid);
                    }
                    let r = r.and_then(|state| {
                        serde_json::to_value(SubmitAccepted { state }).map_err(|e| e.to_string())
                    });
                    reply(&ob, id, r);
                });
            }
            // A reply's state: `unknown` for an id the queue does not know, also once the
            // Terminal was closed (its queue went with it).
            ClientMsg::TermSubmitStatus { terminal, replies } => {
                let r = if replies.len() > SUBMIT_STATUS_MAX {
                    Err(SUBMIT_STATUS_TOO_MANY.to_string())
                } else {
                    self.reply_queue(&terminal).and_then(|listed| {
                        let states = if listed {
                            super::inbox::states(&d, terminal, &replies)
                        } else {
                            replies
                                .iter()
                                .map(|&reply| ReplyStatusEntry {
                                    reply,
                                    state: ReplyState::Unknown,
                                })
                                .collect()
                        };
                        serde_json::to_value(states).map_err(|e| e.to_string())
                    })
                };
                reply(&self.ob, id, r);
            }
            // Take a reply back while it is queued; its state after the call either way.
            ClientMsg::TermSubmitCancel {
                terminal,
                reply: rid,
            } => {
                let r = self.reply_queue(&terminal).and_then(|listed| {
                    let state = if listed {
                        let pi = d.inbox.cancel(terminal, rid);
                        let state = pi.unwrap_or_else(|| d.replies.cancel(terminal, rid));
                        if matches!(state, ReplyState::Returned { .. }) {
                            d.letters.settled(rid, &state);
                        }
                        state
                    } else {
                        ReplyState::Unknown
                    };
                    serde_json::to_value(SubmitAccepted { state }).map_err(|e| e.to_string())
                });
                reply(&self.ob, id, r);
            }
            // From agent hooks on this Host; role::check refuses it for a Mobile.
            ClientMsg::TermEvent {
                terminal,
                run,
                status,
                session_id,
                session_reason,
                session_incarnation,
                session_seq,
                link_only,
                session_cwd,
                background,
                aside,
                turn,
            } => agent::on_event(
                &d,
                &self.ob,
                id,
                terminal,
                run,
                status,
                agent::SessionReport {
                    session: session_id,
                    reason: session_reason,
                    incarnation: session_incarnation,
                    seq: session_seq,
                    link_only,
                    cwd: session_cwd,
                    background,
                    aside,
                    turn,
                },
            ),
            // From the `BROWSER` helper of a Terminal on this Host: never over the
            // Relay (role::check refuses it for a Mobile).
            ClientMsg::TermOpenUrl { terminal, run, url } => {
                let r = if !offered(&d.cfg, ottiri_protocol::cap::TERM_OPEN_URL) {
                    Err("term.open-url unsupported".into())
                } else if self.ingress == Ingress::Relay {
                    Err("term.open-url comes from this Host only".into())
                } else {
                    agent::open_url(&d, terminal, run, &url).map(|()| Value::Null)
                };
                reply(&self.ob, id, r);
            }
            ClientMsg::RingIdentity => reply(
                &self.ob,
                id,
                d.store_admission
                    .admit()
                    .and_then(|_operation| d.ring.identity()),
            ),
            // Only from a Mobile's session: the registration is bound to its Roster entry.
            ClientMsg::PushRegister {
                blob,
                seal_key,
                triggers,
            } => {
                let peer = self.peer.as_ref().filter(|_| self.role == Role::Mobile);
                let r = d
                    .push
                    .register(peer, &blob, &seal_key, triggers, self.reads);
                reply(&self.ob, id, r)
            }
            // Answered by the session-stream worker.
            ClientMsg::SessionSubscribe { terminal, limit } => d
                .session_streams
                .subscribe(self.id, self.role, &self.ob, id, terminal, limit),
            ClientMsg::SessionPage {
                terminal,
                gen,
                before,
                limit,
            } => d.session_streams.page(
                self.id, self.role, &self.ob, id, terminal, gen, before, limit,
            ),
            ClientMsg::SessionUnsubscribe { terminal } => d
                .session_streams
                .unsubscribe(self.id, self.role, &self.ob, id, terminal),
            ClientMsg::PushUnregister => {
                let peer = self.peer.as_ref().filter(|_| self.role == Role::Mobile);
                reply(&self.ob, id, d.push.unregister(peer))
            }
            // Only a connection that said it is the agent surface carries it.
            ClientMsg::AgentOp { .. } => reply(
                &self.ob,
                id,
                Err(ottiri_protocol::agent_control::AgentError::new(
                    ottiri_protocol::agent_control::ErrorCode::Unsupported,
                    "agent.op needs a connection of the agent surface (ottirid mcp)",
                )
                .wire()),
            ),
            // A Mobile's: judged and projected on its own (`rights_mobile`), only when
            // negotiated on this connection. A Mobile is a Ring member authenticated over the
            // Relay (in process: tests), a person's device: the Terminal-origin guard of
            // `rights_person` is for local connections and does not apply to it. No
            // local connection is ever a Mobile; one would be refused here. A Mobile never
            // grants a Ring removal (`rights_mobile::term_rights`).
            ClientMsg::TermRights { terminal, change } if self.role == Role::Mobile => reply(
                &self.ob,
                id,
                if !matches!(self.ingress, Ingress::Relay | Ingress::InProcess) {
                    Err(ottiri_protocol::agent_control::AgentError::new(
                        ottiri_protocol::agent_control::ErrorCode::PersonOnly,
                        "a Mobile changes rights over the Relay only",
                    )
                    .wire())
                } else if self.rights_mobile {
                    super::rights_mobile::term_rights(&d, terminal, change)
                } else {
                    Err("term.rights unsupported: term.rights.mobile was not negotiated".into())
                },
            ),
            ClientMsg::TermRights { terminal, change } => {
                let mut reg = d.reg.lock().unwrap();
                // A person's grant of a removal is answered once it is carried out.
                if let Some(claim) = super::ring_admin::removal_grant(
                    &d,
                    &reg,
                    self.role,
                    self.ingress,
                    self.peer_pid,
                    terminal,
                    &change,
                ) {
                    drop(reg);
                    super::ring_admin::finish_grant(&d, claim, self.ob.clone(), id);
                    return;
                }
                let r = match role::listed(&reg, self.role, &terminal).cloned() {
                    // A Terminal that is gone: the code the Desktop maps.
                    Err(_) if !reg.terminals.contains_key(&terminal) => {
                        Err(ottiri_protocol::agent_control::AgentError::new(
                            ottiri_protocol::agent_control::ErrorCode::UnknownTerminal,
                            format!("unknown terminal {terminal}"),
                        )
                        .wire())
                    }
                    Err(e) => Err(e),
                    // A change only a person may make, from a connection a person can be at.
                    Ok(t) => super::rights_person::check_change(
                        &reg,
                        self.ingress,
                        self.peer_pid,
                        &change,
                    )
                    .map_err(|e| e.wire())
                    .and_then(|()| {
                        super::rights::change(
                            &d,
                            &mut reg,
                            &ottiri_protocol::agent_control::Grantor::Desktop,
                            &t,
                            change,
                        )
                        .map_err(String::from)
                    })
                    .and_then(|r| serde_json::to_value(r).map_err(|e| e.to_string())),
                };
                drop(reg);
                reply(&self.ob, id, r);
            }
            // Daemons meet as Peers (ADR-0012): `peer.*` only ever on a Peer connection, which
            // never reaches this dispatcher (`peer_serve`).
            ClientMsg::PeerOp { .. }
            | ClientMsg::PeerForget { .. }
            | ClientMsg::PeerLinks { .. } => reply(
                &self.ob,
                id,
                Err(ottiri_protocol::agent_control::AgentError::new(
                    ottiri_protocol::agent_control::ErrorCode::Unsupported,
                    "peer requests are carried only by a Peer connection",
                )
                .wire()),
            ),
            // One Terminal's rights as held now, under the registry lock (a Mobile: only a
            // Terminal it sees, without requests).
            ClientMsg::TermRightsRead { terminal } => {
                let reg = d.reg.lock().unwrap();
                let unknown = || {
                    ottiri_protocol::agent_control::AgentError::new(
                        ottiri_protocol::agent_control::ErrorCode::UnknownTerminal,
                        format!("unknown terminal {terminal}"),
                    )
                    .wire()
                };
                let r = match role::listed(&reg, self.role, &terminal).cloned() {
                    Err(_) if !reg.terminals.contains_key(&terminal) => Err(unknown()),
                    // A Terminal a Mobile is not shown reads exactly like one that is gone.
                    Err(_) if self.role == Role::Mobile => Err(unknown()),
                    Err(e) => Err(e),
                    Ok(t) => {
                        let mut read = super::peer_rights::read(&reg, &t);
                        if self.role == Role::Mobile {
                            // The Mobile projection of the lists (`rights_mobile::Shown`) on
                            // every field; nothing across Hosts (a Mobile writes no rights
                            // across Hosts): no slots, no Control records, no held Control.
                            read.rights =
                                super::rights_mobile::Shown::of(&reg).rights(&read.rights);
                            read.slots.clear();
                            read.control.clear();
                            read.held_control = None;
                        }
                        serde_json::to_value(read).map_err(|e| e.to_string())
                    }
                };
                drop(reg);
                reply(&self.ob, id, r);
            }
            // Control across Hosts, a person's at a computer Desktop (`role::check` refused it
            // from a Mobile and a Peer).
            // Turning Control on is a person's, like `control on` on this Host.
            ClientMsg::RingControl { change } => {
                let person = match change {
                    ottiri_protocol::peer::ControlChange::Set { .. } => {
                        let reg = d.reg.lock().unwrap();
                        super::rights_person::check(&reg, self.ingress, self.peer_pid)
                    }
                    _ => Ok(()),
                };
                let r = person.and_then(|()| super::peer_ops::ring_control(&d, change));
                reply(&self.ob, id, r.map_err(|e| e.wire()));
            }
            // A Desktop delivered a Control removal this Host owed another Host: a person's (an
            // agent must not clear its own debt).
            ClientMsg::TermControlRemoved {
                terminal,
                host,
                generation,
            } => {
                let person = {
                    let reg = d.reg.lock().unwrap();
                    super::rights_person::check(&reg, self.ingress, self.peer_pid)
                };
                let r = person.and_then(|()| {
                    super::peer_rights::control_removed(&d, terminal, &host, generation)
                });
                reply(&self.ob, id, r.map_err(|e| e.wire()));
            }
            // A Desktop is about to send this Host's Control generation to Host `host`: a
            // person's, checked against Control here under the registry lock.
            ClientMsg::TermControlSent {
                terminal,
                host,
                generation,
            } => {
                let person = {
                    let reg = d.reg.lock().unwrap();
                    super::rights_person::check(&reg, self.ingress, self.peer_pid)
                };
                let r = person.and_then(|()| {
                    super::peer_rights::control_sent(&d, terminal, &host, generation)
                });
                reply(&self.ob, id, r.map_err(|e| e.wire()));
            }
            ClientMsg::DesktopRingAdminResult { op, outcome } => {
                let r = super::ring_admin::result(&d, self.id, op, outcome).map(|()| Value::Null);
                reply(&self.ob, id, r);
            }
            ClientMsg::DesktopRingAdminCheck { op } => {
                let r = super::ring_admin::check(&d, self.id, op)
                    .map(|lease| json!({ "leaseMs": lease }))
                    .map_err(|e| e.wire());
                reply(&self.ob, id, r);
            }
            ClientMsg::DesktopOrigin { pid } => {
                let reg = d.reg.lock().unwrap();
                let r = super::rights_person::origin(&reg, self.ingress, self.peer_pid, pid)
                    .map(|inside| json!({ "inTerminal": inside }))
                    .map_err(|e| e.wire());
                drop(reg);
                reply(&self.ob, id, r);
            }
        }
    }
}

/// The answer to a Close whose save was put in place: success, also when its durability
/// could not be confirmed (logged): the Close has taken effect and is in the state file.
/// Close listed Terminal `t` (registry locked, not frozen, not already closing): an exited
/// one is removed, a live one marked closing and ended. Its rights end with it, on both
/// ends of every Link, in the same save; a save that did not take changes nothing.
/// `confirmed`: a person said that it may end although it is persistent.
pub(super) fn close_listed(
    d: &Arc<Daemon>,
    reg: &mut Registry,
    t: Arc<Terminal>,
    confirmed: bool,
) -> Result<Value, String> {
    let terminal = t.id;
    if t.persistent() && !confirmed {
        return Err(ottiri_protocol::msg::PERSISTENT.into());
    }
    let rights = t.rights();
    // The cleanup it owes other Hosts, durable before the close is.
    super::peer_rights::owe_before_close(d, reg, terminal, &rights)?;
    // The Links it ends: no write they allowed is left once this is answered.
    let fence = d.agent_ops.fence.change();
    if t.is_exited() {
        // Nothing left to signal; the pid may already be reused. A close that cannot
        // remove the record is refused.
        let undo = super::rights::on_closed(reg, terminal);
        reg.terminals.remove(&terminal);
        match d.commit_staged(reg, None, d.stage_settings()) {
            Err(SaveError::NotSaved(e)) => {
                reg.terminals.insert(terminal, t);
                undo.rollback();
                drop(fence);
                super::peer_rights::unowe(d, reg, terminal);
                Err(e)
            }
            r => {
                drop(fence);
                super::peer_rights::deliver_soon(d);
                d.touch_idle(reg);
                d.broadcast_terminals(reg);
                d.replies.closed(terminal);
                d.inbox.closed(terminal);
                d.attribution.forget(terminal);
                super::notices::closed(d, terminal, t.run);
                close_saved(terminal, r)
            }
        }
    } else {
        // The intent first, in the state file: a restart before the process has ended ends
        // it and does not start it again.
        t.set_close_intent(true);
        let undo = super::rights::on_closed(reg, terminal);
        match d.commit_staged(reg, None, d.stage_settings()) {
            Err(SaveError::NotSaved(e)) => {
                t.set_close_intent(false);
                undo.rollback();
                drop(fence);
                super::peer_rights::unowe(d, reg, terminal);
                Err(e)
            }
            r => {
                drop(fence);
                super::peer_rights::deliver_soon(d);
                if !undo.is_empty() {
                    d.broadcast_terminals(reg);
                }
                t.kill(d.cfg.kill_grace);
                // Its waiting replies are returned (`ended`) at once.
                d.replies.kick(terminal);
                close_saved(terminal, r)
            }
        }
    }
}

fn close_saved(terminal: Uuid, r: Result<(), SaveError>) -> Result<Value, String> {
    if let Err(e) = r {
        crate::log!(
            "WARN",
            "terminal {terminal} closed, but its save is not confirmed durable: {}",
            String::from(e)
        );
    }
    Ok(Value::Null)
}
