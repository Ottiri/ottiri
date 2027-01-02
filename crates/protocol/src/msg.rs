//! Kind-0 JSON messages. Every message is an object with a string `"t"` (its type); fields are
//! camelCase and unknown fields are ignored, so protocol changes stay additive.

use crate::build::BuildId;
use crate::frame::{encode_json, FrameError};
use crate::launch::LaunchSpec;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;
use uuid::Uuid;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub struct ProtocolRange {
    pub min: u32,
    pub max: u32,
}

impl fmt::Display for ProtocolRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.min, self.max)
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Hello {
    pub protocol: ProtocolRange,
    pub version: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Which build of `version` the sender is; `None` when unknown, and then not
    /// sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<BuildId>,
}

/// A Desktop → Host message. `id` lives on the envelope: when present the Host answers with
/// `res`; when absent (the Desktop's choice for high-rate `term.input`/`term.resize`) it does
/// not.
#[derive(Clone, PartialEq, Debug)]
pub struct Inbound {
    pub id: Option<u64>,
    pub msg: ClientMsg,
}

/// The longest `term.attended` lease a Daemon accepts; a longer `ttlMs` is cut to it.
pub const ATTENDED_MAX_TTL_MS: u64 = 120_000;
/// The most Terminals one `term.attended` set names; the rest are ignored.
pub const ATTENDED_MAX_TERMINALS: usize = 64;

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(tag = "t")]
pub enum ClientMsg {
    #[serde(rename = "hello")]
    Hello(Hello),
    #[serde(rename = "call")]
    Call {
        method: String,
        #[serde(default)]
        params: Value,
    },
    /// Start a Terminal. Answered with [`OpenReply`]; with `adoptExisting` (capability
    /// `term.open-existing`) the answer may name the Terminal that already runs the session.
    #[serde(rename = "term.open")]
    TermOpen { spec: OpenSpec },
    #[serde(rename = "term.attach")]
    TermAttach { terminal: Uuid },
    #[serde(rename = "term.detach")]
    TermDetach { terminal: Uuid },
    #[serde(rename = "term.input")]
    TermInput {
        terminal: Uuid,
        data: String,
        #[serde(
            default,
            rename = "handledCompletionId",
            skip_serializing_if = "Option::is_none",
            deserialize_with = "lenient"
        )]
        handled_completion_id: Option<Uuid>,
        /// Its number, to a Daemon with [`crate::cap::TYPED`]: one that it has is not written again.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "lenient"
        )]
        typed: Option<crate::typing::Stroke>,
    },
    /// How much of what the view `writer` typed has arrived, and what its keys would reach now.
    /// Answers [`crate::typing::Arrived`]. Gated on [`crate::cap::TYPED`].
    #[serde(rename = "term.typed")]
    TermTyped { terminal: Uuid, writer: Uuid },
    /// Best-effort shared handling of the exact observed completion, without input or resize.
    #[serde(rename = "term.input-handled", rename_all = "camelCase")]
    TermInputHandled { terminal: Uuid, completion_id: Uuid },
    /// The Terminals a person is attending on the sending Desktop (capability
    /// `term.attended`): a lease on this connection. `terminals` is the full current set and
    /// replaces the one sent before by the same `attendant`; the lease ends `ttlMs` from its
    /// arrival (the Daemon accepts at most [`ATTENDED_MAX_TTL_MS`]), with an empty set, with
    /// `ttlMs` 0, and when the connection closes. `attendant` names the Desktop process, so
    /// that Desktops sharing one connection (one Ring link serves every window's process)
    /// keep separate sets. Sent without an `id`. A Mobile never sends it and is refused.
    #[serde(rename = "term.attended", rename_all = "camelCase")]
    TermAttended {
        terminals: Vec<Uuid>,
        ttl_ms: u64,
        #[serde(default)]
        attendant: Uuid,
    },
    #[serde(rename = "term.resize")]
    TermResize {
        terminal: Uuid,
        cols: u16,
        rows: u16,
    },
    #[serde(rename = "term.close")]
    TermClose { terminal: Uuid },
    /// End a Terminal after a person confirmed that a persistent one may end (capability
    /// `term.persistent`). It also ends one whose mark was removed meanwhile.
    #[serde(rename = "term.end-persistent")]
    TermEndPersistent { terminal: Uuid },
    /// Patch metadata; null removes a key. Reserved `customTitle` is validated and durably
    /// saved, including equal-value retries. It is refused on `term.open`. A Mobile may send
    /// only a rename or clear of a Terminal it sees (no session id, `meta` exactly
    /// `{customTitle: string|null}`, capability `term.custom-title.mobile`); anything else is
    /// refused for Mobile. See [`crate::terminal_meta`] and [`crate::CUSTOM_TITLE_NOT_DURABLE`].
    #[serde(rename = "term.update", rename_all = "camelCase")]
    TermUpdate {
        terminal: Uuid,
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        meta: Option<Map<String, Value>>,
    },
    /// End the Terminal's process (if it still runs) and start it again under the same UUID
    /// with its settings changed, resuming its session. Gated on the `term.relaunch`
    /// capability. Each setting is optional: absent keeps the Terminal's value, present
    /// replaces it (`startupParameters: []` clears them). A request with neither is refused
    /// by the Daemon. A Terminal whose process ended by itself may be relaunched too.
    #[serde(rename = "term.relaunch", rename_all = "camelCase")]
    TermRelaunch {
        terminal: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skip_permissions: Option<bool>,
        /// Startup Parameters, see [`crate::startup_params`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        startup_parameters: Option<Vec<String>>,
    },
    /// An agent hook reporting the Agent Status of the Terminal it runs in. Sent by the hook
    /// client on the Host itself (`ottirid event`, or the Desktop executable for Local Host
    /// Terminals), never by a Desktop's UI. `run` names the Terminal's process (a Relaunch
    /// or restore starts a new run): a report for an older run is refused. Gated on the
    /// `agent.status` capability.
    ///
    /// `sessionId` is the agent's own session id when its hook reports one (Codex's
    /// `thread-id` from its notify payload, Claude Code's `session_id`, the session Pi is
    /// in). The Daemon validates it against the agent's session storage and links the
    /// Terminal to it. Additive: older senders omit it.
    ///
    /// `sessionReason`, `sessionIncarnation` and `sessionSeq` come with Pi's reports: why Pi
    /// entered the session (`startup`, `reload`, `new`, `resume`, `fork`), a random id of the
    /// Pi process and a number that only grows within it, so the Daemon refuses a report
    /// older than one it accepted from that process. `linkOnly`: the report names the
    /// session only and never changes the Agent Status (Claude Code's `SessionStart`);
    /// `status` is then ignored. `sessionCwd`: the working directory the agent reported with
    /// a link-only report; the Daemon requires it to be the Terminal's.
    #[serde(rename = "term.event", rename_all = "camelCase")]
    TermEvent {
        terminal: Uuid,
        #[serde(default)]
        run: u64,
        status: AgentStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_incarnation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_seq: Option<u64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        link_only: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_cwd: Option<String>,
        /// What still runs in the background after the turn that ended (Claude Code's `Stop`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        background: Vec<BackgroundTask>,
        /// A subagent reports, not the session's own turn.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        aside: bool,
        /// What the agent's own record says of the turn. Older hook clients do not say it.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "lenient"
        )]
        turn: Option<TurnFacts>,
    },
    /// A program in Terminal `terminal` (process `run`) asks to open `url` (capability
    /// `term.open-url`). Sent by the Daemon's `BROWSER` helper (`ottirid open-url`)
    /// over the local socket, never by a Desktop's UI, a Relay peer or a Mobile. The Daemon
    /// answers once it has queued [`ServerMsg::TermOpenUrl`] for the Desktop connection
    /// attending that Terminal, and refuses an older run, a URL that
    /// [`crate::link::checked_url`] refuses and a Terminal nobody attends.
    #[serde(rename = "term.open-url")]
    TermOpenUrl {
        terminal: Uuid,
        run: u64,
        url: String,
    },
    /// The user saw notice `notice` of `terminal` (capability `notice`, [`crate::notice`]): no
    /// device shows a notification of it any more. `done`: what the agent needed is dealt with.
    /// Answered with `ok` also for a notice that is gone, so a device can send it again and late.
    /// From a Desktop and a Mobile.
    #[serde(rename = "notice.seen")]
    NoticeSeen {
        terminal: Uuid,
        notice: Uuid,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        done: bool,
    },
    /// This Host's Ring identity: its public keys and name, and its membership if it has
    /// one. Creates the keys on first use; the private keys never leave the Host. Desktop
    /// only; gated on the `ring` capability.
    #[serde(rename = "ring.identity")]
    RingIdentity,
    /// A Mobile's push registration (over its session): the Push Gateway's opaque `blob`
    /// (`opb1.…`), the X25519 `sealKey` pushes are sealed to (b64u; never the Mobile's
    /// session key), and which Agent Status changes push. Replaces the Mobile's previous
    /// registration. Mobile only; gated on the `push` capability.
    #[serde(rename = "push.register", rename_all = "camelCase")]
    PushRegister {
        blob: String,
        seal_key: String,
        triggers: PushTriggers,
    },
    /// Forget this Mobile's push registration. Mobile only; gated on `push`.
    #[serde(rename = "push.unregister")]
    PushUnregister,
    /// Follow the conversation of agent Terminal `terminal` (a direct Claude or Codex): the
    /// `res` is its newest [`SessionPage`] of at most `limit` entries ([`CHAT_PAGE_DEFAULT`],
    /// at most [`CHAT_PAGE_MAX`]), then `session.append` messages carry what is added. Replaces
    /// this connection's earlier subscription to the same Terminal. Gated on the
    /// `session.stream` capability.
    #[serde(rename = "session.subscribe")]
    SessionSubscribe {
        terminal: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// The entries before `before` (a cursor from a page or a reset) of generation `gen` of
    /// this connection's subscription to `terminal`: an older [`SessionPage`]. Refused with
    /// [`SESSION_CHANGED`] once the subscription has moved to another generation.
    #[serde(rename = "session.page")]
    SessionPage {
        terminal: Uuid,
        gen: u64,
        before: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// End this connection's subscription to `terminal`; no `session.append` for it follows
    /// the `res`. Answers `null` also when there was none.
    #[serde(rename = "session.unsubscribe")]
    SessionUnsubscribe { terminal: Uuid },
    /// Answer agent Terminal `terminal`'s current [`PermissionPrompt`] `prompt` with its
    /// option `option` (0-based, in the order listed): the Daemon types that option's key into
    /// the Terminal, without taking the Terminal's size. Answers `null`; [`PROMPT_ANSWERED`]
    /// when `prompt` is no longer the current prompt (someone answered or typed at it first,
    /// or it went away), [`PROMPT_NO_OPTION`] when it has no such option (a text-only prompt
    /// has none). Gated on the `agent.prompt` capability.
    #[serde(rename = "term.answer")]
    TermAnswer {
        terminal: Uuid,
        prompt: u64,
        option: u32,
    },
    /// Stop the turn that the agent of Terminal `terminal` works on: the Daemon types Esc,
    /// without taking the Terminal's size. `status_at_ms` is the `statusAtMs` of the working
    /// status the person saw; a later one of the same turn does not matter. Refused with
    /// [`STOP_NOT_WORKING`] when that work is over (nothing is typed into a later turn, a prompt
    /// or an idle agent), with [`STOP_NOT_NOW`] when the screen shows something over the
    /// agent's input that Esc would close instead. Answers `null` once the key is queued; the
    /// status and the conversation tell the rest. Messages that wait in the agent are its next
    /// turn. Gated on the `term.stop` capability.
    #[serde(rename = "term.stop", rename_all = "camelCase")]
    TermStop { terminal: Uuid, status_at_ms: u64 },
    /// The skills and own commands that agent Terminal `terminal` offers in its folder, for the
    /// completion in the Conversation. Answers a list of [`AgentCommand`]; it is empty for an
    /// agent without any. Gated on the `term.commands` capability.
    #[serde(rename = "term.commands")]
    TermCommands { terminal: Uuid },
    /// Reply to agent Terminal `terminal` from the Chat View: the Daemon
    /// holds the reply in the Terminal's reply queue and types it (`text`, checked and
    /// normalized by [`submit_text`]) into the agent's chat composer as one bracketed paste,
    /// then Enter after a short pause, as soon as a settled screen shows the composer with
    /// bracketed paste on and the agent does not need you. It never takes the Terminal's
    /// size. Only for a direct agent that takes replies ([`SUBMIT_NOT_CHAT`]).
    ///
    /// `reply` is the sender's own id for this reply: a repeated `term.submit` with an id the
    /// Daemon still knows types nothing and answers that reply's current state (the dedup
    /// horizon: at most 64 finished replies per Terminal, for an hour, until it is closed).
    ///
    /// Answered at admission with [`SubmitAccepted`] (`{"state":"queued"}`), or refused when
    /// nothing will be typed: [`SUBMIT_NEEDS_YOU`] while the agent needs you or a prompt is
    /// current or on screen, `terminal has exited`, [`SUBMIT_NOT_CHAT`],
    /// [`SUBMIT_UNSUPPORTED`], [`SUBMIT_NO_NONBLOCK`], [`SUBMIT_STUCK`],
    /// [`SUBMIT_QUEUE_FULL`] (more than [`SUBMIT_QUEUE_MAX`] waiting), and the text and
    /// file rules. Every later change of the reply's
    /// [`ReplyState`] is sent as [`ServerMsg::TermSubmitState`] to each Mobile that sees the
    /// Terminal, after this answer; anyone may ask with [`ClientMsg::TermSubmitStatus`].
    /// Readiness is checked again before every write of the paste and before Enter, and held
    /// through that write; once any byte was written the reply is never typed again.
    /// Gated on the `term.submit` capability.
    ///
    /// `files` (capability `term.submit-files`; an older Daemon ignores the field) are paths
    /// `save_dropped_file` returned on this Host, at most [`SUBMIT_MAX_FILES`]: each must be a
    /// regular file directly in the Daemon's drop directory ([`SUBMIT_NOT_DROPPED`]). Before
    /// the text, each is typed as a bracketed paste of its own (the path alone, quoted when it
    /// has whitespace or quotes, as the agents read a pasted path), then, once the agent's
    /// composer shows the image attached (`[Image #n]`), a space, in the same reply: one
    /// readiness-held delivery, one Enter. A file not shown attached in time ends the reply
    /// `unconfirmed`, with no Enter. With files, `text` may be blank ([`submit_reply`]), and
    /// then only the paths are typed. The files stay out of the drop sweep until the reply's
    /// final state, and for a grace after it.
    #[serde(rename = "term.submit")]
    TermSubmit {
        terminal: Uuid,
        reply: Uuid,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
        #[serde(
            default,
            rename = "handledCompletionId",
            skip_serializing_if = "Option::is_none",
            deserialize_with = "lenient"
        )]
        handled_completion_id: Option<Uuid>,
    },
    /// The current states of replies `replies` (at most [`SUBMIT_STATUS_MAX`]) to Terminal
    /// `terminal`, as [`ReplyStatusEntry`]s in the order asked. A reply the Daemon does not
    /// know (never sent, past the dedup horizon, the Daemon restarted, the Terminal closed)
    /// is [`ReplyState::Unknown`]. A Mobile asks after every new session; a Desktop polls.
    #[serde(rename = "term.submit-status")]
    TermSubmitStatus { terminal: Uuid, replies: Vec<Uuid> },
    /// Take reply `reply` back while it is still queued: answered with its state after the
    /// call ([`SubmitAccepted`]): `returned` with reason `cancelled` when it was queued (and a
    /// [`ServerMsg::TermSubmitState`] says so), else the state it has (a reply being typed
    /// or sent stays as it is; `unknown` when not known).
    #[serde(rename = "term.submit-cancel")]
    TermSubmitCancel { terminal: Uuid, reply: Uuid },
    /// An operation of the agent surface (ADR-0012, capability `agent.control`): sent only on
    /// a connection whose hello lists [`crate::cap::AGENT_SURFACE`], by `ottirid mcp`
    /// on this Host's local socket. `caller` is the Terminal the caller's
    /// environment names; absent for the user. Answered with the operation's result or
    /// `<code>: <message>` ([`crate::agent_control::AgentError`]).
    #[serde(rename = "agent.op")]
    AgentOp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller: Option<crate::agent_control::CallerClaim>,
        #[serde(flatten)]
        op: crate::agent_control::AgentOp,
    },
    /// A person at this Desktop changes Terminal `terminal`'s rights (ADR-0012, capability
    /// `agent.control`): answered with its [`crate::agent_control::TerminalRights`].
    /// Desktop only.
    #[serde(rename = "term.rights")]
    TermRights {
        terminal: Uuid,
        change: crate::agent_control::RightsChange,
    },
    /// Terminal `terminal`'s rights as the Daemon holds them now
    /// ([`crate::peer::RightsRead`], capability [`crate::cap::TERM_RIGHTS_READ`]). Desktop;
    /// Mobile for a Terminal it sees.
    #[serde(rename = "term.rights.read")]
    TermRightsRead { terminal: Uuid },
    /// On the holder's Host H: a Desktop delivered the Control removal H owed Host `host` for
    /// Terminal `terminal` (`ring.control remove` there answered `applied`, `unchanged` or
    /// `stale`), up to generation `generation`; H stops owing it
    /// ([`crate::peer::HeldControl::owed`], capability [`crate::cap::TERM_CONTROL_DEBT`]).
    /// Desktop only. Answers `{"cleared": bool}`.
    #[serde(rename = "term.control.removed")]
    TermControlRemoved {
        terminal: Uuid,
        host: String,
        generation: u64,
    },
    /// On the holder's Host H, before a Desktop sends `ring.control set` of Terminal
    /// `terminal`'s Control at `generation` to Host `host`: refused unless Control is on here
    /// at exactly that generation and `host` is a Daemon member here, so a later Off or Close
    /// owes `host` its removal (capability [`crate::cap::TERM_CONTROL_DEBT`]). Desktop only,
    /// person-only. Answers `{"registered": true}`.
    #[serde(rename = "term.control.sent")]
    TermControlSent {
        terminal: Uuid,
        host: String,
        generation: u64,
    },
    /// An agent operation a Daemon H forwards to this Daemon G for one of H's Terminals
    /// (ADR-0012 "Daemons meet as Peers", capability [`crate::cap::AGENT_PEER`]): sent only on
    /// a Peer connection, a Relay session H opened to G. H is the session's Roster member,
    /// never a field. `caller` absent (or `null`): the user on H, who may only list. `write`:
    /// the condition of a `link-add` / `link-remove` ([`crate::peer::PeerWrite`]). Answered
    /// like `agent.op`.
    #[serde(rename = "peer.op")]
    PeerOp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller: Option<crate::peer::PeerCaller>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        write: Option<crate::peer::PeerWrite>,
        #[serde(flatten)]
        op: crate::agent_control::AgentOp,
    },
    /// H's Terminals `terminals` were closed (Peer connection only): G drops the Links they
    /// held to its Terminals (`links`) and its record of their Control (`control`). Only
    /// Terminals of the session's member are touched. Answered with [`crate::peer::Forgot`].
    #[serde(rename = "peer.forget")]
    PeerForget {
        terminals: Vec<Uuid>,
        #[serde(default)]
        control: bool,
        #[serde(default)]
        links: bool,
    },
    /// The Links G authorizes whose holder is on the calling Host (Peer connection only),
    /// for the holders `holders` (empty: all of them). Answered with
    /// [`crate::peer::PeerLinkList`].
    #[serde(rename = "peer.links")]
    PeerLinks {
        #[serde(default)]
        holders: Vec<Uuid>,
    },
    /// A person at this Desktop changes or lists Control of Terminals on other Hosts as this
    /// Daemon knows it (Desktop role only). Answered with [`crate::peer::ControlAnswer`]
    /// (`set`, `remove`) or [`crate::peer::ControlHolders`] (`list`).
    #[serde(rename = "ring.control")]
    RingControl { change: crate::peer::ControlChange },
    /// Whether local process `pid` runs inside one of this Host's Terminals:
    /// asked by the Desktop window that serves other windows (the Host broker) before it
    /// forwards a change only a person may make for one of them. Answered
    /// `{"inTerminal": bool}`, or `caller_unverified: …` when it cannot be told. Only on a
    /// local Desktop connection that is itself outside every Terminal; capability
    /// `agent.control`.
    #[serde(rename = "desktop.origin")]
    DesktopOrigin { pid: u32 },
    /// A Desktop's answer to `desktop.ring-admin-nonce` or `desktop.ring-admin` for
    /// operation `op`: accepted only from the connection that was asked, for that
    /// op, of the kind expected, once. Answered `null`.
    #[serde(rename = "desktop.ring-admin-result")]
    DesktopRingAdminResult {
        op: Uuid,
        outcome: crate::ring_admin::RingAdminOutcome,
    },
    /// Right before it publishes the Roster that removes a device for operation `op` (and
    /// before every retry after a conflict), the Desktop asks the Daemon whether the removal
    /// still stands: the person's grant, the requester's run and Control, the deadline.
    /// Answered `null`, or `<code>: <message>` (`expired`, `caller_stale_run`, `no_right`,
    /// `not_found`); the Desktop then publishes nothing.
    #[serde(rename = "desktop.ring-admin-check")]
    DesktopRingAdminCheck { op: Uuid },
}

