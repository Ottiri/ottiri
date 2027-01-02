//! One Terminal: a PTY process plus its reader, waiter and input threads, its screen state
//! and the connections attached to it.

mod stop;

use super::background;
use super::letters::{How, Reported, Said};
use super::orphans::Group;
use super::outbox::Outbox;
use super::prompt_cell::{Outcome, PromptCell, Read as PromptRead};
use super::pty;
use super::registry::{frame, now_ms, Daemon, Registry};
use super::replies::{Evidence, Expect, Readiness};
use super::rights_fence::WriteCheck;
use super::size::SizeArbiter;
use super::terminal_state::{QueryReplies, TerminalState};
use super::{ConnId, TestPoint};
use ottiri_core::agent_status::{AgentStatus, Cut, HookAgent, TerminalHooks, Tracker};
use ottiri_core::background::Watch;
use ottiri_core::launch::{relaunch_spec, LaunchSpec, RelaunchChange};
use ottiri_core::prompt::{
    claude_refused_on, codex_nothing_typed_on, composer_empty_on, composer_images_on,
    composer_missing_on, composer_on, composer_text_on, extract_styled, is_windows_path,
    screen_tail, start_question_on, ScreenModel,
};
use ottiri_core::terminal::state::{Leader, PersistedTerminal, ProcIdentity};
use ottiri_protocol::agent_control::TerminalRights;
use ottiri_protocol::msg::{
    encode_res, Background, BackgroundTask, CompletionAttention, LastLine, ReturnReason, ServerMsg,
    Talks, TerminalInfo, TurnFacts, PROMPT_ANSWERED, SUBMIT_NEEDS_YOU, SUBMIT_NOT_CHAT,
    SUBMIT_NO_NONBLOCK, SUBMIT_STUCK, SUBMIT_UNCONFIRMED, SUBMIT_UNSUPPORTED,
};
use ottiri_protocol::projects::{manager_key, started_by, Manager, Started, STARTED};
use ottiri_protocol::typing::{Arrived, Seen, Stroke, Writers};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};
use uuid::Uuid;

const READ_BUF: usize = 16 * 1024;
/// How long the output of a Terminal may go on after its program ended and its console closed.
const DRAIN_WAIT: Duration = Duration::from_secs(5);
/// A reply cannot be typed yet: the agent's chat composer is not what its settled screen
/// shows (starting up, busy, another dialog or menu open, a draft in another mode), the agent
/// has not turned bracketed paste on, or the Terminal is relaunching. Internal: a reply
/// waits in the queue for it; never an answer.
pub const NOT_YET: &str = "agent does not accept pasted input yet";
/// A reply's write while the Daemon is frozen (an update or a stop): nothing is written, and
/// the reply waits for the thaw (Q3). Internal; never an answer.
pub(crate) const FROZEN: &str = "ottirid is upgrading or shutting down";
/// A reply's first write found the screen, the input or the run changed since the reply
/// queue chose to start it (or output not yet read into the screen): nothing is written, and
/// the reply goes back to the head of its queue.
pub(crate) const CHANGED: &str = "the screen changed before the reply";
/// A reply's later write (a piece of the paste after the first, its end, Enter) found output
/// read but not yet on the screen: the write waits until the screen has it, for at most
/// `Submit::stall` (Enter: `Submit::settle_max`), so every write is checked against what
/// the agent last drew. Internal; never an answer.
pub(crate) const UNFED: &str = "output not yet on the screen";
/// How long after an input Codex's composer must read empty before Enter counts as sending
/// nothing (`Terminal::before_input`).
const EMPTY_COMPOSER_QUIET: Duration = Duration::from_millis(500);
const INPUT_BACKLOG: usize = 1024;
const QUERY_REPLY_FIFO_MAX: usize = 256;
const QUERY_REPLY_FIFO_BYTES_MAX: usize = 64 * 1024;
/// Replay is queued in pieces so the per-connection output cap applies to it as well.
const REPLAY_CHUNK: usize = 256 * 1024;

struct Record {
    spec: LaunchSpec,
    meta: Map<String, Value>,
    created_at_ms: u64,
    /// The change a Relaunch in progress will start with (skip-permissions, Startup
    /// Parameters). Persisted in its place, so a restart during the Relaunch restores what
    /// the user asked for.
    pending: Option<RelaunchChange>,
    /// The process a Relaunch started to replace this Terminal's, persisted as this
    /// Terminal's leader from the moment it exists until it is listed in its own right or
    /// confirmed gone: a restart in between ends it instead of running a second agent.
    replacement: Option<Leader>,
    /// A `term.close` was accepted: persisted (`closing`) before the close is acknowledged,
    /// so a restart in between ends the process instead of starting it again.
    close_intent: bool,
    /// Its rights (ADR-0012). Changed only under the registry lock (`super::rights`), and
    /// handed to a Relaunch's replacement under the lock that lists it.
    rights: TerminalRights,
    /// The Project whose agents it works together with now (ADR-0019). Not saved: it follows.
    team: Option<Team>,
    /// When the status was stamped that the project manager which started it has seen.
    seen: u64,
    /// When the status was stamped that is for the project manager and not for the user
    /// (`super::started`). Not saved.
    hushed: u64,
    /// Its project manager does not know what it did before it was started again.
    unheard: bool,
    /// Nobody looked after that yet.
    fresh: bool,
    /// What its agent knows about its role. Not saved: one that starts again is introduced again.
    told: super::team_notes::Told,
    /// Bumped whenever the spec names another agent session (not saved): a read cursor of
    /// an earlier session is never taken again, also after a switch back.
    session_gen: u64,
}

/// The Project whose agents a Terminal works together with.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Team {
    pub id: String,
    /// Its project manager, while it has its right (ADR-0020).
    pub manager: Option<Manager>,
    /// That one may answer the prompts of the sessions that it started.
    pub answers: bool,
}

impl Record {
    fn managed(&self) -> Option<(Manager, bool)> {
        let team = self.team.as_ref()?;
        let manager = team.manager.as_ref()?;
        let by = started_by(&self.meta) == Some(manager.key.as_str());
        by.then(|| (manager.clone(), team.answers))
    }
}

struct TermIo {
    /// `None` for a Terminal restored without a process (see [`unresolved`]).
    master: Option<pty::Master>,
    arb: SizeArbiter,
}

struct TermOutput {
    replay: TerminalState,
    /// Ordered Ghostty replies waiting for the one nonblocking input-queue drainer.
    query_replies: VecDeque<Vec<u8>>,
    query_reply_bytes: usize,
    query_reply_draining: bool,
    subs: HashMap<ConnId, Arc<Outbox>>,
    /// The connections attached to this Terminal after its process ended (its subscribers
    /// at the exit, and attaches since): a Relaunch of the ended Terminal hands them the new
    /// process. A detach removes one.
    watchers: HashMap<ConnId, Arc<Outbox>>,
    /// Set when `term.exit` is published; no output follows it.
    exit_code: Option<i32>,
}

#[derive(Default)]
struct Life {
    closing: bool,
    /// A Relaunch is ending the process to start a replacement: its exit is held back.
    relaunching: bool,
    reader_done: bool,
    exited: Option<i32>,
    /// An exit held back for a Relaunch, published only if the Relaunch fails.
    held_exit: Option<i32>,
    /// The exit code the state file keeps: the program ended by itself, and the Daemon went
    /// on ([`Terminal::settle_exit`]).
    settled: Option<i32>,
}

/// How a listed Terminal holds the agent session its spec names (capability
/// `term.open-existing`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionHold {
    /// Running, or in the middle of a Relaunch (its exit is held back): it is the session.
    Live,
    /// `term.close` is ending it: a new agent on the session would run next to it.
    Closing,
    /// Restored without a process, leftovers of its previous run maybe still running.
    Unresolved,
    /// Its process ended: it holds nothing.
    Ended,
}

impl Life {
    /// How a Terminal in this state holds its session; `unresolved` says it was restored
    /// without a process while its previous run's leader is kept.
    fn hold(&self, unresolved: bool) -> SessionHold {
        if self.closing {
            SessionHold::Closing
        } else if self.exited.is_none() || self.relaunching {
            SessionHold::Live
        } else if unresolved {
            SessionHold::Unresolved
        } else {
            SessionHold::Ended
        }
    }

    /// Whether a Relaunch may start on a Terminal in this state, also one whose process
    /// ended by itself; `unresolved` (restored without a process while its previous
    /// run's leftovers may still run) never. `Ok(true)`: the process has ended.
    fn check_restart(&self, unresolved: bool) -> Result<bool, String> {
        if self.closing {
            Err("terminal is closing".into())
        } else if self.relaunching {
            Err("terminal is already relaunching".into())
        } else if self.exited.is_some() && unresolved {
            Err("terminal is unresolved: leftovers of its previous run may still be running".into())
        } else {
            Ok(self.exited.is_some())
        }
    }

    /// Whether this run is live: not exited, not closing, not relaunching.
    fn check_relaunch(&self) -> Result<(), String> {
        if self.exited.is_some() {
            Err("terminal has exited".into())
        } else if self.closing {
            Err("terminal is closing".into())
        } else if self.relaunching {
            Err("terminal is already relaunching".into())
        } else {
            Ok(())
        }
    }
}

/// An agent Terminal's screen model, for its Permission Prompts.
struct Screen {
    model: ScreenModel,
    agent: HookAgent,
}

impl Screen {
    /// The prompt on the screen, whose rows are `rows`.
    fn prompt(&self, rows: &[String]) -> Option<ottiri_core::prompt::Found> {
        extract_styled(self.agent, rows, &self.model.styles())
    }

    /// The prompt the screen shows, if any, and its rows.
    fn read(&self) -> (Option<ottiri_core::prompt::Found>, Vec<String>) {
        let rows = self.model.rows();
        (self.prompt(&rows), rows)
    }
}

/// How far the input thread got: inputs written, and the screen revision at the last write.
/// One lock, taken last and alone, so the two are read together.
type Written = Mutex<(u64, u64)>;

/// The first moment [`stamp_of`] counts from.
fn epoch() -> Instant {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// A moment as an atomic can hold it: nanoseconds since [`epoch`], plus one (0 is never).
fn stamp_of(at: Instant) -> u64 {
    at.saturating_duration_since(epoch()).as_nanos() as u64 + 1
}

/// The moment [`stamp_of`] gave `ns`; [`epoch`] for never (0).
fn moment_of(ns: u64) -> Instant {
    epoch() + Duration::from_nanos(ns.saturating_sub(1))
}

/// What the reply queue sees of a Terminal at one look (`Terminal::look`), read holding no
/// queue lock.
#[derive(Debug, Clone)]
pub(crate) struct Look {
    pub run: u64,
    pub readiness: Readiness,
    /// Since when what the reply depends on (the composer and its input, the readiness the
    /// screen shows: `Terminal::sync_reply_key`) has not changed and its input has been
    /// quiet; `None` while input is queued that the input thread has not written yet, or
    /// output was read that the screen has not taken yet. Output elsewhere on the screen
    /// (a spinner) does not count.
    pub quiet_since: Option<Instant>,
    /// What is typed in the agent's chat composer ([`composer_text_on`]), when the screen
    /// shows it.
    pub input: Option<String>,
    /// The reply revision the composer was read at (`Terminal::reply_rev`).
    pub rev: u64,
    /// The inputs the input thread had written then.
    pub written: u64,
    /// The prompt epoch ([`Terminal::prompt_epoch`]).
    pub prompt_epoch: u64,
    /// The Agent Status's stamp: it changes with every status change.
    pub status_stamp: u64,
    /// Moves with every pause and resume (a freeze, a thaw, a Relaunch begun or undone).
    pub pause: u64,
    /// Whether the agent is known to work (`Some(true)`) or known not to (`Some(false)`).
    pub working: Option<bool>,
    pub relaunching: bool,
    /// Why the readiness is not now, as far as the Terminal can tell (diagnostics only).
    pub wait: Option<WaitReason>,
    /// Input queued that the input thread has not written yet (`quiet_since` is `None`).
    pub input_queued: bool,
    /// Output read that the screen model has not taken yet (`quiet_since` is `None`).
    pub output_unfed: bool,
}

/// Why a reply cannot be typed now, as the Terminal sees it ([`Terminal::readiness`]): the
/// reply queue logs it when it changes. Diagnostics only: nothing
/// decides on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WaitReason {
    /// The agent needs you: a needs-you status, a Permission Prompt current or on the screen.
    Prompt,
    /// A Relaunch is in progress.
    Relaunching,
    /// The Terminal ended or is closing.
    Ended,
    /// The agent is not run directly: no screen model.
    NoScreen,
    /// The agent has bracketed paste off.
    NoBracketedPaste,
    /// The screen does not end with a composer the recogniser knows (`composer_on`), and
    /// what it lacks (`composer_missing_on`).
    NoComposer(&'static str),
    /// The composer is recognised and holds something (a draft, a leftover paste), or a
    /// character's start is held back.
    Draft,
}

impl WaitReason {
    /// The name the log uses.
    pub fn name(self) -> &'static str {
        match self {
            WaitReason::Prompt => "needs-you",
            WaitReason::Relaunching => "relaunching",
            WaitReason::Ended => "ended",
            WaitReason::NoScreen => "no-screen",
            WaitReason::NoBracketedPaste => "no-bracketed-paste",
            WaitReason::NoComposer(_) => "no-composer",
            WaitReason::Draft => "composer-not-empty",
        }
    }
}

/// What a reply's delivery was started on, checked again at its first write (screen held):
/// the run, the reply revision and the inputs written the reply queue saw, and the prompt
/// epoch at the reply's admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Basis {
    pub run: u64,
    pub rev: u64,
    pub written: u64,
    pub epoch: u64,
}

/// One delivery attempt of a reply, shared by the reply queue and the input thread, and
/// watched by the screen (`Terminal::reply_probe`) while the reply queue keeps it.
#[derive(Debug)]
pub(crate) struct Attempt {
    pub basis: Basis,
    /// What the composer showed of the reply.
    pub evidence: Evidence,
    /// A byte of the paste was written (set right after the write, before anything else).
    pub wrote: Arc<AtomicBool>,
    /// When the last piece of the paste was written ([`stamp_of`], under the screen lock, so
    /// before any output it causes is fed); 0 before.
    pub pasted_at: AtomicU64,
    /// The reply and its attempt number, for the log.
    pub reply: Uuid,
    pub attempt: u64,
    /// When Enter was first refused for an unsettled answer to the paste ([`stamp_of`]); 0
    /// while it never was. The log names the first refusal and the Enter after it.
    pub enter_waited: AtomicU64,
}

impl Attempt {
    #[cfg(test)]
    pub fn new(basis: Basis, expect: Expect) -> Attempt {
        Attempt::of(basis, expect, Uuid::nil(), 0)
    }

    /// An attempt of `reply`, its `attempt`-th.
    pub fn of(basis: Basis, expect: Expect, reply: Uuid, attempt: u64) -> Attempt {
        Attempt {
            basis,
            evidence: Evidence::new(expect),
            wrote: Arc::default(),
            pasted_at: AtomicU64::new(0),
            reply,
            attempt,
            enter_waited: AtomicU64::new(0),
        }
    }
}

/// A hold on a Terminal's reply watch (`Terminal::reply_watch`): while any is held, every
/// screen update of the Terminal, and of a replacement a Relaunch starts, is examined for a
/// prompt (the prompt epoch) and for the reply composer, and pokes the reply worker. Each
/// reply holds one from before its admission's checks until its final state; holds are
/// counted, so none undoes another.
#[derive(Debug)]
pub(crate) struct WatchHold(Arc<AtomicUsize>);

impl WatchHold {
    pub fn new(count: &Arc<AtomicUsize>) -> WatchHold {
        count.fetch_add(1, Ordering::SeqCst);
        WatchHold(count.clone())
    }
}

impl Drop for WatchHold {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The shared side of a reply write fence (`Daemon::reply_fence`, `Terminal::write_fence`).
pub(crate) fn fence_shared<T>(f: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    f.read().unwrap_or_else(|e| e.into_inner())
}

/// The exclusive side: no reply write is between its check and its syscall while it is held.
pub(crate) fn fence_exclusive<T>(f: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    f.write().unwrap_or_else(|e| e.into_inner())
}

/// One item for a Terminal's input thread.
pub(crate) enum Input {
    /// Bytes written as they are.
    Bytes(Vec<u8>),
    /// What a view numbers, and when it came ([`Flood`]).
    Typed(Vec<u8>, Instant),
    /// A prompt answer of the agent surface: written only while its sender still holds the
    /// right, checked under the rights fence right before each write.
    Keys(Box<Keys>),
    /// A reply from the Chat View (`term.submit`).
    Submit(Box<Submit>),
}

/// Keys that were on the way while a connection stood still come all at once. An agent takes that
/// for a paste, and an Enter soon after it for a new line in it (Codex: for more than
/// 150 ms, less than 300 ms). So that Enter waits until the paste is over for the agent.
#[derive(Default)]
struct Flood {
    last: Option<Instant>,
    /// So many in a row came together with the one before.
    row: u32,
    on: bool,
}

impl Flood {
    /// Nobody types [`Self::ROW`] keys this fast, one after the other.
    const TOGETHER: Duration = Duration::from_millis(4);
    const ROW: u32 = 3;
    const QUIET: Duration = Duration::from_millis(400);

    /// How long `data`, which came at `at`, waits after what was written before it.
    fn wait(&mut self, data: &[u8], at: Instant) -> Duration {
        let gap = self.last.map(|it| at.saturating_duration_since(it));
        let together = gap.is_some_and(|it| it < Self::TOGETHER);
        self.row = if together { self.row + 1 } else { 0 };
        let on = self.row >= Self::ROW || (self.on && gap.is_some_and(|it| it < Self::QUIET));
        // Nothing is pasted any more after an Enter, so the next one does not wait.
        let enter = data == b"\r";
        (self.on, self.last) = (on && !enter, (!enter).then_some(at));
        match on && enter {
            true => Self::QUIET,
            false => Duration::ZERO,
        }
    }
}

/// Whether typed text holds an Enter, also as the key code that agents ask for.
fn enters(data: &[u8]) -> bool {
    data.contains(&b'\r') || data.windows(5).any(|it| it == b"\x1b[13u")
}

/// A guarded prompt answer or Stop ([`Input::Keys`]).
pub(crate) struct Keys {
    pub data: Vec<u8>,
    /// Writes what the PTY takes now if the sender still may: the refusal ([`REVOKED`]), or
    /// the write's result.
    pub gate: KeysGate,
}

/// Makes the gate of a guarded prompt answer for its check (given by the agent surface,
/// which knows the Daemon and the Terminal).
pub(crate) type KeysGateFactory = Box<dyn FnOnce(WriteCheck) -> KeysGate + Send>;

pub(crate) type KeysGate =
    Box<dyn FnMut(&mut WriteNow<'_>) -> Result<std::io::Result<usize>, String> + Send>;

/// Which write of a reply the gate runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubmitStep {
    /// A piece of the paste, after checking the agent still accepts the reply.
    Paste,
    /// The first piece of a file's paste: as [`SubmitStep::Paste`], and the images
    /// attached in the composer are counted under the same check, as the baseline the file
    /// must add one to.
    PasteFile,
    /// Enter, after the pause, after checking again.
    Enter,
    /// The rest of a paste that was stopped: whatever completes the bracketed paste frame
    /// (`ESC [201~`), written whatever the readiness, so the agent never stays inside a
    /// paste that swallows the next key.
    Close,
}

/// One write of a reply: what the PTY takes now, without blocking.
pub(crate) type WriteNow<'a> = dyn FnMut() -> std::io::Result<usize> + 'a;
/// Runs a write of a reply with the agent's readiness held (checked, except to
/// [`SubmitStep::Close`]): the refusal, or the write's result.
type SubmitGate =
    Box<dyn FnMut(SubmitStep, &mut WriteNow<'_>) -> Result<std::io::Result<usize>, String> + Send>;
/// How a reply's delivery ended, reported once ([`Submit`]'s `done`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SubmitOutcome {
    /// Paste and Enter were written.
    Typed,
    /// Nothing was written, for this reason (a refusal, or the Terminal ended): the reply
    /// may be tried again.
    NotTyped(String),
    /// Some of the paste was written but Enter was not: never typed again.
    Unconfirmed,
    /// As [`SubmitOutcome::Unconfirmed`], because its sender lost the right to the Terminal
    /// between the paste and Enter (ADR-0012): the text stays in the agent's input
    /// box, nothing removes it, and replies of others behind it stay queued.
    Withheld,
}

pub(crate) type SubmitDone = Box<dyn FnOnce(SubmitOutcome) + Send>;
/// The gate's refusal of Enter while the agent's answer to the paste has not settled
/// (`Terminal::unsettled`): Enter is tried again after [`SUBMIT_WAIT`], for at most
/// `Submit::settle_max`, then withheld. Never an outcome.
pub(crate) const SETTLING: &str = "the screen has not settled since the paste";
/// The same while the agent may still read a picture the reply names, and shows nothing of the
/// reply: for at most `Submit::attach_timeout`.
pub(crate) const ATTACHING: &str = "the agent may still read a picture";
/// How long the `notify` of Codex may take to report a turn that Codex says is done. It runs a
/// program of its own.
const DONE_REPORT_WAIT: Duration = Duration::from_secs(3);
/// How long Enter waits for the screen to settle after the paste
/// (`Config::submit_settle_max`).
pub(crate) const SUBMIT_SETTLE_MAX: Duration = Duration::from_secs(1);
/// Whether a reply's `n`-th file (from 1) shows attached in the agent's composer: `Ok(false)`
/// not yet, an `Err` when the reply must stop (the agent needs you, the Terminal ended).
pub(crate) type SubmitAttach = Box<dyn FnMut(usize) -> Result<bool, String> + Send>;
/// How long a reply waits for a file to show attached (`Config::submit_attach_timeout`).
pub(crate) const SUBMIT_ATTACH_TIMEOUT: Duration = Duration::from_secs(10);

/// A paste is written in pieces of at most this many bytes, each under its own check.
const SUBMIT_CHUNK: usize = 1024;
/// How long the input thread waits (holding nothing) when the PTY takes no more input.
const SUBMIT_WAIT: Duration = Duration::from_millis(10);
/// A PTY that takes nothing of a reply for this long ends it (`Config::submit_stall`).
pub(crate) const SUBMIT_STALL: Duration = Duration::from_secs(10);
/// The end of a bracketed paste.
const PASTE_END: &[u8] = b"\x1b[201~";
/// The start of a bracketed paste.
const PASTE_START: &[u8] = b"\x1b[200~";

/// A reply typed by the input thread: the paste, a pause, then Enter. Every write runs inside
/// the gate, which holds the agent's readiness while it checks it and writes, so nothing the
/// check did not see lands before the write. A paste stopped part way is completed with
/// [`PASTE_END`] (never with more of the text, never with Enter); if even that cannot be
/// written within `stall`, `stuck` is called. `done` gets the outcome exactly once: `Ok` once
/// Enter was written; the refusal when nothing was written; [`SUBMIT_UNCONFIRMED`] when (part
/// of) the paste was written but Enter was not (also when the Terminal ends with the reply
/// half typed).
pub(crate) struct Submit {
    /// Everything typed before Enter: one or more bracketed pastes (`frames`), with a space
    /// typed after each file's.
    pub paste: Vec<u8>,
    frames: Vec<Range<usize>>,
    text_spans: Vec<Range<usize>>,
    on_text: Option<Box<dyn FnOnce() + Send>>,
    /// Offsets in `paste` after which `attach` must answer `true` before more is typed.
    waits: Vec<usize>,
    /// Whether the `n`-th file (from 1) shows attached; an `Err` stops the reply. Called
    /// with nothing held, every [`SUBMIT_WAIT`], for at most `attach_timeout`.
    attach: Option<SubmitAttach>,
    pub attach_timeout: Duration,
    pub enter_after: Duration,
    /// How long Enter is tried again while the gate answers [`SETTLING`].
    pub settle_max: Duration,
    pub stall: Duration,
    pub gate: SubmitGate,
    done: Option<SubmitDone>,
    stuck: Option<Box<dyn FnOnce() + Send>>,
    /// Some of the paste was written.
    pasted: bool,
    /// The gate refused a write with [`REVOKED`].
    withheld: bool,
    /// Set by the gate right after a positive write of the paste, before anything else.
    pub wrote: Arc<AtomicBool>,
    /// The most bytes one piece of the paste has ([`SUBMIT_CHUNK`]; a test makes it less).
    pub max_piece: usize,
}

impl Submit {
    pub fn new(typing: Typing, enter_after: Duration, gate: SubmitGate, done: SubmitDone) -> Self {
        Self {
            paste: typing.bytes,
            frames: typing.frames,
            text_spans: typing.text_spans,
            on_text: None,
            waits: typing.waits,
            attach: None,
            attach_timeout: SUBMIT_ATTACH_TIMEOUT,
            enter_after,
            settle_max: SUBMIT_SETTLE_MAX,
            stall: SUBMIT_STALL,
            gate,
            done: Some(done),
            stuck: None,
            pasted: false,
            withheld: false,
            wrote: Arc::default(),
            max_piece: SUBMIT_CHUNK,
        }
    }

    /// Whether a file's paste starts at `off`.
    fn file_starts_at(&self, off: usize) -> bool {
        self.frames
            .iter()
            .any(|f| f.start == off && self.waits.contains(&f.end))
    }

    /// Wait at each file with `attach`.
    pub fn on_attach(mut self, attach: SubmitAttach) -> Self {
        self.attach = Some(attach);
        self
    }

    /// Call `stuck` when a stopped paste cannot be completed.
    pub fn on_stuck(mut self, stuck: Box<dyn FnOnce() + Send>) -> Self {
        self.stuck = Some(stuck);
        self
    }

    /// Report how the reply ended: `Ok` once Enter was written; an `Err` is
    /// [`SubmitOutcome::NotTyped`] when nothing of the paste was written, else
    /// [`SubmitOutcome::Unconfirmed`] whatever it says.
    fn finish(&mut self, r: Result<(), String>) {
        let outcome = match r {
            Ok(()) => SubmitOutcome::Typed,
            Err(_) if self.withheld && (self.pasted || self.wrote.load(Ordering::SeqCst)) => {
                SubmitOutcome::Withheld
            }
            Err(_) if self.pasted || self.wrote.load(Ordering::SeqCst) => {
                SubmitOutcome::Unconfirmed
            }
            Err(e) => SubmitOutcome::NotTyped(e),
        };
        if let Some(done) = self.done.take() {
            done(outcome);
        }
    }

    /// Nothing written yet: not typed, for `e`; else the outcome is unknown.
    fn stop(&mut self, e: String) {
        self.finish(Err(e));
    }
}

impl Drop for Submit {
    /// Never written to the end: the input thread stopped (the Terminal ended).
    fn drop(&mut self) {
        self.stop("terminal has exited".into());
    }
}

impl Submit {
    /// Where the next piece of the paste after its first `off` bytes ends: at most
    /// `max_piece` on, and never across the start or end of a bracketed paste.
    fn piece_end(&self, off: usize) -> usize {
        self.frames
            .iter()
            .flat_map(|f| [f.start, f.end])
            .filter(|&b| b > off)
            .fold(
                (off + self.max_piece.max(1)).min(self.paste.len()),
                usize::min,
            )
    }

    /// What completes the paste once its first `off` bytes were written: the bracketed
    /// paste `off` is inside of completed ([`paste_close`]); nothing between two.
    fn close_at(&self, off: usize) -> Vec<u8> {
        self.frames
            .iter()
            .find(|f| f.start < off && off < f.end)
            .map(|f| paste_close(&self.paste[f.clone()], off - f.start))
            .unwrap_or_default()
    }
}

/// The bracketed paste `text` is typed as.
fn bracketed(text: &str) -> Vec<u8> {
    let mut v = Vec::with_capacity(text.len() + 12);
    v.extend_from_slice(PASTE_START);
    v.extend_from_slice(text.as_bytes());
    v.extend_from_slice(PASTE_END);
    v
}

/// What a reply types before Enter: `bytes`, made of the bracketed pastes at `frames` and
/// what is typed between them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Typing {
    bytes: Vec<u8>,
    frames: Vec<Range<usize>>,
    text_spans: Vec<Range<usize>>,
    /// Where a file's paste ends: nothing more is typed until the agent shows that file
    /// attached.
    waits: Vec<usize>,
    /// A message of the agent surface: checked right before each write of its paste and
    /// its Enter, under the rights fence (`super::rights_fence`).
    guard: Option<WriteCheck>,
}

/// Codex does nothing any more this soon after the user stopped its turn or answered its question:
/// that is why.
const ENDS_BY_USER: Duration = Duration::from_secs(5);

/// How long an agent may take to report the turn that an Enter began.
const TURN_REPORT: Duration = Duration::from_secs(2);

/// Why a guarded reply or key was not written: its sender lost the right to the Terminal
/// (or the Terminal was relaunched since it was admitted).
pub(crate) const REVOKED: &str = "the sender's right to this terminal was taken back";

impl Typing {
    /// Each of `paths` (as [`typed_path`] gives them) as a bracketed paste of its own
    /// followed by a space, then `text` as one if there is one. Codex attaches an image
    /// only when a paste is exactly its path; Claude Code reads a pasted image path too, but
    /// asynchronously, and drops an Enter that comes while it reads: after each path's
    /// paste the reply waits until the image shows attached ([`SubmitAttach`]).
    /// Everything it types before Enter (tests).
    #[cfg(test)]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// This reply, checked by `guard` before each of its writes.
    pub fn guarded(mut self, guard: WriteCheck) -> Self {
        self.guard = Some(guard);
        self
    }