/// Where a Chat View reply is ([`ClientMsg::TermSubmit`]), tagged `state`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum ReplyState {
    /// Waiting in the Terminal's reply queue until the agent can take it.
    Queued,
    /// Being typed: handed to the Terminal's input; it ends `sent`, `unconfirmed` or (when
    /// nothing was written) `queued` again or `returned`.
    Typing,
    /// Paste and Enter were written.
    Sent,
    /// Part of it was written but Enter was not: the text may wait in the agent's composer.
    /// Never typed again.
    Unconfirmed,
    /// Not typed, and never will be: `reason` says why.
    Returned { reason: ReturnReason },
    /// The Daemon does not know the reply (status answers and cancel only).
    Unknown,
}

impl ReplyState {
    /// Whether the reply will not change any more (`unknown` included).
    pub fn is_final(&self) -> bool {
        !matches!(self, ReplyState::Queued | ReplyState::Typing)
    }
}

/// Why a reply was [`ReplyState::Returned`].
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum ReturnReason {
    /// The agent began needing you (needs-you, a Permission Prompt current or on screen):
    /// Enter would answer it.
    NeedsYou,
    /// The Terminal exited or was closed, or a Relaunch failed and left it ended.
    Ended,
    /// It waited for the wait bound (30 minutes).
    Expired,
    /// The agent's composer did not show: its Agent Status said it was not working, without
    /// a settled composer, for the idle bound (20 s); or an earlier reply is `unconfirmed`.
    NotReady,
    /// Taken back with [`ClientMsg::TermSubmitCancel`].
    Cancelled,
    /// The Daemon stopped or updated while it waited (best effort; its queue is in memory).
    Stopping,
    /// The Terminal's input is stuck or cannot be written without blocking.
    Stuck,
    /// A reason this side does not know.
    #[serde(other)]
    Other,
}

/// The answer to `term.submit` and `term.submit-cancel`: the reply's state, flattened
/// (`{"state":"queued"}`).
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct SubmitAccepted {
    #[serde(flatten)]
    pub state: ReplyState,
}

/// One entry of a `term.commands` answer.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct AgentCommand {
    /// What it is called: `tidy`, `plugin:tidy`.
    pub name: String,
    /// What the agent takes for it at the start of a message: `/tidy`, or `$tidy` for Codex.
    pub text: String,
    /// What it says about itself, in one line. It can be empty.
    #[serde(default)]
    pub about: String,
    /// What it does shows only in the agent's terminal.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_terminal: bool,
}

/// One reply's state in a `term.submit-status` answer: `{"reply":…,"state":…}`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct ReplyStatusEntry {
    pub reply: Uuid,
    #[serde(flatten)]
    pub state: ReplyState,
}

/// The most replies one Terminal holds waiting (queued or being typed).
pub const SUBMIT_QUEUE_MAX: usize = 8;
/// The most replies one `term.submit-status` asks about.
pub const SUBMIT_STATUS_MAX: usize = 16;
/// The refusal of a `term.submit` while [`SUBMIT_QUEUE_MAX`] replies wait for the
/// Terminal. Nothing was queued.
pub const SUBMIT_QUEUE_FULL: &str = "too many replies waiting";
/// The refusal of a `term.submit-status` asking about more than [`SUBMIT_STATUS_MAX`]
/// replies.
pub const SUBMIT_STATUS_TOO_MANY: &str = "too many replies asked";

/// The most files one `term.submit` carries.
pub const SUBMIT_MAX_FILES: usize = 4;
/// The refusal of a `term.submit` with more than [`SUBMIT_MAX_FILES`] files. Nothing was
/// typed.
pub const SUBMIT_TOO_MANY_FILES: &str = "too many files";
/// The refusal of a `term.submit` whose file is not one `save_dropped_file` saved on this
/// Host (not a regular file directly in its drop directory, gone, or a path that cannot be
/// typed). Nothing was typed.
pub const SUBMIT_NOT_DROPPED: &str = "not a dropped file";
/// The largest file a Mobile may save with `save_dropped_file` (decoded), and only with an
/// image name (`.jpg`, `.jpeg`, `.png`); a Desktop's limit is the core's 25 MiB.
pub const MOBILE_DROP_MAX_BYTES: usize = 4 * 1024 * 1024;
/// The image name endings a Mobile's `save_dropped_file` accepts (ASCII case-insensitive).
pub const MOBILE_DROP_EXTENSIONS: &[&str] = &[".jpg", ".jpeg", ".png"];

/// The longest reply a `term.submit` carries, in bytes of UTF-8 after [`submit_text`]
/// normalized it.
pub const SUBMIT_MAX_BYTES: usize = 16 * 1024;
/// The refusal of a `term.submit` while the agent needs you: its Agent Status is needs-you,
/// a Permission Prompt is current, or one is on its screen. Nothing was typed; Enter would
/// answer the prompt. (A reply that already waits is returned with
/// [`ReturnReason::NeedsYou`] instead.)
pub const SUBMIT_NEEDS_YOU: &str = "agent needs you";
/// The refusal of a `term.submit` to a Terminal that is not a direct Claude Code or Codex
/// chat (a shell, another agent).
pub const SUBMIT_NOT_CHAT: &str = "not a chat terminal";
/// The refusal of a `term.submit` by a Host that does not offer it (no `term.submit`
/// capability). Nothing was typed.
pub const SUBMIT_UNSUPPORTED: &str = "replies are not supported on this host";
/// The refusal of a `term.submit` to a Terminal whose input cannot be written without
/// blocking (the Daemon could not get a descriptor for that), so a reply would not be checked
/// at the moment it is written. Nothing was typed; the Terminal View still works.
pub const SUBMIT_NO_NONBLOCK: &str = "terminal input does not take replies";
/// The refusal of a `term.submit` to a Terminal where an earlier reply was stopped and its
/// bracketed paste could not be completed in time: the agent may still be reading a paste.
/// Nothing was typed; the Terminal View still works.
pub const SUBMIT_STUCK: &str = "terminal input is stuck";
/// The Daemon's text for a reply whose outcome is unknown ([`ReplyState::Unconfirmed`], in
/// its log): the paste may have reached the agent but Enter was not typed. Never an answer.
pub const SUBMIT_UNCONFIRMED: &str = "reply pasted but not submitted";

/// The answer to `term.close` for a persistent Terminal. A client that does not know the mark
/// shows it as it is.
pub const PERSISTENT: &str =
    "this session is marked as persistent; a person has to confirm that it may end, in an up-to-date Ottiri";
/// The refusal of a `term.open` that resumes an agent session another listed Terminal runs
/// (capability `term.open-existing`): the client did not set `adoptExisting`, it may not see
/// that Terminal, or the open carries a first message. Nothing was started. A client that may
/// see that Terminal gets its UUID after `": "`. Never contains "already exists" (that names a
/// reused Terminal UUID).
pub const SESSION_OPEN: &str = "session is open in another terminal";
/// The refusal of a `term.open` that resumes an agent session whose Terminal is being closed
/// (capability `term.open-existing`). Nothing was started; retry once it has left the list.
pub const SESSION_CLOSING: &str = "session is still closing; try again";

/// The answer to a `term.open`. A Daemon without capability `term.open-existing` answers
/// only `pid`, which reads as `terminal: None, existed: false`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct OpenReply {
    /// The process id of the Terminal's agent or shell (`None` once it has exited).
    pub pid: Option<u32>,
    /// The Terminal that runs the spec: the requested one, or (`existed`) the listed Terminal
    /// that already runs its agent session.
    #[serde(default)]
    pub terminal: Option<Uuid>,
    /// Nothing was started: `terminal` already ran this agent session (only with
    /// `adoptExisting`).
    #[serde(default)]
    pub existed: bool,
    /// The state file holding the new Terminal was put in place but could not be confirmed
    /// durable: the Terminal runs and is listed,
    /// and a restart may or may not bring it back. Omitted when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub save_uncertain: bool,
}

/// Why [`submit_text`] refused a reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitTextError {
    /// Empty or only whitespace.
    Blank,
    /// Over [`SUBMIT_MAX_BYTES`] once normalized.
    TooLong,
    /// A control character other than newline and tab (ESC, NUL, DEL, C1…).
    Control,
}

impl fmt::Display for SubmitTextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SubmitTextError::Blank => "reply is blank",
            SubmitTextError::TooLong => "reply is too long",
            SubmitTextError::Control => "reply contains control characters",
        })
    }
}

/// A `term.submit` reply as it is typed: `\r\n` and lone `\r` become `\n`. Refused when it
/// is blank, longer than [`SUBMIT_MAX_BYTES`], or contains a C0 control other than `\n` and
/// `\t`, DEL or a C1 control, so no text can end the bracketed paste early (`ESC [201~`) or
/// type a key. Both the Daemon and the Mobile apply it.
pub fn submit_text(s: &str) -> Result<String, SubmitTextError> {
    let text = s.replace("\r\n", "\n").replace('\r', "\n");
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(SubmitTextError::Control);
    }
    if text.trim().is_empty() {
        return Err(SubmitTextError::Blank);
    }
    if text.len() > SUBMIT_MAX_BYTES {
        return Err(SubmitTextError::TooLong);
    }
    Ok(text)
}

/// A `term.submit`'s text when it carries `files` files: as [`submit_text`], except that
/// with at least one file a blank text is no caption (`None`) rather than refused. Too many
/// files is [`SUBMIT_TOO_MANY_FILES`], checked by the caller.
pub fn submit_reply(s: &str, files: usize) -> Result<Option<String>, SubmitTextError> {
    match submit_text(s) {
        Err(SubmitTextError::Blank) if files > 0 => Ok(None),
        r => r.map(Some),
    }
}

/// The refusal of a `term.answer` whose prompt is no longer the Terminal's current one: it
/// was answered (at a Desktop, another Mobile, or by typing at it), or it went away.
pub const PROMPT_ANSWERED: &str = "already answered";
/// The refusal of a `term.answer` naming an option the prompt does not have (a text-only
/// prompt has none).
pub const PROMPT_NO_OPTION: &str = "no such option";

/// The refusal of a `term.stop` whose turn is over, or of an agent that waits for the person.
pub const STOP_NOT_WORKING: &str = "the agent is not working on that any more";
/// The refusal of a `term.stop` while the agent's input is not on its screen.
pub const STOP_NOT_NOW: &str = "the agent shows something else; stop it in the terminal";

/// The most characters (Unicode scalar values) of a [`PermissionPrompt`]'s text.
pub const PROMPT_TEXT_MAX_CHARS: usize = 500;
/// The most options a [`PermissionPrompt`] lists (one key each: `1` to `9`).
pub const PROMPT_OPTIONS_MAX: usize = 9;
/// The most characters of one [`PromptOption`]'s label.
pub const PROMPT_OPTION_MAX_CHARS: usize = 100;

/// A Permission Prompt an agent Terminal shows, read from its screen (capability
/// `agent.prompt`).
///
/// `id` identifies this showing of the prompt and fences answers: a `term.answer` must name
/// it. It is assigned by the Daemon, strictly increases per Terminal (across Relaunches and
/// Daemon restarts too, whatever the clock does), is never reused, and stays below 2^53.
/// A prompt read again unchanged keeps its id; one published again after an ignored answer
/// gets a new one.
///
/// `options: []` is a text-only prompt: the Daemon saw that the agent needs you but could not
/// read options it could safely answer; `text` is the bottom of the screen, and the user
/// answers in the Terminal View. Text and labels never contain control characters.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PermissionPrompt {
    pub id: u64,
    pub text: String,
    pub options: Vec<PromptOption>,
}

impl PermissionPrompt {
    /// It has options, so that it can be answered without the Terminal View.
    pub fn answerable(prompt: Option<&Self>) -> bool {
        prompt.is_some_and(|it| !it.options.is_empty())
    }
}

/// One answer a [`PermissionPrompt`] offers, as its TUI labels it (key hints such as `(esc)`
/// removed).
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PromptOption {
    pub label: String,
}

/// The refusal of a `session.page` for a generation the subscription has left (a reset
/// follows or has already been sent).
pub const SESSION_CHANGED: &str = "session changed";
/// The refusal of a `session.page` without a subscription to that Terminal.
pub const NOT_SUBSCRIBED: &str = "not subscribed";
/// The refusal of a `session.subscribe` for a Terminal whose agent has no session stream
/// (anything but a direct Claude or Codex).
pub const NO_SESSION_STREAM: &str = "no session stream for this agent";

/// Entries a page or append carries by default and at most.
pub const CHAT_PAGE_DEFAULT: u32 = 50;
pub const CHAT_PAGE_MAX: u32 = 200;
/// The most bytes one page or append message takes, serialized as a frame: a `res` carrying
/// a [`SessionPage`], or a `session.append`. One entry alone always fits.
pub const CHAT_PAGE_MAX_BYTES: usize = 256 * 1024;
/// The most characters (Unicode scalar values) of a user or agent text.
pub const CHAT_TEXT_MAX_CHARS: usize = 32 * 1024;
/// The most characters of a tool call's input (compact JSON or raw text).
pub const CHAT_TOOL_INPUT_MAX_CHARS: usize = 4096;
/// The most characters of a tool result's text.
pub const CHAT_TOOL_RESULT_MAX_CHARS: usize = 4096;
/// The most characters of a tool's name and of a call id.
pub const CHAT_TOOL_NAME_MAX_CHARS: usize = 128;
/// The most characters of a tool call's one-line summary.
pub const CHAT_TOOL_SUMMARY_MAX_CHARS: usize = 200;
/// The most characters of a [`Step`]'s `target`, and of its `about`.
pub const CHAT_STEP_TEXT_MAX_CHARS: usize = 400;

fn is_false(b: &bool) -> bool {
    !*b
}

/// One item of an agent conversation, as read from the agent's session. Text is cut at a
/// character boundary to its cap, with `truncated` set; nothing is ever HTML.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ChatItem {
    /// What the user typed (a slash command as `/name args`; an image as `[image]`). `from`:
    /// the Daemon typed it for an agent or `ottirid mcp` (ADR-0012); `text` still begins with
    /// the sender line it typed (for a Mobile, one naming a Terminal it is not shown reads
    /// [`crate::agent_control::SENDER_LINE_OTHER`]). Absent for what a person typed.
    User {
        text: String,
        #[serde(default, skip_serializing_if = "is_false")]
        truncated: bool,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::agent_control::lenient_sender"
        )]
        from: Option<crate::agent_control::ChatSender>,
    },
    /// The agent's reply text (Markdown as the agent wrote it).
    Agent {
        text: String,
        #[serde(default, skip_serializing_if = "is_false")]
        truncated: bool,
    },
    /// The agent called a tool. `call` pairs it with its [`ChatItem::ToolResult`]; `summary`
    /// is one line (a command, a path, a pattern…); `input` the arguments, cut to
    /// [`CHAT_TOOL_INPUT_MAX_CHARS`] (`truncated`).
    ToolCall {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<String>,
        name: String,
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        truncated: bool,
        /// The same call for people. Absent from a Daemon before 0.3.12, and when this side does
        /// not know the kind.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "lenient"
        )]
        step: Option<Step>,
    },
    /// A command that the agent ran did not succeed. Codex notes that apart from the call, and
    /// names no call: it belongs to the newest call before it that holds `command` (one line,
    /// at most [`CHAT_STEP_TEXT_MAX_CHARS`]), else to the newest call before it. A client that
    /// does not know this kind skips it.
    CommandFailed { command: String },
    /// The agent replaced what came before by a summary of its own, to make room. Nobody said
    /// this. `summary` is empty when the agent keeps it to itself. A client that does not know
    /// this kind skips it.
    Compacted {
        summary: String,
        #[serde(default, skip_serializing_if = "is_false")]
        truncated: bool,
    },
    /// A tool's output, cut to [`CHAT_TOOL_RESULT_MAX_CHARS`]; `error` when the tool failed.
    /// `declined`: it did not run, or not to its end, because the person said no or stopped it.
    ToolResult {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<String>,
        text: String,
        #[serde(default, skip_serializing_if = "is_false")]
        error: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        truncated: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        declined: bool,
    },
}

/// What a tool call does, in terms that every agent shares.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub kind: StepKind,
    /// The files (whole paths, `, ` between them), the command on one line, the words searched
    /// for, the address, or the name of another tool.
    pub target: String,
    /// What the agent said that it is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// How many lines an `edit` or `write` adds and removes. The call's `input` is then the
    /// change itself: each line starts with `+`, `-` or a space, or with `@` for the file or
    /// place that follows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<u32>,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum StepKind {
    Read,
    Search,
    Run,
    Edit,
    Write,
    /// Opened a web page.
    Web,
    WebSearch,
    /// Gave work to another agent of its own.
    Agent,
    /// Waited for something that runs.
    Wait,
    /// Wrote down its plan.
    Plan,
    /// Asked the person.
    Question,
    Other,
}

/// A [`ChatItem`] with its place in the conversation. `id` is unique within a subscription's
/// generation and stable across its pages and appends (`"<gen>:<offset>"`, or
/// `"<gen>:<offset>.<n>"` for the n-th item of one session line); `atMs` is when the agent
/// recorded it (Unix ms), if it did.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ChatEntry {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<u64>,
    #[serde(flatten)]
    pub item: ChatItem,
}

/// Chat entries: one this side cannot read (an unknown `kind` from a newer Daemon, a missing
/// field, not an object) is dropped, never the whole message.
fn lenient_chat_entries<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<ChatEntry>, D::Error> {
    let v = Option::<Vec<Value>>::deserialize(d)?;
    Ok(v.unwrap_or_default()
        .into_iter()
        .filter_map(|e| serde_json::from_value(e).ok())
        .collect())
}

/// A page of a conversation, oldest entry first: the answer to `session.subscribe` and
/// `session.page`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SessionPage {
    /// The subscription's generation; `session.page` names it.
    pub gen: u64,
    /// The agent session shown; `null` while the Terminal has none linked.
    pub session: Option<String>,
    #[serde(default, deserialize_with = "lenient_chat_entries")]
    pub items: Vec<ChatEntry>,
    /// An opaque cursor for the next older page (`session.page`'s `before`); absent at the
    /// start of the conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
}

// ── Past sessions (`call get_project_sessions`, capability `project.sessions`) ──

/// The most sessions one `get_project_sessions` page holds; `limit` is clamped to
/// `1..=PAST_SESSIONS_PAGE_MAX` (default [`PAST_SESSIONS_PAGE_DEFAULT`]).
pub const PAST_SESSIONS_PAGE_MAX: u32 = 200;
pub const PAST_SESSIONS_PAGE_DEFAULT: u32 = 50;
/// A [`PastSession`]'s `title` is at most this many characters.
pub const PAST_SESSION_TITLE_MAX_CHARS: usize = 200;
/// A [`PastSession`]'s `gitBranch` is at most this many characters.
pub const PAST_SESSION_BRANCH_MAX_CHARS: usize = 100;

/// Where the next `get_project_sessions` page starts: the last session of the page before.
/// Pages are ordered by `modifiedMs` (newest first), then `agent`, then `id`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PastSessionsCursor {
    pub modified_ms: u64,
    pub agent: String,
    pub id: String,
}

/// One past Claude Code or Codex session of a Project, as a Mobile lists it.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PastSession {
    pub id: String,
    /// `claude` or `codex`.
    pub agent: String,
    /// The session's name or first prompt, whitespace collapsed; empty when it has none.
    pub title: String,
    /// When the session's file last changed (Unix ms): the order and the time shown.
    pub modified_ms: u64,
    /// The prompts the user typed. A lower bound for a very large session, whose middle is
    /// not read.
    pub message_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
}

/// The answer to `get_project_sessions`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PastSessionsPage {
    pub sessions: Vec<PastSession>,
    /// The `before` of the next page; `null` on the last page.
    pub next: Option<PastSessionsCursor>,
}

impl PastSession {
    /// This session as the `before` of the page after it.
    pub fn cursor(&self) -> PastSessionsCursor {
        PastSessionsCursor {
            modified_ms: self.modified_ms,
            agent: self.agent.clone(),
            id: self.id.clone(),
        }
    }
}

/// Which Agent Status changes wake a Mobile. `needsYou` and `finished` are required.
/// `asksAccess` (capability `push.asks-access`): a Terminal asks for a right (ADR-0012).
/// Taken only from a connection whose hello lists [`crate::cap::PUSH_ASKS_ACCESS`]; absent,
/// and from any other connection, it is off, so an app that cannot read the status
/// `asks-access` is never sent it.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PushTriggers {
    pub needs_you: bool,
    pub finished: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub asks_access: bool,
}

/// What an agent Terminal is doing, as its agent's hooks report it.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum AgentStatus {
    Working,
    /// A Permission Prompt or another question blocks the turn.
    NeedsYou,
    /// The turn ended.
    Finished,
    /// The agent exited. Final for the run.
    Ended,
}

impl AgentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentStatus::Working => "working",
            AgentStatus::NeedsYou => "needs-you",
            AgentStatus::Finished => "finished",
            AgentStatus::Ended => "ended",
        }
    }

    pub fn parse(s: &str) -> Option<AgentStatus> {
        serde_json::from_value(Value::String(s.to_string())).ok()
    }
}

/// A background task of an agent, as its hook reports it.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundTask {
    pub id: String,
    /// `shell`, `monitor`, `subagent`, `workflow`, or one this side does not know.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// The most messages of each list in [`TurnFacts`]: the newest are kept.
pub const TURN_MESSAGES_MAX: usize = 20;

/// The most bytes of text in each list of [`TurnFacts`]: the newest messages are kept.
pub const TURN_TEXT_MAX_BYTES: usize = 128 * 1024;

/// What an agent's own record says of one of its turns (`term.event`). It goes from the hook
/// client to the Host of the same computer and no further: the Host compares the texts with the
/// fingerprints of the messages that it delivered and keeps none of them. Every field is absent
/// when the agent does not say it.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct TurnFacts {
    /// The agent's own id of the turn (Claude Code's `prompt_id`, Codex's `turn-id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// With "working": the message that the agent was handed. It can still wait for the next
    /// turn, so this is no proof that the turn reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// With "working": no message began the turn, but work that the agent had left running.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_itself: bool,
    /// With "finished": the messages that the turn has read, in order. Codex names those of the
    /// turns before as well. Absent: unknown, which is not the same as none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<Vec<String>>,
    /// With "finished": messages that the agent has and that this turn did not read. The next
    /// turn does, and no hook tells of its start.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<String>,
    /// With "finished": how the turn ended, when it was not by an answer.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub broke: Option<TurnBroke>,
}

/// How a turn ended that did not end by an answer.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum TurnBroke {
    /// By an error of the agent or its provider.
    Failed,
    /// By the user.
    Aborted,
}

/// The most characters of [`Background::label`].
pub const BACKGROUND_LABEL_MAX_CHARS: usize = 40;

/// What an agent left running when its turn ended.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Background {
    /// The agent waits for it and goes on after it: its status stays working. Otherwise it is
    /// something that stays on, such as a server, and the agent has finished.
    pub works: bool,
    /// A few words for the first of them, such as `cargo build`.
    pub label: String,
    /// How many more there are.
    #[serde(default)]
    pub more: u32,
}

/// Who wrote a [`LastLine`].
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum Speaker {
    User,
    Agent,
}

/// The newest user or agent text message of an agent Terminal's session: one line,
/// whitespace collapsed, at most [`LAST_LINE_MAX_CHARS`] characters. `sender`: a user
/// message the Daemon typed (ADR-0012), as on [`ChatItem::User`].
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct LastLine {
    pub from: Speaker,
    pub text: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_last_line_sender"
    )]
    pub sender: Option<LastLineSender>,
}

/// Who typed a [`LastLine`]'s message, and how many characters of `text` its sender line
/// takes with the space after it (`skip`; `0` when the text does not begin with it).
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct LastLineSender {
    #[serde(flatten)]
    pub from: crate::agent_control::ChatSender,
    pub skip: u32,
}

fn lenient_last_line_sender<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<LastLineSender>, D::Error> {
    let v = Option::<Value>::deserialize(d)?;
    Ok(v.filter(|v| !v.is_null()).map(|v| {
        serde_json::from_value(v.clone()).unwrap_or(LastLineSender {
            from: crate::agent_control::ChatSender::OtherAgent,
            skip: v.get("skip").and_then(Value::as_u64).unwrap_or(0) as u32,
        })
    }))
}

/// The most characters (Unicode scalar values) a [`LastLine`]'s text carries.
pub const LAST_LINE_MAX_CHARS: usize = 200;

/// An optional field that this side cannot read (a newer Daemon's) reads as absent, so that it
/// never fails the message around it, such as the whole `terminals` list.
fn lenient<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let v = Option::<Value>::deserialize(d)?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok()))
}

/// [`lenient`] for a flag: anything but `true` reads as unset.
fn lenient_flag<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(Value::deserialize(d)? == Value::Bool(true))
}

/// Every `t` a Desktop may send in protocol 1.
const CLIENT_TYPES: &[&str] = &[
    "hello",
    "call",
    "term.open",
    "term.attach",
    "term.detach",
    "term.input",
    "term.reply",
    "term.input-handled",
    "term.attended",
    "term.resize",
    "term.close",
    "term.end-persistent",
    "term.update",
    "term.relaunch",
    "daemon.upgrade",
    "daemon.upgrade-selected",
    "daemon.update-info",
    "daemon.stage-begin",
    "daemon.stage-chunk",
    "daemon.stage-commit",
    "daemon.stage-abort",
    "daemon.update-latest",
    "daemon.desktop-register",
    "daemon.desktop-apply",
    "daemon.update-commit",
    "desktop.update-result",
    "desktop.update-ack",
    "term.event",
    "term.open-url",
    "ring.identity",
    "push.register",
    "push.unregister",
    "session.subscribe",
    "session.page",
    "session.unsubscribe",
    "term.answer",
    "term.stop",
    "notice.seen",
    "term.commands",
    "term.typed",
    "term.submit",
    "term.submit-status",
    "term.submit-cancel",
    "agent.op",
    "term.rights",
    "peer.op",
    "peer.forget",
    "peer.links",
    "ring.control",
    "term.rights.read",
    "term.control.removed",
    "term.control.sent",
    "desktop.origin",
    "desktop.ring-admin-result",
    "desktop.ring-admin-check",
];

/// The longest `firstMessage` a `term.open` may carry, in bytes of UTF-8.
pub const FIRST_MESSAGE_MAX_BYTES: usize = 16 * 1024;

pub use crate::startup_params::{
    STARTUP_PARAMETERS_MAX, STARTUP_PARAMETER_MAX_BYTES, STARTUP_PARAMETER_REFUSED,
};

/// `term.open`'s spec: a launch spec plus the client-chosen UUID, initial size and opaque
/// display metadata (title, projectName, createdAt…).
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct OpenSpec {
    pub terminal: Uuid,
    #[serde(flatten)]
    pub launch: LaunchSpec,
    pub cols: u16,
    pub rows: u16,
    #[serde(default)]
    pub meta: Map<String, Value>,
    /// The prompt a new chat starts with (capability `term.first-message`). Open-time only:
    /// the Daemon passes it to this one launch and never persists, lists, restores or
    /// relaunches it. Only for a new direct Claude Code or Codex chat (no session to resume),
    /// at most [`FIRST_MESSAGE_MAX_BYTES`], not blank and without NUL; otherwise the open is
    /// refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_message: Option<String>,
    /// Gated on capability `term.open-existing`: when a listed Terminal already runs this
    /// spec's agent session, answer that Terminal ([`OpenReply::existed`]) instead of refusing
    /// with [`SESSION_OPEN`]. A second agent is never started on one session either way.
    #[serde(default, skip_serializing_if = "is_false")]
    pub adopt_existing: bool,
}

/// Only the current run's last real completion; never persisted or transferred to a successor.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CompletionAttention {
    pub completion_id: Uuid,
    pub input_handled: bool,
}

/// What a Conversation of a session can do besides being read.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Talks {
    /// The agent takes messages: with pictures, its own commands, and it can be stopped.
    #[serde(default)]
    pub replies: bool,
}

impl TerminalInfo {
    /// What a Conversation of this session can do, `None` when it has none. A Daemon that does
    /// not say reads those of Claude Code and Codex.
    pub fn talks(&self) -> Option<Talks> {
        let known = || matches!(self.spec.direct_agent(), Some("claude" | "codex"));
        self.conversation
            .or_else(|| known().then_some(Talks { replies: true }))
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TerminalInfo {
    pub terminal: Uuid,
    pub spec: LaunchSpec,
    pub meta: Map<String, Value>,
    pub created_at_ms: u64,
    pub pid: Option<u32>,
    /// `Some` once the process ended; the Terminal stays listed until `term.close`.
    pub exit_code: Option<i32>,
    /// The Agent Status of an agent Terminal whose agent reports one. Absent for shells,
    /// agents without hooks, before the first report, and from Daemons without the
    /// `agent.status` capability.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub agent_status: Option<AgentStatus>,
    /// What the agent left running in the background when its turn ended. Absent while a turn
    /// goes on, when nothing runs, and from older Daemons.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub background: Option<Background>,
    /// When the Agent Status last changed, in Unix milliseconds of the Daemon's clock.
    /// Strictly increasing per Terminal, across Relaunches and Daemon restarts while the
    /// Daemon remembers the previous value. Absent while `agent_status` is, and from Daemons
    /// that predate it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub status_at_ms: Option<u64>,
    /// Exact completion identity (capability `term.completion-attention`), independent of clocks.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub completion_attention: Option<CompletionAttention>,
    /// The newest text message of the agent's session (capability `agent.last-line`).
    /// Absent for Terminals without a Conversation, without a linked
    /// session, before the session has a text message, and from older Daemons.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub last_line: Option<LastLine>,
    /// The Permission Prompt the agent Terminal shows now (capability `agent.prompt`). Absent
    /// when it shows none the Daemon has read, for Terminals that are not a Claude or Codex
    /// agent, and from older Daemons.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub permission_prompt: Option<PermissionPrompt>,
    /// What the user is told about this session, oldest first (capability `notice`): a
    /// notification stands for each that is not `seen`.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "crate::notice::lenient_list"
    )]
    pub notices: Vec<crate::notice::Notice>,
    /// What the user asked this session for is still open elsewhere (capability `notice`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub waits_for: Option<crate::notice::WaitsFor>,
    /// The user is not told about this status: its project manager is (ADR-0020), or what they
    /// asked for goes on (ADR-0021). Only from Daemons with [`crate::cap::MANAGER`]. A device that
    /// knows `notices` goes by them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quiet: bool,
    /// The program does not read its input: some was refused, and more is refused until what
    /// waits is read. Absent when input is taken, and from older Daemons.
    #[serde(
        default,
        skip_serializing_if = "std::ops::Not::not",
        deserialize_with = "lenient_flag"
    )]
    pub input_refused: bool,
    /// The agent's own input box holds text that nobody sent. A reply waits until it is empty.
    /// Absent when it is empty or cannot be told, and from older Daemons.
    #[serde(
        default,
        skip_serializing_if = "std::ops::Not::not",
        deserialize_with = "lenient_flag"
    )]
    pub input_held: bool,
    /// The agent shows a screen of its own in place of its input (Claude Code's `/mcp`), which
    /// only the Terminal View can show and end. A reply waits until it is closed. Absent when it
    /// shows none or that cannot be told, and from older Daemons.
    #[serde(
        default,
        skip_serializing_if = "std::ops::Not::not",
        deserialize_with = "lenient_flag"
    )]
    pub own_screen: bool,
    /// What a Conversation of this session can do. Absent when it has none, and from older
    /// Daemons: ask [`TerminalInfo::talks`].
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub conversation: Option<Talks>,
    /// The Terminal's rights (ADR-0012, capability `agent.control`): its Links, the Links
    /// to it, Control and pending requests. Absent when it has none, and from older
    /// Daemons; a value this side cannot read reads as absent.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::agent_control::lenient_rights"
    )]
    pub rights: Option<crate::agent_control::TerminalRights>,
    /// The Artifacts of its agent session (capability `artifact`), the last changed first.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "crate::artifact::lenient_list"
    )]
    pub artifacts: Vec<crate::artifact::ArtifactInfo>,
    /// The agent runs an older version than a new session would (capability `agent.updates`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub older_agent: Option<crate::agent_updates::OlderAgent>,
    /// The repository of its folder (capability `projects`), once the Host has looked.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub place: Option<crate::projects::Place>,
    /// The digest of the Host's list of Projects, the same in all its Terminals: one that a
    /// Desktop or Mobile does not know is a list to ask for.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub projects: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(tag = "t")]