    pub fn reply(paths: &[String], text: Option<&str>) -> Self {
        let mut t = Typing {
            bytes: Vec::new(),
            frames: Vec::new(),
            text_spans: Vec::new(),
            waits: Vec::new(),
            guard: None,
        };
        let paste = |t: &mut Typing, s: &str| {
            let start = t.bytes.len();
            t.bytes.extend(bracketed(s));
            t.frames.push(start..t.bytes.len());
        };
        for p in paths {
            paste(&mut t, p);
            t.waits.push(t.bytes.len());
            t.bytes.push(b' ');
        }
        if let Some(text) = text {
            let body = t.bytes.len() + PASTE_START.len();
            t.text_spans = text
                .char_indices()
                .filter(|(_, c)| !c.is_control())
                .map(|(i, c)| body + i..body + i + c.len_utf8())
                .collect();
            paste(&mut t, &pasted_text(text));
        }
        t
    }

    /// `text` alone.
    #[cfg(test)]
    pub fn text(text: &str) -> Self {
        Self::reply(&[], Some(text))
    }
}

/// Whether the agent completes `text`'s last word: one that starts with `@` (`look at @read`)
/// or `$` (Codex's skills), or the last of a slash command (`/clear`, `/add-dir /tmp`). Typed as it
/// is, the caret stays in that word: Claude Code opens its file menu for it a frame or more
/// later, Codex at once (one that matches nothing too), both their command menu at once, and
/// Enter would pick from the menu. Typed with a space after it, the word is closed: Enter sends
/// the text as typed and both drop the space
/// (`claude-2.1.337-at-read-space`, `codex-0.174.0-at-read-space`, `*-command-space`).
/// A few commands list their arguments after the space: `prompt::composer_on` knows the lists
/// that Enter picks nothing from. Any other keeps Enter back.
/// A bare mark is no such word: nothing is added after it.
fn ends_in_completion(text: &str) -> bool {
    let word = text.rsplit(char::is_whitespace).next().unwrap_or("");
    let command = text.starts_with('/') && text.len() > 1 && !text.contains(['\n', '\r']);
    (word.len() > 1 && word.starts_with(['@', '$'])) || (command && !word.is_empty())
}

/// What a reply's paste carries for its text: the text, with a space after a final word the
/// agent would complete ([`ends_in_completion`]). An agent's collapsed paste counts these characters
/// (`replies::Expect::of`).
pub(crate) fn pasted_text(text: &str) -> std::borrow::Cow<'_, str> {
    if ends_in_completion(text) {
        format!("{text} ").into()
    } else {
        text.into()
    }
}

/// How the path of a dropped file is typed: as it is when every character is one no agent
/// reads specially (letters, digits, `/._-+,@:%=~`); otherwise in double quotes with `"` and
/// `\` escaped by `\`. Claude Code strips the outer quotes and then the backslash escapes;
/// Codex reads a pasted path as one shell word. In a path of Windows both leave `\` alone, and
/// it cannot have a `"`. `None` for a path with a control character
/// (ESC, a newline…), which is never typed.
pub(crate) fn typed_path(path: &str) -> Option<String> {
    if path.chars().any(char::is_control) {
        return None;
    }
    let windows = is_windows_path(path);
    let plain =
        |c: char| c.is_alphanumeric() || "/._-+,@:%=~".contains(c) || (windows && c == '\\');
    if path.chars().all(plain) {
        return Some(path.to_string());
    }
    let mut q = String::with_capacity(path.len() + 2);
    q.push('"');
    for c in path.chars() {
        if !windows && (c == '"' || c == '\\') {
            q.push('\\');
        }
        q.push(c);
    }
    q.push('"');
    Some(q)
}

/// What completes `paste` (a bracketed paste) once its first `off` bytes were written:
/// the rest of its start marker, the rest of a character cut in two, and its end marker.
fn paste_close(paste: &[u8], off: usize) -> Vec<u8> {
    let end_at = paste.len() - PASTE_END.len();
    if off >= end_at {
        return paste[off..].to_vec();
    }
    let mut to = off.max(PASTE_START.len());
    while to < end_at && (paste[to] & 0xC0) == 0x80 {
        to += 1;
    }
    let mut v = paste[off..to].to_vec();
    v.extend_from_slice(PASTE_END);
    v
}

/// The PTY's input end, as the input thread writes it.
pub(crate) trait PtyIn: Write {
    /// Write what the PTY takes now, without blocking: `WouldBlock` when it takes nothing,
    /// `Unsupported` when it cannot write without blocking (a reply is then never written).
    fn write_now(&mut self, data: &[u8]) -> std::io::Result<usize>;
}

/// A Terminal's PTY writer, with its own descriptor of the PTY master for writes that must
/// not block (`O_NONBLOCK` is set only for that one write; the reader, which shares the open
/// file, retries a read that would block meanwhile).
struct PtyWriter {
    w: Box<dyn Write + Send>,
    now: Option<pty::Direct>,
}

impl Write for PtyWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.w.write(b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.w.flush()
    }
}

impl PtyIn for PtyWriter {
    fn write_now(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if let Some(now) = &self.now {
            return pty::write_now(now, data);
        }
        // Never a blocking write in its place: it could block holding the agent's state.
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// What one gated write of a reply came to.
enum Step {
    Wrote(usize),
    /// The PTY took nothing.
    Full,
    Refused(String),
}

fn gated(
    s: &mut Submit,
    step: SubmitStep,
    w: &mut dyn PtyIn,
    data: &[u8],
) -> std::io::Result<Step> {
    match (s.gate)(step, &mut || w.write_now(data)) {
        Err(e) => {
            if e == REVOKED {
                s.withheld = true;
            }
            Ok(Step::Refused(e))
        }
        Ok(Ok(0)) => Ok(Step::Full),
        Ok(Ok(n)) => Ok(Step::Wrote(n)),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::Unsupported => {
            Ok(Step::Refused(SUBMIT_NO_NONBLOCK.into()))
        }
        Ok(Err(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            ) =>
        {
            Ok(Step::Full)
        }
        Ok(Err(e)) => Err(e),
    }
}

/// Complete a paste stopped after its first `off` bytes ([`paste_close`]), under the gate's
/// locks but whatever the readiness, then report the unknown outcome. If the PTY takes
/// nothing of it for `stall`, the Terminal's replies are stuck.
fn close_paste(
    mut s: Box<Submit>,
    w: &mut dyn PtyIn,
    off: usize,
    sleep: &dyn Fn(Duration),
) -> std::io::Result<()> {
    let rest = s.close_at(off);
    let (mut done, mut waited) = (0, Duration::ZERO);
    while done < rest.len() {
        match gated(&mut s, SubmitStep::Close, w, &rest[done..])? {
            Step::Wrote(n) => {
                done += n;
                waited = Duration::ZERO;
            }
            Step::Full if waited < s.stall => {
                sleep(SUBMIT_WAIT);
                waited += SUBMIT_WAIT;
            }
            Step::Full | Step::Refused(_) => {
                if let Some(stuck) = s.stuck.take() {
                    stuck();
                }
                break;
            }
        }
    }
    s.finish(Err(SUBMIT_UNCONFIRMED.into()));
    Ok(())
}

/// Wait until the reply's `n`-th file shows attached: polled holding nothing, every
/// [`SUBMIT_WAIT`], for at most `attach_timeout`. `false` when it did not, or the reply must
/// stop.
fn wait_attached(s: &mut Submit, n: usize, sleep: &dyn Fn(Duration)) -> bool {
    let timeout = s.attach_timeout;
    let Some(attach) = s.attach.as_mut() else {
        return true;
    };
    let mut waited = Duration::ZERO;
    loop {
        match attach(n) {
            Ok(true) => return true,
            Ok(false) if waited < timeout => {
                sleep(SUBMIT_WAIT);
                waited += SUBMIT_WAIT;
            }
            Ok(false) | Err(_) => return false,
        }
    }
}

/// Write one input item. A [`Submit`] is the paste, in pieces, and `enter_after` later
/// (`sleep`) a separate `\r`: Enter must not arrive in the same read as the paste (the agent
/// would take it as part of it), nor after the agent stopped accepting the reply (it would
/// answer whatever took the composer's place), nor before the agent's answer to the paste
/// settled (the gate refuses it with [`SETTLING`] until then, for at most `settle_max`:
/// a menu the paste opens is drawn after its text). Each write runs in the gate, with readiness
/// checked and held, and never blocks: when the PTY takes nothing the thread waits holding
/// nothing and checks again. A paste stopped part way is completed ([`close_paste`]). An
/// error stops the input thread. The answer is whether an Enter was written.
pub(crate) fn write_item(
    w: &mut dyn PtyIn,
    item: Input,
    sleep: &dyn Fn(Duration),
) -> std::io::Result<bool> {
    let mut s = match item {
        Input::Bytes(data) | Input::Typed(data, _) => {
            w.write_all(&data)?;
            w.flush()?;
            return Ok(enters(&data));
        }
        Input::Keys(k) => return write_keys(w, *k, sleep).map(|_| false),
        Input::Submit(s) => s,
    };
    let (mut off, mut waited) = (0, Duration::ZERO);
    while off < s.paste.len() {
        let piece = s.paste[off..s.piece_end(off)].to_vec();
        let step = if s.file_starts_at(off) {
            SubmitStep::PasteFile
        } else {
            SubmitStep::Paste
        };
        match gated(&mut s, step, w, &piece)? {
            Step::Wrote(n) => {
                // Recorded first: nothing below may make written bytes look unwritten.
                s.pasted = true;
                // The gate has released readiness locks. Only actual user text spans count,
                // including a positive partial write; never wrappers or attachment paths.
                if s.text_spans
                    .iter()
                    .any(|r| r.start < off + n && off < r.end)
                {
                    if let Some(on_text) = s.on_text.take() {
                        on_text();
                    }
                }
                off += n;
                waited = Duration::ZERO;
                if let Some(k) = s.waits.iter().position(|&w| w == off) {
                    if !wait_attached(&mut s, k + 1, sleep) {
                        // At the end of a paste: nothing to complete, nothing more typed.
                        return close_paste(s, w, off, sleep).map(|_| false);
                    }
                }
                continue;
            }
            Step::Full if waited < s.stall => {
                sleep(SUBMIT_WAIT);
                waited += SUBMIT_WAIT;
                continue;
            }
            Step::Refused(e) if e == UNFED && waited < s.stall => {
                sleep(SUBMIT_WAIT);
                waited += SUBMIT_WAIT;
                continue;
            }
            Step::Refused(e) if off == 0 => s.stop(e),
            Step::Full if off == 0 => s.stop("input backlog full".into()),
            Step::Refused(_) | Step::Full => return close_paste(s, w, off, sleep).map(|_| false),
        }
        return Ok(false);
    }
    sleep(s.enter_after);
    let (mut waited, mut settling) = (Duration::ZERO, Duration::ZERO);
    let mut attaching = Duration::ZERO;
    loop {
        match gated(&mut s, SubmitStep::Enter, w, b"\r")? {
            Step::Wrote(_) => break,
            Step::Full if waited < s.stall => {
                sleep(SUBMIT_WAIT);
                waited += SUBMIT_WAIT;
            }
            Step::Refused(e) if (e == SETTLING || e == UNFED) && settling < s.settle_max => {
                sleep(SUBMIT_WAIT);
                settling += SUBMIT_WAIT;
            }
            Step::Refused(e) if e == ATTACHING && attaching < s.attach_timeout => {
                sleep(SUBMIT_WAIT);
                attaching += SUBMIT_WAIT;
            }
            Step::Refused(_) | Step::Full => {
                s.finish(Err(SUBMIT_UNCONFIRMED.into()));
                return Ok(false);
            }
        }
    }
    s.finish(Ok(()));
    Ok(true)
}

/// Write a guarded prompt answer: each write through its gate, without blocking; a refusal
/// before the first byte drops it (nothing is written), one after it the rest (a key is not
/// left half typed). A PTY that takes nothing for [`SUBMIT_STALL`] drops what is left.
fn write_keys(w: &mut dyn PtyIn, mut k: Keys, sleep: &dyn Fn(Duration)) -> std::io::Result<()> {
    let (mut off, mut waited) = (0, Duration::ZERO);
    while off < k.data.len() {
        let rest = k.data[off..].to_vec();
        match (k.gate)(&mut || w.write_now(&rest)) {
            Err(e) if off == 0 => {
                crate::log!("INFO", "a key was not typed: {e}");
                return Ok(());
            }
            Err(_) => {
                // The rest whatever the right: a key half typed would be worse.
                return w.write_all(&rest).and_then(|_| w.flush());
            }
            Ok(Ok(n)) if n > 0 => {
                off += n;
                waited = Duration::ZERO;
            }
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::Unsupported => {
                crate::log!("INFO", "a key was not typed: {SUBMIT_NO_NONBLOCK}");
                return Ok(());
            }
            Ok(Err(e))
                if !matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                return Err(e)
            }
            Ok(_) if waited < SUBMIT_STALL => {
                sleep(SUBMIT_WAIT);
                waited += SUBMIT_WAIT;
            }
            Ok(_) => {
                crate::log!("WARN", "a key was not typed: the terminal takes no input");
                return Ok(());
            }
        }
    }
    w.flush()
}

pub(crate) struct Terminal {
    pub id: Uuid,
    record: Mutex<Record>,
    io: Mutex<TermIo>,
    out: Mutex<TermOutput>,
    input: Mutex<Option<SyncSender<Input>>>,
    /// The first program. Unix: it leads a session of its own.
    pid: Option<u32>,
    /// What ends it with everything that it started.
    group: Option<Group>,
    /// The secret of this run in its environment (`OTTIRI_TERMINAL_KEY`, ADR-0012): proves a
    /// caller of the agent surface is this run. Memory only.
    caller_key: String,
    start_time: Option<u64>,
    life: Mutex<Life>,
    life_cv: Condvar,
    persist_pending: AtomicBool,
    /// The most a Mobile is replayed (`Config::mobile_replay_cap`).
    mobile_replay_cap: usize,
    /// For a Terminal restored without a process: the previous run's leader, kept in the
    /// state file so a later start retries ending it.
    kept_leader: Option<Leader>,
    /// This process's run: unique per Daemon start and process, so a hook of a process a
    /// Relaunch or restart replaced never reports for its successor.
    pub run: u64,
    /// The Agent Status of this run and when it changed. Locked last, never across another
    /// lock.
    status: Mutex<StatusCell>,
    /// The newest text message of the agent's session, as the last-line worker last read
    /// it. Locked last, never across another lock.
    last_line: Mutex<Option<LastLine>>,
    /// The session the agent reported itself (Codex's notify `thread-id`): linked, and still
    /// to be checked. Locked last, never across another lock.
    link: Mutex<LinkCell>,
    /// Claude and Codex run directly: a model of the screen, fed with the output and resized
    /// with the PTY. Locked alone, or after `io`; `prompt` and `input` may be taken under it.
    screen: Mutex<Option<Screen>>,
    /// The screen's revision: bumped under `screen` by every feed and resize.
    screen_rev: Arc<AtomicU64>,
    /// The Permission Prompt. Locked after the other Terminal locks (`status` and `last_line`
    /// aside), `screen` included; only `input` and `written` may be taken under it.
    prompt: Mutex<PromptCell>,
    /// Inputs queued for the PTY (counted under `input`) and written by the input thread.
    queued: AtomicU64,
    written: Arc<Written>,
    /// The Daemon's pending SIGKILLs, which [`Terminal::kill`] adds to.
    escalations: Arc<super::orphans::Escalations>,
    /// The input thread can write a reply without blocking (`term.submit` needs it).
    reply_writes: bool,
    /// A reply's stopped paste could not be completed: replies are refused from now on.
    reply_stuck: AtomicBool,
    /// The holds on this Terminal's reply watch ([`WatchHold`]), shared with every run of
    /// its UUID (`Daemon::reply_watch`): while any is held, every screen update is examined
    /// for a prompt and the reply composer, and pokes the reply worker. Without one the
    /// output costs the queue nothing.
    reply_watch: Arc<AtomicUsize>,
    /// The reply attempt whose composer the screen watches ([`Attempt::evidence`]), while
    /// the reply queue keeps it. Taken under `screen`.
    reply_probe: Mutex<std::sync::Weak<Attempt>>,
    /// What the reply readiness and the composer depend on, as last read under `screen`
    /// (a hash), its revision (bumped when it changes, never by output elsewhere on the
    /// screen) and when it last changed ([`stamp_of`]).
    reply_key: AtomicU64,
    reply_rev: AtomicU64,
    reply_changed_at: AtomicU64,
    /// Bumped when this run's replies pause or resume (a Relaunch begins or is undone):
    /// the reply queue's idle clock restarts.
    pause_epoch: AtomicU64,
    /// When output last fed the screen ([`stamp_of`]).
    fed_at: AtomicU64,
    /// When the input thread last finished an input ([`stamp_of`]).
    wrote_at: Arc<AtomicU64>,
    /// When the user last pressed Esc or ^C, stopped the turn, or a question was answered
    /// ([`stamp_of`]). 0: not since the turn began.
    stopped_at: AtomicU64,
    /// The agent needs somebody now.
    asks: AtomicBool,
    /// When it last finished one that held an Enter: only that opens a screen of the agent's.
    entered_at: Arc<AtomicU64>,
    /// When a turn last began, or was reported again ([`stamp_of`]). It can be over.
    turn_at: AtomicU64,
    /// Whether text was typed after it: what comes up then only completes that text.
    typed_after: Arc<AtomicBool>,
    /// The reply write fence of this Terminal: a reply's write holds it shared from its
    /// checks through its syscall; Close and Relaunch take it exclusive before they change
    /// the lifecycle. Taken after `screen`, `prompt`, `status` and `Daemon::reply_fence`;
    /// only `life` and `written` are taken under it.
    write_fence: RwLock<()>,
    /// Bumped whenever this Terminal is seen needing you (a needs-you status, a Permission
    /// Prompt current or on its screen); carried over to a Relaunch's replacement. A reply
    /// admitted before a bump is returned (`needs-you`).
    prompt_epoch: AtomicU64,
    /// The agent is starting: its screen may ask whether to trust the folder. Until it reports
    /// something: Codex shows its composer first, and the question over it a moment later.
    starting: AtomicBool,
    /// When Codex said that a turn is done which its `notify` did not report yet (a
    /// [`stamp_of`]); 0 without one.
    done_at: AtomicU64,
    /// Claude Code was given input that may have refused a permission question. No hook says
    /// so: its screen does ([`claude_refused_on`]). Until it reports anything but needs you.
    refusing: AtomicBool,
    /// Claude Code's turn was interrupted by a key: what its screen says next is watched for a
    /// moment. Taken before the screen.
    interruption: Mutex<Option<stop::Interrupted>>,
    /// Text in the agent's input that nobody sent. Taken last.
    unsent: Mutex<Unsent>,
    /// Output read from the PTY that the screen has not taken yet.
    unfed: AtomicU64,
    /// The screen model holds back the start of a character the last read ended inside of
    /// (`ScreenModel::pending`): the screen is not current until the next read, counted as
    /// unfed ([`LiveTerminal::all_fed`]). At EOF it stays so: the Terminal has ended.
    held: AtomicBool,
    /// Input was refused because the program does not read, and what waits is not read yet.
    input_refused: AtomicBool,
    /// Which input it has of each view that numbers it.
    typed: Mutex<Writers>,
}

/// How long text must stay in the agent's input before it is listed: a reply is there too
/// between its paste and its Enter.
const UNSENT_AFTER: Duration = Duration::from_millis(600);
/// How long after an input the agent's screen is read for text left in its input.
const UNSENT_WATCH: Duration = Duration::from_secs(10);
/// How long after an Enter a screen of the agent's own can come up.
const SCREEN_WATCH: Duration = Duration::from_secs(5);

/// Whether the agent's input holds text that nobody sent (`TerminalInfo::input_held`).
#[derive(Default)]
struct Unsent {
    since: Option<Instant>,
    listed: bool,
    /// The same for a screen of the agent's own in place of its input
    /// (`TerminalInfo::own_screen`).
    screen_since: Option<Instant>,
    screen: bool,
}

impl Unsent {
    fn pending(&self) -> bool {
        self.since.is_some() || self.screen_since.is_some()
    }
}

/// The session an agent reported for its Terminal, and a report the last-line worker has
/// still to check (see `session_link`).
#[derive(Default)]
struct LinkCell {
    /// The session the agent reported and the Daemon checked and linked: a `term.update`
    /// naming another one is refused. Not persisted (the spec keeps the link).
    agent_session: Option<String>,
    /// The newest report not yet checked.
    pending: Option<PendingLink>,
    /// The last generation drawn: every report gets a new one.
    gen: u64,
    /// The Pi process reporting in this run (its incarnation) and the highest sequence
    /// number it reported: an older report of it is refused.
    watermark: Option<(String, u64)>,
    /// Earlier Pi processes of this run (a wrapper started Pi again): their reports are
    /// refused. At most [`PAST_INCARNATIONS`].
    past: VecDeque<String>,
    /// Reports are refused from now on: a Relaunch is replacing this run.
    closed: bool,
    /// The newest report refused only because reports were closed (a stop, an update, a
    /// Relaunch): taken again when they open and the run goes on.
    refused: Option<Report>,
}

/// How many earlier Pi incarnations of one run are remembered.
const PAST_INCARNATIONS: usize = 8;

/// A session report waiting to be checked: only the newest one (its generation still
/// current) may be linked, kept for a retry or dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingLink {
    pub gen: u64,
    pub sid: String,
    /// When it was first reported: a missing session file is looked for again until a
    /// retry later. A newer report of the same session keeps it.
    pub at: Instant,
    /// Why the agent entered the session (Pi's `session_start` reason).
    pub reason: Option<String>,
    /// The Pi process and its sequence number.
    pub incarnation: Option<String>,
    pub seq: Option<u64>,
    /// The working directory a link-only report named (Claude Code's `SessionStart`).
    pub cwd: Option<String>,
}

/// One session report as `term.event` carries it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Report {
    pub sid: String,
    pub reason: Option<String>,
    pub incarnation: Option<String>,
    pub seq: Option<u64>,
    pub cwd: Option<String>,
}

/// A run's Agent Status and the time of its last change.
pub(crate) struct StatusCell {
    tracker: Tracker,
    /// When the status last changed (Unix ms); `None` before the first change.
    at_ms: Option<u64>,
    /// Every stamp is above this: the last stamp of the run this one replaced.
    floor: u64,
    completion_attention: Option<CompletionAttention>,
    /// The stamp the current turn began with, while there is one: a question and its answer
    /// belong to it.
    turn_from: Option<u64>,
    /// What the agent left running when its turn ended, and which watch this is.
    background: Option<Watch>,
    watch: u64,
    /// The background tasks that were found to stay on: known at once after the next turn.
    staying: HashSet<String>,
}

impl StatusCell {
    pub(crate) fn new(tracker: Tracker, floor: u64) -> Self {
        Self {
            tracker,
            at_ms: None,
            floor,
            completion_attention: None,
            turn_from: None,
            background: None,
            watch: 0,
            staying: HashSet::new(),
        }
    }

    /// A hook's report, with what still runs in the background. Whether the status changed.
    fn report(
        &mut self,
        status: AgentStatus,
        background: &[BackgroundTask],
        aside: bool,
    ) -> Result<bool, String> {
        let now = Instant::now();
        let waited = aside && status == AgentStatus::Working && self.tracker.waits();
        if let Some(watch) = self.background.as_mut().filter(|_| waited) {
            watch.heard(now);
            return Ok(self.tracker.on_aside());
        }
        // A subagent that was given up goes on after all.
        if let Some(watch) = self.background.as_mut() {
            let finished = self.tracker.status() == Some(AgentStatus::Finished);
            if aside && status == AgentStatus::Working && finished {
                watch.heard(now);
                let waits = watch.works();
                if waits {
                    return self.tracker.on_turn_end(waits);
                }
            }
        }
        match status {
            AgentStatus::Finished => {
                let next = Watch::new(background, &self.staying, now);
                let waits = next.as_ref().is_some_and(Watch::works);
                let changed = self.tracker.on_turn_end(waits)?;
                self.background = next;
                self.watch += 1;
                Ok(changed)
            }
            // What the agent waits for can ask.
            AgentStatus::NeedsYou => {
                if let Some(watch) = self.background.as_mut() {
                    watch.heard(now);
                }
                self.tracker.on_event(status)
            }
            AgentStatus::Working | AgentStatus::Ended => {
                let changed = self.tracker.on_event(status)?;
                self.background = None;
                Ok(changed)
            }
        }
    }

    /// What to list beside the status. Nothing once the agent has ended.
    fn background(&self) -> Option<Background> {
        let ended = self.tracker.status() == Some(AgentStatus::Ended);
        self.background.as_ref().filter(|_| !ended)?.shown()
    }

    /// Whether the turn that was seen at the status stamped `at` still goes on.
    fn same_turn(&self, at: u64) -> bool {
        self.turn_from.is_some_and(|from| at >= from) && at <= self.last_stamp()
    }

    /// Pass on a [`Tracker`] method's result; a change is stamped with `now`, or just after
    /// the previous stamp when the clock has not moved past it (equal or set back), so the
    /// stamps of one Terminal strictly increase.
    pub(crate) fn stamp(&mut self, changed: bool, now: u64) -> bool {
        if changed {
            if self.tracker.status() == Some(AgentStatus::Finished) {
                self.completion_attention = Some(CompletionAttention {
                    completion_id: Uuid::new_v4(),
                    input_handled: false,
                });
            }
            self.at_ms = Some(now.max(self.last_stamp() + 1));
            self.turn_from = match self.tracker.status() {
                Some(AgentStatus::Working | AgentStatus::NeedsYou) => self.turn_from.or(self.at_ms),
                _ => None,
            };
        }
        changed
    }

    fn handle_completion(&mut self, observed: Uuid) -> bool {
        match self.completion_attention.as_mut() {
            Some(c) if c.completion_id == observed && !c.input_handled => {
                c.input_handled = true;
                true
            }
            _ => false,
        }
    }

    /// Continue after `floor` (the replaced run's last stamp): a stamp made before, with a
    /// clock below it, moves to just after it.
    pub(crate) fn raise_floor(&mut self, floor: u64) {
        self.floor = self.floor.max(floor);
        if self.at_ms.is_some_and(|at| at <= floor) {
            self.at_ms = Some(floor + 1);
        }
    }

    /// The latest stamp this Terminal has had, the replaced run's included.
    pub(crate) fn last_stamp(&self) -> u64 {
        self.at_ms.unwrap_or(0).max(self.floor)
    }

    /// The status and its stamp, as listed.
    pub(crate) fn listed(&self) -> (Option<AgentStatus>, Option<u64>) {
        let status = self.tracker.status();
        (status, status.and(self.at_ms))
    }
}

/// Fixed per-entry cost in a `terminals` list on top of the spec and metadata (UUID, pid,
/// exit code, timestamps, keys).
const ENTRY_OVERHEAD: usize = 256;

/// Reserved per entry for the fields the Daemon fills in after admission, at their largest
/// serialized: `agentStatus`, `background`, `statusAtMs`, `completionAttention`, a `lastLine` of [`LAST_LINE_MAX_CHARS`]
/// four-byte characters (control characters never reach it; `"` and `\` escape to two bytes)
/// and a `permissionPrompt` of [`PROMPT_TEXT_MAX_CHARS`] and [`PROMPT_OPTIONS_MAX`] labels
/// of [`PROMPT_OPTION_MAX_CHARS`] such characters (about 5.9 KB), a notice of each kind, as
/// many of `needed` as there can be, and `waitsFor` (about 20 KB). Counted in every entry's
/// budget, so filling them never grows a list past its limit.
///
/// [`LAST_LINE_MAX_CHARS`]: ottiri_protocol::msg::LAST_LINE_MAX_CHARS
/// [`PROMPT_TEXT_MAX_CHARS`]: ottiri_protocol::msg::PROMPT_TEXT_MAX_CHARS
/// [`PROMPT_OPTIONS_MAX`]: ottiri_protocol::msg::PROMPT_OPTIONS_MAX
/// [`PROMPT_OPTION_MAX_CHARS`]: ottiri_protocol::msg::PROMPT_OPTION_MAX_CHARS
pub const OPTIONAL_FIELDS_BYTES: usize = 7424 + 20 * 1024;

/// The size a Terminal with this spec and metadata adds to a serialized `terminals` list.
pub(crate) fn entry_bytes(spec: &LaunchSpec, meta: &Map<String, Value>) -> usize {
    let len = |v: serde_json::Result<Vec<u8>>| v.map_or(usize::MAX / 4, |b| b.len());
    len(serde_json::to_vec(spec))
        + len(serde_json::to_vec(meta))
        + ENTRY_OVERHEAD
        + OPTIONAL_FIELDS_BYTES
}

fn short(id: &Uuid) -> String {
    id.simple().to_string()[..8].to_string()
}

/// Why [`spawn_with`] failed.
pub(crate) struct SpawnError {
    pub message: String,
    /// Set when the process started but some of its threads did not: it is being ended, and
    /// its exit is published on this Terminal (never on a listed one).
    pub started: Option<Arc<Terminal>>,
}

impl From<String> for SpawnError {
    fn from(message: String) -> Self {
        Self {
            message,
            started: None,
        }
    }
}

/// Start a Terminal. Unlike the Desktop, a cwd that is not a directory is an error: the PTY
/// library would silently fall back to `$HOME`, and a restore must fail visibly instead.
pub(crate) fn spawn(
    d: &Arc<Daemon>,
    id: Uuid,
    spec: LaunchSpec,
    meta: Map<String, Value>,
    cols: u16,
    rows: u16,
    created_at_ms: u64,
) -> Result<Arc<Terminal>, String> {
    spawn_with(d, id, spec, meta, (cols, rows), created_at_ms, None, |_| {}).map_err(|e| e.message)
}