pub enum ServerMsg {
    #[serde(rename = "hello")]
    Hello(Hello),
    #[serde(rename = "res")]
    Res(Res),
    #[serde(rename = "terminals")]
    Terminals { list: Vec<TerminalInfo> },
    #[serde(rename = "term.exit")]
    TermExit { terminal: Uuid, code: i32 },
    /// The size now applied to the Terminal's PTY. Sent only to a Mobile attached to the
    /// Terminal, whenever that size changes; never for the transient redraw nudge. Capability
    /// `term.mobile`.
    #[serde(rename = "term.size")]
    TermSize {
        terminal: Uuid,
        cols: u16,
        rows: u16,
    },
    /// Connection-level failure; the Host closes the connection after it.
    #[serde(rename = "error")]
    Error { code: String, message: String },
    /// New entries of a subscribed conversation (`session.subscribe`), in order, for
    /// generation `gen`. With `reset` the subscription moved to a new generation (another
    /// session was linked, the session file was replaced or truncated, or it appeared):
    /// `items` is its newest page and replaces everything shown, and `before` continues it.
    /// Open `url`, which a program in `terminal` asked for, with this Desktop's own opener
    /// (capability `term.open-url`). Sent only to the Desktop connection attending
    /// that Terminal whose hello lists the capability, never to a Mobile. The Desktop checks
    /// the URL again ([`crate::link::checked_url`]) before it opens it.
    #[serde(rename = "term.open-url")]
    TermOpenUrl { terminal: Uuid, url: String },
    #[serde(rename = "session.append")]
    SessionAppend {
        terminal: Uuid,
        gen: u64,
        #[serde(default)]
        reset: bool,
        #[serde(default)]
        session: Option<String>,
        #[serde(default, deserialize_with = "lenient_chat_entries")]
        items: Vec<ChatEntry>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<u64>,
    },
    /// Chat View reply `reply` to `terminal` changed to `state` (flattened:
    /// `{"t":"term.submit-state","terminal":…,"reply":…,"state":"sent"}`). Sent on every
    /// change after the `term.submit` was answered, only to Mobile connections that see the
    /// Terminal (whoever sent the reply); a Desktop asks with `term.submit-status`.
    ///
    /// For a message the Daemon typed for an agent (ADR-0012): `from` names its sender (as
    /// [`ChatItem::User`]'s, projected for the Mobile), and `leftInInput` is `true` with
    /// `unconfirmed`: its text waits in the agent's input box.
    #[serde(rename = "term.submit-state")]
    TermSubmitState {
        terminal: Uuid,
        reply: Uuid,
        #[serde(flatten)]
        state: ReplyState,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::agent_control::lenient_sender"
        )]
        from: Option<crate::agent_control::ChatSender>,
        #[serde(default, skip_serializing_if = "is_false", rename = "leftInInput")]
        left_in_input: bool,
    },
    /// Ring administration by an agent ([`crate::ring_admin`]), step one: the
    /// Daemon asks its local Desktop (capability `ring.admin`) for a fresh nonce for
    /// operation `op`. Answered with `desktop.ring-admin-result` `{kind:"nonce"}`.
    #[serde(rename = "desktop.ring-admin-nonce")]
    DesktopRingAdminNonce { op: Uuid },
    /// Step two: the request, signed with the Daemon's Ring device key over that nonce.
    /// Answered with `desktop.ring-admin-result` carrying the outcome. Sent only on
    /// the local socket, never over the Relay or SSH.
    #[serde(rename = "desktop.ring-admin")]
    DesktopRingAdmin {
        op: Uuid,
        request: crate::ring_admin::RingAdminRequest,
        auth: crate::ring_admin::RingAdminAuth,
    },
}

const SERVER_TYPES: &[&str] = &[
    "hello",
    "res",
    "terminals",
    "term.exit",
    "error",
    "session.append",
    "term.size",
    "term.open-url",
    "daemon.desktop",
    "desktop.restart",
    "desktop.update",
    "desktop.update-commit",
    "term.submit-state",
    "desktop.ring-admin-nonce",
    "desktop.ring-admin",
];

/// `{"t":"res","id":7,"ok":<any>}` or `{"t":"res","id":7,"err":"…"}`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Res {
    pub id: u64,
    #[serde(flatten)]
    pub outcome: Outcome,
}

/// Untagged rather than `Option<Value>`: an `Option` would read `"ok": null` back as `None`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(untagged)]
pub enum Outcome {
    Ok { ok: Value },
    Err { err: String },
}

impl Outcome {
    pub fn from_result(r: Result<Value, String>) -> Self {
        match r {
            Ok(ok) => Outcome::Ok { ok },
            Err(err) => Outcome::Err { err },
        }
    }