/// A new secret for a run: 256 random bits as hex.
fn new_caller_key() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// The agent surface's names of this run in its environment: `OTTIRI_TERMINAL_ID`,
/// `OTTIRI_TERMINAL_KEY`, the socket and (when known) the `ottirid` executable. A hook plan
/// that set one already keeps its value.
fn caller_env(env: &mut Vec<(String, String)>, d: &Daemon, id: Uuid, run: u64, key: &str) {
    use ottiri_core::agent_status::{
        EVENT_EXE_ENV, EVENT_SOCKET_ENV, TERMINAL_ID_ENV, TERMINAL_KEY_ENV,
    };
    let mut add = |k: &str, v: String| {
        if !env.iter().any(|(e, _)| e == k) {
            env.push((k.to_string(), v));
        }
    };
    add(TERMINAL_ID_ENV, format!("{id}.{run}"));
    add(TERMINAL_KEY_ENV, key.to_string());
    add(
        EVENT_SOCKET_ENV,
        d.cfg.paths.socket.to_string_lossy().into_owned(),
    );
    if let Some(exe) = &d.cfg.event_exe {
        add(EVENT_EXE_ENV, exe.to_string_lossy().into_owned());
    }
}

/// [`spawn`], calling `spawned` with the new process's identity as soon as it exists, before
/// any of its threads start. `first` is a new chat's first message (`term.open` only): it
/// goes to this launch's argv and nowhere else, so a restore or Relaunch never sends it again.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_with(
    d: &Arc<Daemon>,
    id: Uuid,
    spec: LaunchSpec,
    meta: Map<String, Value>,
    (cols, rows): (u16, u16),
    created_at_ms: u64,
    first: Option<&str>,
    spawned: impl FnOnce(&Leader),
) -> Result<Arc<Terminal>, SpawnError> {
    ottiri_protocol::terminal_meta::validate_custom_title_record(&meta)
        .map_err(|e| SpawnError::from(e.to_string()))?;
    if !spec.cwd.is_empty() && !Path::new(&spec.cwd).is_dir() {
        return Err(format!("working directory does not exist: {}", spec.cwd).into());
    }
    let run = d.next_run.fetch_add(1, Ordering::SeqCst);
    let hooks = d.hooks.as_ref().map(|hooks| TerminalHooks {
        hooks,
        terminal: id,
        run,
    });
    let mut plan =
        ottiri_core::plan_command_agent(&d.ctx, &spec, hooks, d.surface.as_ref(), first)?;
    // Every Terminal, also a shell and an agent without hooks, can name itself to the agent
    // surface (ADR-0012).
    let caller_key = new_caller_key();
    caller_env(&mut plan.env, d, id, run, &caller_key);
    // Links its programs open go to the Desktop attending it.
    if let Some(script) = &d.browser {
        plan.env
            .extend(ottiri_core::open_url::terminal_env(script, id, run));
    }
    let tracker = Tracker::new(&spec);
    let screen_agent = tracker
        .agent()
        .filter(|a| *a != HookAgent::Pi && spec.is_direct_agent());
    let replay = TerminalState::new(cols, rows, d.cfg.replay_capacity)?;
    // Only the user environment mode restores the caller's HOME/XDG, for shells and agents
    // alike; the Daemon keeps its own environment. What this launch itself sets (its Terminal identity and event socket) stays.
    let cmd = {
        let mut cmd = plan.to_command_builder();
        if let Some(overrides) = ottiri_profile::shell_overrides() {
            let own = |key: &std::ffi::OsStr| plan.env.iter().any(|(name, _)| key == name.as_str());
            for (key, value) in overrides.iter().filter(|(key, _)| !own(key)) {
                match value {
                    Some(value) => cmd.env(key, value),
                    None => cmd.env_remove(key),
                }
            }
        }
        cmd
    };
    let pty::Running {
        mut child,
        mut master,
        group,
    } = pty::start(cmd, (cols, rows))?;
    let pid = child.id();
    let start_time = pid.and_then(|p| super::orphans::start_time(p as i32));
    if let Some(pid) = pid {
        spawned(&Leader {
            pid,
            start_time,
            groups: vec![ProcIdentity {
                pid: pid as i32,
                start_time,
            }],
        });
    }
    let ends = master.ends()?;
    let reader = ends.reader;
    let writer = PtyWriter {
        w: ends.writer,
        // For replies' writes that must not block.
        now: ends
            .direct
            .filter(|_| !d.test_point(id, TestPoint::ReplyDescriptor)),
    };
    let reply_writes = writer.now.is_some();
    let (tx, rx) = sync_channel::<Input>(INPUT_BACKLOG);
    let t = Arc::new(Terminal {
        id,
        record: Mutex::new(Record {
            spec,
            meta,
            created_at_ms,
            pending: None,
            replacement: None,
            close_intent: false,
            rights: TerminalRights::default(),
            team: None,
            seen: 0,
            hushed: 0,
            unheard: false,
            fresh: false,
            told: Default::default(),
            session_gen: 0,
        }),
        io: Mutex::new(TermIo {
            master: Some(master),
            arb: SizeArbiter::new(cols, rows),
        }),
        out: Mutex::new(TermOutput {
            replay,
            query_replies: VecDeque::new(),
            query_reply_bytes: 0,
            query_reply_draining: false,
            subs: HashMap::new(),
            watchers: HashMap::new(),
            exit_code: None,
        }),
        input: Mutex::new(Some(tx)),
        pid,
        group,
        caller_key,
        start_time,
        life: Mutex::new(Life::default()),
        life_cv: Condvar::new(),
        persist_pending: AtomicBool::new(false),
        mobile_replay_cap: d.cfg.mobile_replay_cap,
        kept_leader: None,
        run,
        screen: Mutex::new(screen_agent.map(|agent| Screen {
            model: ScreenModel::new(cols, rows),
            agent,
        })),
        screen_rev: Arc::new(AtomicU64::new(0)),
        prompt: Mutex::new(PromptCell::new(0)),
        queued: AtomicU64::new(0),
        written: Arc::new(Mutex::new((0, 0))),
        status: Mutex::new(StatusCell::new(tracker, 0)),
        last_line: Mutex::new(None),
        link: Mutex::new(LinkCell::default()),
        escalations: d.escalations.clone(),
        reply_writes,
        reply_stuck: AtomicBool::new(false),
        reply_watch: d.reply_watch(id),
        reply_probe: Mutex::new(std::sync::Weak::new()),
        reply_key: AtomicU64::new(0),
        reply_rev: AtomicU64::new(0),
        reply_changed_at: AtomicU64::new(0),
        pause_epoch: AtomicU64::new(0),
        fed_at: AtomicU64::new(0),
        wrote_at: Arc::new(AtomicU64::new(0)),
        stopped_at: AtomicU64::new(0),
        asks: AtomicBool::new(false),
        entered_at: Arc::new(AtomicU64::new(0)),
        turn_at: AtomicU64::new(0),
        typed_after: Arc::new(AtomicBool::new(false)),
        write_fence: RwLock::new(()),
        prompt_epoch: AtomicU64::new(0),
        starting: AtomicBool::new(true),
        done_at: AtomicU64::new(0),
        refusing: AtomicBool::new(false),
        interruption: Mutex::new(None),
        unsent: Mutex::default(),
        unfed: AtomicU64::new(0),
        held: AtomicBool::new(false),
        input_refused: AtomicBool::new(false),
        typed: Mutex::default(),
    });
    let tag = short(&id);

    let (tr, dr) = (t.clone(), d.clone());
    let reader_thread = std::thread::Builder::new()
        .name(format!("pty-read-{tag}"))
        .spawn(move || tr.read_loop(&dr, reader));

    let (tw, dw) = (t.clone(), d.clone());
    let waiter = std::thread::Builder::new()
        .name(format!("pty-wait-{tag}"))
        .spawn(move || {
            let code = match child.wait() {
                Ok(code) => code,
                Err(e) => {
                    crate::log!("WARN", "wait for terminal {} failed: {e}", tw.id);
                    -1
                }
            };
            // The output of a console ends only when that closes, which waits for the reader.
            // Whatever the program left behind ends after the grace.
            let drained_by = pty::CLOSING_HANGS_UP.then(|| {
                tw.kill_after(tw.groups(), dw.cfg.kill_grace);
                let master = tw.io.lock().unwrap().master.take();
                drop(master);
                Instant::now() + DRAIN_WAIT
            });
            let mut l = tw.life.lock().unwrap();
            while !l.reader_done {
                match drained_by {
                    None => l = tw.life_cv.wait(l).unwrap(),
                    Some(by) => {
                        let left = by.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            crate::log!("WARN", "output of terminal {} never ended", tw.id);
                            break;
                        }
                        l = tw.life_cv.wait_timeout(l, left).unwrap().0;
                    }
                }
            }
            drop(l);
            tw.publish_exit(&dw, code);
        });

    let input_thread = if d.test_point(id, TestPoint::StartInput) {
        Err(std::io::Error::other("refused by a test hook"))
    } else {
        std::thread::Builder::new()
            .name(format!("pty-in-{tag}"))
            .spawn({
                let (written, rev) = (t.written.clone(), t.screen_rev.clone());
                let (wrote_at, entered_at) = (t.wrote_at.clone(), t.entered_at.clone());
                let typed_after = t.typed_after.clone();
                let (tq, dq) = (Arc::downgrade(&t), d.clone());
                move || {
                    let mut writer = writer;
                    let mut flood = Flood::default();
                    for item in rx {
                        if let Input::Typed(data, at) = &item {
                            std::thread::sleep(flood.wait(data, *at));
                        }
                        // Keys such as arrows, and what a terminal reports, begin with Escape.
                        let types = matches!(&item, Input::Bytes(it) | Input::Typed(it, _) if it.first() != Some(&0x1b));
                        let Ok(entered) = write_item(&mut writer, item, &std::thread::sleep) else {
                            break;
                        };
                        // Before the count: a look that sees every input written also sees
                        // when the last one was.
                        let now = stamp_of(Instant::now());
                        wrote_at.store(now, Ordering::SeqCst);
                        if entered {
                            entered_at.store(now, Ordering::SeqCst);
                            typed_after.store(false, Ordering::SeqCst);
                        } else if types {
                            typed_after.store(true, Ordering::SeqCst);
                        }
                        let count = {
                            let mut w = written.lock().unwrap();
                            w.0 += 1;
                            w.1 = rev.load(Ordering::SeqCst);
                            w.0
                        };
                        if let Some(t) = tq.upgrade() {
                            t.took_input(&dq, count);
                        }
                    }
                }
            })
    };
    if let Some(e) = [reader_thread.err(), waiter.err(), input_thread.err()]
        .into_iter()
        .flatten()
        .next()
    {
        t.kill(d.cfg.kill_grace);
        return Err(SpawnError {
            message: format!("failed to start terminal threads: {e}"),
            started: Some(t),
        });
    }
    Ok(t)
}

impl Terminal {
    fn read_loop(&self, d: &Arc<Daemon>, mut reader: Box<dyn Read + Send>) {
        let mut buf = vec![0u8; READ_BUF];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    d.test_point(self.id, TestPoint::OutputRead { len: n });
                    // Counted until the screen took it: a reply's first write waits for it.
                    self.unfed.fetch_add(1, Ordering::SeqCst);
                    self.on_output(d, &buf[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                // A reply's write set `O_NONBLOCK` on the shared open file for a moment.
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2))
                }
                // EIO once every slave fd is closed.
                Err(_) => break,
            }
        }
        self.life.lock().unwrap().reader_done = true;
        self.life_cv.notify_all();
    }

    fn on_output(&self, d: &Arc<Daemon>, bytes: &[u8]) {
        let chunk: Arc<[u8]> = Arc::from(bytes);
        let (drain_query_replies, query_reply_drops) = {
            let mut o = self.out.lock().unwrap();
            let query_replies = o.replay.push_live(bytes);
            for ob in o.subs.values() {
                if !ob.try_live(self.id, chunk.clone()) {
                    // Still under out: the next read cannot get ahead of this cut.
                    ob.drop_output(self.id);
                    let limit = if ob.is_mobile() {
                        self.mobile_replay_cap
                    } else {
                        usize::MAX
                    };
                    let snap = o.replay.snapshot_tail(limit);
                    ob.push_snapshot(self.id, &snap, REPLAY_CHUNK, false);
                }
            }
            self.stage_query_replies(&mut o, query_replies)
        };
        self.log_query_reply_drops(query_reply_drops);
        if drain_query_replies {
            // No lock is held. A test may pause here while another source appends a reply.
            d.test_point(self.id, TestPoint::ReplyDrain);
            self.drain_query_replies();
        }
        self.feed_screen(d, bytes);
        let managed = self.managed().is_some();
        let changed = {
            let mut c = self.status.lock().unwrap();
            let changed = c.tracker.on_output(bytes);
            let done = c.tracker.done_unreported();
            if done != (self.done_at.load(Ordering::SeqCst) != 0) {
                let now = Instant::now();
                let at = if done { stamp_of(now) } else { 0 };
                self.done_at.store(at, Ordering::SeqCst);
                if done {
                    d.prompts.at(self.id, now + DONE_REPORT_WAIT);
                }
            }
            let mut how = How::Seen;
            let moves = c.tracker.moves().iter().filter(|_| changed);
            for (n, (status, cut)) in moves.enumerate() {
                how = match cut {
                    None => How::Seen,
                    Some(Cut::Idle) if self.was_stopped() => How::Stopped,
                    Some(_) => How::Broke,
                };
                // The last one is listed.
                if n + 1 < c.tracker.moves().len() {
                    self.becomes(d, Some(*status), how, managed);
                }
            }
            self.stamped(d, &mut c, changed, how, managed)
        };
        if let Some((status, stamp)) = changed {
            self.follow_status(d, status, stamp);
            super::agent::changed(d, self);
        }
    }

    /// Append complete Ghostty replies under `out`, electing one ordered drainer.
    fn stage_query_replies(&self, out: &mut TermOutput, replies: QueryReplies) -> (bool, u64) {
        let mut dropped = replies.dropped;
        for reply in replies.items {
            if out.query_replies.len() == QUERY_REPLY_FIFO_MAX
                || reply.len() > QUERY_REPLY_FIFO_BYTES_MAX - out.query_reply_bytes
            {
                dropped += 1;
                continue;
            }
            out.query_reply_bytes += reply.len();
            out.query_replies.push_back(reply);
        }
        let drain = !out.query_reply_draining && !out.query_replies.is_empty();
        if drain {
            out.query_reply_draining = true;
        }
        (drain, dropped)
    }

    /// Drain the ordered reply FIFO. `out` is never held while waiting for `input`, and every
    /// channel operation is nonblocking. Holding `input` across sequence accounting prevents a
    /// concurrent ordinary input from observing a queued sequence that is later rolled back.
    fn drain_query_replies(&self) {
        loop {
            let replies = {
                let mut out = self.out.lock().unwrap();
                out.query_reply_bytes = 0;
                std::mem::take(&mut out.query_replies)
            };
            let mut dropped = 0u64;
            let reply_count = replies.len() as u64;
            {
                let input = self.input.lock().unwrap();
                if let Some(tx) = input.as_ref() {
                    for reply in replies {
                        self.queued.fetch_add(1, Ordering::SeqCst);
                        if tx.try_send(Input::Bytes(reply)).is_err() {
                            self.queued.fetch_sub(1, Ordering::SeqCst);
                            dropped += 1;
                        }
                    }
                } else {
                    dropped = reply_count;
                }
            }
            self.log_query_reply_drops(dropped);

            let more = {
                let mut out = self.out.lock().unwrap();
                if out.query_replies.is_empty() {
                    out.query_reply_draining = false;
                    false
                } else {
                    true
                }
            };
            if !more {
                break;
            }
        }
    }

    fn finish_query_replies(&self, (drain, dropped): (bool, u64)) {
        self.log_query_reply_drops(dropped);
        if drain {
            self.drain_query_replies();
        }
    }

    fn log_query_reply_drops(&self, dropped: u64) {
        if dropped != 0 {
            crate::log!(
                "WARN",
                "terminal {}: dropped {dropped} native query replies under backpressure",
                self.id
            );
        }
    }

    /// Feed the screen model. A listed prompt the screen no longer shows becomes
    /// unanswerable at once, before anything else sees the new screen; the worker reads the
    /// screen once it settles.
    fn feed_screen(&self, d: &Daemon, bytes: &[u8]) {
        let mut g = self.screen.lock().unwrap();
        let Some(s) = g.as_mut() else {
            self.unfed.fetch_sub(1, Ordering::SeqCst);
            return;
        };
        s.model.feed(bytes);
        self.held.store(s.model.pending(), Ordering::SeqCst);
        self.screen_rev.fetch_add(1, Ordering::SeqCst);
        self.fed_at
            .store(stamp_of(Instant::now()), Ordering::SeqCst);
        self.unfed.fetch_sub(1, Ordering::SeqCst);
        d.test_point(self.id, TestPoint::ScreenFed);
        let watched = self.reply_watch.load(Ordering::SeqCst) > 0;
        // The delivery whose composer is watched, while the reply queue keeps it.
        let probe = {
            let mut w = self.reply_probe.lock().unwrap();
            let at = w.upgrade();
            if at.is_none() {
                *w = std::sync::Weak::new();
            }
            at
        };
        let mut p = self.prompt.lock().unwrap();
        // A reply waits: a prompt on the screen, however briefly, returns it (the prompt
        // epoch), also when it is gone before the reply worker or the prompt worker looks.
        // Its composer and readiness are read at every update (`reply_rev`), and a delivery
        // still guarded sees what its composer shows, however briefly.
        let (found, prompted) = if p.watching().is_some() || watched || probe.is_some() {
            let (found, rows) = s.read();
            if watched || probe.is_some() {
                let (rev, input) = self.sync_reply_key(s, &rows, stamp_of(Instant::now()));
                if let Some(at) = probe.as_ref().filter(|a| a.wrote.load(Ordering::SeqCst)) {
                    at.evidence.see(input.as_deref(), rev);
                }
            }
            let prompted = watched && found.is_some();
            (found.map(|f| f.fingerprint), prompted)
        } else {
            (None, false)
        };
        if p.watching().is_some() {
            p.observe(found);
        }
        if prompted {
            self.prompt_epoch.fetch_add(1, Ordering::SeqCst);
        }
        let interested = p.interested()
            || self.starting.load(Ordering::SeqCst)
            || self.refusing.load(Ordering::SeqCst)
            || watched
            || self.unsent.lock().unwrap().pending()
            || moment_of(self.wrote_at.load(Ordering::SeqCst)).elapsed() < UNSENT_WATCH;
        drop(p);
        drop(g);
        if interested {
            d.prompts.request(self.id);
        }
        if prompted {
            d.replies.needs_you(self.id);
        }
        // A reply waits: look again once the screen has settled (no lock, coalesced).
        if watched {
            d.replies.poke();
        }
    }

    /// Whether Claude Code's screen says that the turn ended with the "No" of a permission
    /// question, after input that may have been that answer.
    fn interrupted(&self, s: &Screen) -> bool {
        self.refusing.load(Ordering::SeqCst)
            && s.agent == HookAgent::Claude
            && claude_refused_on(&s.model)
    }

    /// The prompt worker's look at the settled screen after such input: the turn ended, as
    /// with Esc. A hook's report that came first ended the wait: the next turn may have begun.
    pub fn read_interrupted(&self, d: &Daemon) {
        let seen = self
            .screen
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|s| self.interrupted(s));
        if !seen {
            return;
        }
        let managed = self.managed().is_some();
        let changed = {
            let mut c = self.status.lock().unwrap();
            let changed = self.refusing.load(Ordering::SeqCst) && c.tracker.on_interrupted();
            self.stamped(d, &mut c, changed, How::Stopped, managed)
        };
        if let Some((status, stamp)) = changed {
            self.follow_status(d, status, stamp);
            super::agent::changed(d, self);
        }
    }

    /// The prompt worker's look at the agent's input: text that stays in it holds up every
    /// reply, and so does a screen that the agent shows in its place, so both are listed.
    pub fn read_unsent(&self, d: &Daemon) {
        let (input, asks) = {
            let g = self.screen.lock().unwrap();
            let Some(s) = g.as_ref().filter(|s| !s.model.pending()) else {
                return;
            };
            (
                composer_text_on(s.agent, &s.model),
                s.prompt(&s.model.rows()).is_some(),
            )
        };
        self.read_own_screen(d, input.is_none() && !asks);
        // An input that cannot be seen says nothing about its text.
        let Some(mut input) = input else {
            return;
        };
        let now = Instant::now();
        // A reply waits there for its Enter, a picture for seconds.
        if !input.is_empty() && d.replies.typing(self.id) {
            input.clear();
            d.prompts.at(self.id, now + UNSENT_AFTER);
        }
        let changed = {
            let mut u = self.unsent.lock().unwrap();
            u.since = (!input.is_empty()).then(|| u.since.unwrap_or(now));
            let due = u.since.map(|since| since + UNSENT_AFTER);
            let listed = due.is_some_and(|due| due <= now);
            if let Some(due) = due.filter(|_| !listed) {
                d.prompts.at(self.id, due);
            }
            std::mem::replace(&mut u.listed, listed) != listed
        };
        if changed {
            self.publish(d);
        }
    }

    /// `hidden`: the agent's input is not on its screen, and no question either. That is a screen
    /// of its own when it follows an Enter that did not begin a turn: some views of a working
    /// agent are not known here, and while it draws itself in another size it shows no input.
    fn read_own_screen(&self, d: &Daemon, hidden: bool) {
        let now = Instant::now();
        let mut own = hidden;
        if own {
            let began = self.unsent.lock().unwrap().screen_since.is_some();
            let entered = self.entered_at.load(Ordering::SeqCst);
            let since_enter = moment_of(entered).elapsed();
            let typed = self.typed_after.load(Ordering::SeqCst);
            let (status, _) = self.status.lock().unwrap().listed();
            // A short one is over by now.
            let turn = entered != 0 && self.turn_at.load(Ordering::SeqCst) >= entered;
            own = status != Some(AgentStatus::NeedsYou)
                && !turn
                && (began || (entered != 0 && !typed && since_enter < SCREEN_WATCH));
        }
        // Between a paste and its Enter the agent can show what completes it.
        if own && d.replies.typing(self.id) {
            own = false;
            d.prompts.at(self.id, now + UNSENT_AFTER);
        }
        let changed = {
            let mut u = self.unsent.lock().unwrap();
            u.screen_since = own.then(|| u.screen_since.unwrap_or(now));
            let due = u.screen_since.map(|since| since + UNSENT_AFTER);
            let listed = due.is_some_and(|due| due <= now);
            if let Some(due) = due.filter(|_| !listed) {
                d.prompts.at(self.id, due);
            }
            std::mem::replace(&mut u.screen, listed) != listed
        };
        if changed {
            self.publish(d);
        }
    }

    /// The prompt worker's look at a turn of Codex that is over and that its `notify` did not
    /// report in time: finished, as if it had.
    pub fn read_done(&self, d: &Daemon) {
        let at = self.done_at.load(Ordering::SeqCst);
        if at == 0 {
            return;
        }
        let due = moment_of(at) + DONE_REPORT_WAIT;
        if Instant::now() < due {
            d.prompts.at(self.id, due);
            return;
        }
        let managed = self.managed().is_some();
        let changed = {
            let mut c = self.status.lock().unwrap();
            // Another end of a turn may have come since.
            if self.done_at.load(Ordering::SeqCst) != at {
                return;
            }
            self.done_at.store(0, Ordering::SeqCst);
            let changed = c.tracker.on_done_unreported();
            self.stamped(d, &mut c, changed, How::Seen, managed)
        };
        if let Some((status, stamp)) = changed {
            self.follow_status(d, status, stamp);
            super::agent::changed(d, self);
            d.last_lines.request(self.id);
            d.session_streams.wake(self.id);
        }
    }

    /// The prompt worker's look at the settled screen of an agent that starts: its questions
    /// before it takes input (whether to trust the folder) need an answer, and no hook reports them.
    pub fn read_question(&self, d: &Daemon) {
        if !self.starting.load(Ordering::SeqCst) {
            return;
        }
        let shown = {
            let g = self.screen.lock().unwrap();
            let Some(s) = g.as_ref() else {
                self.starting.store(false, Ordering::SeqCst);
                return;
            };
            start_question_on(s.agent, &s.model)
        };
        let changed = {
            let mut c = self.status.lock().unwrap();
            if c.tracker.started() {
                self.starting.store(false, Ordering::SeqCst);
            }
            let changed = c.tracker.on_question(shown);
            self.stamped(d, &mut c, changed, How::Seen, false)
        };
        if let Some((status, stamp)) = changed {
            self.follow_status(d, status, stamp);
            super::agent::changed(d, self);
        }
    }

    /// What the screen says about input before it is written: whether it may refuse Claude
    /// Code's permission question, and whether Codex's composer is empty, so that Enter sends
    /// nothing. Empty counts only on a screen that had time to show what was typed.
    fn before_input(&self, d: &Daemon, data: &[u8], may_answer: bool) {
        if !may_answer {
            return;
        }
        let g = self.screen.lock().unwrap();
        let Some(s) = g.as_ref() else {
            return;
        };
        match s.agent {
            HookAgent::Claude => {
                if self.agent_status() == Some(AgentStatus::NeedsYou) || s.read().0.is_some() {
                    self.refusing.store(true, Ordering::SeqCst);
                    drop(g);
                    self.watch_answered(d);
                }
            }
            HookAgent::Codex if data.contains(&b'\r') => {
                let wrote = moment_of(self.wrote_at.load(Ordering::SeqCst));
                let settled = self.all_fed()
                    && self.written.lock().unwrap().0 == self.queued.load(Ordering::SeqCst)
                    && wrote.elapsed() >= EMPTY_COMPOSER_QUIET;
                if settled && codex_nothing_typed_on(&s.model) {
                    self.status.lock().unwrap().tracker.on_empty_composer();
                }
            }
            _ => {}
        }
    }

    /// Read what a reply's readiness and composer depend on from `s` (its `rows`): when it
    /// changed since the last reading, the reply revision moves on, changed `at` (a
    /// [`stamp_of`]). The revision and the composer input ([`composer_text_on`]). Under
    /// `screen`.
    fn sync_reply_key(&self, s: &Screen, rows: &[String], at: u64) -> (u64, Option<String>) {
        use std::hash::{Hash, Hasher};
        let input = composer_text_on(s.agent, &s.model);
        let mut h = std::collections::hash_map::DefaultHasher::new();
        input.hash(&mut h);
        composer_on(s.agent, &s.model).hash(&mut h);
        s.model.bracketed_paste().hash(&mut h);
        s.prompt(rows).map(|f| f.fingerprint).hash(&mut h);
        // Never 0: the first reading always counts as a change.
        let key = h.finish() | 1;
        if self.reply_key.swap(key, Ordering::SeqCst) != key {
            self.reply_changed_at.store(at, Ordering::SeqCst);
            self.reply_rev.fetch_add(1, Ordering::SeqCst);
        }
        (self.reply_rev.load(Ordering::SeqCst), input)
    }

    /// A hold on this Terminal's reply watch, for a reply from before its admission's
    /// checks to its final state.
    pub fn reply_watch_hold(&self) -> WatchHold {
        WatchHold::new(&self.reply_watch)
    }

    /// The prompt epoch: bumped whenever this Terminal is seen needing you.
    pub fn prompt_epoch(&self) -> u64 {
        self.prompt_epoch.load(Ordering::SeqCst)
    }

    /// This Terminal was seen needing you (a Permission Prompt current, a needs-you status):
    /// the prompt epoch moves on, and the replies waiting are returned.
    pub fn saw_needs_you(&self, d: &Daemon) {
        self.prompt_epoch.fetch_add(1, Ordering::SeqCst);
        d.replies.needs_you(self.id);
    }

    /// [`StatusCell::stamp`], and the letters hear of it (`super::letters`). `managed` as
    /// [`Self::managed`] said before the status was locked.
    fn stamped(
        &self,
        d: &Daemon,
        c: &mut StatusCell,
        changed: bool,
        how: How,
        managed: bool,
    ) -> Option<(Option<AgentStatus>, Option<u64>)> {
        let listed = c.stamp(changed, now_ms()).then(|| c.listed())?;
        self.becomes(d, listed.0, how, managed);
        Some(listed)
    }

    fn becomes(&self, d: &Daemon, status: Option<AgentStatus>, how: How, managed: bool) {
        let asks = status == Some(AgentStatus::NeedsYou);
        let asked = self.asks.swap(asks, Ordering::SeqCst);
        if status == Some(AgentStatus::Working) && !asked {
            // What they did before is not about this turn.
            self.stopped_at.store(0, Ordering::SeqCst);
        }
        d.letters.changed(self.id, status, how, managed);
    }

    /// The user is about to type `key`, which can end a turn of Codex: an Esc or ^C, and a "no" to what
    /// it asks. Before it gets that, because its answer can be faster.
    fn may_stop(&self, key: &[u8], shows: Option<&ottiri_core::prompt::Found>) {
        let no = || match shows {
            Some(it) => it.refuses(key),
            None => key == b"n",
        };
        if key == b"\x1b" || key == b"\x03" || (self.asks.load(Ordering::SeqCst) && no()) {
            self.user_stops();
        }
    }

    /// The turn that ends now ended by what the user did.
    fn was_stopped(&self) -> bool {
        let at = self.stopped_at.load(Ordering::SeqCst);
        // It stopped at its question.
        self.asks.load(Ordering::SeqCst) || (at != 0 && moment_of(at).elapsed() < ENDS_BY_USER)
    }

    /// The user does what can end a turn of Codex.
    fn user_stops(&self) {
        self.stopped_at
            .store(stamp_of(Instant::now()), Ordering::SeqCst);
    }

    /// The Agent Status changed to `status` (stamped `stamp`): a needs-you starts a prompt
    /// episode; anything else ends it and unlists the prompt, in the list that carries the
    /// new status.
    fn follow_status(&self, d: &Daemon, status: Option<AgentStatus>, stamp: Option<u64>) {
        super::started::changed(d, self, status, stamp);
        // The replies waiting: a needs-you returns them now, also if it is gone by the next
        // look (latched); any other change may make the agent ready.
        if status == Some(AgentStatus::NeedsYou) {
            self.saw_needs_you(d);
        } else {
            if status == Some(AgentStatus::Working) {
                self.turn_at
                    .store(stamp_of(Instant::now()), Ordering::SeqCst);
            }
            d.replies.kick(self.id);
        }
        if self.screen.lock().unwrap().is_none() {
            return;
        }
        let mut p = self.prompt.lock().unwrap();
        match status {
            Some(AgentStatus::NeedsYou) => {
                let now = Instant::now();
                p.needs_you(stamp.unwrap_or(0), now);
                drop(p);
                d.prompts.request(self.id);
                d.prompts.at(self.id, now + d.cfg.prompt_grace);
            }
            Some(AgentStatus::Ended) => {
                p.end();
            }
            _ => {
                p.left_needs_you();
            }
        }
    }

    /// The prompt worker's read: snapshot the screen, extract without a lock, then commit
    /// unless the prompt changed meanwhile (an answer, typing, a status change: the result
    /// is dropped, and whatever changed it asked for its own read). The commit holds the
    /// screen: a screen that changed since the snapshot is read again, and none changes
    /// before the commit is done.
    pub fn read_prompt(&self, d: &Daemon, recheck: bool) -> Outcome {
        let gen = self.prompt.lock().unwrap().gen();
        let snap = {
            let g = self.screen.lock().unwrap();
            let Some(s) = g.as_ref() else {
                return Outcome::default();
            };
            (
                s.model.rows(),
                s.model.styles(),
                self.screen_rev.load(Ordering::SeqCst),
                s.agent,
            )
        };
        let (rows, styles, rev, agent) = snap;
        let found = extract_styled(agent, &rows, &styles);
        d.test_point(self.id, super::TestPoint::PromptRead);
        let g = self.screen.lock().unwrap();
        let Some(s) = g.as_ref() else {
            return Outcome::default();
        };
        let mut p = self.prompt.lock().unwrap();
        if p.gen() != gen {
            return Outcome {
                recheck_again: recheck,
                ..Outcome::default()
            };
        }
        let now_rev = self.screen_rev.load(Ordering::SeqCst);
        let (found, rows, rev) = if now_rev != rev {
            let (f, r) = s.read();
            (f, r, now_rev)
        } else {
            (found, rows, rev)
        };
        // The writer's progress as one snapshot, then the inputs queued so far (never fewer
        // than it has written).
        let written = *self.written.lock().unwrap();
        let queued = self.queued.load(Ordering::SeqCst);
        let tail = || screen_tail(&rows);
        p.commit(&PromptRead {
            found: found.as_ref(),
            tail: &tail,
            rev,
            recheck,
            written,
            queued,
            now: Instant::now(),
            now_ms: d.cfg.prompt_clock.as_ref().map_or_else(now_ms, |c| (c.0)()),
            grace: d.cfg.prompt_grace,
            recheck_delay: d.cfg.prompt_recheck,
        })
    }

    /// The prompt-id floor `floor` was persisted (`ok`) or could not be: list the prompt
    /// waiting for it, or drop it. `true` when the listed prompt changed.
    pub fn confirm_prompt(&self, floor: u64, ok: bool) -> bool {
        self.prompt.lock().unwrap().confirm(floor, ok)
    }

    /// Answer the listed prompt `id` with `option`: type that option's key, without taking
    /// the size. Refused with [`PROMPT_ANSWERED`] unless `id` is listed and the screen still
    /// shows it, with `PROMPT_NO_OPTION` for an option it does not have. The screen is held
    /// from that check until the key is queued and the prompt spent: no output lands in
    /// between.
    pub fn answer(&self, d: &Daemon, id: u64, option: u32) -> Result<(), String> {
        self.answer_checked(d, id, option, None)
    }

    /// [`Terminal::answer`]; with `check` (the agent surface) its key is written only while
    /// the sender still holds Answer prompts, checked under the rights fence at the write.
    pub fn answer_checked(
        &self,
        d: &Daemon,
        id: u64,
        option: u32,
        check: Option<(WriteCheck, KeysGateFactory)>,
    ) -> Result<(), String> {
        let keys = {
            let g = self.screen.lock().unwrap();
            let mut p = self.prompt.lock().unwrap();
            let (keys, fp) = p.check_answer(id, option)?;
            let shows = g.as_ref().and_then(|s| s.read().0);
            let shows = shows.filter(|it| it.fingerprint == fp);
            if shows.is_none() {
                p.set_gone();
                drop(p);
                drop(g);
                d.prompts.request(self.id);
                return Err(PROMPT_ANSWERED.into());
            }
            d.test_point(self.id, super::TestPoint::AnswerChecked);
            self.may_stop(&keys, shows.as_ref());
            let input = self.input.lock().unwrap();
            let tx = input.as_ref().ok_or("terminal has exited")?;
            let item = match check {
                Some((check, make)) => Input::Keys(Box::new(Keys {
                    data: keys.clone(),
                    gate: make(check),
                })),
                None => Input::Bytes(keys.clone()),
            };
            match tx.try_send(item) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => return Err("input backlog full".into()),
                Err(TrySendError::Disconnected(_)) => return Err("terminal has exited".into()),
            }
            let seq = self.queued.fetch_add(1, Ordering::SeqCst) + 1;
            p.spend(seq, self.screen_rev.load(Ordering::SeqCst), Instant::now());
            self.refusing.store(true, Ordering::SeqCst);
            keys
        };
        if self.status.lock().unwrap().tracker.agent() == Some(HookAgent::Claude) {
            self.watch_answered(d);
        }
        // A Codex answer key also says the turn goes on.
        self.note_input(d, &keys);
        self.publish(d);
        d.prompts.recheck(self.id);
        Ok(())
    }

    /// Whether a reply may be typed now: the agent does not need you (no needs-you status,
    /// no Permission Prompt current or on the screen), and its screen ends with its chat
    /// composer with bracketed paste on. The caller holds `screen`, `prompt` and `status`.
    fn reply_ready(screen: &Option<Screen>, p: &PromptCell, c: &StatusCell) -> Result<(), String> {
        match Self::reply_wait(screen, p, c) {
            None => Ok(()),
            Some(WaitReason::Prompt) => Err(SUBMIT_NEEDS_YOU.into()),
            Some(_) => Err(NOT_YET.into()),
        }
    }

    /// [`Self::reply_ready`]'s reason: `None` when ready, else the first check that failed.
    fn reply_wait(screen: &Option<Screen>, p: &PromptCell, c: &StatusCell) -> Option<WaitReason> {
        if p.is_current() || c.tracker.status() == Some(AgentStatus::NeedsYou) {
            return Some(WaitReason::Prompt);
        }
        // An agent not run directly has no screen model: its composer cannot be seen.
        let Some(s) = screen.as_ref() else {
            return Some(WaitReason::NoScreen);
        };
        let rows = s.model.rows();
        if s.prompt(&rows).is_some() {
            return Some(WaitReason::Prompt);
        }
        if !s.model.bracketed_paste() {
            return Some(WaitReason::NoBracketedPaste);
        }
        if !composer_on(s.agent, &s.model) {
            let lacks = composer_missing_on(s.agent, &s.model);
            return Some(WaitReason::NoComposer(lacks));
        }
        None
    }

    /// Whether the process may get a reply: not ended or ending, not being relaunched.
    fn reply_life(&self) -> Result<(), String> {
        let l = self.life.lock().unwrap();
        if l.exited.is_some() || l.closing {
            Err("terminal has exited".into())
        } else if l.relaunching {
            Err(NOT_YET.into())
        } else {
            Ok(())
        }
    }

    /// Whether the agent's composer shows at least `want` attached images (a reply's file
    /// was taken), with the screen, prompt and status held. `Err` when the reply must stop:
    /// the agent needs you or shows a prompt, or the Terminal ended.
    fn images_attached(&self, base: usize) -> Result<bool, String> {
        self.reply_life()?;
        let g = self.screen.lock().unwrap();
        let p = self.prompt.lock().unwrap();
        let c = self.status.lock().unwrap();
        if p.is_current() || c.tracker.status() == Some(AgentStatus::NeedsYou) {
            return Err(SUBMIT_NEEDS_YOU.into());
        }
        let Some(s) = g.as_ref() else {
            return Ok(false);
        };
        let rows = s.model.rows();
        if s.prompt(&rows).is_some() {
            return Err(SUBMIT_NEEDS_YOU.into());
        }
        match composer_images_on(s.agent, &s.model) {
            // An image went away (the composer was cleared or edited): the file's chip
            // cannot be told apart any more.
            Some(n) if n < base => Err(NOT_YET.into()),
            Some(n) => Ok(n > base),
            None => Ok(false),
        }
    }

    fn turn_mark(&self, c: &StatusCell) -> super::rights_fence::TurnMark {
        super::rights_fence::TurnMark {
            entered: self.entered_at.load(Ordering::SeqCst),
            status: c.last_stamp(),
        }
    }

    /// Where it stands between two turns. `None` right after an Enter that no status followed
    /// yet: a turn may have begun that the agent has not reported.
    pub fn between_turns(&self) -> Option<super::rights_fence::TurnMark> {
        let c = self.status.lock().unwrap();
        let mark = self.turn_mark(&c);
        let ago = moment_of(mark.entered).elapsed();
        let reported = mark.status >= now_ms().saturating_sub(ago.as_millis() as u64);
        (mark.entered == 0 || reported || ago >= TURN_REPORT).then_some(mark)
    }

    /// [`Self::reply_ready`], after [`Self::reply_life`].
    pub fn check_reply(&self) -> Result<(), String> {
        self.reply_life()?;
        let g = self.screen.lock().unwrap();
        let p = self.prompt.lock().unwrap();
        let c = self.status.lock().unwrap();
        Self::reply_ready(&g, &p, &c)
    }

    /// One write of a reply (the input thread's [`write_item`]): check readiness and, if the
    /// agent is ready, `write`, holding `screen`, `prompt` and `status` throughout. Output,
    /// a hook's report or a prompt the check did not see therefore lands only after the
    /// write (the write never blocks). Enter, once written, starts the turn it starts for a
    /// Desktop's Enter (Codex), under the same locks: a report that comes after it is applied
    /// after it, never overwritten by it.
    ///
    /// The reply write fences (`Daemon::reply_fence`, then `Terminal::write_fence`) are held
    /// shared from the checks through the write: a freeze (an update, a stop), a Close or a
    /// Relaunch takes one exclusive before it changes anything, so it waits for a write
    /// already checked, and every write after it sees the change. No write is made while the
    /// Daemon is frozen ([`FROZEN`]), nor while the process ends, closes or is relaunched
    /// ([`Self::reply_life`]), nor once the Terminal was seen needing you after the reply's
    /// admission (the prompt epoch: `needs-you`).
    ///
    /// Until a byte of the paste was written, the write also needs the run, the reply
    /// revision (what the readiness and the composer depend on, `Self::sync_reply_key`) and
    /// the inputs written the reply queue started the reply on (`at.basis`), and no output
    /// read but not yet on the screen ([`CHANGED`] otherwise); the composer then goes to
    /// `at.evidence` as the one before the paste. Right before Enter it goes there again;
    /// every screen update in between and after does too (`Self::feed_screen`): with it, the
    /// reply queue tells whether the agent took the reply.
    ///
    /// For a file's paste ([`SubmitStep::PasteFile`]), `images` gets the count of images
    /// attached in the composer as the check saw it, right before the write.
    ///
    /// Completing a stopped paste ([`SubmitStep::Close`]) is none of this: it is written
    /// whatever the readiness, outside the fences.
    #[allow(clippy::too_many_arguments)]
    fn write_if_ready(
        &self,
        d: &Daemon,
        step: SubmitStep,
        write: &mut WriteNow<'_>,
        images: &AtomicUsize,
        at: &Attempt,
        rights: Option<(&WriteCheck, &super::rights_fence::Resolved)>,
    ) -> Result<std::io::Result<usize>, String> {
        // A message of the agent surface: its sender's right, under the fence's read side
        // from here to the write (taken before this Terminal's locks; released before
        // anything that takes the registry, below).
        let fence = &d.agent_ops.fence;
        let rights_held = match rights {
            Some((check, resolved)) => {
                let held = fence.read();
                // A Peer's message: its session lives through the write.
                let session = check.enter_session().map_err(|_| REVOKED.to_string())?;
                if !check.allows(fence, resolved, self).map_err(String::from)? {
                    return Err(REVOKED.into());
                }
                d.test_point(self.id, TestPoint::SubmitRightsChecked);
                Some((held, session, check))
            }
            None => None,
        };
        // Completing a stopped paste is written whatever the readiness: its end marker is
        // what keeps the next key out of the paste.
        let check = step != SubmitStep::Close;
        if check {
            // Early and cheap; the check under the fences below is the one that counts.
            self.reply_life()?;
            d.test_point(self.id, TestPoint::SubmitLifeChecked);
        }
        let g = self.screen.lock().unwrap();
        let mut p = self.prompt.lock().unwrap();
        let mut c = self.status.lock().unwrap();
        // Held through the write; nothing that takes the registry is done under them.
        let fences = check.then(|| {
            (
                fence_shared(&d.reply_fence),
                fence_shared(&self.write_fence),
            )
        });
        let first = !at.wrote.load(Ordering::SeqCst);
        // The composer and the reply revision now (a change since the last reading counts).
        let (rev, input) = match g.as_ref() {
            Some(s) => self.sync_reply_key(s, &s.model.rows(), stamp_of(Instant::now())),
            None => (self.reply_rev.load(Ordering::SeqCst), None),
        };
        if let Some((frozen, _)) = &fences {
            if **frozen {
                return Err(FROZEN.into());
            }
            self.reply_life()?;
            if step == SubmitStep::Enter {
                if let Some(why) = self.unsettled(d, at, input.as_deref()) {
                    // Logged at the first refusal only: Enter is tried again every
                    // `SUBMIT_WAIT`.
                    let now = stamp_of(Instant::now());
                    if at
                        .enter_waited
                        .compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        crate::log!(
                            "INFO",
                            "terminal {}: reply {} attempt {}: Enter waits: {why}",
                            self.id,
                            at.reply,
                            at.attempt
                        );
                    }
                    let reads = at.evidence.may_attach()
                        && (why == "no-echo-yet" || input.as_deref() == Some(""));
                    return Err(if reads { ATTACHING } else { SETTLING }.into());
                }
            }
            // A command: a turn that began since it was asked for ends it like a lost right.
            let mark = rights.and_then(|(check, _)| check.between);
            if mark.is_some_and(|mark| {
                c.tracker.status() == Some(AgentStatus::Working) || self.turn_mark(&c) != mark
            }) {
                return Err(REVOKED.into());
            }
            Self::reply_ready(&g, &p, &c)?;
            if self.prompt_epoch.load(Ordering::SeqCst) > at.basis.epoch {
                return Err(SUBMIT_NEEDS_YOU.into());
            }
            // Every later write too is checked against a screen that has all output read.
            if !first && !self.all_fed() {
                return Err(UNFED.into());
            }
            if first && step != SubmitStep::Enter {
                if !Self::composer_empty(&g) {
                    return Err(NOT_YET.into());
                }
                let b = &at.basis;
                let changed = self.run != b.run
                    || rev != b.rev
                    || !self.all_fed()
                    || self.written.lock().unwrap().0 != b.written;
                if changed {
                    return Err(CHANGED.into());
                }
            }
            d.test_point(self.id, TestPoint::SubmitChecked);
        }
        if check && first && step != SubmitStep::Enter {
            at.evidence.before(input.as_deref());
        }
        if step == SubmitStep::PasteFile {
            let n = g
                .as_ref()
                .and_then(|s| composer_images_on(s.agent, &s.model))
                .unwrap_or(0);
            images.store(n, Ordering::SeqCst);
        }
        if step == SubmitStep::Enter {
            at.evidence.see(input.as_deref(), rev);
        }
        let r = write();
        if step != SubmitStep::Enter && matches!(r, Ok(n) if n > 0) {
            at.wrote.store(true, Ordering::SeqCst);
            at.pasted_at
                .store(stamp_of(Instant::now()), Ordering::SeqCst);
        }
        if check && matches!(r, Ok(n) if n > 0) {
            if first && step != SubmitStep::Enter {
                crate::log!(
                    "INFO",
                    "terminal {}: reply {} attempt {}: first write of the paste (reply revision {rev})",
                    self.id,
                    at.reply,
                    at.attempt
                );
            } else if step == SubmitStep::Enter {
                let waited = at.enter_waited.load(Ordering::SeqCst);
                let ms = if waited == 0 {
                    0
                } else {
                    stamp_of(Instant::now()).saturating_sub(waited) / 1_000_000
                };
                crate::log!(
                    "INFO",
                    "terminal {}: reply {} attempt {}: Enter written (waited {ms} ms for the paste to settle)",
                    self.id,
                    at.reply,
                    at.attempt
                );
            }
        }
        drop(fences);
        let mut changed = None;
        let mut entered_at = None;
        if step == SubmitStep::Enter && matches!(r, Ok(n) if n > 0) {
            d.letters.handed(self.id, at.reply);
            let ch = c.tracker.on_submitted();
            if let Some((status, _)) = self.stamped(d, &mut c, ch, How::Seen, false) {
                changed = Some(status);
            }
            // The stamp every status after this Enter is above, read under the status lock
            // it is stamped under.
            entered_at = Some(c.last_stamp());
        }
        drop(c);
        let mut typed = None;
        if let (Some((_, _, check)), Some(at)) = (&rights_held, entered_at) {
            if let Some(reply) = check.reply {
                // The session file's identity and end, taken while the write locks are
                // held: the message's entry comes after (`super::attribution`).
                typed = d
                    .agent_ops
                    .typed(reply, self.run, at)
                    .and_then(super::attribution::Typed::at_enter);
            }
        }
        // Nothing below may hold the fence: it takes the registry.
        drop(rights_held);
        // As `follow_status` does, with the prompt still held.
        match changed {
            Some(Some(AgentStatus::Ended)) => {
                p.end();
            }
            Some(Some(AgentStatus::NeedsYou)) | None => {}
            Some(_) => {
                p.left_needs_you();
            }
        }
        drop(p);
        drop(g);
        // A message typed for an agent: remembered by its session, time and keyed hash
        // (`super::attribution`), off every lock.
        if let Some(m) = typed {
            let session = ottiri_core::chat::stream_session(&self.spec()).map(str::to_string);
            d.attribution
                .typed(self.id, m, session.as_deref(), now_ms());
            // Its last line is read again: the message is its newest one.
            d.last_lines.request(self.id);
        }
        if changed.is_some() {
            super::agent::changed(d, self);
        }
        Ok(r)
    }

    /// Whether the screen model has taken all output read so far: nothing unfed, no
    /// character's start held back (`held`).
    fn all_fed(&self) -> bool {
        self.unfed.load(Ordering::SeqCst) == 0 && !self.held.load(Ordering::SeqCst)
    }

    /// Whether the agent's answer to the reply's paste has settled, so the frame Enter is
    /// checked on is the one the paste led to: what the reply depends on (the composer, its
    /// input, the bracketed paste mode and any prompt: the reply key, `sync_reply_key`)
    /// changed after the last piece of the paste was written (its echo arrived), has not
    /// changed for `Config::submit_settle_quiet` since, and no output read is left unfed to
    /// the screen model. Output elsewhere on the screen (a busy agent's spinner and timer)
    /// does not count, so a working agent settles too. And the composer, `input` as just
    /// read, shows the whole reply (`Evidence::shows`: its text, whitespace aside, or its
    /// collapsed paste chip): a changed revision alone is no evidence, as a partial redraw
    /// (the first letter only) or a held echo is not. Under the screen lock, with the key just read. The test switch
    /// (`Config::submit_settle` off) skips all of this.
    ///
    /// `None` when settled, else the first part that is not (for the log).
    fn unsettled(&self, d: &Daemon, at: &Attempt, input: Option<&str>) -> Option<&'static str> {
        if !d.cfg.submit_settle {
            return None;
        }
        let pasted = at.pasted_at.load(Ordering::SeqCst);
        let changed = self.reply_changed_at.load(Ordering::SeqCst);
        let now = stamp_of(Instant::now());
        if !self.all_fed() {
            Some("output-unfed")
        } else if pasted == 0 || changed <= pasted {
            Some("no-echo-yet")
        } else if now.saturating_sub(changed) < d.cfg.submit_settle_quiet.as_nanos() as u64 {
            Some("reply-key-churn")
        } else if !at.evidence.shows(input) {
            Some(if input.is_none() {
                "composer-unreadable"
            } else {
                "composer-does-not-show-the-reply"
            })
        } else {
            None
        }
    }

    /// The refusals of a reply that do not depend on the screen (`term.submit` admission):
    /// this Host takes replies, the Terminal is a direct Claude Code or Codex chat, its
    /// process has not exited and is not being closed (a Relaunch in progress passes), and
    /// its input takes writes that cannot block and is not stuck.
    pub fn admit_checks(&self, d: &Daemon) -> Result<(), String> {
        if !d.cfg.submit {
            return Err(SUBMIT_UNSUPPORTED.into());
        }
        let agent = self.status.lock().unwrap().tracker.agent();
        if agent.is_none() || ottiri_core::chat::typed_agent(&self.spec()).is_none() {
            return Err(SUBMIT_NOT_CHAT.into());
        }
        {
            let l = self.life.lock().unwrap();
            if l.exited.is_some() && !l.relaunching || l.closing {
                return Err("terminal has exited".into());
            }
        }
        if !self.reply_writes {
            return Err(SUBMIT_NO_NONBLOCK.into());
        }
        if self.reply_stuck.load(Ordering::SeqCst) {
            return Err(SUBMIT_STUCK.into());
        }
        Ok(())
    }

    /// Whether a reply may be typed now, from the Terminal's lifecycle, then its screen,
    /// prompt and status (held together, [`Self::reply_ready`])): exited or closing is never (`ended`); needing you (a needs-you status, a prompt current or on screen)
    /// is never (`needs-you`); relaunching, no screen model, no composer or no bracketed
    /// paste is later. A filter only: each write checks again ([`Self::write_if_ready`]).
    pub fn readiness(&self) -> Readiness {
        self.readiness_why().0
    }

    /// [`Self::readiness`], and why it is not now ([`WaitReason`], for the log).
    pub fn readiness_why(&self) -> (Readiness, Option<WaitReason>) {
        {
            let l = self.life.lock().unwrap();
            if l.closing || l.exited.is_some() && !l.relaunching {
                return (
                    Readiness::Never(ReturnReason::Ended),
                    Some(WaitReason::Ended),
                );
            }
            if l.relaunching {
                return (Readiness::Later(None), Some(WaitReason::Relaunching));
            }
        }
        {
            let g = self.screen.lock().unwrap();
            let p = self.prompt.lock().unwrap();
            let c = self.status.lock().unwrap();
            match Self::reply_wait(&g, &p, &c) {
                None => {}
                Some(WaitReason::Prompt) => {
                    return (
                        Readiness::Never(ReturnReason::NeedsYou),
                        Some(WaitReason::Prompt),
                    )
                }
                Some(why) => return (Readiness::Later(None), Some(why)),
            }
            if !Self::composer_empty(&g) {
                return (Readiness::Later(None), Some(WaitReason::Draft));
            }
        }
        (Readiness::Now, None)
    }

    /// Whether the composer [`Self::reply_ready`] recognised holds nothing (`composer_empty_on`:
    /// nothing, or only the agent's faint placeholder) on a current screen (no character held
    /// back): a reply is typed only into an empty one, never into a draft (the user's at the
    /// computer, a chip, what is left of an earlier paste), with which it would be sent as one
    /// message (plan decision 7, amended).
    fn composer_empty(screen: &Option<Screen>) -> bool {
        screen
            .as_ref()
            .is_some_and(|s| !s.model.pending() && composer_empty_on(s.agent, &s.model))
    }

    /// What the reply queue sees of this Terminal now ([`Look`]). Its readiness first
    /// ([`Self::readiness`]), then the screen, the input thread's progress and the status,
    /// each locked alone.
    pub fn look(&self, d: &Daemon) -> Look {
        let (readiness, wait) = self.readiness_why();
        let relaunching = self.life.lock().unwrap().relaunching;
        let (input, rev, changed, unfed) = {
            let g = self.screen.lock().unwrap();
            // Unwatched, the reading may be late: a change it finds is dated at the last
            // output.
            let fed = self.fed_at.load(Ordering::SeqCst);
            let (rev, input) = match g.as_ref() {
                Some(s) => self.sync_reply_key(s, &s.model.rows(), fed),
                None => (self.reply_rev.load(Ordering::SeqCst), None),
            };
            (
                input,
                rev,
                self.reply_changed_at.load(Ordering::SeqCst),
                u64::from(!self.all_fed()),
            )
        };
        // Written first: an input counted as written was stamped before it was counted.
        let written = self.written.lock().unwrap().0;
        let wrote = self.wrote_at.load(Ordering::SeqCst);
        let queued = self.queued.load(Ordering::SeqCst);
        // Quiet: what the reply depends on unchanged, no input left to write and no output
        // left to feed (a spinner elsewhere on the screen does not count).
        let quiet_since = (queued <= written && unfed == 0).then(|| moment_of(changed.max(wrote)));
        let (working, status_stamp) = {
            let c = self.status.lock().unwrap();
            let working = match c.tracker.status() {
                // One that waits for its background has a free input.
                Some(AgentStatus::Working) => Some(!c.tracker.waits()),
                Some(_) => Some(false),
                None => None,
            };
            (working, c.last_stamp())
        };
        Look {
            run: self.run,
            readiness,
            quiet_since,
            input,
            rev,
            written,
            prompt_epoch: self.prompt_epoch.load(Ordering::SeqCst),
            status_stamp,
            pause: d.reply_pauses.load(Ordering::SeqCst) + self.pause_epoch.load(Ordering::SeqCst),
            working,
            relaunching,
            wait,
            input_queued: queued > written,
            output_unfed: unfed != 0,
        }
    }

    /// Whether a Permission Prompt is current (listed, or waiting to be).
    pub fn prompt_is_current(&self) -> bool {
        self.prompt.lock().unwrap().is_current()
    }

    /// Start typing `typing` (a checked text, and the checked paths of dropped files, as
    /// [`Typing::reply`] makes them) into the agent's chat: queue its bracketed pastes and,
    /// after `Config::submit_enter_delay`, Enter, as one item for the input thread. It never
    /// touches the size. Not started (`Err`, the reason; `done` never called) unless the
    /// process lives and is not relaunching, its input is not stuck, and the reply is ready
    /// ([`Self::reply_ready`], checked with the screen held until it is queued); otherwise
    /// `done` gets the outcome from the input thread, which writes each piece of the paste
    /// and Enter only with readiness checked and held ([`Self::write_if_ready`]).
    pub fn start_delivery(
        self: &Arc<Self>,
        d: &Arc<Daemon>,
        typing: Typing,
        handled_completion_id: Option<Uuid>,
        done: SubmitDone,
        at: Arc<Attempt>,
    ) -> Result<(), String> {
        self.reply_life()?;
        if *fence_shared(&d.reply_fence) {
            return Err(FROZEN.into());
        }
        if self.run != at.basis.run {
            return Err(CHANGED.into());
        }
        // From here the screen watches what its composer shows of the reply.
        *self.reply_probe.lock().unwrap() = Arc::downgrade(&at);
        if self.reply_stuck.load(Ordering::SeqCst) {
            return Err(SUBMIT_STUCK.into());
        }
        let id = self.id;
        let guard = typing.guard.clone();
        // The images in the composer right before the current file's paste (delivery, not
        // admission: input queued ahead of this reply may change the composer).
        let images = Arc::new(AtomicUsize::new(0));
        let (weak, dg, base) = (Arc::downgrade(self), d.clone(), images.clone());
        // A test's refusal once this many bytes of the paste were written.
        let (stop_after, mut sent) = (d.cfg.submit_probe.stop_after, 0usize);
        let (at2, wrote) = (at.clone(), at.wrote.clone());
        let gate: SubmitGate = Box::new(move |step, write| {
            dg.test_point(
                id,
                match step {
                    SubmitStep::Paste | SubmitStep::PasteFile => TestPoint::SubmitPaste,
                    SubmitStep::Enter => TestPoint::SubmitEnter,
                    SubmitStep::Close => TestPoint::SubmitClose,
                },
            );
            if step != SubmitStep::Close && stop_after.is_some_and(|k| sent >= k) {
                return Err(NOT_YET.into());
            }
            // A message of the agent surface: its records resolved under the registry lock
            // (nothing held here), checked under the rights fence in the write itself; again
            // when a change landed in between. Never for the paste's close.
            let mut moved = 0;
            let r = loop {
                let check = guard.as_ref().filter(|_| step != SubmitStep::Close);
                let resolved = check.map(|g| {
                    let reg = dg.reg.lock().unwrap();
                    g.resolve(&dg.agent_ops.fence, &reg)
                });
                let r = weak
                    .upgrade()
                    .ok_or_else(|| "terminal has exited".to_string())?
                    .write_if_ready(&dg, step, write, &base, &at2, check.zip(resolved.as_ref()));
                match r {
                    Err(e) if e == super::rights_fence::FENCE_MOVED && moved < 16 => moved += 1,
                    r => break r,
                }
            };
            if let Ok(Ok(n)) = &r {
                sent += n;
                #[cfg(any(test, debug_assertions))]
                if *n > 0 && step == SubmitStep::Paste {
                    dg.test_point(id, TestPoint::SubmitPasteWritten);
                }
            }
            r
        });
        let dd = d.clone();
        let done: SubmitDone = Box::new(move |o: SubmitOutcome| {
            dd.test_point(id, TestPoint::Submitted);
            done(o);
        });
        let g = self.screen.lock().unwrap();
        let p = self.prompt.lock().unwrap();
        {
            let c = self.status.lock().unwrap();
            Self::reply_ready(&g, &p, &c)?;
        }
        // Each file must add one image to the composer's count before its paste.
        let (weak, da) = (Arc::downgrade(self), d.clone());
        let attach: SubmitAttach = Box::new(move |_| {
            da.test_point(id, TestPoint::SubmitAttach);
            weak.upgrade()
                .ok_or_else(|| "terminal has exited".to_string())?
                .images_attached(images.load(Ordering::SeqCst))
        });
        let input = self.input.lock().unwrap();
        let tx = input.as_ref().ok_or("terminal has exited")?;
        // Made only now: once made, its outcome is reported.
        let weak = Arc::downgrade(self);
        let stuck = Box::new(move || {
            crate::log!(
                "WARN",
                "terminal {id}: a stopped reply's paste could not be completed; replies are refused"
            );
            if let Some(t) = weak.upgrade() {
                t.reply_stuck.store(true, Ordering::SeqCst);
            }
        });
        let mut item = Submit::new(typing, d.cfg.submit_enter_delay, gate, done)
            .on_stuck(stuck)
            .on_attach(attach);
        if let Some(observed) = handled_completion_id {
            let (weak, da) = (Arc::downgrade(self), d.clone());
            item.on_text = Some(Box::new(move || {
                if let Some(t) = weak.upgrade() {
                    if t.handle_completion(observed).unwrap_or(false) {
                        super::agent::changed(&da, &t);
                    }
                }
            }));
        }
        item.stall = d.cfg.submit_stall;
        item.settle_max = d.cfg.submit_settle_max;
        item.attach_timeout = d.cfg.submit_attach_timeout;
        item.wrote = wrote;
        if let Some(n) = d.cfg.submit_probe.max_piece {
            item.max_piece = n;
        }
        let refused = match tx.try_send(Input::Submit(Box::new(item))) {
            Ok(()) => None,
            Err(TrySendError::Full(i)) => Some((i, "input backlog full")),
            Err(TrySendError::Disconnected(i)) => Some((i, "terminal has exited")),
        };
        if let Some((item, e)) = refused {
            // Not queued: refused here, so its outcome is never reported.
            if let Input::Submit(mut s) = item {
                s.done = None;
            }
            return Err(e.into());
        }
        self.queued.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// `count` pieces of input are written. Once none waits, input is taken again.
    fn took_input(&self, d: &Daemon, count: u64) {
        if self.input_refused.load(Ordering::SeqCst)
            && count >= self.queued.load(Ordering::SeqCst)
            && self.input_refused.swap(false, Ordering::SeqCst)
        {
            self.publish(d);
        }
    }

    /// Publish the list after something in it changed, if this Terminal is the one listed.
    fn publish(&self, d: &Daemon) {
        let reg = d.reg.lock().unwrap();
        let listed = reg
            .terminals
            .get(&self.id)
            .is_some_and(|c| std::ptr::eq(Arc::as_ptr(c), self));
        if listed && !reg.frozen {
            d.broadcast_terminals(&reg);
        }
    }

    /// Continue prompt ids above `floor`, persisted by the run before a restart.
    pub fn restore_prompt_floor(&self, floor: u64) {
        self.prompt.lock().unwrap().restored(floor);
    }

    /// Test hook: the screen model's revision.
    pub fn screen_rev(&self) -> u64 {
        self.screen_rev.load(Ordering::SeqCst)
    }

    /// Start this run's Agent Status afresh, as a running process would (tests only: a
    /// Terminal restored without a process has ended).
    #[cfg(test)]
    pub(crate) fn reset_status_for_test(&self) {
        let tracker = Tracker::new(&self.spec());
        *self.status.lock().unwrap() = StatusCell::new(tracker, 0);
    }

    /// Let this Terminal count as running (tests only: without a process it has ended).
    #[cfg(test)]
    pub(crate) fn revive_for_test(&self) {
        self.life.lock().unwrap().exited = None;
    }

    /// Name a process that led this Terminal's session, or one still leading it (tests only,
    /// before the Terminal is shared).
    #[cfg(all(test, unix))]
    pub(crate) fn set_pid_for_test(self: &mut Arc<Self>, pid: u32, ended: bool) {
        let t = Arc::get_mut(self).expect("not shared yet");
        t.pid = Some(pid);
        t.life.get_mut().unwrap().exited = ended.then_some(0);
    }

    /// The Agent Status of this run.
    pub fn agent_status(&self) -> Option<AgentStatus> {
        self.status.lock().unwrap().tracker.status()
    }

    /// A hook's report for process `run`. A change reaches the prompt before the list that
    /// carries it is published.
    /// Whether run `run` of this Terminal may report: an agent Terminal, the current run.
    /// Nothing changes (a link-only report).
    pub fn check_agent_report(&self, run: u64) -> Result<(), String> {
        let c = self.status.lock().unwrap();
        if c.tracker.agent().is_none() {
            return Err("not an agent terminal".into());
        }
        if run != self.run {
            return Err("stale run".into());
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn on_agent_event(
        &self,
        d: &Daemon,
        run: u64,
        status: AgentStatus,
    ) -> Result<bool, String> {
        let done = self.on_agent_report(d, run, status, &[], false, &TurnFacts::default());
        done.map(|(changed, _)| changed)
    }

    /// A hook's report for process `run`: whether the status changed, and whether what runs in
    /// the background did. A change reaches the prompt before the list that carries it is
    /// published. The messages of Ottiri's that wait for the agent's next turn wait on.
    pub fn on_agent_report(
        &self,
        d: &Daemon,
        run: u64,
        status: AgentStatus,
        background: &[BackgroundTask],
        aside: bool,
        turn: &TurnFacts,
    ) -> Result<(bool, bool), String> {
        // Claude Code reports a question some seconds late: this one was refused already.
        let refused = status == AgentStatus::NeedsYou
            && self
                .screen
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|s| self.interrupted(s));
        let said = Said::of(d, self.id, turn);
        let managed = self.managed().is_some();
        let (shown, watched);
        let changed = {
            let mut c = self.status.lock().unwrap();
            if c.tracker.agent().is_none() {
                return Err("not an agent terminal".into());
            }
            if run != self.run {
                return Err("stale run".into());
            }
            if refused {
                return Ok((false, false));
            }
            if status != AgentStatus::NeedsYou {
                self.refusing.store(false, Ordering::SeqCst);
            }
            if !aside {
                c.tracker.in_turn(turn.id.as_deref());
            }
            let before = c.background();
            let changed = c.report(status, background, aside)?;
            shown = c.background() != before;
            watched = c.background.is_some();
            let changed = c.stamp(changed, now_ms());
            d.agent_ops
                .not_read(self.id, self.run, &said.waiting, c.last_stamp());
            let now = c.tracker.status();
            let works = now == Some(AgentStatus::Working);
            d.letters.reported(
                self.id,
                Reported {
                    said: &said,
                    status,
                    now,
                    aside,
                    only_asked: c.tracker.only_asked(),
                    whole: c.tracker.agent() == Some(HookAgent::Codex),
                    owes: managed && (changed || works || d.started.busy(&self.id)),
                },
            );
            changed.then(|| c.listed())
        };
        if watched {
            d.backgrounds.watch(self.id);
        }
        if let Some((status, stamp)) = changed {
            self.follow_status(d, status, stamp);
        }
        Ok((changed.is_some(), shown))
    }

    /// Look at what the agent left running. `None` when there is nothing to watch any more, else
    /// whether the agent waits for it.
    pub fn look_at_background(&self, d: &Daemon) -> Option<bool> {
        let (wanted, watch) = {
            let c = self.status.lock().unwrap();
            (c.background.as_ref()?.wanted(), c.watch)
        };
        if self.is_exited() {
            return None;
        }
        let (seen, shells) = background::look(self.pid?, &wanted);
        let managed = self.managed().is_some();
        let (changed, shown, works) = {
            let mut c = self.status.lock().unwrap();
            let c = &mut *c;
            // Another turn ended since: this look says nothing about it.
            if c.watch != watch {
                return Some(true);
            }
            let before = c.background();
            let tasks = c.background.as_mut()?;
            let now = Instant::now();
            // Nothing goes on before the answer, so silence says nothing.
            if c.tracker.waits() && c.tracker.status() == Some(AgentStatus::NeedsYou) {
                tasks.heard(now);
            }
            tasks.look(&seen, shells, &d.cfg.background_times, now);
            c.staying.extend(tasks.staying().map(str::to_string));
            let works = tasks.works();
            let over = !works && c.tracker.on_waited();
            let changed = self.stamped(d, c, over, How::Waited, managed);
            let over = c.background.as_ref().is_none_or(Watch::is_over) && !c.tracker.waits();
            (changed, c.background() != before, (!over).then_some(works))
        };
        if let Some((status, stamp)) = changed {
            self.follow_status(d, status, stamp);
        }
        if changed.is_some() || shown {
            super::agent::changed(d, self);
        }
        works
    }

    /// Exact-token handling never changes lifecycle. Caller publishes after releasing locks.
    pub fn handle_completion(&self, observed: Uuid) -> Result<bool, String> {
        self.reply_life()?;
        let mut c = self.status.lock().unwrap();
        if c.tracker.agent().is_none() {
            return Err("not an agent terminal".into());
        }
        if c.tracker.status() == Some(AgentStatus::Ended) {
            return Err("terminal has exited".into());
        }
        Ok(c.handle_completion(observed))
    }

    /// Successfully queued input may answer a prompt or interrupt a turn.
    pub fn note_input(&self, d: &Daemon, data: &[u8]) {
        let managed = self.managed().is_some();
        let changed = {
            let mut c = self.status.lock().unwrap();
            // Not a pasted line.
            if !data.starts_with(b"\x1b") && data.contains(&b'\r') && c.tracker.agent().is_some() {
                d.letters.writes(self.id);
            }
            let changed = c.tracker.on_input(data);
            self.stamped(d, &mut c, changed, How::Stopped, managed)
        };
        if let Some((status, stamp)) = changed {
            // Only Claude Code's turn ends by a key here.
            if status == Some(AgentStatus::Finished) {
                self.watch_interrupted(d, stamp, None);
            }
            self.follow_status(d, status, stamp);
            super::agent::changed(d, self);
        }
    }

    /// Runs once the process has exited and its output is drained. During a Relaunch the
    /// exit is held back: no `term.exit`, and the attached connections stay for the
    /// replacement.
    fn publish_exit(self: &Arc<Self>, d: &Arc<Daemon>, code: i32) {
        let mut reg = d.reg.lock().unwrap();
        let held = {
            let mut l = self.life.lock().unwrap();
            let hold = l.relaunching && !l.closing && !reg.frozen;
            if hold {
                l.exited = Some(code);
                l.held_exit = Some(code);
            }
            hold
        };
        if held {
            self.input.lock().unwrap().take();
            self.life_cv.notify_all();
        } else {
            self.finish_exit(d, &mut reg, code);
        }
        drop(reg);
        d.test_point(self.id, TestPoint::ExitHandled { pid: self.pid });
    }

    /// Mark the Terminal ended and tell every connection, unless the Daemon is upgrading or
    /// shutting down or this Terminal is not the one listed under its UUID.
    fn finish_exit(self: &Arc<Self>, d: &Arc<Daemon>, reg: &mut Registry, code: i32) {
        // Published by the `terminals` list below.
        let ended = {
            let mut c = self.status.lock().unwrap();
            let changed = c.tracker.on_exit();
            c.stamp(changed, now_ms()).then(|| c.listed())
        };
        self.prompt.lock().unwrap().end();
        {
            let mut o = self.out.lock().unwrap();
            o.exit_code = Some(code);
            let subs = std::mem::take(&mut o.subs);
            // A connection that fell behind gets the end, too: no output follows that would
            // bring it.
            for ob in subs.values().filter(|ob| ob.is_behind(self.id)) {
                self.send_state(&o, ob, true);
            }
            o.watchers.extend(subs);
        }
        // Ends the input thread, which drops the PTY writer.
        self.input.lock().unwrap().take();
        let closing = {
            let mut l = self.life.lock().unwrap();
            l.exited = Some(code);
            l.closing
        };
        self.life_cv.notify_all();
        if reg.frozen {
            // Upgrade/shutdown: the Terminal stays in the state file and on the Desktops.
            return;
        }
        if !d.is_current(reg, self) {
            // A Relaunch replacement whose start failed: the listed Terminal is not this one.
            return;
        }
        if let Some(f) = frame(&ServerMsg::TermExit {
            terminal: self.id,
            code,
        }) {
            d.broadcast_about(reg, self.id, &self.spec(), f);
        }
        if !closing {
            let tells = self.managed().is_some() && (ended.is_some() || d.started.busy(&self.id));
            d.letters.exits(self.id, tells);
        }
        if let Some((status, stamp)) = ended.filter(|_| !closing) {
            super::started::changed(d, self, status, stamp);
        }
        if closing {
            // Its rights ended when the close was accepted; a Link given since is dropped
            // with it (saved below).
            let _fence = d.agent_ops.fence.change();
            drop(super::rights::on_closed(reg, self.id));
            reg.terminals.remove(&self.id);
            d.touch_idle(reg);
            d.replies.closed(self.id);
            d.inbox.closed(self.id);
            // Who typed its messages goes with it (`super::attribution`).
            d.attribution.forget(self.id);
            d.letters.closes(d, self, false);
            super::notices::closed(d, self.id, self.run);
        } else {
            d.replies.kick(self.id);
            self.end_inbox(d);
            self.settle_exit(d, code);
        }
        // Also when it stays listed: the state file must stop naming its process, whose pid
        // may be reused from now on.
        d.persist(reg);
        d.broadcast_terminals(reg);
    }

    /// Messages that wait for an agent that ended, or that it never confirmed, end with it.
    /// Telling takes the registry, which the caller holds.
    fn end_inbox(&self, d: &Arc<Daemon>) {
        let ended = d.inbox.ended(self.id, self.run, Instant::now());
        d.agent_ops.waits.notify();
        if !ended.is_empty() {
            let (d, id) = (d.clone(), self.id);
            for (reply, state) in &ended {
                d.letters.settled(*reply, state);
            }
            std::thread::spawn(move || {
                for (reply, state) in &ended {
                    super::replies::tell(&d, id, *reply, state);
                }
            });
        }
    }

    /// Save that the program ended by itself, unless the Daemon stops within [`SETTLE`]: then
    /// the two ended together, and a restart brings the Terminal back.
    fn settle_exit(self: &Arc<Self>, d: &Arc<Daemon>, code: i32) {
        let (t, d) = (self.clone(), d.clone());
        let r = std::thread::Builder::new()
            .name(format!("pty-ended-{}", short(&self.id)))
            .spawn(move || {
                std::thread::sleep(SETTLE);
                let reg = d.reg.lock().unwrap();
                if reg.frozen || d.exiting.load(Ordering::SeqCst) || !d.is_current(&reg, &t) {
                    return;
                }
                t.life.lock().unwrap().settled = Some(code);
                d.persist(&reg);
            });
        if let Err(e) = r {
            crate::log!("ERROR", "cannot save the end of {}: {e}", self.id);
        }
    }

    /// The process that leads this Terminal's session, or led it: background jobs can go on
    /// after it.
    pub fn leader(&self) -> Option<Leader> {
        Some(Leader {
            pid: self.pid?,
            start_time: self.start_time,
            groups: Vec::new(),
        })
    }

    /// The current launch spec and the metadata.
    pub fn record(&self) -> (LaunchSpec, Map<String, Value>) {
        let r = self.record.lock().unwrap();
        (r.spec.clone(), r.meta.clone())
    }

    /// Keep what its folder was when it started, if it is in that folder and keeps nothing yet.
    pub fn keep_start(&self, started: &Started) -> bool {
        let mut r = self.record.lock().unwrap();
        let new = r.spec.cwd == started.folder && Started::of(&r.meta, &r.spec.cwd).is_none();
        if let Some(it) = serde_json::to_value(started).ok().filter(|_| new) {
            r.meta.insert(STARTED.into(), it);
        }
        new
    }

    /// The Project whose agents it works together with ([`super::projects::Store::teams`]).
    pub fn team(&self) -> Option<String> {
        let team = &self.record.lock().unwrap().team;
        team.as_ref().map(|it| it.id.clone())
    }

    pub fn team_now(&self) -> Option<Team> {
        self.record.lock().unwrap().team.clone()
    }

    /// What it is called as a project manager.
    pub fn manager_key(&self) -> String {
        manager_key(&self.record.lock().unwrap().meta, &self.id.to_string())
    }

    /// The project manager that started it, while it is that in the same Project and has its
    /// right, and whether it may answer the prompts here (ADR-0020).
    pub fn managed(&self) -> Option<(Manager, bool)> {
        self.record.lock().unwrap().managed()
    }

    pub fn status_now(&self) -> (Option<AgentStatus>, Option<u64>) {
        self.status.lock().unwrap().listed()
    }

    /// Its project manager knows the status that was stamped then.
    pub fn saw(&self, status_at: Option<u64>) {
        let mut r = self.record.lock().unwrap();
        r.seen = r.seen.max(status_at.unwrap_or(0));
        r.unheard = false;
    }

    /// Whether its project manager does not know yet what it did last.
    pub fn unheard(&self) -> bool {
        let (status, at) = self.status_now();
        let r = self.record.lock().unwrap();
        r.unheard || status == Some(AgentStatus::Working) || at.unwrap_or(0) > r.seen
    }

    /// Whether its project manager is to be told that it was started again.
    pub fn restarted(&self) -> bool {
        self.record.lock().unwrap().unheard
    }

    pub fn set_restarted(&self, unheard: bool) {
        let mut r = self.record.lock().unwrap();
        (r.unheard, r.fresh) = (unheard, unheard);
    }

    /// Whether this is the first look at it since then.
    pub fn first_look(&self) -> bool {
        std::mem::take(&mut self.record.lock().unwrap().fresh)
    }

    /// The status that was stamped then is for its project manager, and not for the user.
    pub fn hush(&self, status_at: Option<u64>) {
        self.record.lock().unwrap().hushed = status_at.unwrap_or(0);
    }

    /// It is for the user after all. `false`: it was before.
    pub fn unhush(&self, status_at: u64) -> bool {
        let mut r = self.record.lock().unwrap();
        let was = r.hushed != 0 && r.hushed == status_at;
        if was {
            r.hushed = 0;
        }
        was
    }

    /// Whether the user is told that it has the status it has now.
    pub fn for_user(&self) -> bool {
        let at = self.status_now().1.unwrap_or(0);
        at == 0 || self.record.lock().unwrap().hushed != at
    }

    pub fn seen(&self) -> u64 {
        self.record.lock().unwrap().seen
    }

    pub fn told<T>(&self, what: impl FnOnce(&mut super::team_notes::Told) -> T) -> T {
        what(&mut self.record.lock().unwrap().told)
    }

    pub fn set_team(&self, team: Option<Team>) {
        self.record.lock().unwrap().team = team;
    }

    /// The current launch spec.
    pub fn spec(&self) -> LaunchSpec {
        self.record.lock().unwrap().spec.clone()
    }

    /// Whether this Terminal's current spec runs `agent`'s session `sid`
    /// (`LaunchSpec::agent_session`). Only Pi additionally scopes the ID to `cwd`.
    pub fn runs_session(&self, agent: &str, sid: &str, cwd: &str) -> bool {
        let r = self.record.lock().unwrap();
        r.spec.agent_session() == Some((agent, sid))
            && (agent != "pi"
                || ottiri_core::pi::project_key(&r.spec.cwd) == ottiri_core::pi::project_key(cwd))
    }

    /// How this Terminal holds its session now. Locks `life` alone.
    pub fn session_hold(&self) -> SessionHold {
        let unresolved = self.pid.is_none() && self.kept_leader.is_some();
        self.life.lock().unwrap().hold(unresolved)
    }

    /// When this Terminal was first opened (kept across Relaunches and restarts).
    pub fn created_at_ms(&self) -> u64 {
        self.record.lock().unwrap().created_at_ms
    }

    /// Whether this run is live: it has not exited (nor was restored without a process),
    /// is not closing and is not being relaunched. With the reason it is not.
    pub fn check_live(&self) -> Result<(), String> {
        self.life
            .lock()
            .unwrap()
            .check_relaunch()
            .map_err(|e| e.replace("terminal is already relaunching", "terminal is relaunching"))
    }

    /// Whether a Relaunch may start now: `Ok(true)` when the process has ended (a Relaunch
    /// starts it again), `Ok(false)` when it runs.
    pub fn check_relaunch(&self) -> Result<bool, String> {
        self.life
            .lock()
            .unwrap()
            .check_restart(self.is_unresolved())
    }

    /// Restored without a process while its previous run's leftovers may still run.
    pub fn is_unresolved(&self) -> bool {
        self.pid.is_none() && self.kept_leader.is_some()
    }

    /// Reserve the Terminal for a Relaunch with `change`: from now on its exit is held back
    /// (it holds its session) and the state file names the pending spec. Refused while it
    /// is closing, already relaunching or unresolved. `Ok(true)`: its process had ended.
    pub fn begin_relaunch(&self, change: &RelaunchChange) -> Result<bool, String> {
        // No reply write is between its check and its syscall from here on.
        let _fence = fence_exclusive(&self.write_fence);
        let mut r = self.record.lock().unwrap();
        let mut l = self.life.lock().unwrap();
        let ended = l.check_restart(self.is_unresolved())?;
        l.relaunching = true;
        self.pause_epoch.fetch_add(1, Ordering::SeqCst);
        r.pending = Some(change.clone());
        Ok(ended)
    }

    /// Undo [`Terminal::begin_relaunch`] after a failed Relaunch: publish an exit held back
    /// in the meantime, exactly once, and drop the pending spec from the state file.
    pub fn abort_relaunch(
        self: &Arc<Self>,
        d: &Arc<Daemon>,
        reg: &mut Registry,
    ) -> Result<(), String> {
        self.record.lock().unwrap().pending = None;
        if let Some(r) = self.open_links() {
            super::session_link::readmit_one(d, self, r);
        }
        let held = {
            let mut l = self.life.lock().unwrap();
            l.relaunching = false;
            self.pause_epoch.fetch_add(1, Ordering::SeqCst);
            l.held_exit.take()
        };
        // The pending spec is gone from the record and from the session settings in one
        // save (the store never held it). A rollback that cannot be saved is reported.
        let saved = if reg.frozen {
            Ok(())
        } else {
            d.commit_staged(reg, None, d.stage_settings())
                .map_err(String::from)
        };
        if let Some(code) = held {
            self.finish_exit(d, reg, code);
        }
        // Its replies waited through the Relaunch: the old run goes on, or has ended.
        d.replies.kick(self.id);
        saved
    }

    /// The spec a Relaunch in progress will start, on `base` (the record's spec, or a
    /// candidate for it); `None` without one.
    pub fn pending_spec_on(&self, base: &LaunchSpec) -> Option<LaunchSpec> {
        let r = self.record.lock().unwrap();
        r.pending
            .as_ref()
            .and_then(|change| relaunch_spec(base, change).ok())
    }

    /// Whether a `term.close` of this Terminal was accepted.
    pub fn close_intent(&self) -> bool {
        self.record.lock().unwrap().close_intent
    }

    /// Record (or drop) the intent of an accepted `term.close`, for the state file.
    pub fn set_close_intent(&self, on: bool) {
        self.record.lock().unwrap().close_intent = on;
    }

    /// Name (or stop naming) the process a Relaunch started to replace this one's.
    pub fn set_replacement(&self, leader: Option<Leader>) {
        self.record.lock().unwrap().replacement = leader;
    }

    /// What a Relaunch restarts with: spec, metadata, creation time and the current size.
    pub fn relaunch_parts(&self) -> (LaunchSpec, Map<String, Value>, u64, (u16, u16)) {
        let r = self.record.lock().unwrap();
        let size = self.io.lock().unwrap().arb.current();
        (r.spec.clone(), r.meta.clone(), r.created_at_ms, size)
    }

    /// Move the attached connections and the size arbiter to `next`, which replaces this
    /// Terminal under its UUID, and send them `next`'s replay: a reset, then whatever `next`
    /// printed so far (a Mobile: its tail). A size this Terminal took after `next` started
    /// is applied to `next`.
    pub fn hand_over(&self, d: &Daemon, next: &Terminal) {
        let (subs, arb) = {
            let mut io = self.io.lock().unwrap();
            let mut o = self.out.lock().unwrap();
            let (cols, rows) = io.arb.current();
            // An ended Terminal's watchers get the new process too.
            let mut subs = std::mem::take(&mut o.subs);
            subs.extend(std::mem::take(&mut o.watchers));
            (
                subs,
                std::mem::replace(&mut io.arb, SizeArbiter::new(cols, rows)),
            )
        };
        // The replacement resumes the same session, and its stamps continue after this run's,
        // also one it made already (its reader runs before the hand-over).
        let floor = self.status.lock().unwrap().last_stamp();
        next.status.lock().unwrap().raise_floor(floor);
        // Prompt ids too: an answer to this run's prompt never matches the next run's.
        let (ids, reserved) = {
            let p = self.prompt.lock().unwrap();
            (p.high_water(), p.reserved())
        };
        next.prompt.lock().unwrap().inherit(ids, reserved);
        // A reply admitted before this run needed you is returned from the next run too.
        next.prompt_epoch
            .fetch_add(self.prompt_epoch.load(Ordering::SeqCst), Ordering::SeqCst);
        let line = self.last_line.lock().unwrap().clone();
        *next.last_line.lock().unwrap() = line;
        // Its rights (ADR-0012): the same Terminal, the same Links, under the lock that lists
        // the replacement.
        next.set_rights(self.rights());
        let unheard = self.managed().is_some() && self.unheard();
        next.set_restarted(unheard);
        d.letters.relaunches(self.id, unheard);
        // The replacement resumes the session the agent linked: a `term.update` naming
        // another one is still refused before the new run reports. A report still waiting
        // was the old run's and stays behind.
        let resumes = next.spec().session_id;
        let agent = self.agent_session().filter(|a| resumes.as_ref() == Some(a));
        next.link.lock().unwrap().agent_session = agent;
        let mut io = next.io.lock().unwrap();
        let spawned = io.arb.current();
        let inherited = arb.current();
        io.arb = arb;
        io.arb.set_applied(spawned);
        let mut o = next.out.lock().unwrap();
        let reply_stage = if inherited != spawned {
            match next.apply_size(&mut io, &mut o, inherited) {
                Ok(replies) => next.stage_query_replies(&mut o, replies),
                Err(_) => (false, 0),
            }
        } else {
            (false, 0)
        };
        // If inheriting the grid failed, viewers need the spawned grid for replay.
        let (cols, rows) = io.arb.current();
        let mut full = None;
        let mut tail = None;
        for (conn, ob) in subs {
            if inherited != spawned && ob.wants_sizes() {
                if let Some(f) = frame(&ServerMsg::TermSize {
                    terminal: self.id,
                    cols,
                    rows,
                }) {
                    ob.push_size(self.id, f);
                }
            }
            let snap = if ob.is_mobile() {
                tail.get_or_insert_with(|| o.replay.snapshot_tail(next.mobile_replay_cap))
            } else {
                full.get_or_insert_with(|| o.replay.snapshot())
            };
            ob.push_snapshot(self.id, snap, REPLAY_CHUNK, true);
            o.subs.insert(conn, ob);
        }
        drop(o);
        drop(io);
        next.finish_query_replies(reply_stage);
    }

    pub fn is_exited(&self) -> bool {
        self.life.lock().unwrap().exited.is_some()
    }

    pub fn wait_exited(&self, deadline: Instant) -> bool {
        let mut l = self.life.lock().unwrap();
        while l.exited.is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            l = self.life_cv.wait_timeout(l, left).unwrap().0;
        }
        true
    }

    /// Subscribe `conn`: queue the reply (`{exitCode, cols, rows}`), then the replay (a
    /// Mobile's is a shorter tail), atomically with respect to new output and size changes
    /// (both happen under the size and output locks). For an exited Terminal, `term.exit`
    /// follows the replay.
    pub fn attach(&self, conn: ConnId, ob: &Arc<Outbox>, id: Option<u64>) {
        let io = self.io.lock().unwrap();
        let mut o = self.out.lock().unwrap();
        if let Some(id) = id {
            let (cols, rows) = io.arb.current();
            let res = json!({ "exitCode": o.exit_code, "cols": cols, "rows": rows });
            ob.push_about(self.id, Arc::from(encode_res(id, Ok(res))));
        }
        let snap = if ob.is_mobile() {
            o.replay.snapshot_tail(self.mobile_replay_cap)
        } else {
            o.replay.snapshot()
        };
        ob.push_snapshot(self.id, &snap, REPLAY_CHUNK, true);
        match o.exit_code {
            Some(code) => {
                if let Some(f) = frame(&ServerMsg::TermExit {
                    terminal: self.id,
                    code,
                }) {
                    ob.push_about(self.id, f);
                }
                o.watchers.insert(conn, ob.clone());
            }
            None => {
                o.subs.insert(conn, ob.clone());
            }
        }
    }

    /// Unsubscribe `conn` and forget its size. A Mobile's output still queued is dropped.
    /// Returns whether the size changed (an owning Mobile left; see [`SizeArbiter::forget`]).
    pub fn detach(&self, conn: ConnId) -> bool {
        let (changed, reply_stage) = {
            let mut io = self.io.lock().unwrap();
            let mut o = self.out.lock().unwrap();
            if let Some(ob) = o.subs.remove(&conn) {
                if ob.is_mobile() {
                    ob.cancel_output(self.id);
                }
            }
            o.watchers.remove(&conn);
            match io.arb.forget(conn) {
                Some(sz) => match self.apply_size(&mut io, &mut o, sz) {
                    Ok(replies) => {
                        self.notify_size(&o, sz);
                        (true, self.stage_query_replies(&mut o, replies))
                    }
                    Err(_) => (false, (false, 0)),
                },
                None => (false, (false, 0)),
            }
        };
        self.finish_query_replies(reply_stage);
        changed
    }

    /// Tell the attached connections that want it (Mobiles, and Desktops with
    /// `term.size.desktop`) the size now applied.
    fn notify_size(&self, o: &TermOutput, (cols, rows): (u16, u16)) {
        let mut told = o.subs.values().filter(|ob| ob.wants_sizes()).peekable();
        if told.peek().is_none() {
            return;
        }
        if let Some(f) = frame(&ServerMsg::TermSize {
            terminal: self.id,
            cols,
            rows,
        }) {
            for ob in told {
                ob.push_size(self.id, f.clone());
            }
        }
    }

    /// Put the current state in place of the output still queued for `ob`. Under the output
    /// lock, so no newer output gets ahead of it. Not `urgent`: it may wait for room.
    fn send_state(&self, o: &TermOutput, ob: &Outbox, urgent: bool) {
        ob.drop_output(self.id);
        let snap = if ob.is_mobile() {
            o.replay.snapshot_tail(self.mobile_replay_cap)
        } else {
            o.replay.snapshot()
        };
        ob.push_snapshot(self.id, &snap, REPLAY_CHUNK, urgent);
    }

    /// Send the current state to a connection that was too far behind for the output.
    pub fn catch_up(&self, ob: &Arc<Outbox>) {
        let o = self.out.lock().unwrap();
        if o.subs.values().any(|s| Arc::ptr_eq(s, ob)) {
            self.send_state(&o, ob, false);
        }
    }

    /// Commit an arbitrated size only once the grid change succeeds.
    fn apply_size(
        &self,
        io: &mut TermIo,
        out: &mut TermOutput,
        size: (u16, u16),
    ) -> Result<QueryReplies, String> {
        let replies = self.resize_grid(io, out, size)?;
        io.arb.set_applied(size);
        Ok(replies)
    }

    /// Resize the PTY (`io` locked), and the screen model with it.
    fn resize_grid(
        &self,
        io: &TermIo,
        out: &mut TermOutput,
        (cols, rows): (u16, u16),
    ) -> Result<QueryReplies, String> {
        if let Some(master) = &io.master {
            master
                .resize(cols, rows)
                .map_err(|e| format!("resize failed: {e}"))?;
            // Once the PTY changed, live clients and recognition must follow it
            // even if the observer cannot allocate the new grid. In that case
            // TerminalState refuses future snapshots rather than serving stale cells.
            let replies = match out.replay.resize(cols, rows) {
                Ok(replies) => replies,
                Err(e) => {
                    crate::log!("ERROR", "terminal {}: {e}; snapshots unavailable", self.id);
                    QueryReplies::default()
                }
            };
            if let Some(s) = self.screen.lock().unwrap().as_mut() {
                s.model.resize(cols, rows);
                self.screen_rev.fetch_add(1, Ordering::SeqCst);
            }
            return Ok(replies);
        }
        if let Some(s) = self.screen.lock().unwrap().as_mut() {
            s.model.resize(cols, rows);
            self.screen_rev.fetch_add(1, Ordering::SeqCst);
        }
        Ok(QueryReplies::default())
    }

    /// `conn` (a Mobile when `mobile`) resized its view; see [`SizeArbiter::on_resize`].
    /// Returns whether the PTY size changed.
    pub fn resize(&self, conn: ConnId, cols: u16, rows: u16, mobile: bool) -> Result<bool, String> {
        let (changed, reply_stage) = {
            let mut io = self.io.lock().unwrap();
            match io.arb.on_resize(conn, cols, rows, mobile) {
                Some(sz) => {
                    let mut out = self.out.lock().unwrap();
                    let replies = self.apply_size(&mut io, &mut out, sz)?;
                    self.notify_size(&out, sz);
                    (true, self.stage_query_replies(&mut out, replies))
                }
                None => (false, (false, 0)),
            }
        };
        self.finish_query_replies(reply_stage);
        Ok(changed)
    }

    /// `conn` (a Mobile when `mobile`) typed: it takes over the size. Input that
    /// `may_answer` the listed prompt makes it stale, atomically with queueing it, so an
    /// answer racing it either goes first or is refused. Returns whether the PTY size changed.
    #[allow(clippy::too_many_arguments)]
    pub fn write_input(
        &self,
        d: &Daemon,
        conn: ConnId,
        data: String,
        mobile: bool,
        may_answer: bool,
        handled_completion_id: Option<Uuid>,
        typed: Option<Stroke>,
    ) -> Result<bool, String> {
        self.reply_life()?;
        if typed.is_some_and(|it| !self.typed.lock().unwrap().is_new(it, conn)) {
            return Ok(false);
        }
        d.test_point(self.id, TestPoint::InputIsNew);
        let bytes = data.as_bytes().to_vec();
        let (changed, reply_stage) = {
            let mut io = self.io.lock().unwrap();
            let mut out = self.out.lock().unwrap();
            let size = io.arb.on_input(conn, mobile);
            match size.map(|size| (size, self.apply_size(&mut io, &mut out, size))) {
                Some((size, Ok(replies))) => {
                    self.notify_size(&out, size);
                    (true, self.stage_query_replies(&mut out, replies))
                }
                _ => (false, (false, 0)),
            }
        };
        self.finish_query_replies(reply_stage);
        self.before_input(d, &bytes, may_answer);
        // Only a question is read for it, and one key takes an answer.
        let asks = bytes.len() == 1 && self.asks.load(Ordering::SeqCst);
        let screen = asks.then(|| self.screen.lock().unwrap());
        let shows = screen.and_then(|g| g.as_ref().and_then(|s| s.read().0));
        self.may_stop(&bytes, shows.as_ref());
        let spent = {
            let mut p = self.prompt.lock().unwrap();
            let g = self.input.lock().unwrap();
            let tx = g.as_ref().ok_or("terminal has exited")?;
            d.test_point(self.id, TestPoint::InputLocked);
            // The same piece can come over the old connection and the new one at once.
            let mut writers = self.typed.lock().unwrap();
            if typed.is_some_and(|it| !writers.is_new(it, conn)) {
                return Ok(changed);
            }
            let item = match typed {
                Some(_) => Input::Typed(data.into_bytes(), Instant::now()),
                None => Input::Bytes(data.into_bytes()),
            };
            match tx.try_send(item) {
                Ok(()) => typed.into_iter().for_each(|it| writers.wrote(it, conn)),
                Err(TrySendError::Full(_)) => {
                    // Typed input has no answer on the wire, so the list says that it was lost.
                    let first = !self.input_refused.swap(true, Ordering::SeqCst);
                    drop(writers);
                    drop(g);
                    drop(p);
                    if first {
                        self.publish(d);
                    }
                    return Err("input backlog full".into());
                }
                Err(TrySendError::Disconnected(_)) => return Err("terminal has exited".into()),
            }
            let seq = self.queued.fetch_add(1, Ordering::SeqCst) + 1;
            may_answer && p.spend(seq, self.screen_rev.load(Ordering::SeqCst), Instant::now())
        };
        if spent {
            self.publish(d);
            d.prompts.recheck(self.id);
        }
        // Queue/prompt/input locks are released before status (which is always last).
        self.note_input(d, &bytes);
        if ottiri_protocol::terminal_input::is_text_frame(&bytes) {
            if let Some(observed) = handled_completion_id {
                if self.handle_completion(observed).unwrap_or(false) {
                    super::agent::changed(d, self);
                }
            }
        }
        Ok(changed)
    }

    /// The same session goes on in `next`, with the numbers of what was typed.
    pub fn hand_typed(&self, next: &Terminal) {
        *next.typed.lock().unwrap() = self.typed.lock().unwrap().clone();
    }

    /// What has arrived of the view `writer`, and what its keys would reach now. Older connections
    /// than `conn` bring nothing of it any more.
    pub fn arrived(&self, writer: Uuid, conn: ConnId) -> Arrived {
        // What is on the screen is read after the number: a question that came between is seen.
        let last = self.typed.lock().unwrap().asks(writer, conn);
        let seen = Seen::of(&self.info());
        Arrived { last, seen }
    }

    /// Persist the size after it settles, at most once per `delay`.
    pub fn schedule_persist(self: &Arc<Self>, d: &Arc<Daemon>) {
        if self.persist_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let (t, d) = (self.clone(), d.clone());
        let r = std::thread::Builder::new()
            .name(format!("persist-{}", short(&self.id)))
            .spawn(move || {
                std::thread::sleep(d.cfg.resize_persist_delay);
                t.persist_pending.store(false, Ordering::SeqCst);
                let reg = d.reg.lock().unwrap();
                if reg.terminals.contains_key(&t.id) {
                    d.persist(&reg);
                }
            });
        if r.is_err() {
            self.persist_pending.store(false, Ordering::SeqCst);
        }
    }

    /// Whether a save is scheduled ([`Terminal::schedule_persist`]) and not done yet.
    pub fn persist_waits(&self) -> bool {
        self.persist_pending.load(Ordering::SeqCst)
    }

    /// End the Terminal: [`Terminal::signal_groups`], marked as closing so that its exit
    /// removes it from the list.
    pub fn kill(self: &Arc<Self>, grace: Duration) {
        self.hang_up(grace, true);
    }

    /// End the process: SIGHUP the session leader's group and the foreground job's group
    /// (job control puts an agent under `bash -i` in its own group), then SIGKILL each group
    /// that still exists after `grace`. A Terminal that already exited is never signalled.
    pub fn signal_groups(self: &Arc<Self>, grace: Duration) {
        self.hang_up(grace, false);
    }

    /// What ending the Terminal ends: the program with its group, and the foreground job's.
    fn groups(&self) -> Vec<Group> {
        let mut groups: Vec<Group> = self.group.iter().cloned().collect();
        let io = self.io.lock().unwrap();
        let foreground = io.master.as_ref().and_then(pty::Master::foreground);
        drop(io);
        if let Some(g) = foreground {
            if !groups.contains(&g) {
                groups.push(g);
            }
        }
        groups
    }

    /// [`Terminal::kill`], then wait until the process has exited and every group it
    /// signalled is gone, or until `deadline`. Answers whether they are gone.
    pub fn end_and_wait(self: &Arc<Self>, grace: Duration, deadline: Instant) -> bool {
        let groups = self.groups();
        self.kill(grace);
        if !self.wait_exited(deadline) {
            return false;
        }
        loop {
            if !groups.iter().any(super::orphans::group_alive) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn hang_up(self: &Arc<Self>, grace: Duration, closing: bool) {
        let groups = self.groups();
        {
            // No reply write is between its check and its syscall from here on.
            let _fence = fence_exclusive(&self.write_fence);
            let mut l = self.life.lock().unwrap();
            if l.exited.is_some() {
                return;
            }
            l.closing |= closing;
            groups.iter().for_each(super::orphans::hang_up_group);
        }
        if pty::CLOSING_HANGS_UP {
            self.close_console();
        }
        self.kill_after(groups, grace);
    }

    /// Close the pseudo terminal, on a thread of its own: that can take until somebody has read
    /// the rest of its output.
    fn close_console(&self) {
        let Some(master) = self.io.lock().unwrap().master.take() else {
            return;
        };
        let name = format!("pty-close-{}", short(&self.id));
        let closing = std::thread::Builder::new().name(name);
        if let Err(e) = closing.spawn(move || drop(master)) {
            crate::log!("ERROR", "cannot close the console of {}: {e}", self.id);
        }
    }

    /// Kill what is left of `groups` after `grace`. Recorded until the timer ran, so an exit
    /// in between, or the Daemon's own exit, still kills them.
    fn kill_after(&self, groups: Vec<Group>, grace: Duration) {
        let esc = self.escalations.clone();
        let entry = esc.add(groups.clone(), Instant::now() + grace);
        let r = std::thread::Builder::new()
            .name(format!("pty-kill-{}", short(&self.id)))
            .spawn(move || {
                std::thread::sleep(grace);
                super::orphans::kill_remaining(&groups);
                esc.done(entry);
            });
        if let Err(e) = r {
            crate::log!("ERROR", "cannot start kill timer for {}: {e}", self.id);
        }
    }

    /// The spec and metadata a `term.update` would produce, without applying it.
    pub fn updated(
        &self,
        session_id: Option<String>,
        meta: Option<Map<String, Value>>,
    ) -> (LaunchSpec, Map<String, Value>) {
        let r = self.record.lock().unwrap();
        let (mut spec, mut m) = (r.spec.clone(), r.meta.clone());
        if let Some(s) = session_id {
            spec.session_id = Some(s);
        }
        for (k, v) in meta.into_iter().flatten() {
            if v.is_null() {
                m.remove(&k);
            } else {
                m.insert(k, v);
            }
        }
        (spec, m)
    }

    /// A person has to confirm that it may end.
    pub fn persistent(&self) -> bool {
        ottiri_protocol::terminal_meta::persistent(&self.record.lock().unwrap().meta)
    }

    pub fn custom_title_changed(&self, meta: &Map<String, Value>) -> bool {
        let record = self.record.lock().unwrap();
        let key = ottiri_protocol::terminal_meta::CUSTOM_TITLE_KEY;
        record.meta.get(key) != meta.get(key)
    }

    pub fn set_record(&self, spec: LaunchSpec, meta: Map<String, Value>) {
        let mut r = self.record.lock().unwrap();
        if (r.spec.agent.as_deref(), r.spec.session_id.as_deref())
            != (spec.agent.as_deref(), spec.session_id.as_deref())
        {
            r.session_gen += 1;
        }
        r.spec = spec;
        r.meta = meta;
    }

    /// Whether a report of Pi process `incarnation` with sequence number `seq` may be
    /// taken: refused while a Relaunch replaces this run, for an earlier Pi process of this
    /// run, and below the highest number its process reported. Changes nothing.
    pub fn admit_report(&self, incarnation: Option<&str>, seq: Option<u64>) -> Result<(), String> {
        let l = self.link.lock().unwrap();
        if let (Some(i), Some(n)) = (incarnation, seq) {
            if l.past.iter().any(|p| p == i) {
                return Err("stale report: an earlier Pi process".into());
            }
            if matches!(&l.watermark, Some((w, high)) if w == i && n < *high) {
                return Err("stale report: older than one accepted".into());
            }
        }
        Ok(())
    }

    /// The agent reported session `r.sid` (admitted by [`Terminal::admit_report`] under the
    /// same registry lock): it waits for the last-line worker to check it. A report of the
    /// session already waiting, for the same reason and directory, leaves that one as it
    /// is (its check goes on, its retry deadline holds); any other replaces it.
    pub fn request_link(&self, r: Report) {
        let mut l = self.link.lock().unwrap();
        if let (Some(i), Some(n)) = (r.incarnation.clone(), r.seq) {
            match l.watermark.take() {
                Some((w, high)) if w == i => l.watermark = Some((w, high.max(n))),
                old => {
                    if let Some((w, _)) = old {
                        l.past.push_back(w);
                        if l.past.len() > PAST_INCARNATIONS {
                            l.past.pop_front();
                        }
                    }
                    l.watermark = Some((i, n));
                }
            }
        }
        if l.pending
            .as_ref()
            .is_some_and(|p| p.sid == r.sid && p.reason == r.reason && p.cwd == r.cwd)
        {
            return;
        }
        l.gen += 1;
        l.pending = Some(PendingLink {
            gen: l.gen,
            sid: r.sid,
            at: Instant::now(),
            reason: r.reason,
            incarnation: r.incarnation,
            seq: r.seq,
            cwd: r.cwd,
        });
    }

    /// Refuse reports from now on (a Relaunch); [`Terminal::open_links`] undoes it.
    pub fn close_links(&self) {
        self.link.lock().unwrap().closed = true;
    }

    /// Take reports again; returns the newest one refused while they were closed.
    pub fn open_links(&self) -> Option<Report> {
        let mut l = self.link.lock().unwrap();
        l.closed = false;
        l.refused.take()
    }

    /// Whether this Terminal refuses reports (a Relaunch replaces its run).
    pub fn links_closed(&self) -> bool {
        self.link.lock().unwrap().closed
    }

    /// Keep `r`, refused because reports were closed, for when they open again.
    pub fn keep_refused(&self, r: Report) {
        self.link.lock().unwrap().refused = Some(r);
    }

    /// The report refused while reports were closed, if any.
    pub fn take_refused(&self) -> Option<Report> {
        self.link.lock().unwrap().refused.take()
    }

    /// Drop whatever report is still waiting; returns it.
    pub fn take_pending(&self) -> Option<PendingLink> {
        self.link.lock().unwrap().pending.take()
    }

    /// The session report waiting to be checked.
    pub fn pending_link(&self) -> Option<PendingLink> {
        self.link.lock().unwrap().pending.clone()
    }

    /// Drop report `gen`, if it is still the one waiting; `true` when it was.
    pub fn drop_link(&self, gen: u64) -> bool {
        let mut l = self.link.lock().unwrap();
        let current = l.pending.as_ref().is_some_and(|p| p.gen == gen);
        if current {
            l.pending = None;
        }
        current
    }

    /// Report `gen` was checked and its session is linked: it becomes the agent's session.
    /// Call under the registry lock that linked it; `false` (nothing changes) when a newer
    /// report replaced it.
    pub fn commit_link(&self, gen: u64) -> bool {
        let mut l = self.link.lock().unwrap();
        match l.pending.take_if(|p| p.gen == gen) {
            Some(p) => {
                l.agent_session = Some(p.sid);
                true
            }
            None => false,
        }
    }

    /// The session the agent reported and the Daemon linked, if any.
    pub fn agent_session(&self) -> Option<String> {
        self.link.lock().unwrap().agent_session.clone()
    }

    /// Store the last line the worker read; `true` when it changed.
    pub fn set_last_line(&self, line: Option<LastLine>) -> bool {
        let mut l = self.last_line.lock().unwrap();
        if *l == line {
            return false;
        }
        *l = line;
        true
    }

    /// Connections attached to the output.
    pub fn attached(&self) -> usize {
        self.out.lock().unwrap().subs.len()
    }

    /// Connections the size arbiter still remembers.
    pub fn size_tracked(&self) -> usize {
        self.io.lock().unwrap().arb.tracked()
    }

    /// This Terminal's share of the `terminals` list budget.
    pub fn entry_bytes(&self) -> usize {
        let r = self.record.lock().unwrap();
        entry_bytes(&r.spec, &r.meta) + super::rights::rights_bytes(&r.rights)
    }

    /// [`Terminal::entry_bytes`] with `rights` in place of its own.
    pub fn entry_bytes_with_rights(&self, rights: &TerminalRights) -> usize {
        let r = self.record.lock().unwrap();
        entry_bytes(&r.spec, &r.meta) + super::rights::rights_bytes(rights)
    }

    /// Whether `key` is this run's secret (compared in constant time).
    pub fn caller_key_is(&self, key: &str) -> bool {
        let (a, b) = (self.caller_key.as_bytes(), key.as_bytes());
        a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }

    /// The session leader's pid, while its process runs.
    #[cfg(unix)]
    pub fn leader_pid(&self) -> Option<u32> {
        self.pid.filter(|_| !self.is_exited())
    }

    /// The Job that holds all its processes.
    #[cfg(windows)]
    pub fn group(&self) -> Option<&Group> {
        self.group.as_ref()
    }

    /// The id of the session its leader started (Unix: the leader's pid), also after the
    /// leader ended: the session lives on while any of its processes runs, and the kernel
    /// does not hand out its id meanwhile.
    #[cfg(unix)]
    pub fn session_leader(&self) -> Option<u32> {
        self.pid
    }

    /// Which agent session of this run its spec names, as a generation.
    pub fn session_gen(&self) -> u64 {
        self.record.lock().unwrap().session_gen
    }

    /// Its rights (ADR-0012).
    pub fn rights(&self) -> TerminalRights {
        self.record.lock().unwrap().rights.clone()
    }

    /// Replace its rights. Only `super::rights` (under the registry lock), a restore and a
    /// Relaunch's replacement call it.
    pub fn set_rights(&self, rights: TerminalRights) {
        self.record.lock().unwrap().rights = rights;
    }

    pub fn info(&self) -> TerminalInfo {
        let r = self.record.lock().unwrap();
        let exit_code = self.out.lock().unwrap().exit_code;
        let (agent_status, status_at_ms, completion_attention, background) = {
            let c = self.status.lock().unwrap();
            let (status, at) = c.listed();
            (status, at, c.completion_attention.clone(), c.background())
        };
        let permission_prompt = self.prompt.lock().unwrap().listed();
        let quiet = r.hushed != 0 && status_at_ms == Some(r.hushed);
        TerminalInfo {
            notices: Vec::new(),
            waits_for: None,
            quiet,
            rights: (!r.rights.is_empty()).then(|| r.rights.clone()),
            completion_attention,
            terminal: self.id,
            spec: r.spec.clone(),
            meta: r.meta.clone(),
            created_at_ms: r.created_at_ms,
            pid: self.pid,
            exit_code,
            agent_status,
            background,
            status_at_ms,
            last_line: self.last_line.lock().unwrap().clone(),
            permission_prompt,
            input_refused: exit_code.is_none() && self.input_refused.load(Ordering::SeqCst),
            input_held: exit_code.is_none() && self.unsent.lock().unwrap().listed,
            own_screen: exit_code.is_none() && self.unsent.lock().unwrap().screen,
            conversation: ottiri_core::chat::chat_agent(&r.spec).map(|agent| Talks {
                replies: agent.takes() != ottiri_core::chat::Takes::Nothing,
            }),
            // Filled in where the list is made.
            artifacts: Vec::new(),
            older_agent: None,
            place: None,
            projects: None,
        }
    }

    pub fn persisted(&self) -> PersistedTerminal {
        self.persisted_record(None)
    }

    /// Candidate metadata/spec with all live persistence bookkeeping (including pending
    /// Relaunch, replacement leaders and prompt floor) taken by the same serializer.
    pub fn persisted_with_record(
        &self,
        spec: &LaunchSpec,
        meta: &Map<String, Value>,
    ) -> PersistedTerminal {
        self.persisted_record(Some((spec, meta)))
    }

    fn persisted_record(
        &self,
        candidate: Option<(&LaunchSpec, &Map<String, Value>)>,
    ) -> PersistedTerminal {
        let unheard = self.managed().is_some() && self.unheard();
        let r = self.record.lock().unwrap();
        let io = self.io.lock().unwrap();
        let (cols, rows) = io.arb.current();
        // An exited Terminal has no process left to end; its pid may already be reused.
        let pid = self.pid.filter(|_| !self.is_exited());
        let leader = pid.map(|pid| {
            #[cfg_attr(windows, allow(unused_mut))]
            let mut groups = vec![ProcIdentity {
                pid: pid as i32,
                start_time: self.start_time,
            }];
            #[cfg(unix)]
            if let Some(g) = io.master.as_ref().and_then(pty::Master::foreground) {
                if g != pid as i32 {
                    groups.push(super::orphans::identity(g));
                }
            }
            Leader {
                pid,
                start_time: self.start_time,
                groups,
            }
        });
        let (base_spec, meta) = candidate.unwrap_or((&r.spec, &r.meta));
        let spec = r
            .pending
            .as_ref()
            .and_then(|change| relaunch_spec(base_spec, change).ok())
            .unwrap_or_else(|| base_spec.clone());
        let leader = leader
            .or_else(|| r.replacement.clone())
            .or_else(|| self.kept_leader.clone());
        let named = leader.is_some();
        PersistedTerminal {
            terminal: self.id,
            spec,
            meta: meta.clone(),
            cols,
            rows,
            created_at_ms: r.created_at_ms,
            leader,
            prompt_id_floor: self.prompt.lock().unwrap().persist_floor(),
            closing: r.close_intent,
            unheard,
            // A replacement that was started counts, not the end of the run before it.
            ended: self.life.lock().unwrap().settled.filter(|_| !named),
            rights: r.rights.clone(),
        }
    }
}

/// Exit code listed for a Terminal that was not relaunched because leftovers of its previous
/// run could not be ended or confirmed gone.
pub(crate) const UNRESOLVED_EXIT: i32 = -1;

/// How long the Daemon must go on after a program's end for that end to be the program's own.
/// A service manager ends both at once.
const SETTLE: Duration = Duration::from_secs(3);

/// A restored Terminal without a process: listed as exited (`UNRESOLVED_EXIT`), its record
/// and previous leader kept in the state file until `term.close` removes it.
pub(crate) fn unresolved(d: &Arc<Daemon>, p: PersistedTerminal) -> Arc<Terminal> {
    without_process(d, p, UNRESOLVED_EXIT)
}

/// A restored Terminal not started because another record of its session starts:
/// listed as ended (`UNRESOLVED_EXIT`) with no leader, so it holds no session; a Relaunch
/// may start it again. Also one whose program had ended by itself, with its exit code.
pub(crate) fn ended(d: &Arc<Daemon>, mut p: PersistedTerminal) -> Arc<Terminal> {
    p.leader = None;
    let code = p.ended.unwrap_or(UNRESOLVED_EXIT);
    without_process(d, p, code)
}

fn without_process(d: &Arc<Daemon>, p: PersistedTerminal, code: i32) -> Arc<Terminal> {
    let mut status = StatusCell::new(Tracker::new(&p.spec), 0);
    let ended = status.tracker.on_exit();
    status.stamp(ended, now_ms());
    let t = Terminal {
        id: p.terminal,
        record: Mutex::new(Record {
            spec: p.spec,
            meta: p.meta,
            created_at_ms: p.created_at_ms,
            pending: None,
            replacement: None,
            close_intent: false,
            rights: p.rights,
            team: None,
            seen: 0,
            hushed: 0,
            unheard: false,
            fresh: false,
            told: Default::default(),
            session_gen: 0,
        }),
        io: Mutex::new(TermIo {
            master: None,
            arb: SizeArbiter::new(p.cols, p.rows),
        }),
        out: Mutex::new(TermOutput {
            replay: TerminalState::default(),
            query_replies: VecDeque::new(),
            query_reply_bytes: 0,
            query_reply_draining: false,
            subs: HashMap::new(),
            watchers: HashMap::new(),
            exit_code: Some(code),
        }),
        input: Mutex::new(None),
        pid: None,
        group: None,
        caller_key: new_caller_key(),
        start_time: None,
        life: Mutex::new(Life {
            exited: Some(code),
            settled: p.ended,
            reader_done: true,
            ..Life::default()
        }),
        life_cv: Condvar::new(),
        persist_pending: AtomicBool::new(false),
        mobile_replay_cap: d.cfg.mobile_replay_cap,
        kept_leader: p.leader,
        run: d.next_run.fetch_add(1, Ordering::SeqCst),
        screen: Mutex::new(None),
        screen_rev: Arc::new(AtomicU64::new(0)),
        prompt: Mutex::new(PromptCell::new(p.prompt_id_floor.unwrap_or(0))),
        queued: AtomicU64::new(0),
        written: Arc::new(Mutex::new((0, 0))),
        status: Mutex::new(status),
        last_line: Mutex::new(None),
        link: Mutex::new(LinkCell::default()),
        escalations: d.escalations.clone(),
        reply_writes: false,
        reply_stuck: AtomicBool::new(false),
        reply_watch: d.reply_watch(p.terminal),
        reply_probe: Mutex::new(std::sync::Weak::new()),
        reply_key: AtomicU64::new(0),
        reply_rev: AtomicU64::new(0),
        reply_changed_at: AtomicU64::new(0),
        pause_epoch: AtomicU64::new(0),
        fed_at: AtomicU64::new(0),
        wrote_at: Arc::new(AtomicU64::new(0)),
        stopped_at: AtomicU64::new(0),
        asks: AtomicBool::new(false),
        entered_at: Arc::new(AtomicU64::new(0)),
        turn_at: AtomicU64::new(0),
        typed_after: Arc::new(AtomicBool::new(false)),
        write_fence: RwLock::new(()),
        prompt_epoch: AtomicU64::new(0),
        starting: AtomicBool::new(true),
        done_at: AtomicU64::new(0),
        refusing: AtomicBool::new(false),
        interruption: Mutex::new(None),
        unsent: Mutex::default(),
        unfed: AtomicU64::new(0),
        held: AtomicBool::new(false),
        input_refused: AtomicBool::new(false),
        typed: Mutex::default(),
    };
    Arc::new(t)
}

#[cfg(test)]
#[path = "terminal_properties.rs"]
mod properties;

#[cfg(test)]
mod status_tests {
    use super::*;

    fn cell(floor: u64) -> StatusCell {
        StatusCell::new(
            Tracker::new(&LaunchSpec {
                agent: Some("claude".into()),
                ..Default::default()
            }),
            floor,
        )
    }

    fn event(c: &mut StatusCell, s: AgentStatus, now: u64) -> bool {
        let changed = c.tracker.on_event(s).unwrap();
        c.stamp(changed, now)
    }

    /// A message's Enter is recorded only when a byte of it was written, with the
    /// status stamp read under the status lock it is stamped under.
    #[test]
    fn an_enter_is_recorded_only_when_written() {
        let dir = tempfile::tempdir().unwrap();
        let mut d = super::super::role::tests::daemon(dir.path());
        // The settle after a paste is not what this is about.
        Arc::get_mut(&mut d)
            .expect("not shared yet")
            .cfg
            .submit_settle = false;
        let raw = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../core/tests/fixtures/prompts/claude-composer-idle.raw"),
        )
        .unwrap();
        let spec = LaunchSpec {
            agent: Some("claude".into()),
            ..Default::default()
        };
        let t = unresolved(
            &d,
            PersistedTerminal {
                rights: Default::default(),
                terminal: Uuid::new_v4(),
                spec: spec.clone(),
                meta: Map::new(),
                cols: 100,
                rows: 30,
                created_at_ms: 0,
                leader: None,
                prompt_id_floor: None,
                closing: false,
                unheard: false,
                ended: None,
            },
        );
        t.life.lock().unwrap().exited = None;
        t.status.lock().unwrap().tracker = Tracker::new(&spec);
        let mut model = ScreenModel::new(100, 30);
        model.feed(&raw);
        model.feed(b"\x1b[?2004h");
        *t.screen.lock().unwrap() = Some(Screen {
            model,
            agent: HookAgent::Claude,
        });
        d.reg.lock().unwrap().terminals.insert(t.id, t.clone());
        let reply = Uuid::new_v4();
        d.agent_ops.record_send(
            reply,
            super::super::rights_ops::SendRecord {
                target: t.id,
                run: t.run,
                typed: None,
                print: Default::default(),
                handed: None,
                at: Instant::now(),
                mark: None,
                from: None,
                command: None,
            },
        );
        let check = WriteCheck {
            target: t.id,
            target_run: t.run,
            sender: crate::server::rights_fence::Sender::User,
            answer: false,
            reply: Some(reply),
            between: None,
        };
        let at = Attempt::new(
            Basis {
                run: t.run,
                rev: 0,
                written: 0,
                epoch: t.prompt_epoch.load(Ordering::SeqCst),
            },
            Expect::of(Some("x"), 0, Some(ottiri_core::chat::ChatAgent::Claude)),
        );
        let enter = |n: usize| {
            let resolved = check.resolve(&d.agent_ops.fence, &d.reg.lock().unwrap());
            t.write_if_ready(
                &d,
                SubmitStep::Enter,
                &mut || Ok(n),
                &AtomicUsize::new(0),
                &at,
                Some((&check, &resolved)),
            )
        };
        enter(0).unwrap().unwrap();
        assert_eq!(
            d.agent_ops.send_record(reply).unwrap().typed,
            None,
            "nothing written"
        );
        enter(1).unwrap().unwrap();
        let (run, stamp) = d
            .agent_ops
            .send_record(reply)
            .unwrap()
            .typed
            .expect("recorded");
        assert_eq!(run, t.run);
        assert_eq!(stamp, t.status.lock().unwrap().last_stamp());
    }

    /// The reply queue's readiness from the Terminal's life, then its screen, prompt and
    /// status: exited is never (`ended`), relaunching later; a needs-you status, a prompt
    /// current or a prompt on the screen never (`needs-you`); no composer or no bracketed
    /// paste later; the composer with bracketed paste on is now.
    #[test]
    fn readiness_table() {
        let dir = tempfile::tempdir().unwrap();
        let d = super::super::role::tests::daemon(dir.path());
        let raw = |name: &str| {
            std::fs::read(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../core/tests/fixtures/prompts")
                    .join(format!("{name}.raw")),
            )
            .unwrap()
        };
        let spec = LaunchSpec {
            agent: Some("claude".into()),
            ..Default::default()
        };
        let term = |screen: Option<&str>, paste: bool| {
            let t = unresolved(
                &d,
                PersistedTerminal {
                    rights: Default::default(),
                    terminal: Uuid::new_v4(),
                    spec: spec.clone(),
                    meta: Map::new(),
                    cols: 100,
                    rows: 30,
                    created_at_ms: 0,
                    leader: None,
                    prompt_id_floor: None,
                    closing: false,
                    unheard: false,
                    ended: None,
                },
            );
            t.life.lock().unwrap().exited = None;
            t.status.lock().unwrap().tracker = Tracker::new(&spec);
            if let Some(name) = screen {
                let mut model = ScreenModel::new(100, 30);
                model.feed(&raw(name));
                if paste {
                    model.feed(b"\x1b[?2004h");
                }
                *t.screen.lock().unwrap() = Some(Screen {
                    model,
                    agent: HookAgent::Claude,
                });
            }
            t
        };
        let now = Readiness::Now;
        let later = Readiness::Later(None);
        let never = Readiness::Never;

        let t = term(Some("claude-composer-idle"), true);
        assert_eq!(t.readiness(), now, "the composer, bracketed paste on");
        t.life.lock().unwrap().relaunching = true;
        assert_eq!(t.readiness(), later, "relaunching");
        t.life.lock().unwrap().relaunching = false;
        t.life.lock().unwrap().exited = Some(0);
        assert_eq!(t.readiness(), never(ReturnReason::Ended), "exited");
        let t = term(Some("claude-composer-idle"), true);
        t.life.lock().unwrap().closing = true;
        assert_eq!(t.readiness(), never(ReturnReason::Ended), "closing");

        assert_eq!(
            term(Some("claude-composer-idle"), false).readiness(),
            later,
            "bracketed paste off"
        );
        assert_eq!(
            term(Some("claude-composer-working"), true).readiness(),
            now,
            "the composer while the agent works"
        );
        assert_eq!(
            term(Some("claude-model-picker"), true).readiness(),
            later,
            "no composer"
        );
        assert_eq!(term(None, true).readiness(), later, "no screen model");
        assert_eq!(
            term(Some("claude-edit-100x30"), true).readiness(),
            never(ReturnReason::NeedsYou),
            "a prompt on the screen"
        );

        let t = term(Some("claude-composer-idle"), true);
        {
            let mut c = t.status.lock().unwrap();
            let ch = c.tracker.on_event(AgentStatus::NeedsYou).unwrap();
            c.stamp(ch, 1);
        }
        assert_eq!(
            t.readiness(),
            never(ReturnReason::NeedsYou),
            "a needs-you status"
        );

        // A prompt read off the screen stays current after the screen left it, until the
        // prompt worker sees it gone.
        let t = term(Some("claude-edit-100x30"), true);
        {
            let mut c = t.status.lock().unwrap();
            let ch = c.tracker.on_event(AgentStatus::NeedsYou).unwrap();
            c.stamp(ch, 1);
        }
        t.prompt.lock().unwrap().needs_you(1, Instant::now());
        t.read_prompt(&d, false);
        assert!(t.prompt_is_current());
        {
            let mut c = t.status.lock().unwrap();
            let ch = c.tracker.on_event(AgentStatus::Finished).unwrap();
            c.stamp(ch, 2);
            let mut g = t.screen.lock().unwrap();
            let s = g.as_mut().unwrap();
            s.model.feed(b"\x1b[2J\x1b[H");
            s.model.feed(&raw("claude-composer-idle"));
        }
        assert_eq!(
            t.readiness(),
            never(ReturnReason::NeedsYou),
            "a prompt current"
        );
    }

    #[test]
    fn completion_attention_central_transitions_ignore_clock_order() {
        let mut c = cell(0);
        assert!(c.completion_attention.is_none());
        event(&mut c, AgentStatus::Working, 1000);
        event(&mut c, AgentStatus::Finished, 1000);
        let f = c.completion_attention.clone().unwrap();
        assert!(!f.input_handled);
        assert!(!event(&mut c, AgentStatus::Finished, 2000));
        assert_eq!(c.completion_attention, Some(f.clone()));
        assert!(c.handle_completion(f.completion_id));
        assert!(!c.handle_completion(f.completion_id));
        event(&mut c, AgentStatus::Working, 10);
        assert!(c.completion_attention.as_ref().unwrap().input_handled);
        event(&mut c, AgentStatus::NeedsYou, 9);
        assert!(c.completion_attention.as_ref().unwrap().input_handled);
        let changed = c.tracker.on_input(b"\x03");
        assert!(c.stamp(changed, 8));
        let g = c.completion_attention.clone().unwrap();
        assert_ne!(f.completion_id, g.completion_id);
        assert!(!c.handle_completion(f.completion_id));
        assert_eq!(c.completion_attention, Some(g));
        // A fresh process starts empty even with an inherited stamp floor.
        let mut successor = cell(c.last_stamp());
        assert!(successor.completion_attention.is_none());
        event(&mut successor, AgentStatus::Finished, 1);
        assert!(!successor.handle_completion(f.completion_id));
        assert!(
            !successor
                .completion_attention
                .as_ref()
                .unwrap()
                .input_handled
        );
    }

    #[test]
    fn completion_attention_rejected_raw_queue_neither_notes_lifecycle_nor_handles() {
        let dir = tempfile::tempdir().unwrap();
        let d = crate::server::role::tests::daemon(dir.path());
        let t = unresolved(
            &d,
            PersistedTerminal {
                rights: Default::default(),
                terminal: Uuid::new_v4(),
                spec: LaunchSpec {
                    agent: Some("claude".into()),
                    ..Default::default()
                },
                meta: Map::new(),
                cols: 80,
                rows: 24,
                created_at_ms: 0,
                leader: None,
                prompt_id_floor: None,
                closing: false,
                unheard: false,
                ended: None,
            },
        );
        t.reset_status_for_test();
        t.life.lock().unwrap().exited = None;
        t.out.lock().unwrap().exit_code = None;
        {
            let mut c = t.status.lock().unwrap();
            event(&mut c, AgentStatus::Finished, 1);
        }
        let f = t.info().completion_attention.unwrap();
        let (tx, rx) = sync_channel(1);
        tx.try_send(Input::Bytes(vec![])).unwrap();
        *t.input.lock().unwrap() = Some(tx);
        let input = |data: &str| {
            t.write_input(
                &d,
                1,
                data.into(),
                false,
                false,
                Some(f.completion_id),
                None,
            )
        };
        assert_eq!(input("ö"), Err("input backlog full".into()));
        assert!(!t.info().completion_attention.unwrap().input_handled);
        // The list says that input is lost, until the program has read what waits.
        assert!(t.info().input_refused);
        t.queued.store(2, Ordering::SeqCst);
        t.took_input(&d, 1);
        assert!(t.info().input_refused);
        t.took_input(&d, 2);
        assert!(!t.info().input_refused);
        // Regression for note_input after a failed queue: an interrupt cannot manufacture
        // Finished when its bytes were not admitted.
        t.on_agent_event(&d, t.run, AgentStatus::Working).unwrap();
        assert_eq!(input("\x03"), Err("input backlog full".into()));
        assert_eq!(t.agent_status(), Some(AgentStatus::Working));
        drop(rx);
        assert_eq!(input("ö"), Err("terminal has exited".into()));
        assert!(!t.info().completion_attention.unwrap().input_handled);
    }

    #[test]
    fn custom_title_candidate_preserves_pending_relaunch_prompt_and_leaders() {
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let d = crate::server::role::tests::daemon(dir.path());
        let kept = Leader {
            pid: 123,
            start_time: Some(456),
            groups: vec![ProcIdentity {
                pid: 123,
                start_time: Some(456),
            }],
        };
        let p = PersistedTerminal {
            rights: Default::default(),
            terminal: Uuid::new_v4(),
            spec: LaunchSpec {
                agent: Some("claude".into()),
                shell_mode: Some("claude".into()),
                session_id: Some("old".into()),
                ..Default::default()
            },
            meta: json!({"title":"automatic", "other":42})
                .as_object()
                .unwrap()
                .clone(),
            cols: 103,
            rows: 37,
            created_at_ms: 789,
            leader: Some(kept.clone()),
            prompt_id_floor: Some(999),
            closing: false,
            unheard: false,
            ended: None,
        };
        let t = unresolved(&d, p.clone());
        t.restore_prompt_floor(999);
        t.record.lock().unwrap().pending = Some(RelaunchChange::skip(true));
        let mut spec = p.spec.clone();
        spec.session_id = Some("new".into());
        let meta = json!({"title":"latest", "customTitle":"name", "other":42})
            .as_object()
            .unwrap()
            .clone();
        let mut expected = p.clone();
        expected.spec = spec.clone();
        expected.spec.skip_permissions = Some(true);
        expected.meta = meta.clone();
        assert_eq!(t.persisted_with_record(&spec, &meta), expected);
        let replacement = Leader {
            pid: 321,
            start_time: Some(654),
            groups: vec![],
        };
        t.set_replacement(Some(replacement.clone()));
        expected.leader = Some(replacement);
        assert_eq!(t.persisted_with_record(&spec, &meta), expected);
        assert_eq!(
            t.info().meta,
            p.meta,
            "candidate must not mutate the live record"
        );
        assert_eq!(t.spec(), p.spec);
    }

    #[test]
    fn life_hold_states() {
        let running = Life::default();
        assert_eq!(running.hold(false), SessionHold::Live);
        // In the middle of a Relaunch the old process's exit is held: still the session.
        let relaunching = Life {
            relaunching: true,
            exited: Some(0),
            held_exit: Some(0),
            ..Life::default()
        };
        assert_eq!(relaunching.hold(false), SessionHold::Live);
        let closing = Life {
            closing: true,
            ..Life::default()
        };
        assert_eq!(closing.hold(false), SessionHold::Closing);
        let closed = Life {
            closing: true,
            exited: Some(0),
            ..Life::default()
        };
        assert_eq!(closed.hold(false), SessionHold::Closing);
        let exited = Life {
            exited: Some(0),
            ..Life::default()
        };
        assert_eq!(exited.hold(false), SessionHold::Ended);
        assert_eq!(exited.hold(true), SessionHold::Unresolved);
    }

    #[test]
    fn optional_fields_fit_their_reserve() {
        use ottiri_protocol::msg::{
            PermissionPrompt, PromptOption, Speaker, LAST_LINE_MAX_CHARS, PROMPT_OPTIONS_MAX,
            PROMPT_OPTION_MAX_CHARS, PROMPT_TEXT_MAX_CHARS,
        };
        use ottiri_protocol::notice::*;
        let bare = TerminalInfo {
            notices: Vec::new(),
            waits_for: None,
            rights: None,
            completion_attention: None,
            terminal: Uuid::new_v4(),
            spec: LaunchSpec::default(),
            meta: Map::new(),
            created_at_ms: u64::MAX,
            pid: Some(u32::MAX),
            exit_code: Some(i32::MIN),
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
        };
        let size = |i: &TerminalInfo| serde_json::to_vec(i).unwrap().len();
        // The widest character in JSON: four UTF-8 bytes, or two for an escaped `"`.
        for widest in ["\u{1D11E}", "\"", "\\"] {
            let text =
                ottiri_core::last_line::normalize(&widest.repeat(LAST_LINE_MAX_CHARS * 2)).unwrap();
            let most = |chars: usize, bytes: usize| {
                let mut text = String::new();
                for c in widest.chars().cycle().take(chars) {
                    if text.len() + c.len_utf8() <= bytes {
                        text.push(c);
                    }
                }
                text
            };
            let words = Some(most(NOTICE_TEXT_MAX_CHARS, NOTICE_TEXT_MAX_BYTES));
            let session = NoticeSession {
                terminal: Some(ottiri_protocol::agent_control::TerminalRef {
                    host: Some("k".repeat(43)),
                    terminal: Uuid::new_v4(),
                }),
                name: Some(most(NOTICE_NAME_MAX_BYTES, NOTICE_NAME_MAX_BYTES)),
            };
            let notice = |kind| Notice {
                id: Uuid::new_v4(),
                kind,
                at: u64::MAX,
                seen: true,
                text: words.clone(),
                text_at: Some(u64::MAX),
                belongs_to: Some(session.clone()),
                why: Some(NoticeWhy::Unchecked),
                who: Some(session.clone()),
                more: u32::MAX,
                worked: u32::MAX,
                took_ms: Some(u64::MAX),
            };
            let kinds = [
                NoticeKind::Question,
                NoticeKind::Access,
                NoticeKind::Needed,
                NoticeKind::Finished,
                NoticeKind::Stopped,
                NoticeKind::NoNews,
                NoticeKind::StillGoing,
            ];
            let full = TerminalInfo {
                notices: (kinds.into_iter())
                    .chain([NoticeKind::Needed; super::super::letters::NEEDED_MAX - 1])
                    .map(notice)
                    .collect(),
                waits_for: Some(WaitsFor {
                    who: session.clone(),
                    more: u32::MAX,
                    text: words.clone(),
                }),
                agent_status: Some(AgentStatus::NeedsYou),
                background: Some(Background {
                    works: false,
                    label: widest.repeat(ottiri_protocol::msg::BACKGROUND_LABEL_MAX_CHARS),
                    more: u32::MAX,
                }),
                status_at_ms: Some(u64::MAX),
                completion_attention: Some(CompletionAttention {
                    completion_id: Uuid::new_v4(),
                    input_handled: false,
                }),
                last_line: Some(LastLine {
                    from: Speaker::Agent,
                    text,
                    sender: None,
                }),
                permission_prompt: Some(PermissionPrompt {
                    id: u64::MAX,
                    text: widest.repeat(PROMPT_TEXT_MAX_CHARS),
                    options: vec![
                        PromptOption {
                            label: widest.repeat(PROMPT_OPTION_MAX_CHARS),
                        };
                        PROMPT_OPTIONS_MAX
                    ],
                }),
                ..bare.clone()
            };
            let extra = size(&full) - size(&bare);
            assert!(extra <= OPTIONAL_FIELDS_BYTES, "{widest:?}: {extra}");
        }
        // The fixed fields of the bare entry fit the per-entry overhead.
        let fixed = size(&bare)
            - serde_json::to_vec(&bare.spec).unwrap().len()
            - serde_json::to_vec(&bare.meta).unwrap().len();
        assert!(fixed <= ENTRY_OVERHEAD, "{fixed}");
    }

    #[test]
    fn status_stamps_strictly_increase() {
        let mut c = cell(0);
        assert_eq!(c.listed(), (None, None));
        assert!(event(&mut c, AgentStatus::Working, 1000));
        assert_eq!(c.listed(), (Some(AgentStatus::Working), Some(1000)));
        // The same status again: no change, no new stamp.
        assert!(!event(&mut c, AgentStatus::Working, 2000));
        assert_eq!(c.listed().1, Some(1000));
        // The clock did not move: just after the previous stamp.
        assert!(event(&mut c, AgentStatus::Finished, 1000));
        assert_eq!(c.listed(), (Some(AgentStatus::Finished), Some(1001)));
        // The clock went back.
        assert!(event(&mut c, AgentStatus::Working, 10));
        assert_eq!(c.listed().1, Some(1002));
        // And forward again.
        assert!(event(&mut c, AgentStatus::NeedsYou, 5000));
        assert_eq!(c.listed().1, Some(5000));
        assert_eq!(c.last_stamp(), 5000);
    }

    #[test]
    fn hand_over_moves_an_early_replacement_stamp_after_the_previous_run() {
        let dir = tempfile::tempdir().unwrap();
        let d = super::super::role::tests::daemon(dir.path());
        let persisted = || PersistedTerminal {
            rights: Default::default(),
            terminal: Uuid::new_v4(),
            spec: LaunchSpec {
                agent: Some("codex".into()),
                ..Default::default()
            },
            meta: Map::new(),
            cols: 80,
            rows: 24,
            created_at_ms: 0,
            leader: None,
            prompt_id_floor: None,
            closing: false,
            unheard: false,
            ended: None,
        };
        let prev = unresolved(&d, persisted());
        let next = unresolved(&d, persisted());
        // The previous run stamped at 5000; the replacement's reader stamped an OSC 9 at
        // 100 (a clock set back), before the hand-over.
        prev.status.lock().unwrap().at_ms = Some(5000);
        {
            let mut c = next.status.lock().unwrap();
            c.at_ms = None;
            c.tracker = Tracker::new(&next.spec());
            let changed = c.tracker.on_output(b"\x1b]9;Approval requested\x07");
            assert!(c.stamp(changed, 100));
            assert_eq!(c.listed().1, Some(100));
        }
        prev.hand_over(&d, &next);
        assert_eq!(
            next.info().status_at_ms,
            Some(5001),
            "listed after the previous run's stamp"
        );
        // Later stamps continue from there, the clock still behind.
        let mut c = next.status.lock().unwrap();
        let changed = c.tracker.on_event(AgentStatus::Working).unwrap();
        assert!(c.stamp(changed, 200));
        assert_eq!(c.listed().1, Some(5002));
        drop(c);
        // A replacement stamped after the floor keeps its stamp.
        let mut c = cell(0);
        assert!(event(&mut c, AgentStatus::Working, 9000));
        c.raise_floor(5000);
        assert_eq!(c.listed().1, Some(9000));
    }

    /// A Relaunch's replacement starts at the size read before it started; a size taken on
    /// the old Terminal after that (late input) is applied to it at the hand-over, and the
    /// attached Mobiles are told. The replacement is a real process: its PTY's size is read
    /// back.
    // Every program that stays prints something at its start on Windows.
    #[cfg(unix)]
    #[test]
    fn hand_over_applies_a_size_taken_while_the_replacement_started() {
        use super::super::outbox::{Out, PaceCfg};
        let dir = tempfile::tempdir().unwrap();
        let d = super::super::role::tests::daemon(dir.path());
        let id = Uuid::new_v4();
        let persisted = || PersistedTerminal {
            rights: Default::default(),
            terminal: id,
            spec: LaunchSpec {
                agent: Some("claude".into()),
                ..Default::default()
            },
            meta: Map::new(),
            cols: 80,
            rows: 24,
            created_at_ms: 0,
            leader: None,
            prompt_id_floor: None,
            closing: false,
            unheard: false,
            ended: None,
        };
        let prev = unresolved(&d, persisted());
        let spec = LaunchSpec {
            cwd: dir.path().to_string_lossy().into_owned(),
            shell_mode: Some("raw".into()),
            shell_command: Some("/bin/cat".into()),
            ..Default::default()
        };
        // Started at the size read before the late input.
        let next = spawn(&d, id, spec, Map::new(), 80, 24, 0).unwrap();
        let pty_size = |t: &Terminal| {
            let io = t.io.lock().unwrap();
            io.master.as_ref().unwrap().size()
        };
        assert_eq!(pty_size(&next), (80, 24));
        let desk = Outbox::with_pace(1 << 20, 1 << 21, None, None, false);
        let pace = PaceCfg {
            idle: Duration::from_secs(1),
            burst: Duration::from_millis(100),
            window: Duration::from_secs(3),
        };
        let mob = Outbox::with_pace(1 << 20, 1 << 21, None, Some(pace), true);
        {
            let mut o = prev.out.lock().unwrap();
            o.subs.insert(1, desk.clone());
            o.subs.insert(2, mob.clone());
        }
        // The Mobile typed after the replacement started at 80×24.
        {
            let mut io = prev.io.lock().unwrap();
            io.arb.on_resize(2, 40, 20, true);
            let size = io.arb.on_input(2, true).unwrap();
            prev.apply_size(&mut io, &mut prev.out.lock().unwrap(), size)
                .unwrap();
        }
        prev.hand_over(&d, &next);
        assert_eq!(next.io.lock().unwrap().arb.current(), (40, 20));
        assert_eq!(
            pty_size(&next),
            (40, 20),
            "the replacement's PTY was not resized"
        );
        assert_eq!(next.attached(), 2);
        let kinds = |ob: &Outbox| -> Vec<String> {
            ob.take_all()
                .into_iter()
                .map(|o| match o {
                    Out::Output { urgent, .. } => format!("output urgent={urgent}"),
                    Out::Size { frame, .. } => String::from_utf8_lossy(&frame[5..]).into(),
                    _ => "other".into(),
                })
                .collect()
        };
        assert_eq!(kinds(&desk), vec!["output urgent=true"]);
        assert_eq!(
            kinds(&mob),
            vec![
                format!(r#"{{"t":"term.size","terminal":"{id}","cols":40,"rows":20}}"#),
                "output urgent=true".to_string()
            ]
        );
        // Unchanged size: no notice.
        let third = unresolved(&d, persisted());
        third.io.lock().unwrap().arb = SizeArbiter::new(40, 20);
        next.hand_over(&d, &third);
        assert_eq!(kinds(&mob), vec!["output urgent=true"]);
        next.kill(Duration::from_millis(100));
        assert!(next.wait_exited(Instant::now() + Duration::from_secs(5)));
    }

    /// An overflow recovered with a fresh replay keeps the size notice still queued.
    #[test]
    fn mobile_overflow_recovery_keeps_the_size_notice() {
        use super::super::outbox::{Out, PaceCfg};
        let dir = tempfile::tempdir().unwrap();
        let d = super::super::role::tests::daemon(dir.path());
        let t = unresolved(
            &d,
            PersistedTerminal {
                rights: Default::default(),
                terminal: Uuid::new_v4(),
                spec: LaunchSpec::default(),
                meta: Map::new(),
                cols: 80,
                rows: 24,
                created_at_ms: 0,
                leader: None,
                prompt_id_floor: None,
                closing: false,
                unheard: false,
                ended: None,
            },
        );
        let desk = Outbox::with_pace(1 << 20, 1 << 21, None, None, false);
        let pace = PaceCfg {
            idle: Duration::from_secs(1),
            burst: Duration::from_millis(100),
            window: Duration::from_secs(3),
        };
        let mob = Outbox::with_pace(1 << 20, 1 << 21, None, Some(pace), true);
        {
            let mut o = t.out.lock().unwrap();
            o.subs.insert(1, desk.clone());
            o.subs.insert(2, mob.clone());
            mob.try_live(t.id, Arc::from(&b"stale"[..]));
            t.notify_size(&o, (40, 20));
            mob.try_live(t.id, Arc::from(&b"more"[..]));
        }
        t.catch_up(&mob);
        let got: Vec<String> = mob
            .take_all()
            .into_iter()
            .map(|o| match o {
                Out::Output { data, .. } => format!("out {}", String::from_utf8_lossy(&data)),
                Out::Size { frame, .. } => String::from_utf8_lossy(&frame[5..]).into(),
                _ => "other".into(),
            })
            .collect();
        assert_eq!(
            got,
            vec![
                format!(
                    r#"{{"t":"term.size","terminal":"{}","cols":40,"rows":20}}"#,
                    t.id
                ),
                "out \u{1b}c".to_string(),
            ]
        );
    }

    #[test]
    fn replacement_run_stamps_after_the_previous_run() {
        // A Relaunch's run starts unstamped, above the replaced run's last stamp.
        let mut c = cell(5000);
        assert_eq!(c.listed(), (None, None));
        assert_eq!(c.last_stamp(), 5000);
        assert!(event(&mut c, AgentStatus::Working, 4000));
        assert_eq!(c.listed().1, Some(5001));
        let mut c = cell(5000);
        assert!(event(&mut c, AgentStatus::Working, 9000));
        assert_eq!(c.listed().1, Some(9000));
        // Non-agent Terminals have no status and so no stamp.
        let mut shell = StatusCell::new(
            Tracker::new(&LaunchSpec {
                shell_mode: Some("raw".into()),
                ..Default::default()
            }),
            0,
        );
        let ended = shell.tracker.on_exit();
        assert!(!shell.stamp(ended, 1));
        assert_eq!(shell.listed(), (None, None));
    }

    /// A PTY that records each write, takes at most `take` bytes per write, answers
    /// `WouldBlock` `full` times first, and fails on demand.
    #[derive(Default)]
    struct Recorder {
        ops: Arc<Mutex<Vec<String>>>,
        input: Vec<u8>,
        take: Option<usize>,
        full: usize,
        fail_on: Option<&'static [u8]>,
        /// Cannot write without blocking (no descriptor).
        blocking_only: bool,
    }

    impl Write for Recorder {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            let s = String::from_utf8_lossy(b).into_owned();
            self.ops.lock().unwrap().push(format!("write {s:?}"));
            self.input.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.ops.lock().unwrap().push("flush".into());
            Ok(())
        }
    }

    impl PtyIn for Recorder {
        fn write_now(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if self.fail_on == Some(b) {
                return Err(std::io::Error::other("closed"));
            }
            if self.blocking_only {
                return Err(std::io::ErrorKind::Unsupported.into());
            }
            if self.full > 0 {
                self.full -= 1;
                self.ops.lock().unwrap().push("full".into());
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            let b = &b[..b.len().min(self.take.unwrap_or(usize::MAX))];
            let s = String::from_utf8_lossy(b).into_owned();
            self.ops.lock().unwrap().push(format!("write {s:?}"));
            self.input.extend_from_slice(b);
            Ok(b.len())
        }
    }

    type Outcome = Arc<Mutex<Vec<SubmitOutcome>>>;

    /// A submit of `text` whose gate answers from `gates` (one per call, then `Ok`) and
    /// records its steps and the outcomes in `ops` and `out`. The write runs inside the gate.
    fn submit_of(
        text: &str,
        ops: &Arc<Mutex<Vec<String>>>,
        out: &Outcome,
        mut gates: Vec<Result<(), String>>,
    ) -> Input {
        let (o, r) = (ops.clone(), out.clone());
        gates.reverse();
        let gate: SubmitGate = Box::new(move |step, write| {
            o.lock().unwrap().push(format!("gate {step:?}"));
            gates.pop().unwrap_or(Ok(()))?;
            Ok(write())
        });
        let done = Box::new(move |res| r.lock().unwrap().push(res));
        Input::Submit(Box::new(Submit::new(
            Typing::text(text),
            Duration::from_millis(50),
            gate,
            done,
        )))
    }

    fn submit(
        ops: &Arc<Mutex<Vec<String>>>,
        out: &Outcome,
        gates: Vec<Result<(), String>>,
    ) -> Input {
        submit_of("fix it\nplease", ops, out, gates)
    }

    fn sleeper(ops: &Arc<Mutex<Vec<String>>>) -> impl Fn(Duration) {
        let o = ops.clone();
        move |d| o.lock().unwrap().push(format!("sleep {}ms", d.as_millis()))
    }

    #[test]
    fn submit_item_writes_paste_pause_enter() {
        let mut w = Recorder::default();
        let ops = w.ops.clone();
        let out = Outcome::default();
        let item = submit(&ops, &out, vec![]);
        write_item(&mut w, item, &sleeper(&ops)).unwrap();
        assert_eq!(
            *ops.lock().unwrap(),
            [
                "gate Paste",
                "write \"\\u{1b}[200~fix it\\nplease\\u{1b}[201~\"",
                "sleep 50ms",
                "gate Enter",
                "write \"\\r\"",
            ]
        );
        assert_eq!(*out.lock().unwrap(), [SubmitOutcome::Typed]);
        // Plain bytes are written as they are.
        ops.lock().unwrap().clear();
        write_item(&mut w, Input::Bytes(b"ab".to_vec()), &sleeper(&ops)).unwrap();
        assert_eq!(*ops.lock().unwrap(), ["write \"ab\"", "flush"]);
    }

    /// Keys that come all at once are a paste for an agent: the Enter behind them waits, also when
    /// more was typed at a normal speed in between. Nobody else's Enter does.
    #[test]
    fn an_enter_after_many_keys_at_once_waits() {
        let start = Instant::now();
        let waits = |keys: &[(u64, &str)]| {
            let mut flood = Flood::default();
            let waited = keys.iter().map(|(ms, key)| {
                let at = start + Duration::from_millis(*ms);
                u64::from(!flood.wait(key.as_bytes(), at).is_zero())
            });
            waited.collect::<Vec<_>>()
        };
        let yes = [(0, "y"), (1, "e"), (2, "s")];
        let then = |more: &[(u64, &str)]| waits(&[&yes[..], &[(3, "!")], more].concat());
        assert_eq!(
            waits(&[&yes[..], &[(3, "\r"), (4, "c")]].concat()),
            [0, 0, 0, 1, 0]
        );
        assert_eq!(then(&[(90, "c"), (180, "\r")]), [0, 0, 0, 0, 0, 1]);
        assert_eq!(then(&[(600, "c"), (650, "\r")]), [0; 6]);
        assert_eq!(
            then(&[(4, "\r"), (5, "\r"), (6, "\r")]),
            [0, 0, 0, 0, 1, 0, 0]
        );
        // Two that come together by chance are no flood.
        assert_eq!(waits(&[(0, "a"), (1, "b"), (60, "c"), (90, "\r")]), [0; 4]);
        assert_eq!(
            waits(&[(0, "\r"), (1, "\r"), (2, "\r"), (3, "\r"), (4, "\r")]),
            [0; 5]
        );
    }

    /// A long paste goes in pieces, a PTY that takes part of a piece gets the rest next, and
    /// one that takes nothing is waited for holding nothing: every write is inside its gate.
    #[test]
    fn submit_item_writes_in_gated_pieces() {
        let text = "x".repeat(SUBMIT_CHUNK * 2 + 10);
        let mut w = Recorder {
            take: Some(700),
            full: 2,
            ..Default::default()
        };
        let ops = w.ops.clone();
        let out = Outcome::default();
        write_item(&mut w, submit_of(&text, &ops, &out, vec![]), &sleeper(&ops)).unwrap();
        let mut want = bracketed(&text);
        want.push(b'\r');
        assert_eq!(w.input, want);
        assert_eq!(*out.lock().unwrap(), [SubmitOutcome::Typed]);
        let ops = ops.lock().unwrap();
        for (i, op) in ops.iter().enumerate() {
            if op.starts_with("write") || op == "full" {
                assert!(ops[i - 1].starts_with("gate"), "{i}: {ops:?}");
            }
        }
        assert_eq!(ops.iter().filter(|o| *o == "full").count(), 2);
        assert!(ops.contains(&format!("sleep {}ms", SUBMIT_WAIT.as_millis())));
        let pieces = ops.iter().filter(|o| *o == "gate Paste").count();
        assert!(pieces >= 5, "{pieces}: {ops:?}");
    }

    /// A later write that finds output not yet on the screen ([`UNFED`]) waits for it
    /// and is checked again, holding nothing: a piece of the paste and Enter each go only
    /// once a check passes, the bytes are those of one reply, and a wait that outlasts its
    /// bound stops the reply as any refusal does (the paste completed, no Enter).
    #[test]
    fn unfed_output_holds_a_later_write_until_the_screen_has_it() {
        let text = "x".repeat(SUBMIT_CHUNK + 10);
        let mut w = Recorder::default();
        let ops = w.ops.clone();
        let out = Outcome::default();
        let unfed = || Err(UNFED.to_string());
        // The first piece passes; the second waits twice; Enter waits once.
        let item = submit_of(
            &text,
            &ops,
            &out,
            vec![Ok(()), unfed(), unfed(), Ok(()), unfed()],
        );
        write_item(&mut w, item, &sleeper(&ops)).unwrap();
        let mut want = bracketed(&text);
        want.push(b'\r');
        assert_eq!(w.input, want);
        assert_eq!(*out.lock().unwrap(), [SubmitOutcome::Typed]);
        let ops = ops.lock().unwrap();
        for (i, op) in ops.iter().enumerate() {
            if op.starts_with("write") {
                assert!(ops[i - 1].starts_with("gate"), "{i}: {ops:?}");
            }
        }
        let wait = format!("sleep {}ms", SUBMIT_WAIT.as_millis());
        assert_eq!(ops.iter().filter(|o| **o == wait).count(), 3, "{ops:?}");
        drop(ops);
        // Never fed within the bound: the paste is completed, Enter withheld.
        let mut w = Recorder::default();
        let ops = w.ops.clone();
        let out = Outcome::default();
        // Three waits fit the bound, the fourth refusal stops it; the completion passes.
        let mut gates = vec![Ok(())];
        gates.extend((0..4).map(|_| unfed()));
        let mut item = submit_of(&text, &ops, &out, gates);
        if let Input::Submit(s) = &mut item {
            s.stall = SUBMIT_WAIT * 3;
        }
        write_item(&mut w, item, &sleeper(&ops)).unwrap();
        assert!(
            w.input.ends_with(PASTE_END),
            "{:?}",
            String::from_utf8_lossy(&w.input)
        );
        assert!(!w.input.contains(&b'\r'));
        assert_eq!(*out.lock().unwrap(), [SubmitOutcome::Unconfirmed]);
    }

    #[test]
    fn submit_item_stops_where_the_gate_refuses() {
        let enter = "write \"\\r\"".to_string();
        // Before the paste: nothing is written, and the refusal is the outcome.
        let mut w = Recorder::default();
        let ops = w.ops.clone();
        let out = Outcome::default();
        let item = submit(&ops, &out, vec![Err(SUBMIT_NEEDS_YOU.into())]);
        write_item(&mut w, item, &sleeper(&ops)).unwrap();
        assert_eq!(*ops.lock().unwrap(), ["gate Paste"]);
        assert_eq!(
            *out.lock().unwrap(),
            [SubmitOutcome::NotTyped(SUBMIT_NEEDS_YOU.to_string())]
        );
        // In the middle of the paste: unknown, and no Enter.
        let mut w = Recorder {
            take: Some(5),
            ..Default::default()
        };
        let ops = w.ops.clone();
        let out = Outcome::default();
        let item = submit(&ops, &out, vec![Ok(()), Err(NOT_YET.into())]);
        write_item(&mut w, item, &sleeper(&ops)).unwrap();
        // The paste's frame is completed, nothing more of the text.
        assert_eq!(w.input, b"\x1b[200~\x1b[201~");
        assert!(!ops.lock().unwrap().contains(&enter));
        assert_eq!(*out.lock().unwrap(), [SubmitOutcome::Unconfirmed]);
        // Before Enter: the paste is out, Enter is not; the outcome is unknown.
        let mut w = Recorder::default();
        let ops = w.ops.clone();
        let out = Outcome::default();
        let item = submit(&ops, &out, vec![Ok(()), Err(SUBMIT_NEEDS_YOU.into())]);
        write_item(&mut w, item, &sleeper(&ops)).unwrap();
        let ops = ops.lock().unwrap();
        assert_eq!(ops.last().unwrap(), "gate Enter");
        assert!(!ops.contains(&enter), "{ops:?}");
        assert_eq!(*out.lock().unwrap(), [SubmitOutcome::Unconfirmed]);
    }

    #[test]
    fn a_stopped_paste_is_closed() {
        let p = bracketed("aé🦀b");
        let n = p.len();
        // Inside the start marker, inside the text, inside a character, inside the end.
        assert_eq!(paste_close(&p, 3), b"00~\x1b[201~");
        assert_eq!(paste_close(&p, 6), b"\x1b[201~");
        assert_eq!(paste_close(&p, 7), b"\x1b[201~");
        assert_eq!(
            paste_close(&p, 8),
            [&p[8..9], PASTE_END].concat(),
            "é cut in two"
        );
        assert_eq!(
            paste_close(&p, 10),
            [&p[10..13], PASTE_END].concat(),
            "🦀 cut"
        );
        assert_eq!(paste_close(&p, n - 3), &p[n - 3..]);
        // Refused after the first piece of a long reply: the end marker, under the gate
        // (a Close step), then nothing; the outcome is unknown.
        let text = "y".repeat(SUBMIT_CHUNK * 2);
        let mut w = Recorder::default();
        let ops = w.ops.clone();
        let out = Outcome::default();
        let item = submit_of(
            &text,
            &ops,
            &out,
            vec![Ok(()), Err(SUBMIT_NEEDS_YOU.into())],
        );
        write_item(&mut w, item, &sleeper(&ops)).unwrap();
        let mut want = PASTE_START.to_vec();
        want.extend(std::iter::repeat_n(b'y', SUBMIT_CHUNK - PASTE_START.len()));
        want.extend_from_slice(PASTE_END);
        assert_eq!(w.input, want);
        let ops = ops.lock().unwrap();
        assert_eq!(
            &ops[ops.len() - 2..],
            ["gate Close", "write \"\\u{1b}[201~\""]
        );
        assert_eq!(*out.lock().unwrap(), [SubmitOutcome::Unconfirmed]);
    }

    /// A submit of `typing`, gated as [`submit_of`].
    fn submit_typing(
        typing: Typing,
        ops: &Arc<Mutex<Vec<String>>>,
        out: &Outcome,
        mut gates: Vec<Result<(), String>>,
    ) -> Input {
        let (o, r) = (ops.clone(), out.clone());
        gates.reverse();
        let gate: SubmitGate = Box::new(move |step, write| {
            o.lock().unwrap().push(format!("gate {step:?}"));
            gates.pop().unwrap_or(Ok(()))?;
            Ok(write())
        });
        let done = Box::new(move |res| r.lock().unwrap().push(res));
        Input::Submit(Box::new(Submit::new(
            typing,
            Duration::from_millis(50),
            gate,
            done,
        )))
    }

    #[test]
    fn completion_attention_submit_only_after_positive_user_text_not_wrappers_or_paths() {
        // The actual write loop, including partial/unknown outcomes. Pieces are single
        // bytes so the acceptance edge cannot hide behind a whole-paste write.
        for (paths, text, accepted, want) in [
            (vec![], Some("ö"), 0, false),
            (vec![], Some("ö"), PASTE_START.len(), false),
            (vec![], Some("ö"), PASTE_START.len() + 1, true),
            (vec![], Some("\nö"), PASTE_START.len() + 1, false),
            (vec!["/d/photo.jpg".into()], None, usize::MAX, false),
            (vec![], Some("done"), usize::MAX, true),
        ] {
            let mut w = Recorder {
                take: Some(1),
                ..Default::default()
            };
            let out = Outcome::default();
            let result = out.clone();
            let handled = Arc::new(AtomicUsize::new(0));
            let handled_in = handled.clone();
            let locked = Arc::new(AtomicBool::new(false));
            let gate_locked = locked.clone();
            let mut writes = 0usize;
            let gate: SubmitGate = Box::new(move |step, write| {
                assert!(!gate_locked.swap(true, Ordering::SeqCst));
                let r = if step != SubmitStep::Close && writes >= accepted {
                    Err(NOT_YET.into())
                } else {
                    let r = write();
                    if let Ok(n) = r {
                        writes += n;
                    }
                    Ok(r)
                };
                gate_locked.store(false, Ordering::SeqCst);
                r
            });
            let mut item = Submit::new(
                Typing::reply(&paths, text),
                Duration::ZERO,
                gate,
                Box::new(move |r| result.lock().unwrap().push(r)),
            );
            item.on_text = Some(Box::new(move || {
                assert!(!locked.load(Ordering::SeqCst));
                handled_in.fetch_add(1, Ordering::SeqCst);
            }));
            write_item(&mut w, Input::Submit(Box::new(item)), &|_| {}).unwrap();
            assert_eq!(
                handled.load(Ordering::SeqCst),
                usize::from(want),
                "{paths:?} {text:?} {accepted}"
            );
            let outcome = out.lock().unwrap();
            assert_eq!(outcome.len(), 1);
            if accepted == 0 {
                assert_eq!(outcome[0], SubmitOutcome::NotTyped(NOT_YET.into()));
            } else if accepted != usize::MAX {
                assert_eq!(outcome[0], SubmitOutcome::Unconfirmed);
            } else {
                assert_eq!(outcome[0], SubmitOutcome::Typed);
            }
        }
    }

    #[test]
    fn typed_paths_are_quoted_as_the_agents_read_them() {
        for (p, want) in [
            (
                "/run/user/1000/ottiri/tmp/ottiri-clipboard/1-ab-photo.jpg",
                Some("/run/user/1000/ottiri/tmp/ottiri-clipboard/1-ab-photo.jpg"),
            ),
            ("/home/é/x+y,z@h:1%=~.png", Some("/home/é/x+y,z@h:1%=~.png")),
            ("/home/a b/p.jpg", Some(r#""/home/a b/p.jpg""#)),
            (
                r#"/home/it's "x"/p.jpg"#,
                Some(r#""/home/it's \"x\"/p.jpg""#),
            ),
            (r"/home/a\b/p.jpg", Some(r#""/home/a\\b/p.jpg""#)),
            (
                "/home/$HOME/`x`;|&#*?[]<>(){}!/p.jpg",
                Some("\"/home/$HOME/`x`;|&#*?[]<>(){}!/p.jpg\""),
            ),
            (r"C:\Users\é\p.jpg", Some(r"C:\Users\é\p.jpg")),
            (r"C:\a b\p.jpg", Some(r#""C:\a b\p.jpg""#)),
            (r"\\nas\a&b\p.jpg", Some(r#""\\nas\a&b\p.jpg""#)),
            ("/home/a\x1b[201~/p.jpg", None),
            ("/home/a\nb/p.jpg", None),
            ("/home/a\rb/p.jpg", None),
            ("/home/a\tb/p.jpg", None),
            ("/home/a\u{9b}b/p.jpg", None),
            ("/home/a\x7fb/p.jpg", None),
        ] {
            assert_eq!(typed_path(p).as_deref(), want, "{p:?}");
        }
        // What Claude Code does with a pasted path: outer quotes off, then `\x` → `x`
        // (`\\` → `\`). Every quoted path comes back as it was.
        let claude = |t: &str| {
            let t = t
                .strip_prefix('"')
                .and_then(|t| t.strip_suffix('"'))
                .unwrap_or(t);
            let mut out = String::new();
            let mut it = t.chars();
            while let Some(c) = it.next() {
                out.push(if c == '\\' { it.next().unwrap_or(c) } else { c });
            }
            out
        };
        for p in [
            "/a b/c.jpg",
            r#"/it's "x"/p.jpg"#,
            r"/a\b\\c/p.jpg",
            "/plain/p.png",
        ] {
            assert_eq!(claude(&typed_path(p).unwrap()), p);
        }
    }

    /// A last word starting with `@` or `$`, or a command alone, gets a space after it, inside
    /// the paste (no agent opens its menu then); anywhere else, or already followed by
    /// whitespace, nothing.
    #[test]
    fn a_reply_ending_in_a_completion_gets_a_space() {
        for (text, typed) in [
            ("look at @read", "look at @read "),
            ("@x", "@x "),
            ("mail me @", "mail me @"),
            ("Please ask @nobody", "Please ask @nobody "),
            ("look at @read ", "look at @read "),
            ("ask @rea please", "ask @rea please"),
            ("mail a@b", "mail a@b"),
            ("plain", "plain"),
            ("two\nlook at @read", "two\nlook at @read "),
            ("use $review", "use $review "),
            ("costs 5 $", "costs 5 $"),
            ("/clear", "/clear "),
            ("/unknown", "/unknown "),
            ("/clear ", "/clear "),
            ("/review the names", "/review the names "),
            ("/add-dir /tmp", "/add-dir /tmp "),
            ("/tmp\nis full", "/tmp\nis full"),
            ("!echo hi", "!echo hi"),
            ("see /clear", "see /clear"),
            ("/", "/"),
        ] {
            let mut want = PASTE_START.to_vec();
            want.extend_from_slice(typed.as_bytes());
            want.extend_from_slice(PASTE_END);
            assert_eq!(Typing::text(text).bytes, want, "{text:?}");
        }
        let t = Typing::reply(&["/d/1.jpg".into()], Some("see @a"));
        assert!(t.bytes.ends_with(b"see @a \x1b[201~"));
    }

    #[test]
    fn a_reply_with_files_types_each_path_as_its_own_paste() {
        let typing = Typing::reply(
            &["/d/1-a.jpg".into(), r#""/d d/2.png""#.into()],
            Some("what is this"),
        );
        let mut want = b"\x1b[200~/d/1-a.jpg\x1b[201~ ".to_vec();
        want.extend_from_slice(b"\x1b[200~\"/d d/2.png\"\x1b[201~ ");
        want.extend_from_slice(b"\x1b[200~what is this\x1b[201~");
        assert_eq!(typing.bytes, want);
        assert_eq!(typing.frames.len(), 3);
        for f in &typing.frames {
            assert!(typing.bytes[f.clone()].starts_with(PASTE_START));
            assert!(typing.bytes[f.clone()].ends_with(PASTE_END));
        }
        // No caption: the paths only.
        let only = Typing::reply(&["/d/1-a.jpg".into()], None);
        assert_eq!(only.bytes, b"\x1b[200~/d/1-a.jpg\x1b[201~ ");
        // Written in one item: each paste a gated piece of its own, then Enter after the
        // pause.
        let mut w = Recorder::default();
        let ops = w.ops.clone();
        let out = Outcome::default();
        write_item(
            &mut w,
            submit_typing(typing, &ops, &out, vec![]),
            &sleeper(&ops),
        )
        .unwrap();
        want.push(b'\r');
        assert_eq!(w.input, want);
        assert_eq!(*out.lock().unwrap(), [SubmitOutcome::Typed]);
        let ops = ops.lock().unwrap();
        assert_eq!(
            &ops[..],
            [
                "gate PasteFile",
                "write \"\\u{1b}[200~/d/1-a.jpg\\u{1b}[201~\"",
                "gate Paste",
                "write \" \"",
                "gate PasteFile",
                "write \"\\u{1b}[200~\\\"/d d/2.png\\\"\\u{1b}[201~\"",
                "gate Paste",
                "write \" \"",
                "gate Paste",
                "write \"\\u{1b}[200~what is this\\u{1b}[201~\"",
                "sleep 50ms",
                "gate Enter",
                "write \"\\r\"",
            ]
        );
    }

    /// After each file's paste the reply waits, holding nothing, until the file shows
    /// attached, before its space; and stops with no more typed when it never does or the
    /// agent needs you meanwhile.
    #[test]
    fn a_reply_waits_for_each_file_to_attach() {
        let typing = || Typing::reply(&["/d/1.jpg".into(), "/d/2.jpg".into()], Some("cap"));
        assert_eq!(typing().waits, [20, 41]);
        // Attached after two checks, then at once.
        let mut w = Recorder::default();
        let ops = w.ops.clone();
        let out = Outcome::default();
        let o = ops.clone();
        let mut answers = vec![Ok(true), Ok(true), Ok(false), Ok(false)];
        let attach: SubmitAttach = Box::new(move |n| {
            o.lock().unwrap().push(format!("attach {n}"));
            answers.pop().unwrap()
        });
        let Input::Submit(s) = submit_typing(typing(), &ops, &out, vec![]) else {
            unreachable!()
        };
        let s = s.on_attach(attach);
        write_item(&mut w, Input::Submit(Box::new(s)), &sleeper(&ops)).unwrap();
        assert_eq!(*out.lock().unwrap(), [SubmitOutcome::Typed]);
        let ops = ops.lock().unwrap();
        let first = ops.iter().position(|o| o == "attach 1").unwrap();
        assert_eq!(
            &ops[first - 1..first + 9],
            [
                "write \"\\u{1b}[200~/d/1.jpg\\u{1b}[201~\"",
                "attach 1",
                "sleep 10ms",
                "attach 1",
                "sleep 10ms",
                "attach 1",
                "gate Paste",
                "write \" \"",
                "gate PasteFile",
                "write \"\\u{1b}[200~/d/2.jpg\\u{1b}[201~\"",
            ]
        );
        assert_eq!(ops[first + 9], "attach 2");
        assert_eq!(ops[first + 10], "gate Paste");
        // Never attached within the timeout: no space, no caption, no Enter.
        for answer in [Ok(false), Err(SUBMIT_NEEDS_YOU.to_string())] {
            let mut w = Recorder::default();
            let ops = w.ops.clone();
            let out = Outcome::default();
            let Input::Submit(s) = submit_typing(typing(), &ops, &out, vec![]) else {
                unreachable!()
            };
            let a = answer.clone();
            let mut s = s.on_attach(Box::new(move |_| a.clone()));
            s.attach_timeout = Duration::from_millis(30);
            write_item(&mut w, Input::Submit(Box::new(s)), &sleeper(&ops)).unwrap();
            assert_eq!(w.input, b"\x1b[200~/d/1.jpg\x1b[201~", "{answer:?}");
            assert_eq!(*out.lock().unwrap(), [SubmitOutcome::Unconfirmed]);
            let sleeps = ops
                .lock()
                .unwrap()
                .iter()
                .filter(|o| *o == "sleep 10ms")
                .count();
            assert_eq!(sleeps, if answer.is_ok() { 3 } else { 0 });
        }
    }

    /// Stopped inside the second paste: that paste is closed, nothing else is typed (no
    /// caption, no Enter), and the outcome is unknown. Stopped between two pastes: nothing
    /// to close. Before the first: refused, nothing written.
    #[test]
    fn a_reply_with_files_stops_cleanly() {
        let typing = || Typing::reply(&["/d/1.jpg".into(), "/d/2.jpg".into()], Some("cap"));
        let first = b"\x1b[200~/d/1.jpg\x1b[201~ ".to_vec();
        // Refused at the second paste's second piece (it takes 4 bytes at a time).
        let mut w = Recorder {
            take: Some(4),
            ..Default::default()
        };
        let ops = w.ops.clone();
        let out = Outcome::default();
        // The first paste in 4-byte pieces, its space, one piece of the second.
        let pieces = (first.len() - 1).div_ceil(4) + 2;
        let mut gates = vec![Ok(()); pieces];
        gates.push(Err(SUBMIT_NEEDS_YOU.into()));
        write_item(
            &mut w,
            submit_typing(typing(), &ops, &out, gates),
            &sleeper(&ops),
        )
        .unwrap();
        let mut want = first.clone();
        want.extend_from_slice(b"\x1b[20");
        want.extend_from_slice(b"0~");
        want.extend_from_slice(PASTE_END);
        assert_eq!(
            String::from_utf8_lossy(&w.input),
            String::from_utf8_lossy(&want)
        );
        assert_eq!(*out.lock().unwrap(), [SubmitOutcome::Unconfirmed]);
        assert!(!ops.lock().unwrap().iter().any(|o| o.contains("\\r")));
        // Refused right after the first path and its space: nothing to close.
        let mut w = Recorder::default();
        let ops = w.ops.clone();
        let out = Outcome::default();
        let gates = vec![Ok(()), Ok(()), Err(NOT_YET.into())];
        write_item(
            &mut w,
            submit_typing(typing(), &ops, &out, gates),
            &sleeper(&ops),
        )
        .unwrap();
        assert_eq!(w.input, first);
        assert_eq!(ops.lock().unwrap().last().unwrap(), "gate PasteFile");
        assert_eq!(*out.lock().unwrap(), [SubmitOutcome::Unconfirmed]);
        // Refused before anything: the refusal.
        let mut w = Recorder::default();
        let ops = w.ops.clone();
        let out = Outcome::default();
        let gates = vec![Err(SUBMIT_NEEDS_YOU.into())];
        write_item(
            &mut w,
            submit_typing(typing(), &ops, &out, gates),
            &sleeper(&ops),
        )
        .unwrap();
        assert!(w.input.is_empty());
        assert_eq!(
            *out.lock().unwrap(),
            [SubmitOutcome::NotTyped(SUBMIT_NEEDS_YOU.to_string())]
        );
    }

    /// The end marker cannot be written in time: the Terminal's replies are stuck.
    #[test]
    fn an_unclosable_paste_is_stuck() {
        let mut w = Recorder {
            take: Some(10),
            ..Default::default()
        };
        let ops = w.ops.clone();
        let out = Outcome::default();
        let stuck = Arc::new(Mutex::new(0));
        let st = stuck.clone();
        let Input::Submit(s) = submit(&ops, &out, vec![Ok(())]) else {
            unreachable!()
        };
        let mut s = s.on_stuck(Box::new(move || *st.lock().unwrap() += 1));
        // The first piece goes through; then the PTY takes nothing, the end marker neither.
        let mut inner = std::mem::replace(&mut s.gate, Box::new(|_, _| Ok(Ok(0))));
        let mut gates = 0;
        s.gate = Box::new(move |step, write| {
            gates += 1;
            if gates == 1 {
                inner(step, write)
            } else {
                Ok(Err(std::io::ErrorKind::WouldBlock.into()))
            }
        });
        write_item(&mut w, Input::Submit(Box::new(s)), &sleeper(&ops)).unwrap();
        assert_eq!(*stuck.lock().unwrap(), 1);
        assert_eq!(*out.lock().unwrap(), [SubmitOutcome::Unconfirmed]);
        assert_eq!(w.input.len(), 10);
    }

    /// No descriptor for writes that cannot block: a reply is refused, and nothing is
    /// written in its place.
    #[test]
    fn a_reply_never_blocks() {
        let mut w = Recorder {
            blocking_only: true,
            ..Default::default()
        };
        let ops = w.ops.clone();
        let out = Outcome::default();
        write_item(&mut w, submit(&ops, &out, vec![]), &sleeper(&ops)).unwrap();
        assert!(w.input.is_empty());
        assert_eq!(*ops.lock().unwrap(), ["gate Paste"]);
        assert_eq!(
            *out.lock().unwrap(),
            [SubmitOutcome::NotTyped(SUBMIT_NO_NONBLOCK.to_string())]
        );
        // The PtyWriter without one refuses too, never writing through its blocking writer.
        let rec = Recorder::default();
        let rops = rec.ops.clone();
        let mut pw = PtyWriter {
            w: Box::new(rec),
            now: None,
        };
        let e = pw.write_now(b"x").unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
        assert!(rops.lock().unwrap().is_empty());
    }

    /// A PTY that takes nothing for `SUBMIT_STALL`: nothing written is a refusal, a paste
    /// without its Enter is unknown.
    #[test]
    fn submit_item_gives_up_on_a_stalled_pty() {
        let mut w = Recorder {
            full: usize::MAX,
            ..Default::default()
        };
        let ops = w.ops.clone();
        let out = Outcome::default();
        write_item(&mut w, submit(&ops, &out, vec![]), &sleeper(&ops)).unwrap();
        assert!(w.input.is_empty());
        assert_eq!(
            *out.lock().unwrap(),
            [SubmitOutcome::NotTyped("input backlog full".to_string())]
        );
        let waits = SUBMIT_STALL.as_millis() / SUBMIT_WAIT.as_millis();
        let slept = ops
            .lock()
            .unwrap()
            .iter()
            .filter(|o| o.starts_with("sleep"))
            .count();
        assert_eq!(slept as u128, waits);
    }

    #[test]
    fn submit_item_reports_once_whatever_ends_it() {
        // The PTY fails at Enter: unknown, reported once, and the thread stops.
        let mut w = Recorder {
            fail_on: Some(b"\r"),
            ..Default::default()
        };
        let ops = w.ops.clone();
        let out = Outcome::default();
        assert!(write_item(&mut w, submit(&ops, &out, vec![]), &sleeper(&ops)).is_err());
        assert_eq!(*out.lock().unwrap(), [SubmitOutcome::Unconfirmed]);
        // It fails before any of the paste: nothing was written.
        let mut w = Recorder {
            fail_on: Some(b"\x1b[200~fix it\nplease\x1b[201~"),
            ..Default::default()
        };
        let out = Outcome::default();
        assert!(write_item(&mut w, submit(&ops, &out, vec![]), &sleeper(&ops)).is_err());
        assert_eq!(
            *out.lock().unwrap(),
            [SubmitOutcome::NotTyped("terminal has exited".to_string())]
        );
        // Still queued when the input thread ends: nothing was written.
        let ops = Arc::new(Mutex::new(Vec::new()));
        let out = Outcome::default();
        drop(submit(&ops, &out, vec![]));
        assert_eq!(
            *out.lock().unwrap(),
            [SubmitOutcome::NotTyped("terminal has exited".to_string())]
        );
        assert!(ops.lock().unwrap().is_empty());
    }
}