    pub fn into_result(self) -> Result<Value, String> {
        match self {
            Outcome::Ok { ok } => Ok(ok),
            Outcome::Err { err } => Err(err),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DecodeError {
    /// Not JSON, not an object, or no string `t`. The receiver closes the connection.
    Malformed(String),
    /// A well-formed message of a type this side does not know. Answered with an `err`.
    UnknownType { id: Option<u64>, t: String },
    /// A known type with bad fields. Answered with an `err`.
    Invalid {
        id: Option<u64>,
        t: String,
        error: String,
    },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::Malformed(e) => write!(f, "malformed message: {e}"),
            DecodeError::UnknownType { t, .. } => write!(f, "unknown message type: {t}"),
            DecodeError::Invalid { t, error, .. } => write!(f, "invalid {t}: {error}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Stage one: parse to a `Value` and read `t` and `id`, so a bad message of a known type can
/// still be answered under its id instead of closing the connection.
fn split(json: &[u8]) -> Result<(Value, String, Option<u64>), DecodeError> {
    let v: Value =
        serde_json::from_slice(json).map_err(|e| DecodeError::Malformed(e.to_string()))?;
    let obj = v
        .as_object()
        .ok_or_else(|| DecodeError::Malformed("not an object".into()))?;
    let t = obj
        .get("t")
        .and_then(Value::as_str)
        .ok_or_else(|| DecodeError::Malformed("missing string \"t\"".into()))?
        .to_string();
    let id = obj.get("id").and_then(Value::as_u64);
    Ok((v, t, id))
}

/// Whether message `t` (its JSON `v`) may carry Device Code words: `desktop.ring-admin`, and
/// `agent.op` `ring-approve`.
pub fn secret_bearing(t: &str, v: &Value) -> bool {
    t == "desktop.ring-admin"
        || (t == "agent.op" && v.get("op").and_then(Value::as_str) == Some("ring-approve"))
}

/// Wipe every string in `v` (object keys stay): what a secret-bearing message decoded into
/// before it is dropped.
fn wipe_value(v: &mut Value) {
    match v {
        Value::String(s) => crate::ring_admin::wipe_string(s),
        Value::Array(a) => a.iter_mut().for_each(wipe_value),
        Value::Object(o) => o.values_mut().for_each(wipe_value),
        _ => {}
    }
}

fn typed<T: serde::de::DeserializeOwned>(
    mut v: Value,
    t: String,
    id: Option<u64>,
    known: &[&str],
) -> Result<T, DecodeError> {
    if !known.contains(&t.as_str()) {
        return Err(DecodeError::UnknownType { id, t });
    }
    if secret_bearing(&t, &v) {
        // A fixed error that never quotes a field, and the parsed copy wiped.
        let r = T::deserialize(&v).map_err(|_| DecodeError::Invalid {
            id,
            t,
            error: "invalid fields".into(),
        });
        wipe_value(&mut v);
        return r;
    }
    serde_json::from_value(v).map_err(|e| DecodeError::Invalid {
        id,
        t,
        error: e.to_string(),
    })
}

/// Decode a Desktop → Host message.
pub fn decode_inbound(json: &[u8]) -> Result<Inbound, DecodeError> {
    let (v, t, id) = split(json)?;
    let msg = typed(v, t, id, CLIENT_TYPES)?;
    Ok(Inbound { id, msg })
}

/// Decode a Host → Desktop message.
pub fn decode_server(json: &[u8]) -> Result<ServerMsg, DecodeError> {
    let (v, t, id) = split(json)?;
    typed(v, t, id, SERVER_TYPES)
}

/// Encode `msg` as one complete kind-0 frame, injecting `"id"` when given. Fails when the
/// frame would exceed `MAX_FRAME_LEN`.
pub fn encode_msg<T: Serialize>(msg: &T, id: Option<u64>) -> Result<Vec<u8>, FrameError> {
    let json = serde_json::to_vec(msg).expect("protocol messages always serialize");
    let json = match id {
        // Every message is a tagged object, so it starts with `{` and is never empty.
        Some(id) if json.first() == Some(&b'{') => {
            let mut v = format!("{{\"id\":{id},").into_bytes();
            v.extend_from_slice(&json[1..]);
            v
        }
        _ => json,
    };
    let mut out = Vec::with_capacity(json.len() + 5);
    encode_json(&json, &mut out)?;
    Ok(out)
}

/// Encode a `res`. A result too large for one frame becomes an `err` under the same id.
pub fn encode_res(id: u64, result: Result<Value, String>) -> Vec<u8> {
    let msg = ServerMsg::Res(Res {
        id,
        outcome: Outcome::from_result(result),
    });
    match encode_msg(&msg, None) {
        Ok(f) => f,
        Err(e) => {
            let err = match e {
                FrameError::TooLarge(n) => format!("response too large ({n} bytes)"),
                e => e.to_string(),
            };
            let msg = ServerMsg::Res(Res {
                id,
                outcome: Outcome::Err { err },
            });
            encode_msg(&msg, None).expect("a short err always fits")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{read_frame, Frame, MAX_FRAME_LEN};
    use serde_json::json;

    fn body(frame: Vec<u8>) -> Vec<u8> {
        match read_frame(&mut std::io::Cursor::new(frame), MAX_FRAME_LEN)
            .unwrap()
            .unwrap()
        {
            Frame::Json(b) => b,
            f => panic!("{f:?}"),
        }
    }

    #[test]
    fn hello_golden_json() {
        let h = ServerMsg::Hello(Hello {
            protocol: ProtocolRange { min: 1, max: 1 },
            version: "x".into(),
            capabilities: vec!["call".into()],
            build: None,
        });
        let b = body(encode_msg(&h, None).unwrap());
        assert_eq!(
            String::from_utf8(b).unwrap(),
            r#"{"t":"hello","protocol":{"min":1,"max":1},"version":"x","capabilities":["call"]}"#
        );
    }

    #[test]
    fn hello_build_is_additive() {
        // Without a build: unknown.
        let old = br#"{"t":"hello","protocol":{"min":1,"max":1},"version":"x","capabilities":[]}"#;
        let ServerMsg::Hello(h) = decode_server(old).unwrap() else {
            panic!()
        };
        assert_eq!(h.build, None);
        let h = ServerMsg::Hello(Hello {
            protocol: ProtocolRange { min: 1, max: 1 },
            version: "x".into(),
            capabilities: vec![],
            build: Some(BuildId {
                commit: "85ee920a1b2c".into(),
                dirty: None,
                time: 1760000000,
            }),
        });
        let b = body(encode_msg(&h, None).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            r#"{"t":"hello","protocol":{"min":1,"max":1},"version":"x","capabilities":[],"build":{"commit":"85ee920a1b2c","dirty":null,"time":1760000000}}"#
        );
        assert_eq!(decode_server(&b).unwrap(), h);
    }

    #[test]
    fn res_ok_null_roundtrip() {
        let b = body(encode_res(7, Ok(Value::Null)));
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            r#"{"t":"res","id":7,"ok":null}"#
        );
        assert_eq!(
            decode_server(&b).unwrap(),
            ServerMsg::Res(Res {
                id: 7,
                outcome: Outcome::Ok { ok: Value::Null }
            })
        );
    }

    #[test]
    fn res_err_roundtrip() {
        let b = body(encode_res(8, Err("boom".into())));
        let ServerMsg::Res(r) = decode_server(&b).unwrap() else {
            panic!()
        };
        assert_eq!(r.id, 8);
        assert_eq!(r.outcome.into_result(), Err("boom".to_string()));
    }

    #[test]
    fn res_too_large_becomes_err() {
        let big = "x".repeat(MAX_FRAME_LEN as usize);
        let b = body(encode_res(9, Ok(Value::String(big))));
        let ServerMsg::Res(r) = decode_server(&b).unwrap() else {
            panic!()
        };
        assert_eq!(r.id, 9);
        let err = r.outcome.into_result().unwrap_err();
        assert!(err.starts_with("response too large ("), "{err}");
    }

    #[test]
    fn open_spec_camel_case() {
        let id = Uuid::new_v4();
        let raw = json!({"t":"term.open","id":1,"spec":{"terminal":id,"sessionId":"s","cwd":"/x",
            "shellMode":"raw","cols":80,"rows":24,"meta":{"title":"T"}}});
        let inb = decode_inbound(raw.to_string().as_bytes()).unwrap();
        assert_eq!(inb.id, Some(1));
        let mut meta = Map::new();
        meta.insert("title".into(), json!("T"));
        assert_eq!(
            inb.msg,
            ClientMsg::TermOpen {
                spec: OpenSpec {
                    terminal: id,
                    launch: LaunchSpec {
                        session_id: Some("s".into()),
                        cwd: "/x".into(),
                        shell_mode: Some("raw".into()),
                        ..Default::default()
                    },
                    cols: 80,
                    rows: 24,
                    meta,
                    first_message: None,
                    adopt_existing: false,
                }
            }
        );
    }

    #[test]
    fn open_spec_adopt_existing_golden() {
        let id = Uuid::new_v4();
        let spec = OpenSpec {
            terminal: id,
            launch: LaunchSpec {
                agent: Some("claude".into()),
                session_id: Some("s".into()),
                cwd: "/x".into(),
                ..Default::default()
            },
            cols: 80,
            rows: 24,
            adopt_existing: true,
            ..Default::default()
        };
        let v = serde_json::to_value(&spec).unwrap();
        assert_eq!(v["adoptExisting"], json!(true));
        assert!(v.get("adopt_existing").is_none());
        assert_eq!(serde_json::from_value::<OpenSpec>(v).unwrap(), spec);
        let off = serde_json::to_value(OpenSpec {
            adopt_existing: false,
            ..spec.clone()
        })
        .unwrap();
        assert!(off.get("adoptExisting").is_none(), "{off}");
        let old = json!({"terminal":id,"sessionId":"s","cwd":"/x","cols":80,"rows":24});
        assert!(
            !serde_json::from_value::<OpenSpec>(old)
                .unwrap()
                .adopt_existing
        );
    }

    #[test]
    fn open_reply_reads_older_daemons() {
        let old: OpenReply = serde_json::from_value(json!({"pid":7})).unwrap();
        assert_eq!(
            old,
            OpenReply {
                pid: Some(7),
                terminal: None,
                existed: false,
                save_uncertain: false
            }
        );
        let id = Uuid::new_v4();
        let full = OpenReply {
            pid: None,
            terminal: Some(id),
            existed: true,
            save_uncertain: false,
        };
        let v = serde_json::to_value(&full).unwrap();
        assert_eq!(v, json!({"pid":null,"terminal":id,"existed":true}));
        assert_eq!(serde_json::from_value::<OpenReply>(v).unwrap(), full);
        assert!(!SESSION_OPEN.contains("already exists"));
        assert!(!SESSION_CLOSING.contains("already exists"));
    }

    #[test]
    fn open_spec_first_message_golden() {
        let id = Uuid::new_v4();
        let spec = OpenSpec {
            terminal: id,
            launch: LaunchSpec {
                agent: Some("claude".into()),
                cwd: "/x".into(),
                ..Default::default()
            },
            cols: 120,
            rows: 40,
            first_message: Some("hello there".into()),
            ..Default::default()
        };
        let v = serde_json::to_value(&spec).unwrap();
        assert_eq!(v["firstMessage"], json!("hello there"));
        assert!(v.get("first_message").is_none());
        let back: OpenSpec = serde_json::from_value(v).unwrap();
        assert_eq!(back, spec);
        // Absent when `None`, and JSON from peers that predate it still decodes.
        let none = serde_json::to_value(OpenSpec {
            first_message: None,
            ..spec.clone()
        })
        .unwrap();
        assert!(none.get("firstMessage").is_none(), "{none}");
        let old = json!({"terminal":id,"agent":"claude","cwd":"/x","cols":120,"rows":40});
        let back: OpenSpec = serde_json::from_value(old).unwrap();
        assert_eq!(back.first_message, None);
        assert_eq!(back.launch.agent.as_deref(), Some("claude"));
    }

    #[test]
    fn term_update_camel_case() {
        let id = Uuid::new_v4();
        let raw = json!({"t":"term.update","terminal":id,"sessionId":"s2","meta":{"a":null}});
        let inb = decode_inbound(raw.to_string().as_bytes()).unwrap();
        let ClientMsg::TermUpdate {
            session_id, meta, ..
        } = inb.msg
        else {
            panic!()
        };
        assert_eq!(session_id.as_deref(), Some("s2"));
        assert_eq!(meta.unwrap().get("a"), Some(&Value::Null));
    }

    #[test]
    fn term_relaunch_camel_case() {
        let id = Uuid::new_v4();
        let msg = ClientMsg::TermRelaunch {
            terminal: id,
            skip_permissions: Some(true),
            startup_parameters: None,
        };
        let b = body(encode_msg(&msg, Some(4)).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            format!(r#"{{"id":4,"t":"term.relaunch","terminal":"{id}","skipPermissions":true}}"#)
        );
        assert_eq!(decode_inbound(&b).unwrap(), Inbound { id: Some(4), msg });
    }

    #[test]
    fn term_relaunch_startup_parameters_golden() {
        let id = Uuid::new_v4();
        let msg = ClientMsg::TermRelaunch {
            terminal: id,
            skip_permissions: Some(false),
            startup_parameters: Some(vec!["--model opus".into(), "--effort high".into()]),
        };
        let b = body(encode_msg(&msg, Some(5)).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            format!(
                r#"{{"id":5,"t":"term.relaunch","terminal":"{id}","skipPermissions":false,"startupParameters":["--model opus","--effort high"]}}"#
            )
        );
        assert_eq!(decode_inbound(&b).unwrap(), Inbound { id: Some(5), msg });
        // `[]` clears: it decodes as an empty list, not as absent.
        let raw = json!({"t":"term.relaunch","id":6,"terminal":id,"startupParameters":[]});
        let inb = decode_inbound(raw.to_string().as_bytes()).unwrap();
        assert_eq!(
            inb.msg,
            ClientMsg::TermRelaunch {
                terminal: id,
                skip_permissions: None,
                startup_parameters: Some(vec![]),
            }
        );
        // Parameters only: no `skipPermissions` key is written.
        let only = ClientMsg::TermRelaunch {
            terminal: id,
            skip_permissions: None,
            startup_parameters: Some(vec!["--a".into()]),
        };
        let b = body(encode_msg(&only, None).unwrap());
        assert!(!String::from_utf8_lossy(&b).contains("skipPermissions"));
    }

    /// Both settings are optional on the wire: a request with neither decodes, and
    /// the Daemon refuses it. A wrong type is still invalid and keeps its id.
    #[test]
    fn term_relaunch_fields_optional_and_typed() {
        let id = Uuid::new_v4();
        let raw = json!({"t":"term.relaunch","id":5,"terminal":id});
        let inb = decode_inbound(raw.to_string().as_bytes()).unwrap();
        assert_eq!(
            inb.msg,
            ClientMsg::TermRelaunch {
                terminal: id,
                skip_permissions: None,
                startup_parameters: None,
            }
        );
        let raw = json!({"t":"term.relaunch","id":5,"terminal":id,"startupParameters":"--a"});
        let e = decode_inbound(raw.to_string().as_bytes()).unwrap_err();
        assert!(
            matches!(&e, DecodeError::Invalid { id: Some(5), t, .. } if t == "term.relaunch"),
            "{e:?}"
        );
    }

    #[test]
    fn open_spec_startup_parameters_flattened() {
        let id = Uuid::new_v4();
        let mut spec = OpenSpec {
            terminal: id,
            cols: 80,
            rows: 24,
            ..Default::default()
        };
        let v = serde_json::to_value(&spec).unwrap();
        assert!(v.get("startupParameters").is_none());
        spec.launch.startup_parameters = Some(vec!["--model opus".into()]);
        let v = serde_json::to_value(&spec).unwrap();
        assert_eq!(v["startupParameters"], json!(["--model opus"]));
        assert_eq!(serde_json::from_value::<OpenSpec>(v).unwrap(), spec);
    }

    #[test]
    fn terminals_roundtrip_startup_parameters() {
        let list = ServerMsg::Terminals {
            list: vec![TerminalInfo {
                notices: Vec::new(),
                waits_for: None,
                rights: None,
                completion_attention: None,
                terminal: Uuid::new_v4(),
                spec: LaunchSpec {
                    session_id: Some("s".into()),
                    skip_permissions: Some(true),
                    startup_parameters: Some(vec!["--model opus".into(), "--effort high".into()]),
                    ..Default::default()
                },
                meta: Map::new(),
                created_at_ms: 5,
                pid: Some(9),
                exit_code: None,
                agent_status: None,
                background: None,
                status_at_ms: None,
                last_line: None,
                artifacts: Vec::new(),
                permission_prompt: None,
                input_refused: false,
                input_held: false,
                own_screen: false,
                conversation: None,
                older_agent: None,
                place: None,
                projects: None,
                quiet: false,
            }],
        };
        let b = body(encode_msg(&list, None).unwrap());
        assert!(String::from_utf8_lossy(&b).contains(
            r#""skipPermissions":true,"startupParameters":["--model opus","--effort high"]"#
        ));
        assert_eq!(decode_server(&b).unwrap(), list);
    }

    #[test]
    fn unknown_type_keeps_id() {
        assert_eq!(
            decode_inbound(br#"{"t":"nope","id":5}"#).unwrap_err(),
            DecodeError::UnknownType {
                id: Some(5),
                t: "nope".into()
            }
        );
    }

    #[test]
    fn invalid_fields_keep_id() {
        let e = decode_inbound(br#"{"t":"term.resize","id":6,"terminal":"bad"}"#).unwrap_err();
        assert!(
            matches!(&e, DecodeError::Invalid { id: Some(6), t, .. } if t == "term.resize"),
            "{e:?}"
        );
        assert!(e.to_string().starts_with("invalid term.resize: "));
    }

    #[test]
    fn unknown_fields_ignored() {
        let id = Uuid::new_v4();
        let raw = json!({"t":"term.input","terminal":id,"data":"x","future":1});
        let inb = decode_inbound(raw.to_string().as_bytes()).unwrap();
        assert_eq!(
            inb.msg,
            ClientMsg::TermInput {
                handled_completion_id: None,
                terminal: id,
                data: "x".into(),
                typed: None,
            }
        );
    }

    #[test]
    fn malformed_json() {
        for bad in [&b"{"[..], b"[]", br#"{"x":1}"#, br#"{"t":5}"#] {
            assert!(
                matches!(decode_inbound(bad), Err(DecodeError::Malformed(_))),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn id_optional() {
        let id = Uuid::new_v4();
        let raw = json!({"t":"term.input","terminal":id,"data":"x"});
        assert_eq!(decode_inbound(raw.to_string().as_bytes()).unwrap().id, None);
    }

    #[test]
    fn encode_msg_injects_id() {
        let terminal = Uuid::nil();
        let b = body(encode_msg(&ClientMsg::TermClose { terminal }, Some(3)).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            r#"{"id":3,"t":"term.close","terminal":"00000000-0000-0000-0000-000000000000"}"#
        );
        let inb = decode_inbound(&b).unwrap();
        assert_eq!(inb.id, Some(3));
        assert_eq!(inb.msg, ClientMsg::TermClose { terminal });
    }

    #[cfg(feature = "ring")]
    #[test]
    fn ring_identity_roundtrips() {
        let b = body(encode_msg(&ClientMsg::RingIdentity, Some(4)).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            r#"{"id":4,"t":"ring.identity"}"#
        );
        assert_eq!(decode_inbound(&b).unwrap().msg, ClientMsg::RingIdentity);
    }

    #[test]
    fn push_messages_roundtrip() {
        let reg = ClientMsg::PushRegister {
            blob: "opb1.k.AAAA".into(),
            seal_key: "S".into(),
            triggers: PushTriggers {
                needs_you: true,
                finished: false,
                asks_access: false,
            },
        };
        let b = body(encode_msg(&reg, Some(7)).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            r#"{"id":7,"t":"push.register","blob":"opb1.k.AAAA","sealKey":"S","triggers":{"needsYou":true,"finished":false}}"#
        );
        assert_eq!(decode_inbound(&b).unwrap().msg, reg);
        let b = body(encode_msg(&ClientMsg::PushUnregister, Some(8)).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            r#"{"id":8,"t":"push.unregister"}"#
        );
        assert_eq!(decode_inbound(&b).unwrap().msg, ClientMsg::PushUnregister);
        // Both triggers are required.
        let raw = json!({"t":"push.register","id":9,"blob":"b","sealKey":"k","triggers":{"needsYou":true}});
        assert!(matches!(
            decode_inbound(raw.to_string().as_bytes()),
            Err(DecodeError::Invalid { id: Some(9), .. })
        ));
    }

    #[test]
    fn terminals_roundtrip_skip_permissions() {
        let list = ServerMsg::Terminals {
            list: vec![TerminalInfo {
                notices: Vec::new(),
                waits_for: None,
                rights: None,
                completion_attention: None,
                terminal: Uuid::new_v4(),
                spec: LaunchSpec {
                    session_id: Some("s".into()),
                    skip_permissions: Some(true),
                    ..Default::default()
                },
                meta: Map::new(),
                created_at_ms: 5,
                pid: Some(9),
                exit_code: None,
                agent_status: None,
                background: None,
                status_at_ms: None,
                last_line: None,
                artifacts: Vec::new(),
                permission_prompt: None,
                input_refused: false,
                input_held: false,
                own_screen: false,
                conversation: None,
                older_agent: None,
                place: None,
                projects: None,
                quiet: false,
            }],
        };
        let b = body(encode_msg(&list, None).unwrap());
        assert!(String::from_utf8_lossy(&b).contains("\"skipPermissions\":true"));
        assert_eq!(decode_server(&b).unwrap(), list);
    }

    #[test]
    fn terminals_and_exit_roundtrip() {
        let id = Uuid::new_v4();
        let list = ServerMsg::Terminals {
            list: vec![TerminalInfo {
                notices: Vec::new(),
                waits_for: None,
                rights: None,
                completion_attention: None,
                terminal: id,
                spec: LaunchSpec::default(),
                meta: Map::new(),
                created_at_ms: 5,
                pid: Some(9),
                exit_code: None,
                agent_status: None,
                background: None,
                status_at_ms: None,
                last_line: None,
                artifacts: Vec::new(),
                permission_prompt: None,
                input_refused: false,
                input_held: false,
                own_screen: false,
                conversation: None,
                older_agent: None,
                place: None,
                projects: None,
                quiet: false,
            }],
        };
        let b = body(encode_msg(&list, None).unwrap());
        assert!(String::from_utf8_lossy(&b).contains("\"createdAtMs\":5"));
        assert_eq!(decode_server(&b).unwrap(), list);
        let exit = ServerMsg::TermExit {
            terminal: id,
            code: 7,
        };
        assert_eq!(
            decode_server(&body(encode_msg(&exit, None).unwrap())).unwrap(),
            exit
        );
    }

    #[test]
    fn term_size_golden_roundtrip() {
        let id = Uuid::parse_str("00000000-0000-0000-0000-000000000007").unwrap();
        let m = ServerMsg::TermSize {
            terminal: id,
            cols: 40,
            rows: 20,
        };
        let b = body(encode_msg(&m, None).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            r#"{"t":"term.size","terminal":"00000000-0000-0000-0000-000000000007","cols":40,"rows":20}"#
        );
        assert_eq!(decode_server(&b).unwrap(), m);
    }

    /// A decoder from before `term.size` reports it as an unknown type, which every client
    /// skips (additive protocol).
    #[test]
    fn term_size_unknown_to_older_decoder() {
        let b = body(
            encode_msg(
                &ServerMsg::TermSize {
                    terminal: Uuid::new_v4(),
                    cols: 40,
                    rows: 20,
                },
                None,
            )
            .unwrap(),
        );
        let (v, t, id) = split(&b).unwrap();
        let older: Vec<&str> = SERVER_TYPES
            .iter()
            .copied()
            .filter(|t| *t != "term.size")
            .collect();
        assert_eq!(
            typed::<ServerMsg>(v, t, id, &older).unwrap_err(),
            DecodeError::UnknownType {
                id: None,
                t: "term.size".into()
            }
        );
    }

    /// A Desktop opts in to `term.size` by listing the capability in its
    /// own `hello` (the Daemon lists it when it sends them). The hello with it, golden; and
    /// the hello of an older Desktop or Daemon, without it, still decodes.
    #[test]
    fn term_size_desktop_capability_golden() {
        assert_eq!(crate::cap::TERM_SIZE_DESKTOP, "term.size.desktop");
        assert!(crate::CAPABILITIES.contains(&crate::cap::TERM_SIZE_DESKTOP));
        let h = ClientMsg::Hello(Hello {
            protocol: ProtocolRange { min: 1, max: 1 },
            version: "1.6.0".into(),
            capabilities: vec!["term".into(), crate::cap::TERM_SIZE_DESKTOP.into()],
            build: None,
        });
        let b = body(encode_msg(&h, None).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            r#"{"t":"hello","protocol":{"min":1,"max":1},"version":"1.6.0","capabilities":["term","term.size.desktop"]}"#
        );
        assert_eq!(decode_inbound(&b).unwrap().msg, h);
        let old: Hello = serde_json::from_str(
            r#"{"protocol":{"min":1,"max":1},"version":"1.6.0-pre.12","capabilities":["term","term.mobile"]}"#,
        )
        .unwrap();
        assert!(!old
            .capabilities
            .iter()
            .any(|c| c == crate::cap::TERM_SIZE_DESKTOP));
    }

    fn info_with(status: Option<AgentStatus>) -> TerminalInfo {
        TerminalInfo {
            notices: Vec::new(),
            waits_for: None,
            rights: None,
            completion_attention: None,
            terminal: Uuid::new_v4(),
            spec: LaunchSpec::default(),
            meta: Map::new(),
            created_at_ms: 5,
            pid: Some(9),
            exit_code: None,
            agent_status: status,
            background: None,
            status_at_ms: None,
            last_line: None,
            artifacts: Vec::new(),
            permission_prompt: None,
            input_refused: false,
            input_held: false,
            own_screen: false,
            conversation: None,
            older_agent: None,
            place: None,
            projects: None,
            quiet: false,
        }
    }

    #[test]
    fn term_event_roundtrip() {
        let id = Uuid::new_v4();
        let msg = ClientMsg::TermEvent {
            terminal: id,
            run: 3,
            status: AgentStatus::NeedsYou,
            session_id: None,
            session_reason: None,
            session_incarnation: None,
            session_seq: None,
            link_only: false,
            session_cwd: None,
            background: Vec::new(),
            aside: false,
            turn: None,
        };
        let b = body(encode_msg(&msg, Some(1)).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            format!(
                r#"{{"id":1,"t":"term.event","terminal":"{id}","run":3,"status":"needs-you"}}"#
            )
        );
        assert_eq!(decode_inbound(&b).unwrap(), Inbound { id: Some(1), msg });
        // `run` is additive: a report without one is run 0.
        let raw = json!({"t":"term.event","terminal":id,"status":"working"});
        assert_eq!(
            decode_inbound(raw.to_string().as_bytes()).unwrap().msg,
            ClientMsg::TermEvent {
                terminal: id,
                run: 0,
                status: AgentStatus::Working,
                session_id: None,
                session_reason: None,
                session_incarnation: None,
                session_seq: None,
                link_only: false,
                session_cwd: None,
                background: Vec::new(),
                aside: false,
                turn: None,
            }
        );
    }

    #[test]
    fn term_event_session_id_roundtrip() {
        let id = Uuid::new_v4();
        let msg = ClientMsg::TermEvent {
            terminal: id,
            run: 2,
            status: AgentStatus::Finished,
            session_id: Some("019a-thread".into()),
            session_reason: None,
            session_incarnation: None,
            session_seq: None,
            link_only: false,
            session_cwd: None,
            background: Vec::new(),
            aside: false,
            turn: None,
        };
        let b = body(encode_msg(&msg, Some(4)).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            format!(
                r#"{{"id":4,"t":"term.event","terminal":"{id}","run":2,"status":"finished","sessionId":"019a-thread"}}"#
            )
        );
        assert_eq!(decode_inbound(&b).unwrap(), Inbound { id: Some(4), msg });
        // Absent: not serialized, and the old shape still decodes to `None`.
        let none = ClientMsg::TermEvent {
            terminal: id,
            run: 2,
            status: AgentStatus::Finished,
            session_id: None,
            session_reason: None,
            session_incarnation: None,
            session_seq: None,
            link_only: false,
            session_cwd: None,
            background: Vec::new(),
            aside: false,
            turn: None,
        };
        let b = body(encode_msg(&none, None).unwrap());
        assert!(!String::from_utf8_lossy(&b).contains("sessionId"));
        let raw = json!({"t":"term.event","terminal":id,"run":2,"status":"finished"});
        assert_eq!(
            decode_inbound(raw.to_string().as_bytes()).unwrap().msg,
            none
        );
    }

    #[test]
    fn terminals_agent_status_kebab_case() {
        let list = ServerMsg::Terminals {
            list: vec![info_with(Some(AgentStatus::NeedsYou))],
        };
        let b = body(encode_msg(&list, None).unwrap());
        assert!(String::from_utf8_lossy(&b).contains(r#""agentStatus":"needs-you""#));
        assert_eq!(decode_server(&b).unwrap(), list);
        for (s, wire) in [
            (AgentStatus::Working, "working"),
            (AgentStatus::NeedsYou, "needs-you"),
            (AgentStatus::Finished, "finished"),
            (AgentStatus::Ended, "ended"),
        ] {
            assert_eq!(serde_json::to_value(s).unwrap(), json!(wire));
            assert_eq!(s.as_str(), wire);
            assert_eq!(AgentStatus::parse(wire), Some(s));
        }
        assert_eq!(AgentStatus::parse("bogus"), None);
    }

    #[test]
    fn terminals_agent_status_omitted_when_none() {
        let b = body(
            encode_msg(
                &ServerMsg::Terminals {
                    list: vec![info_with(None)],
                },
                None,
            )
            .unwrap(),
        );
        assert!(!String::from_utf8_lossy(&b).contains("agentStatus"));
    }

    /// The Host says which sessions have a Conversation, also for an agent that this side never
    /// heard of. Of one that does not say, only those of Claude Code and Codex are known.
    #[test]
    fn the_host_says_what_a_conversation_can_do() {
        let talks = |agent: &str, more: &str| {
            let info = format!(
                r#"{{"terminal":"{}","spec":{{"agent":"{agent}","cwd":"/p"}},"meta":{{}},"createdAtMs":5{more}}}"#,
                Uuid::nil()
            );
            serde_json::from_str::<TerminalInfo>(&info).unwrap().talks()
        };
        let (reads, replies) = (
            Some(Talks { replies: false }),
            Some(Talks { replies: true }),
        );
        assert_eq!(
            talks("heron", r#","conversation":{"replies":true}"#),
            replies
        );
        assert_eq!(talks("heron", r#","conversation":{"later":1}"#), reads);
        assert_eq!(talks("heron", ""), None);
        assert_eq!(talks("claude", ""), replies);
        assert_eq!(talks("codex", ""), replies);
        assert_eq!(talks("pi", ""), None);
    }

    #[test]
    fn terminal_info_without_agent_status_decodes() {
        // An older Daemon's entry.
        let id = Uuid::new_v4();
        let raw = json!({"t":"terminals","list":[{"terminal":id,"spec":{"cwd":"/w"},"meta":{},
            "createdAtMs":1,"pid":2,"exitCode":null}]});
        let ServerMsg::Terminals { list } = decode_server(raw.to_string().as_bytes()).unwrap()
        else {
            panic!()
        };
        assert_eq!(list[0].agent_status, None);
    }

    /// A newer Host may describe a Terminal in ways this side cannot read: only that part is
    /// missing here. The Terminal, the others and the connection stay.
    #[test]
    fn what_a_newer_host_says_in_another_way_hides_only_itself() {
        let id = Uuid::new_v4();
        let known = json!({
            "terminal": id, "spec": {"cwd": "/w"}, "meta": {}, "createdAtMs": 1, "pid": 2,
            "exitCode": null, "statusAtMs": 5, "agentStatus": "working",
            "completionAttention": {"completionId": id, "inputHandled": false},
            "inputRefused": true, "inputHeld": true, "ownScreen": true,
            "background": {"works": true, "label": "cargo build", "more": 0},
            "lastLine": {"from": "user", "text": "hi"},
            "permissionPrompt": {"id": 1, "text": "Run it?", "options": []},
            "rights": {"control": true},
            "artifacts": [{"id": id, "title": "T", "version": 1, "changedAtMs": 1, "bytes": 1}],
        });
        let read = |list: Value| {
            let raw = json!({"t": "terminals", "list": list}).to_string();
            let ServerMsg::Terminals { list } = decode_server(raw.as_bytes()).unwrap() else {
                panic!()
            };
            serde_json::to_value(list).unwrap()
        };
        let good = read(json!([known]))[0].clone();
        for field in [
            "agentStatus",
            "statusAtMs",
            "completionAttention",
            "inputRefused",
            "inputHeld",
            "ownScreen",
            "background",
            "lastLine",
            "permissionPrompt",
            "rights",
            "artifacts",
        ] {
            assert!(!good[field].is_null(), "{field} is not read at all");
            for later in [
                Value::Null,
                json!(7),
                json!("later"),
                json!([1]),
                json!({"works": "later"}),
                json!({"from": "robot", "text": "x"}),
                json!({"from": "user"}),
            ] {
                if field == "statusAtMs" && later.is_u64() {
                    continue;
                }
                let mut odd = known.clone();
                odd[field] = later.clone();
                let mut got = read(json!([odd, known]));
                assert_eq!(got[1], good, "{field}: {later}");
                // Nothing is made up in its place.
                let nothing = [Value::Null, json!([]), json!({})];
                assert!(nothing.contains(&got[0][field]), "{field}: {later}");
                got[0][field] = good[field].clone();
                assert_eq!(got[0], good, "{field}: {later}");
            }
        }
    }

    #[test]
    fn term_event_session_report_fields_roundtrip() {
        let id = Uuid::new_v4();
        let msg = ClientMsg::TermEvent {
            terminal: id,
            run: 2,
            status: AgentStatus::Finished,
            session_id: Some("01a24af8-817a".into()),
            session_reason: Some("new".into()),
            session_incarnation: Some("a1b2".into()),
            session_seq: Some(7),
            link_only: true,
            session_cwd: Some("/w".into()),
            background: Vec::new(),
            aside: false,
            turn: None,
        };
        let b = body(encode_msg(&msg, Some(5)).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            format!(
                r#"{{"id":5,"t":"term.event","terminal":"{id}","run":2,"status":"finished","sessionId":"01a24af8-817a","sessionReason":"new","sessionIncarnation":"a1b2","sessionSeq":7,"linkOnly":true,"sessionCwd":"/w"}}"#
            )
        );
        assert_eq!(decode_inbound(&b).unwrap(), Inbound { id: Some(5), msg });
        // Absent: the earlier shape, `linkOnly` false.
        let raw =
            json!({"t":"term.event","terminal":id,"run":2,"status":"finished","sessionId":"x"});
        match decode_inbound(raw.to_string().as_bytes()).unwrap().msg {
            ClientMsg::TermEvent {
                session_reason,
                session_seq,
                link_only,
                ..
            } => assert_eq!(
                (session_reason, session_seq, link_only),
                (None, None, false)
            ),
            m => panic!("{m:?}"),
        }
    }

    #[test]
    fn term_event_unknown_status_invalid_keeps_id() {
        let id = Uuid::new_v4();
        let raw = json!({"t":"term.event","id":9,"terminal":id,"run":1,"status":"bogus"});
        let e = decode_inbound(raw.to_string().as_bytes()).unwrap_err();
        assert!(
            matches!(&e, DecodeError::Invalid { id: Some(9), t, .. } if t == "term.event"),
            "{e:?}"
        );
    }

    #[test]
    fn terminals_status_at_and_last_line_golden() {
        let id = Uuid::new_v4();
        let info = TerminalInfo {
            status_at_ms: Some(1_700_000_000_123),
            last_line: Some(LastLine {
                from: Speaker::Agent,
                text: "Refactor done.".into(),
                sender: None,
            }),
            terminal: id,
            ..info_with(Some(AgentStatus::Finished))
        };
        let list = ServerMsg::Terminals { list: vec![info] };
        let b = body(encode_msg(&list, None).unwrap());
        let s = String::from_utf8(b.clone()).unwrap();
        assert!(
            s.ends_with(
                r#""agentStatus":"finished","statusAtMs":1700000000123,"lastLine":{"from":"agent","text":"Refactor done."}}]}"#
            ),
            "{s}"
        );
        assert_eq!(decode_server(&b).unwrap(), list);
        assert_eq!(serde_json::to_value(Speaker::User).unwrap(), json!("user"));
    }

    #[test]
    fn new_fields_omitted_when_none() {
        let b = body(
            encode_msg(
                &ServerMsg::Terminals {
                    list: vec![info_with(Some(AgentStatus::Working))],
                },
                None,
            )
            .unwrap(),
        );
        let s = String::from_utf8_lossy(&b);
        assert!(!s.contains("statusAtMs"), "{s}");
        assert!(!s.contains("lastLine"), "{s}");
    }

    #[test]
    fn terminal_info_from_older_daemon_decodes() {
        let id = Uuid::new_v4();
        let raw = json!({"t":"terminals","list":[{"terminal":id,"spec":{"cwd":"/w"},"meta":{},
            "createdAtMs":1,"pid":2,"exitCode":null,"agentStatus":"working"}]});
        let ServerMsg::Terminals { list } = decode_server(raw.to_string().as_bytes()).unwrap()
        else {
            panic!()
        };
        assert_eq!(list[0].agent_status, Some(AgentStatus::Working));
        assert_eq!(list[0].status_at_ms, None);
        assert_eq!(list[0].last_line, None);
    }

    #[test]
    fn session_subscribe_page_unsubscribe_golden() {
        let id = Uuid::new_v4();
        for (msg, want) in [
            (
                ClientMsg::SessionSubscribe {
                    terminal: id,
                    limit: None,
                },
                format!(r#"{{"id":3,"t":"session.subscribe","terminal":"{id}"}}"#),
            ),
            (
                ClientMsg::SessionSubscribe {
                    terminal: id,
                    limit: Some(20),
                },
                format!(r#"{{"id":3,"t":"session.subscribe","terminal":"{id}","limit":20}}"#),
            ),
            (
                ClientMsg::SessionPage {
                    terminal: id,
                    gen: 7,
                    before: 4096,
                    limit: Some(50),
                },
                format!(
                    r#"{{"id":3,"t":"session.page","terminal":"{id}","gen":7,"before":4096,"limit":50}}"#
                ),
            ),
            (
                ClientMsg::SessionUnsubscribe { terminal: id },
                format!(r#"{{"id":3,"t":"session.unsubscribe","terminal":"{id}"}}"#),
            ),
        ] {
            let b = body(encode_msg(&msg, Some(3)).unwrap());
            assert_eq!(String::from_utf8(b.clone()).unwrap(), want);
            assert_eq!(decode_inbound(&b).unwrap(), Inbound { id: Some(3), msg });
        }
        // `gen` and `before` are required on a page request.
        let raw = json!({"t":"session.page","id":4,"terminal":id,"before":1});
        assert!(matches!(
            decode_inbound(raw.to_string().as_bytes()),
            Err(DecodeError::Invalid { id: Some(4), .. })
        ));
    }

    fn sample_entries() -> Vec<ChatEntry> {
        vec![
            ChatEntry {
                id: "2:0".into(),
                at_ms: Some(1_700_000_000_000),
                item: ChatItem::User {
                    text: "fix it".into(),
                    truncated: false,
                    from: None,
                },
            },
            ChatEntry {
                id: "2:90.1".into(),
                at_ms: None,
                item: ChatItem::ToolCall {
                    call: Some("toolu_1".into()),
                    name: "Bash".into(),
                    summary: "npm test".into(),
                    input: Some(r#"{"command":"npm test"}"#.into()),
                    truncated: false,
                    step: Some(Step {
                        kind: StepKind::Run,
                        target: "npm test".into(),
                        about: None,
                        added: None,
                        removed: None,
                    }),
                },
            },
            ChatEntry {
                id: "2:200".into(),
                at_ms: None,
                item: ChatItem::ToolResult {
                    call: Some("toolu_1".into()),
                    text: "3 passed".into(),
                    error: true,
                    truncated: true,
                    declined: false,
                },
            },
            ChatEntry {
                id: "2:300".into(),
                at_ms: None,
                item: ChatItem::Agent {
                    text: "Done.".into(),
                    truncated: true,
                },
            },
        ]
    }

    #[test]
    fn session_append_golden() {
        let id = Uuid::new_v4();
        let msg = ServerMsg::SessionAppend {
            terminal: id,
            gen: 2,
            reset: true,
            session: Some("s1".into()),
            items: sample_entries(),
            before: Some(12),
        };
        let b = body(encode_msg(&msg, None).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            format!(
                concat!(
                    r#"{{"t":"session.append","terminal":"{}","gen":2,"reset":true,"session":"s1","items":["#,
                    r#"{{"id":"2:0","atMs":1700000000000,"kind":"user","text":"fix it"}},"#,
                    r#"{{"id":"2:90.1","kind":"tool-call","call":"toolu_1","name":"Bash","summary":"npm test","input":"{{\"command\":\"npm test\"}}","step":{{"kind":"run","target":"npm test"}}}},"#,
                    r#"{{"id":"2:200","kind":"tool-result","call":"toolu_1","text":"3 passed","error":true,"truncated":true}},"#,
                    r#"{{"id":"2:300","kind":"agent","text":"Done.","truncated":true}}],"before":12}}"#
                ),
                id
            )
        );
        assert_eq!(decode_server(&b).unwrap(), msg);
        // A plain append: no `before`, and an unlinked session is `null`.
        let msg = ServerMsg::SessionAppend {
            terminal: id,
            gen: 3,
            reset: false,
            session: None,
            items: vec![],
            before: None,
        };
        let b = body(encode_msg(&msg, None).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            format!(
                r#"{{"t":"session.append","terminal":"{id}","gen":3,"reset":false,"session":null,"items":[]}}"#
            )
        );
        assert_eq!(decode_server(&b).unwrap(), msg);
    }

    #[test]
    fn session_page_golden() {
        let page = SessionPage {
            gen: 1,
            session: None,
            items: vec![],
            before: None,
        };
        assert_eq!(
            serde_json::to_string(&page).unwrap(),
            r#"{"gen":1,"session":null,"items":[]}"#
        );
        let page = SessionPage {
            gen: 4,
            session: Some("abc".into()),
            items: sample_entries(),
            before: Some(99),
        };
        let v = serde_json::to_value(&page).unwrap();
        assert_eq!(v["before"], json!(99));
        assert_eq!(serde_json::from_value::<SessionPage>(v).unwrap(), page);
    }

    #[test]
    fn chat_entries_lenient() {
        let id = Uuid::new_v4();
        let items = json!([
            {"id":"1:0","kind":"user","text":"kept"},
            {"id":"1:1","kind":"hologram","text":"newer daemon"},
            {"id":"1:2","kind":"agent"},
            7,
            {"kind":"agent","text":"no id"},
            {"id":"1:3","kind":"tool-result","text":"out","future":true},
            {"id":"1:4","kind":"tool-call","name":"x","summary":"y","step":{"kind":"newer","target":"z"}},
        ]);
        let raw = json!({"t":"session.append","terminal":id,"gen":1,"reset":false,
                         "session":"s","items":items});
        let ServerMsg::SessionAppend { items: got, .. } =
            decode_server(raw.to_string().as_bytes()).unwrap()
        else {
            panic!()
        };
        let ids: Vec<_> = got.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["1:0", "1:3", "1:4"]);
        assert!(matches!(
            &got[2].item,
            ChatItem::ToolCall { step: None, .. }
        ));
        assert_eq!(
            got[1].item,
            ChatItem::ToolResult {
                call: None,
                text: "out".into(),
                error: false,
                truncated: false,
                declined: false
            }
        );
        let page: SessionPage =
            serde_json::from_value(json!({"gen":1,"session":null,"items":items,"before":5}))
                .unwrap();
        assert_eq!(page.items, got);
        assert_eq!(page.before, Some(5));
        // `items` missing or null reads as none.
        let page: SessionPage =
            serde_json::from_value(json!({"gen":1,"session":null,"items":null})).unwrap();
        assert!(page.items.is_empty());
    }

    #[test]
    fn session_append_is_known_server_type() {
        assert!(SERVER_TYPES.contains(&"session.append"));
        // A bad known message is Invalid (answerable), an unknown type is UnknownType.
        let raw = json!({"t":"session.append","gen":1});
        assert!(matches!(
            decode_server(raw.to_string().as_bytes()),
            Err(DecodeError::Invalid { .. })
        ));
        assert!(matches!(
            decode_server(br#"{"t":"session.future"}"#),
            Err(DecodeError::UnknownType { .. })
        ));
        for t in ["session.subscribe", "session.page", "session.unsubscribe"] {
            assert!(CLIENT_TYPES.contains(&t), "{t}");
        }
    }

    #[test]
    fn past_session_serde_shape() {
        let raw = json!({
            "sessions": [
                {"id": "11111111-2222", "agent": "claude", "title": "fix the bug",
                 "modifiedMs": 1_767_398_400_000u64, "messageCount": 3, "gitBranch": "main"},
                {"id": "0199aaaa", "agent": "codex", "title": "",
                 "modifiedMs": 1_767_398_300_000u64, "messageCount": 0}
            ],
            "next": {"modifiedMs": 1_767_398_300_000u64, "agent": "codex", "id": "0199aaaa"}
        });
        let page: PastSessionsPage = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(page.sessions.len(), 2);
        assert_eq!(page.sessions[0].git_branch.as_deref(), Some("main"));
        assert_eq!(page.sessions[1].git_branch, None);
        assert_eq!(page.next, Some(page.sessions[1].cursor()));
        // Round trip: the same JSON, `gitBranch` left out when absent.
        assert_eq!(serde_json::to_value(&page).unwrap(), raw);
        // The last page.
        let last: PastSessionsPage =
            serde_json::from_value(json!({"sessions": [], "next": null})).unwrap();
        assert_eq!(last.next, None);
        assert_eq!(
            serde_json::to_value(&last).unwrap(),
            json!({"sessions": [], "next": null})
        );
    }

    fn sample_prompt() -> PermissionPrompt {
        PermissionPrompt {
            id: 1_700_000_000_123,
            text: "Bash command\nls -la\nDo you want to proceed?".into(),
            options: vec![
                PromptOption {
                    label: "Yes".into(),
                },
                PromptOption {
                    label: "No, and tell Claude what to do differently".into(),
                },
            ],
        }
    }

    #[test]
    fn permission_prompt_golden() {
        let info = TerminalInfo {
            permission_prompt: Some(sample_prompt()),
            ..info_with(Some(AgentStatus::NeedsYou))
        };
        let list = ServerMsg::Terminals { list: vec![info] };
        let b = body(encode_msg(&list, None).unwrap());
        let s = String::from_utf8(b.clone()).unwrap();
        assert!(
            s.ends_with(concat!(
                r#""agentStatus":"needs-you","permissionPrompt":{"id":1700000000123,"#,
                r#""text":"Bash command\nls -la\nDo you want to proceed?","options":["#,
                r#"{"label":"Yes"},{"label":"No, and tell Claude what to do differently"}]}}]}"#
            )),
            "{s}"
        );
        assert_eq!(decode_server(&b).unwrap(), list);
        // A text-only prompt lists no options.
        let text_only = PermissionPrompt {
            id: 2,
            text: "x".into(),
            options: vec![],
        };
        assert_eq!(
            serde_json::to_string(&text_only).unwrap(),
            r#"{"id":2,"text":"x","options":[]}"#
        );
        // Omitted when `None`.
        let b = body(
            encode_msg(
                &ServerMsg::Terminals {
                    list: vec![info_with(Some(AgentStatus::NeedsYou))],
                },
                None,
            )
            .unwrap(),
        );
        assert!(!String::from_utf8_lossy(&b).contains("permissionPrompt"));
    }

    #[test]
    fn permission_prompt_malformed_reads_absent() {
        let id = Uuid::new_v4();
        let entry = |p: Value| {
            json!({"terminal":id,"spec":{"cwd":"/w"},"meta":{},"createdAtMs":1,"pid":2,
                   "exitCode":null,"agentStatus":"needs-you","permissionPrompt":p})
        };
        let raw = json!({"t":"terminals","list":[
            entry(json!("Do you want to proceed?")),
            entry(json!({"text":"x","options":[]})),
            entry(json!({"id":"7","text":"x","options":[]})),
            entry(json!({"id":7,"text":"x","options":[{"title":"Yes"}]})),
            entry(json!({"id":7,"text":"x","options":"Yes"})),
            entry(json!({"id":-1,"text":"x","options":[]})),
            entry(json!(null)),
            entry(json!({"id":7,"text":"x","options":[{"label":"Yes","key":"1"}],"future":1})),
        ]});
        let ServerMsg::Terminals { list } = decode_server(raw.to_string().as_bytes()).unwrap()
        else {
            panic!()
        };
        assert_eq!(list.len(), 8);
        for t in &list[..7] {
            assert_eq!(t.permission_prompt, None);
            assert_eq!(t.agent_status, Some(AgentStatus::NeedsYou));
        }
        // Unknown extra fields are ignored.
        assert_eq!(
            list[7].permission_prompt,
            Some(PermissionPrompt {
                id: 7,
                text: "x".into(),
                options: vec![PromptOption {
                    label: "Yes".into()
                }],
            })
        );
    }

    #[test]
    fn term_answer_golden_roundtrip() {
        let id = Uuid::parse_str("00000000-0000-0000-0000-000000000007").unwrap();
        let msg = ClientMsg::TermAnswer {
            terminal: id,
            prompt: 1_700_000_000_123,
            option: 1,
        };
        let b = body(encode_msg(&msg, Some(9)).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            r#"{"id":9,"t":"term.answer","terminal":"00000000-0000-0000-0000-000000000007","prompt":1700000000123,"option":1}"#
        );
        assert_eq!(decode_inbound(&b).unwrap(), Inbound { id: Some(9), msg });
        assert!(CLIENT_TYPES.contains(&"term.answer"));
    }

    #[test]
    fn term_stop_golden_roundtrip() {
        let id = Uuid::parse_str("00000000-0000-0000-0000-000000000007").unwrap();
        let msg = ClientMsg::TermStop {
            terminal: id,
            status_at_ms: 1_700_000_000_123,
        };
        let b = body(encode_msg(&msg, Some(9)).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            r#"{"id":9,"t":"term.stop","terminal":"00000000-0000-0000-0000-000000000007","statusAtMs":1700000000123}"#
        );
        assert_eq!(decode_inbound(&b).unwrap(), Inbound { id: Some(9), msg });
        assert!(CLIENT_TYPES.contains(&"term.stop"));
        assert!(crate::CAPABILITIES.contains(&crate::cap::TERM_STOP));
        // Which work it means is never left out.
        let raw = json!({"t":"term.stop","id":5,"terminal":id});
        assert!(decode_inbound(raw.to_string().as_bytes()).is_err());
    }

    #[test]
    fn term_commands_golden_roundtrip() {
        let id = Uuid::parse_str("00000000-0000-0000-0000-000000000007").unwrap();
        let msg = ClientMsg::TermCommands { terminal: id };
        let b = body(encode_msg(&msg, Some(9)).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            r#"{"id":9,"t":"term.commands","terminal":"00000000-0000-0000-0000-000000000007"}"#
        );
        assert_eq!(decode_inbound(&b).unwrap(), Inbound { id: Some(9), msg });
        assert!(CLIENT_TYPES.contains(&"term.commands"));
        assert!(crate::CAPABILITIES.contains(&crate::cap::TERM_COMMANDS));
        let bare: AgentCommand = serde_json::from_str(r#"{"name":"a","text":"/a"}"#).unwrap();
        assert!(bare.about.is_empty());
    }

    #[test]
    fn term_answer_missing_field_invalid_with_id() {
        let id = Uuid::new_v4();
        for raw in [
            json!({"t":"term.answer","id":5,"terminal":id,"option":0}),
            json!({"t":"term.answer","id":5,"terminal":id,"prompt":3}),
            json!({"t":"term.answer","id":5,"prompt":3,"option":0}),
            json!({"t":"term.answer","id":5,"terminal":id,"prompt":3,"option":-1}),
        ] {
            let e = decode_inbound(raw.to_string().as_bytes()).unwrap_err();
            assert!(
                matches!(&e, DecodeError::Invalid { id: Some(5), t, .. } if t == "term.answer"),
                "{raw}: {e:?}"
            );
        }
    }

    #[test]
    fn submit_text_rules() {
        use SubmitTextError::*;
        let max = "x".repeat(SUBMIT_MAX_BYTES);
        let over = "x".repeat(SUBMIT_MAX_BYTES + 1);
        // `\r\n` counts as one byte once normalized: a reply at the limit with them fits.
        let crlf_at_max = format!("{}\r\n", "x".repeat(SUBMIT_MAX_BYTES - 1));
        for (input, want) in [
            ("a\r\nb\rc", Ok("a\nb\nc")),
            ("tab\there", Ok("tab\there")),
            ("emoji 🦀 ünïcode", Ok("emoji 🦀 ünïcode")),
            ("/compact", Ok("/compact")),
            ("!ls", Ok("!ls")),
            (max.as_str(), Ok(max.as_str())),
            ("", Err(Blank)),
            ("  \n ", Err(Blank)),
            ("\r\n\t", Err(Blank)),
            (over.as_str(), Err(TooLong)),
            ("a\x1bb", Err(Control)),
            // The end of a bracketed paste: never inside one.
            ("x\x1b[201~\r", Err(Control)),
            ("a\0b", Err(Control)),
            ("a\x7fb", Err(Control)),
            ("a\u{85}b", Err(Control)),
            ("a\u{9b}201~", Err(Control)),
            ("a\x03", Err(Control)),
            ("a\x08", Err(Control)),
        ] {
            assert_eq!(
                submit_text(input).as_deref().map_err(|e| *e),
                want,
                "{input:?}"
            );
        }
        assert_eq!(submit_text(&crlf_at_max).unwrap().len(), SUBMIT_MAX_BYTES);
        assert_eq!(Blank.to_string(), "reply is blank");
    }

    #[test]
    fn term_submit_golden_roundtrip() {
        let id = Uuid::parse_str("00000000-0000-0000-0000-000000000007").unwrap();
        let reply = Uuid::parse_str("00000000-0000-0000-0000-0000000000a1").unwrap();
        let msg = ClientMsg::TermSubmit {
            handled_completion_id: None,
            terminal: id,
            reply,
            text: "fix it\nplease 🦀".into(),
            files: vec![],
        };
        // The whole path: encoded as a frame, read back, decoded as a Host would.
        let frame = encode_msg(&msg, Some(4)).unwrap();
        let b = body(frame);
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            r#"{"id":4,"t":"term.submit","terminal":"00000000-0000-0000-0000-000000000007","reply":"00000000-0000-0000-0000-0000000000a1","text":"fix it\nplease 🦀"}"#
        );
        assert_eq!(decode_inbound(&b).unwrap(), Inbound { id: Some(4), msg });
        assert!(CLIENT_TYPES.contains(&"term.submit"));
        // A missing field is answerable.
        for raw in [
            json!({"t":"term.submit","id":5,"terminal":id,"reply":reply}),
            json!({"t":"term.submit","id":5,"text":"x","reply":reply}),
            json!({"t":"term.submit","id":5,"terminal":id,"text":7,"reply":reply}),
            json!({"t":"term.submit","id":5,"terminal":id,"text":"x"}),
            json!({"t":"term.submit","id":5,"terminal":id,"text":"x","reply":"no"}),
        ] {
            let e = decode_inbound(raw.to_string().as_bytes()).unwrap_err();
            assert!(
                matches!(&e, DecodeError::Invalid { id: Some(5), t, .. } if t == "term.submit"),
                "{raw}: {e:?}"
            );
        }
    }

    #[test]
    fn term_submit_files_roundtrip_and_default() {
        let id = Uuid::parse_str("00000000-0000-0000-0000-000000000007").unwrap();
        let reply = Uuid::parse_str("00000000-0000-0000-0000-0000000000a1").unwrap();
        let msg = ClientMsg::TermSubmit {
            handled_completion_id: None,
            terminal: id,
            reply,
            text: String::new(),
            files: vec!["/run/user/1000/ottiri/tmp/ottiri-clipboard/1-a.jpg".into()],
        };
        let b = body(encode_msg(&msg, Some(4)).unwrap());
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            r#"{"id":4,"t":"term.submit","terminal":"00000000-0000-0000-0000-000000000007","reply":"00000000-0000-0000-0000-0000000000a1","text":"","files":["/run/user/1000/ottiri/tmp/ottiri-clipboard/1-a.jpg"]}"#
        );
        assert_eq!(decode_inbound(&b).unwrap(), Inbound { id: Some(4), msg });
        // A message without files.
        let old = json!({"t":"term.submit","id":5,"terminal":id,"reply":reply,"text":"x"});
        assert_eq!(
            decode_inbound(old.to_string().as_bytes()).unwrap().msg,
            ClientMsg::TermSubmit {
                handled_completion_id: None,
                terminal: id,
                reply,
                text: "x".into(),
                files: vec![]
            }
        );
        let bad =
            json!({"t":"term.submit","id":5,"terminal":id,"reply":reply,"text":"x","files":[1]});
        assert!(decode_inbound(bad.to_string().as_bytes()).is_err());
    }

    #[test]
    fn submit_reply_allows_a_blank_caption_with_files() {
        use SubmitTextError::*;
        assert_eq!(submit_reply("", 1), Ok(None));
        assert_eq!(submit_reply(" \r\n", 4), Ok(None));
        assert_eq!(submit_reply("", 0), Err(Blank));
        assert_eq!(submit_reply("a\r\nb", 1), Ok(Some("a\nb".into())));
        assert_eq!(submit_reply("a\x1b", 1), Err(Control));
        assert_eq!(
            submit_reply(&"x".repeat(SUBMIT_MAX_BYTES + 1), 1),
            Err(TooLong)
        );
    }
}

#[cfg(test)]
mod completion_attention_tests {
    use super::*;

    #[test]
    fn completion_attention_wire_and_old_snapshot() {
        let id = Uuid::new_v4();
        let raw = serde_json::json!({"terminal":id,"spec":{"cwd":"/p"},"meta":{},"createdAtMs":1,"pid":null,"exitCode":null});
        let mut info: TerminalInfo = serde_json::from_value(raw).unwrap();
        assert!(info.completion_attention.is_none());
        assert!(serde_json::to_value(&info)
            .unwrap()
            .get("completionAttention")
            .is_none());
        info.completion_attention = Some(CompletionAttention {
            completion_id: id,
            input_handled: false,
        });
        let value = serde_json::to_value(&info).unwrap();
        assert_eq!(
            value["completionAttention"],
            serde_json::json!({"completionId":id,"inputHandled":false})
        );
        assert_eq!(serde_json::from_value::<TerminalInfo>(value).unwrap(), info);
        assert!(crate::CAPABILITIES.contains(&crate::cap::TERM_COMPLETION_ATTENTION));
        assert_eq!(crate::PROTOCOL.min, 1);
        assert_eq!(crate::PROTOCOL.max, 1);
    }

    #[test]
    fn optional_input_metadata_is_lenient_and_preserves_wire_names() {
        let id = Uuid::new_v4();
        for method in ["term.input", "term.submit"] {
            for bad in [
                Value::Null,
                Value::Bool(true),
                serde_json::json!(123),
                serde_json::json!({}),
                serde_json::json!([]),
                serde_json::json!("not-a-uuid"),
            ] {
                let raw = serde_json::json!({"t":method,"id":7,"terminal":id,"reply":id,"data":"ö","text":"reply","handledCompletionId":bad});
                let msg = decode_inbound(raw.to_string().as_bytes()).unwrap().msg;
                match &msg {
                    ClientMsg::TermInput {
                        data,
                        handled_completion_id,
                        ..
                    } => {
                        assert_eq!(data, "ö");
                        assert_eq!(*handled_completion_id, None);
                    }
                    ClientMsg::TermSubmit {
                        text,
                        handled_completion_id,
                        ..
                    } => {
                        assert_eq!(text, "reply");
                        assert_eq!(*handled_completion_id, None);
                    }
                    _ => panic!("wrong message"),
                }
                assert!(serde_json::to_value(msg)
                    .unwrap()
                    .get("handledCompletionId")
                    .is_none());
            }
        }
        for msg in [
            ClientMsg::TermInput {
                terminal: id,
                data: "x".into(),
                handled_completion_id: Some(id),
                typed: None,
            },
            ClientMsg::TermSubmit {
                terminal: id,
                reply: id,
                text: "reply".into(),
                files: vec![],
                handled_completion_id: Some(id),
            },
        ] {
            let value = serde_json::to_value(&msg).unwrap();
            assert_eq!(value["handledCompletionId"], id.to_string());
            assert!(value.get("handled_completion_id").is_none());
            assert_eq!(
                decode_inbound(value.to_string().as_bytes()).unwrap().msg,
                msg
            );
        }
    }

    #[test]
    fn standalone_is_strict_id_res_request() {
        let id = Uuid::new_v4();
        let msg = ClientMsg::TermInputHandled {
            terminal: id,
            completion_id: id,
        };
        let value = serde_json::to_value(&msg).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"t":"term.input-handled","terminal":id,"completionId":id})
        );
        let mut request = value;
        request["id"] = 9.into();
        assert_eq!(
            decode_inbound(request.to_string().as_bytes()).unwrap(),
            Inbound { id: Some(9), msg }
        );
        request["completionId"] = "invalid".into();
        assert!(matches!(
            decode_inbound(request.to_string().as_bytes()),
            Err(DecodeError::Invalid { id: Some(9), .. })
        ));
    }
}

#[cfg(test)]
mod attended_tests {
    use super::*;

    #[test]
    fn attended_wire_round_trip() {
        let (a, b, who) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let msg = ClientMsg::TermAttended {
            terminals: vec![a, b],
            ttl_ms: 90_000,
            attendant: who,
        };
        let value = serde_json::to_value(&msg).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"t":"term.attended","terminals":[a,b],"ttlMs":90_000,"attendant":who})
        );
        // Sent as a notice: no `id`, no `res`.
        assert_eq!(
            decode_inbound(value.to_string().as_bytes()).unwrap(),
            Inbound { id: None, msg }
        );
        // The end of a lease, and a sender that names no attendant.
        let end = serde_json::json!({"t":"term.attended","terminals":[],"ttlMs":0});
        assert_eq!(
            decode_inbound(end.to_string().as_bytes()).unwrap().msg,
            ClientMsg::TermAttended {
                terminals: vec![],
                ttl_ms: 0,
                attendant: Uuid::nil(),
            }
        );
        assert!(crate::CAPABILITIES.contains(&crate::cap::TERM_ATTENDED));
    }

    /// A Daemon from before the capability does not know the message: it must not be sent
    /// there, and a peer that sends it anyway gets an ordinary "unknown" back, not a broken
    /// connection.
    #[test]
    fn attended_is_unknown_to_an_old_peer() {
        #[derive(Deserialize)]
        #[serde(tag = "t")]
        enum Old {
            #[serde(rename = "term.detach")]
            #[allow(dead_code)]
            TermDetach { terminal: Uuid },
        }
        let wire = serde_json::to_string(&ClientMsg::TermAttended {
            terminals: vec![Uuid::new_v4()],
            ttl_ms: 1,
            attendant: Uuid::nil(),
        })
        .unwrap();
        assert!(serde_json::from_str::<Old>(&wire).is_err());
        // What this side answers to a type it does not know: a per-message error.
        let unknown = br#"{"t":"term.from-the-future","id":4,"terminals":[]}"#;
        assert!(matches!(
            decode_inbound(unknown),
            Err(DecodeError::UnknownType { id: Some(4), .. })
        ));
        // An old Daemon's hello lacks the capability, which is what the Desktop gates on.
        let old: Hello = serde_json::from_str(
            r#"{"protocol":{"min":1,"max":1},"version":"1.5.0","capabilities":["term","push"]}"#,
        )
        .unwrap();
        assert!(!old
            .capabilities
            .iter()
            .any(|c| c == crate::cap::TERM_ATTENDED));
    }
}

#[cfg(test)]
mod open_url_tests {
    use super::*;
    use crate::frame::Frame;

    #[test]
    fn open_url_request_golden() {
        let t = Uuid::parse_str("6f1c2c4e-1b7a-4c1e-9a52-0d8f0e3b7a11").unwrap();
        let msg = ClientMsg::TermOpenUrl {
            terminal: t,
            run: 1764680000123,
            url: "https://example.com/y?a=1&b=2".into(),
        };
        let wire = encode_msg(&msg, Some(1)).unwrap();
        let Some(Frame::Json(b)) =
            crate::frame::read_frame(&mut std::io::Cursor::new(wire), crate::frame::MAX_FRAME_LEN)
                .unwrap()
        else {
            panic!()
        };
        assert_eq!(
            String::from_utf8(b.clone()).unwrap(),
            r#"{"id":1,"t":"term.open-url","terminal":"6f1c2c4e-1b7a-4c1e-9a52-0d8f0e3b7a11","run":1764680000123,"url":"https://example.com/y?a=1&b=2"}"#
        );
        assert_eq!(decode_inbound(&b).unwrap(), Inbound { id: Some(1), msg });
    }

    #[test]
    fn open_url_notice_golden() {
        let t = Uuid::parse_str("6f1c2c4e-1b7a-4c1e-9a52-0d8f0e3b7a11").unwrap();
        let msg = ServerMsg::TermOpenUrl {
            terminal: t,
            url: "https://example.com/x".into(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(
            json,
            r#"{"t":"term.open-url","terminal":"6f1c2c4e-1b7a-4c1e-9a52-0d8f0e3b7a11","url":"https://example.com/x"}"#
        );
        assert_eq!(decode_server(json.as_bytes()).unwrap(), msg);
    }

    /// A Desktop from before the capability reads the notice as an unknown type, which its
    /// reader skips: the link is not broken (and the Daemon does not send it there anyway).
    #[test]
    fn open_url_is_unknown_to_an_old_desktop() {
        const OLD_SERVER_TYPES: &[&str] = &[
            "hello",
            "res",
            "terminals",
            "term.exit",
            "error",
            "session.append",
            "term.size",
        ];
        let json = r#"{"t":"term.open-url","terminal":"6f1c2c4e-1b7a-4c1e-9a52-0d8f0e3b7a11","url":"https://example.com/x"}"#;
        let (v, t, id) = split(json.as_bytes()).unwrap();
        assert!(matches!(
            typed::<ServerMsg>(v, t, id, OLD_SERVER_TYPES),
            Err(DecodeError::UnknownType { .. })
        ));
    }
}

/// The Chat View reply queue's wire, against
/// `testdata/reply-queue.json`, which the Mobile's ffi shares.
#[cfg(test)]
mod reply_queue_tests {
    use super::*;
    use crate::frame::{read_frame, Frame, MAX_FRAME_LEN};
    use serde_json::json;

    fn body(frame: Vec<u8>) -> Vec<u8> {
        match read_frame(&mut std::io::Cursor::new(frame), MAX_FRAME_LEN)
            .unwrap()
            .unwrap()
        {
            Frame::Json(b) => b,
            f => panic!("{f:?}"),
        }
    }

    fn vectors() -> Value {
        const PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/reply-queue.json");
        serde_json::from_slice(&std::fs::read(PATH).unwrap()).unwrap()
    }

    fn cases<'a>(v: &'a Value, kind: &str) -> Vec<(&'a str, &'a Value)> {
        v[kind]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["name"].as_str().unwrap(), &c["json"]))
            .collect()
    }

    /// A client that leaves the id out is refused (answerable), never accepted without one:
    /// without it a repeated reply could not be recognised.
    #[test]
    fn submit_requires_reply_id() {
        let t = Uuid::new_v4();
        for raw in [
            json!({"t":"term.submit","id":3,"terminal":t,"text":"x"}),
            json!({"t":"term.submit","id":3,"terminal":t,"text":"x","reply":null}),
            json!({"t":"term.submit","id":3,"terminal":t,"text":"x","reply":"not-a-uuid"}),
        ] {
            let e = decode_inbound(raw.to_string().as_bytes()).unwrap_err();
            assert!(
                matches!(&e, DecodeError::Invalid { id: Some(3), t, .. } if t == "term.submit"),
                "{raw}: {e:?}"
            );
        }
        let ok = json!({"t":"term.submit","id":3,"terminal":t,"text":"x","reply":t});
        assert!(matches!(
            decode_inbound(ok.to_string().as_bytes()).unwrap().msg,
            ClientMsg::TermSubmit { reply, .. } if reply == t
        ));
    }

    /// Every vector decodes with the production decoders and encodes back to the same JSON:
    /// one per state and reason, the event, the status request and answer, the cancel.
    #[test]
    fn reply_state_vectors_round_trip() {
        let v = vectors();
        let client = cases(&v, "client");
        assert_eq!(client.len(), 4);
        for (name, json) in client {
            let b = json.to_string();
            let inbound = decode_inbound(b.as_bytes()).unwrap_or_else(|e| panic!("{name}: {e}"));
            let b = body(encode_msg(&inbound.msg, inbound.id).unwrap());
            let back: Value = serde_json::from_slice(&b).unwrap();
            assert_eq!(&back, json, "{name}");
        }
        let accepted = cases(&v, "accepted");
        // Every state, and every reason but `other`.
        assert_eq!(accepted.len(), 5 + 7, "{accepted:?}");
        for (name, json) in accepted {
            let a: SubmitAccepted =
                serde_json::from_value(json.clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_ne!(
                a.state,
                ReplyState::Returned {
                    reason: ReturnReason::Other
                }
            );
            assert_eq!(&serde_json::to_value(&a).unwrap(), json, "{name}");
        }
        for (name, json) in cases(&v, "server") {
            let b = json.to_string();
            let msg = decode_server(b.as_bytes()).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(&serde_json::to_value(&msg).unwrap(), json, "{name}");
            if let ServerMsg::Res(r) = &msg {
                // The answers' contents are the queue's own types.
                let ok = r.outcome.clone().into_result().unwrap();
                if ok.is_array() {
                    let list: Vec<ReplyStatusEntry> = serde_json::from_value(ok.clone()).unwrap();
                    assert_eq!(serde_json::to_value(&list).unwrap(), ok, "{name}");
                } else {
                    let a: SubmitAccepted = serde_json::from_value(ok.clone()).unwrap();
                    assert_eq!(serde_json::to_value(&a).unwrap(), ok, "{name}");
                }
            }
        }
        for (name, json) in cases(&v, "status") {
            let list: Vec<ReplyStatusEntry> = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(list.len(), 3, "{name}");
            assert_eq!(list[2].state, ReplyState::Unknown);
            assert_eq!(&serde_json::to_value(&list).unwrap(), json, "{name}");
        }
        // The exact flattened event, built here.
        let m = ServerMsg::TermSubmitState {
            terminal: Uuid::parse_str("00000000-0000-0000-0000-000000000007").unwrap(),
            reply: Uuid::parse_str("00000000-0000-0000-0000-0000000000a1").unwrap(),
            state: ReplyState::Returned {
                reason: ReturnReason::NeedsYou,
            },
            from: None,
            left_in_input: false,
        };
        let b = body(encode_msg(&m, None).unwrap());
        assert_eq!(
            std::str::from_utf8(&b).unwrap(),
            r#"{"t":"term.submit-state","terminal":"00000000-0000-0000-0000-000000000007","reply":"00000000-0000-0000-0000-0000000000a1","state":"returned","reason":"needs-you"}"#
        );
        assert_eq!(decode_server(&b).unwrap(), m);
    }

    /// A reason a later Daemon adds reads as `other`, in the event and in a status list,
    /// through the production decoder: a Mobile's list never fails on it.
    #[test]
    fn unknown_return_reason_decodes_as_other() {
        let t = Uuid::new_v4();
        let raw = json!({"t":"term.submit-state","terminal":t,"reply":t,"state":"returned","reason":"moon-phase"});
        assert_eq!(
            decode_server(raw.to_string().as_bytes()).unwrap(),
            ServerMsg::TermSubmitState {
                terminal: t,
                reply: t,
                state: ReplyState::Returned {
                    reason: ReturnReason::Other
                },
                from: None,
                left_in_input: false,
            }
        );
        let list: Vec<ReplyStatusEntry> = serde_json::from_value(json!([
            {"reply": t, "state": "returned", "reason": "moon-phase"},
            {"reply": t, "state": "sent"}
        ]))
        .unwrap();
        assert_eq!(
            list[0].state,
            ReplyState::Returned {
                reason: ReturnReason::Other
            }
        );
        assert_eq!(list[1].state, ReplyState::Sent);
        // A returned state without a reason is not a state.
        assert!(serde_json::from_value::<SubmitAccepted>(json!({"state":"returned"})).is_err());
    }

    /// The event is a known server type (an unknown one is skipped by every client); the two
    /// new requests are known client types.
    #[test]
    fn server_types_include_submit_state() {
        assert!(SERVER_TYPES.contains(&"term.submit-state"));
        for t in ["term.submit-status", "term.submit-cancel"] {
            assert!(CLIENT_TYPES.contains(&t), "{t}");
        }
        // A bad known message is answerable, not a broken connection.
        assert!(matches!(
            decode_server(br#"{"t":"term.submit-state","terminal":"x"}"#),
            Err(DecodeError::Invalid { .. })
        ));
        assert!(matches!(
            decode_inbound(br#"{"t":"term.submit-status","id":2,"terminal":"x"}"#),
            Err(DecodeError::Invalid { id: Some(2), .. })
        ));
        assert!(ReplyState::Sent.is_final());
        assert!(!ReplyState::Queued.is_final() && !ReplyState::Typing.is_final());
        assert_eq!(SUBMIT_QUEUE_MAX, 8);
        assert_eq!(SUBMIT_STATUS_MAX, 16);
    }
}

#[cfg(test)]
mod agent_control_tests {
    use super::*;
    use crate::agent_control::{
        AgentOp, CallerClaim, RightsChange, TerminalArg, TerminalRef, TerminalRights,
    };
    use serde_json::json;

    /// `agent.op` and `term.rights` are known client types, carried flat on the envelope:
    /// `{"t":"agent.op","id":1,"caller":{…},"op":"send","args":{…}}`.
    #[test]
    fn agent_op_envelope_round_trips() {
        let t = Uuid::from_u128(1);
        let msg = ClientMsg::AgentOp {
            caller: Some(CallerClaim {
                terminal: t,
                run: 7,
                key: "k".into(),
            }),
            op: AgentOp::Send {
                target: TerminalArg::new("a41d0000"),
                text: "Run the tests".into(),
                letter: None,
            },
        };
        let frame = encode_msg(&msg, Some(1)).unwrap();
        let json = &frame[5..];
        assert_eq!(
            serde_json::from_slice::<Value>(json).unwrap(),
            json!({"id": 1, "t": "agent.op", "caller": {"terminal": t, "run": 7, "key": "k"},
                "op": "send", "args": {"target": {"terminal": "a41d0000"}, "text": "Run the tests"}})
        );
        let back = decode_inbound(json).unwrap();
        assert_eq!(back.id, Some(1));
        assert_eq!(back.msg, msg);
        // The user: no caller; an operation without arguments.
        let user = decode_inbound(br#"{"t":"agent.op","id":2,"op":"whoami"}"#).unwrap();
        assert_eq!(
            user.msg,
            ClientMsg::AgentOp {
                caller: None,
                op: AgentOp::Whoami
            }
        );
        // An unknown operation is answerable, not a broken connection.
        assert!(matches!(
            decode_inbound(br#"{"t":"agent.op","id":3,"op":"format-disk"}"#),
            Err(DecodeError::Invalid { id: Some(3), .. })
        ));
        let rights = ClientMsg::TermRights {
            terminal: t,
            change: RightsChange::Control { on: true },
        };
        let v = serde_json::to_value(&rights).unwrap();
        assert_eq!(
            v,
            json!({"t": "term.rights", "terminal": t, "change": {"op": "control", "on": true}})
        );
        assert_eq!(
            decode_inbound(&serde_json::to_vec(&v).unwrap())
                .unwrap()
                .msg,
            rights
        );
        assert!(CLIENT_TYPES.contains(&"agent.op") && CLIENT_TYPES.contains(&"term.rights"));
    }

    fn info_json() -> Value {
        json!({"terminal": Uuid::from_u128(1), "spec": {"cwd": "/p"}, "meta": {},
            "createdAtMs": 1, "pid": null, "exitCode": null})
    }

    #[test]
    fn terminal_info_without_rights_decodes() {
        let i: TerminalInfo = serde_json::from_value(info_json()).unwrap();
        assert_eq!(i.rights, None);
        // And it is not written when there are none.
        assert!(serde_json::to_value(&i).unwrap().get("rights").is_none());
    }

    /// The pinned Mobile decodes the list with the struct as it was before rights: the new
    /// field is ignored, everything else reads the same.
    #[test]
    fn old_terminal_info_struct_ignores_rights() {
        #[derive(Deserialize, Debug, PartialEq)]
        #[serde(rename_all = "camelCase")]
        struct Old {
            terminal: Uuid,
            spec: LaunchSpec,
            meta: Map<String, Value>,
            created_at_ms: u64,
            pid: Option<u32>,
            exit_code: Option<i32>,
            #[serde(default)]
            agent_status: Option<AgentStatus>,
            #[serde(default)]
            status_at_ms: Option<u64>,
        }
        let mut with = info_json();
        with["agentStatus"] = json!("working");
        with["statusAtMs"] = json!(5);
        let without: Old = serde_json::from_value(with.clone()).unwrap();
        with["rights"] = json!({"control": true, "requests": [{"id": Uuid::from_u128(9),
            "right": {"kind": "control"}, "atMs": 3}]});
        let old: Old = serde_json::from_value(with.clone()).unwrap();
        assert_eq!(old, without);
        let new: TerminalInfo = serde_json::from_value(with).unwrap();
        assert!(new.rights.unwrap().control);
    }

    #[test]
    fn lenient_rights_drops_garbage() {
        for bad in [
            json!("yes"),
            json!({"links": 3}),
            json!({"control": "maybe"}),
            json!([1]),
        ] {
            let mut v = info_json();
            v["rights"] = bad;
            let list: ServerMsg =
                serde_json::from_value(json!({"t": "terminals", "list": [v, info_json()]}))
                    .unwrap();
            let ServerMsg::Terminals { list } = list else {
                panic!()
            };
            assert_eq!(list.len(), 2, "the list survives");
            assert_eq!(list[0].rights, None);
        }
        let mut v = info_json();
        v["rights"] = json!({"links": [{"target": {"terminal": Uuid::from_u128(2)},
            "by": {"kind": "desktop"}}]});
        let i: TerminalInfo = serde_json::from_value(v).unwrap();
        assert_eq!(
            i.rights.unwrap().links[0].target,
            TerminalRef::local(Uuid::from_u128(2))
        );
        assert!(TerminalRights::default().is_empty());
    }

    /// A malformed secret-bearing message is refused with a fixed error
    /// that quotes no field (serde would echo an unknown variant's text).
    #[test]
    fn secret_bearing_decode_errors_quote_nothing() {
        let words = "alpha bravo charlie delta";
        for raw in [
            serde_json::json!({"t": "agent.op", "id": 1, "op": "ring-approve",
                "args": {"code": "x", "expect": words}}),
            serde_json::json!({"t": "desktop.ring-admin", "op": "00000000-0000-0000-0000-000000000000",
                "request": {"kind": "approve", "code": "x", "expect": words}, "auth": words}),
        ] {
            let b = raw.to_string();
            let e = if raw["t"] == "agent.op" {
                decode_inbound(b.as_bytes()).map(|_| ()).unwrap_err()
            } else {
                decode_server(b.as_bytes()).map(|_| ()).unwrap_err()
            };
            let text = e.to_string();
            assert!(!text.contains("alpha"), "{text}");
            assert!(text.ends_with("invalid fields"), "{text}");
        }
        // Other messages keep serde's explanation.
        let e = decode_inbound(br#"{"t":"term.resize","id":6,"terminal":"bad"}"#).unwrap_err();
        assert!(!e.to_string().ends_with("invalid fields"));
    }

    /// The agent-origin marker (ADR-0012): additive and optional on every
    /// frame it is on; a frame without it reads as before.
    #[test]
    fn agent_origin_marker_wire() {
        use crate::agent_control::ChatSender;
        let t = Uuid::parse_str("00000000-0000-0000-0000-000000000007").unwrap();
        let m = ServerMsg::TermSubmitState {
            terminal: t,
            reply: t,
            state: ReplyState::Unconfirmed,
            from: Some(ChatSender::OtherAgent),
            left_in_input: true,
        };
        let b = serde_json::to_vec(&m).unwrap();
        assert_eq!(
            std::str::from_utf8(&b).unwrap(),
            r#"{"t":"term.submit-state","terminal":"00000000-0000-0000-0000-000000000007","reply":"00000000-0000-0000-0000-000000000007","state":"unconfirmed","from":{"kind":"other-agent"},"leftInInput":true}"#
        );
        assert_eq!(decode_server(&b).unwrap(), m);
        let plain = json!({"t":"term.submit-state","terminal":t,"reply":t,"state":"sent"});
        let ServerMsg::TermSubmitState {
            from,
            left_in_input,
            ..
        } = decode_server(plain.to_string().as_bytes()).unwrap()
        else {
            panic!()
        };
        assert_eq!((from, left_in_input), (None, false));

        let line = LastLine {
            from: Speaker::User,
            text: "From another Ottiri agent: run".into(),
            sender: Some(LastLineSender {
                from: ChatSender::OtherAgent,
                skip: 27,
            }),
        };
        let v = serde_json::to_value(&line).unwrap();
        assert_eq!(
            v,
            json!({"from":"user","text":"From another Ottiri agent: run","sender":{"kind":"other-agent","skip":27}})
        );
        assert_eq!(serde_json::from_value::<LastLine>(v).unwrap(), line);
        let newer: LastLine = serde_json::from_value(
            json!({"from":"user","text":"x","sender":{"kind":"robot","skip":3}}),
        )
        .unwrap();
        assert_eq!(
            newer.sender,
            Some(LastLineSender {
                from: ChatSender::OtherAgent,
                skip: 3
            })
        );

        let e: ChatEntry = serde_json::from_value(json!({
            "id":"1:5","kind":"user","text":"From the user (ottirid, h):\nhi",
            "from":{"kind":"user","hostName":"h"}
        }))
        .unwrap();
        assert_eq!(
            e.item,
            ChatItem::User {
                text: "From the user (ottirid, h):\nhi".into(),
                truncated: false,
                from: Some(ChatSender::User {
                    host_name: "h".into()
                }),
            }
        );

        let old: PushTriggers =
            serde_json::from_value(json!({"needsYou":true,"finished":false})).unwrap();
        assert!(!old.asks_access);
        let all = PushTriggers {
            needs_you: false,
            finished: false,
            asks_access: true,
        };
        assert_eq!(
            serde_json::to_value(all).unwrap(),
            json!({"needsYou":false,"finished":false,"asksAccess":true})
        );
    }
}

/// Daemons meet as Peers: `peer.op`, `peer.forget`, `peer.links` and
/// `ring.control`, carried flat on the envelope like `agent.op`.
#[cfg(test)]
mod peer_tests {
    use super::*;
    use crate::agent_control::{AgentOp, TerminalArg, TerminalRef};
    use crate::peer::{ControlChange, PeerCaller, PeerWrite};
    use serde_json::json;

    fn t(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    /// Encodes `msg` with `id`, checks its JSON against `want`, and decodes it back.
    fn round_trip(msg: &ClientMsg, id: u64, want: Value) {
        let frame = encode_msg(msg, Some(id)).unwrap();
        let json = &frame[5..];
        assert_eq!(serde_json::from_slice::<Value>(json).unwrap(), want);
        let back = decode_inbound(json).unwrap();
        assert_eq!(back.id, Some(id));
        assert_eq!(&back.msg, msg);
    }

    #[test]
    fn peer_op_round_trips() {
        let msg = ClientMsg::PeerOp {
            caller: Some(PeerCaller {
                terminal: t(1),
                run: 4,
                name: Some("api fixer".into()),
                agent: Some("claude".into()),
                generation: None,
                team: None,
                key: None,
            }),
            write: None,
            op: AgentOp::Send {
                target: TerminalArg::new("a41d0000"),
                text: "Run the tests".into(),
                letter: None,
            },
        };
        round_trip(
            &msg,
            12,
            json!({"t": "peer.op", "id": 12, "caller": {"terminal": t(1), "run": 4,
                "name": "api fixer", "agent": "claude"}, "op": "send",
                "args": {"target": {"terminal": "a41d0000"}, "text": "Run the tests"}}),
        );
        // A conditional Link write; the holder on the calling Host carries its key.
        let add = ClientMsg::PeerOp {
            caller: Some(PeerCaller {
                terminal: t(1),
                run: 4,
                name: None,
                agent: None,
                generation: None,
                team: None,
                key: None,
            }),
            write: Some(PeerWrite {
                id: t(7),
                expect: 0,
            }),
            op: AgentOp::LinkAdd {
                holder: Some(TerminalArg {
                    host: Some("hkey".into()),
                    terminal: t(3).to_string(),
                }),
                target: TerminalArg::new(t(2).to_string()),
                answer_prompts: false,
            },
        };
        round_trip(
            &add,
            13,
            json!({"t": "peer.op", "id": 13, "caller": {"terminal": t(1), "run": 4},
                "write": {"id": t(7), "expect": 0}, "op": "link-add",
                "args": {"holder": {"host": "hkey", "terminal": t(3).to_string()},
                    "target": {"terminal": t(2).to_string()}}}),
        );
        // The user on H: `caller` absent or null.
        for j in [
            br#"{"t":"peer.op","id":2,"op":"terminals"}"#.as_slice(),
            br#"{"t":"peer.op","id":2,"caller":null,"op":"terminals"}"#.as_slice(),
        ] {
            assert_eq!(
                decode_inbound(j).unwrap().msg,
                ClientMsg::PeerOp {
                    caller: None,
                    write: None,
                    op: AgentOp::Terminals
                }
            );
        }
        // An unknown operation is answerable, not a broken connection.
        assert!(matches!(
            decode_inbound(br#"{"t":"peer.op","id":3,"op":"format-disk"}"#),
            Err(DecodeError::Invalid { id: Some(3), .. })
        ));
    }

    #[test]
    fn peer_forget_and_links_round_trip() {
        round_trip(
            &ClientMsg::PeerForget {
                terminals: vec![t(1), t(2)],
                control: true,
                links: true,
            },
            13,
            json!({"t": "peer.forget", "id": 13, "terminals": [t(1), t(2)], "control": true,
                "links": true}),
        );
        assert_eq!(
            decode_inbound(br#"{"t":"peer.forget","id":1,"terminals":[]}"#)
                .unwrap()
                .msg,
            ClientMsg::PeerForget {
                terminals: vec![],
                control: false,
                links: false
            }
        );
        round_trip(
            &ClientMsg::PeerLinks {
                holders: vec![t(1)],
            },
            14,
            json!({"t": "peer.links", "id": 14, "holders": [t(1)]}),
        );
        assert_eq!(
            decode_inbound(br#"{"t":"peer.links","id":1}"#).unwrap().msg,
            ClientMsg::PeerLinks { holders: vec![] }
        );
    }

    #[test]
    fn ring_control_round_trips() {
        round_trip(
            &ClientMsg::RingControl {
                change: ControlChange::Set {
                    holder: TerminalRef {
                        host: Some("hkey".into()),
                        terminal: t(1),
                    },
                    generation: 2,
                },
            },
            5,
            json!({"t": "ring.control", "id": 5, "change": {"op": "set",
                "holder": {"host": "hkey", "terminal": t(1)}, "generation": 2}}),
        );
        round_trip(
            &ClientMsg::RingControl {
                change: ControlChange::List,
            },
            6,
            json!({"t": "ring.control", "id": 6, "change": {"op": "list"}}),
        );
    }

    /// An older Daemon reports the new types as unknown (a per-message error), never a
    /// broken connection.
    #[test]
    fn peer_types_are_known_and_older_daemons_answer_them() {
        let new = ["peer.op", "peer.forget", "peer.links", "ring.control"];
        for t in new {
            assert!(CLIENT_TYPES.contains(&t), "{t}");
        }
        let older: Vec<&str> = CLIENT_TYPES
            .iter()
            .copied()
            .filter(|t| !new.contains(t))
            .collect();
        let b = br#"{"t":"peer.links","id":9}"#;
        let (v, t, id) = split(b).unwrap();
        assert_eq!(
            typed::<ClientMsg>(v, t, id, &older).unwrap_err(),
            DecodeError::UnknownType {
                id: Some(9),
                t: "peer.links".into()
            }
        );
        assert!(crate::CAPABILITIES.contains(&crate::cap::AGENT_PEER));
        assert_eq!(crate::cap::AGENT_PEER, "agent.peer");
    }
}

#[cfg(test)]
#[path = "msg_properties.rs"]
mod properties;
