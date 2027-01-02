//! `ottirid serve`: the socket server, the Terminal registry and the
//! Daemon lifecycle.
//!
//! Threads only, blocking std I/O. Lock order, never reversed: `Registry` →
//! `Terminal.record` → `Terminal.io` → `Terminal.out` → `Outbox` (a connection's send queue,
//! the last lock wherever it is taken: size notices are queued holding `io` and `out`);
//! `Terminal.life` and `Terminal.input` are taken last and alone, except that
//! `Terminal.screen` (the screen model) → `Terminal.prompt` (the Permission Prompt) →
//! `Terminal.input`, and nothing else is taken under `screen` or `prompt` but the input
//! thread's progress (`Terminal.written`, last); `screen` is taken alone or after `io` (a
//! resize), `prompt` also after the other Terminal locks; `Terminal.status` (the Agent Status),
//! `Terminal.last_line`, `Terminal.link` (the session the agent reported), the last-line and prompt workers' queues and the session-stream
//! queue are taken last, and nothing is locked while one is held (the session-stream worker
//! queues its results under the registry lock, like every publish: `Registry` → `Outbox`); the
//! state file's lock (`Daemon.saves`) is taken after `Registry` or alone, last. No
//! lock is held across a blocking PTY or
//! socket write (a reply's writes hold `screen` → `prompt` → `status` but never block): writers own their sockets, input threads own PTY writers. The push
//! pipeline's state lock comes after `Registry` and the Ring's locks; under it only a push
//! frame is queued on the Relay connection (never blocking).

pub mod adoption;
mod agent;
pub mod agent_updates;
mod artifacts;
mod attribution;
mod calls;
mod came_back;
pub(crate) mod companion;
mod conn;
mod drops;
pub mod host_update;
mod inbox;
mod last_line;
mod letters;
mod letters_away;
mod notices;
mod orphans;
mod peer;
mod peer_dial;
mod peer_forward;
mod peer_ops;
mod peer_rights;
mod peer_serve;
mod projects;
mod pty;
mod session_link;
mod session_settings;
pub(crate) mod standalone_journal;
mod started;
mod team_notes;
pub use orphans::Cleanup;
mod background;
mod outbox;
mod prompt_cell;
mod prompts;
#[cfg(test)]
mod property_kit;
mod push;
mod registry;
mod relaunch;
mod relay_conn;
mod replies;
mod rights;
mod rights_caller;
mod rights_fence;
mod rights_mobile;
pub(crate) mod rights_ops;
mod rights_person;
mod rights_read;
mod rights_wait;
mod ring_admin;
/// What the `reply_ready` test hook says while a reply would wait (internal; never an answer).
#[doc(hidden)]
pub use terminal::NOT_YET as REPLY_NOT_YET;
#[doc(hidden)]
pub(crate) mod ring;
mod role;
mod session_stream;
pub use role::Role;
mod signals;
pub(crate) use signals::watch_pair_signals;
pub use signals::{catch_exit_signals, watch_exit_signals};
mod size;
#[doc(hidden)]
mod terminal;
mod terminal_state;
pub use terminal::OPTIONAL_FIELDS_BYTES;
pub mod transport;

use crate::paths::{check_endpoint, ensure_private_dir, private_file, Paths};
use ottiri_core::terminal::state::Leader;
use ottiri_core::HostCtx;
use registry::{Daemon, Registry};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;

pub(crate) type ConnId = u64;

/// The home whose agents and sessions this Daemon serves. An Ottiri Host in user environment
/// mode keeps its own state in its profile, but runs the user's agents.
fn agents_home(cfg: &Config) -> PathBuf {
    let home = ottiri_profile::shell_overrides()
        .and_then(|overrides| {
            overrides
                .iter()
                .find(|(name, _)| name == ottiri_platform::HOME)
        })
        .and_then(|(_, home)| home.clone());
    if let Some(home) = home {
        return home.into();
    }

    cfg.home.clone()
}

#[derive(Debug, Clone)]
pub struct Config {
    pub home: PathBuf,
    pub paths: Paths,
    /// Exit after this long with no Terminals and no connections. `None` (the default): never;
    /// the Daemon is always on (ADR-0002). Only `--idle-timeout-ms` (tests) sets it.
    pub idle_timeout: Option<Duration>,
    /// SIGHUP → SIGKILL delay when ending a Terminal.
    pub kill_grace: Duration,
    /// How long a refused `term.open` (its Terminal could not be saved) waits for the
    /// Terminal's processes to be gone. `None`: `kill_grace` plus one second.
    pub refused_open_wait: Option<Duration>,
    /// A connection whose socket accepts no bytes for this long is dropped.
    pub write_stall_timeout: Duration,
    /// The first message must arrive within this.
    pub hello_timeout: Duration,
    /// An agent-surface connection with no operation running and nothing received for this
    /// long is closed (ADR-0012).
    pub surface_idle: Duration,
    /// At most this many callers wait in `held` at once (one each); past it `busy`.
    pub held_waits_max: usize,
    /// How long the Daemon waits for its local Desktop per Ring operation.
    pub ring_admin_wait: RingAdminWaits,
    pub replay_capacity: usize,
    /// Queued output bytes per connection before output is dropped with a notice.
    pub conn_output_cap: usize,
    /// Queued bytes of any kind per connection before the connection is dropped.
    pub conn_total_cap: usize,
    /// A Mobile gets a Terminal's output at most once per this interval…
    pub mobile_frame_idle: Duration,
    /// …and at most once per this one for `mobile_burst_window` after it typed.
    pub mobile_frame_burst: Duration,
    pub mobile_burst_window: Duration,
    /// The same three for a Desktop that arrived over the Relay (Local and SSH are unpaced).
    pub relay_frame_idle: Duration,
    pub relay_frame_burst: Duration,
    pub relay_burst_window: Duration,
    /// The most of a Terminal's replay buffer a Mobile is sent when it attaches.
    pub mobile_replay_cap: usize,
    pub max_calls_per_conn: usize,
    /// Size changes are persisted at most this often per Terminal.
    pub resize_persist_delay: Duration,
    /// Largest spec + metadata one Terminal may carry, serialized.
    pub max_terminal_bytes: usize,
    /// Largest serialized `terminals` list; keeps it far below the 64 MiB frame limit.
    pub max_list_bytes: usize,
    /// The most agent sessions whose settings (Startup Parameters, skip-permissions) the
    /// state file keeps, and the most bytes they take; the oldest write is evicted first.
    pub session_settings_max: usize,
    pub session_settings_max_bytes: usize,
    /// The agent hook client agents run (`<exe> event …`): this executable by default.
    /// `None` launches agents without hooks, so they report no Agent Status.
    pub event_exe: Option<PathBuf>,
    /// Stops the server from another thread, also while it is still starting: a trigger
    /// during restore abandons the start (Terminals ended, state file kept).
    pub abort: Option<Arc<StopLatch>>,
    /// The Relay connection's backoff unit (1 s; tests shorten it).
    pub ring_backoff_unit: Duration,
    /// The Relay client's timeouts (tests shorten them).
    pub ring_timeouts: ottiri_protocol::ring::relay::RingTimeouts,
    /// Pushes to one Mobile go out at most once per window (leading and trailing).
    pub push_window: Duration,
    /// How long a push waits for the Relay's answer; past it the outcome is unknown and the
    /// push is not retried.
    pub push_timeout: Duration,
    /// The delay before the one retry of a push the gateway answered `reconcile_pending`.
    pub push_retry: Duration,
    /// While a person is at a Desktop, a question waits this long for them to see it there before it
    /// goes to their phone too.
    pub push_hold: Duration,
    /// Test hooks for the push pipeline.
    #[doc(hidden)]
    pub push_hooks: PushHooks,
    /// A Terminal's last line is read when asked for and once more after this long, for a
    /// session file written after the hook that asked.
    pub last_line_retry: Duration,
    /// How often a subscribed session file is checked for appended lines (1 s); agent
    /// reports and relinks read it at once.
    pub session_poll: Duration,
    /// Session subscriptions per connection.
    pub max_session_subs: usize,
    /// Session requests (subscribe, page, unsubscribe) queued per connection.
    pub max_session_requests: usize,
    /// Session requests queued over all connections.
    pub max_session_queue: usize,
    /// An agent Terminal's screen is read for a Permission Prompt this long after the last
    /// output or status change that may show one (150 ms).
    pub prompt_settle: Duration,
    /// A needs-you without a prompt read in this long gets a text-only prompt (1 s).
    pub prompt_grace: Duration,
    /// How long a project manager that does not run is waited for, before the user is told what it
    /// was to be told: it can be resumed, or its Host be starting.
    pub manager_back: Duration,
    /// How long a question waits for the answer of a project manager, before it is the user's (10 min).
    pub manager_answers: Duration,
    /// When the user is told that there is no news, or that it still goes on.
    pub slow: ottiri_core::letters::Limits,
    /// How often another Host is asked what became of letters (15 s).
    pub receipts_every: Duration,
    /// The screen is read again this long after an answer or typing, for a prompt the TUI
    /// ignored (1.5 s).
    pub prompt_recheck: Duration,
    /// How often the processes that an agent left running are looked at (2 s), and what is made
    /// of what is seen.
    pub background_poll: Duration,
    pub background_times: ottiri_core::background::Times,
    /// Test hook: replaces the clock prompt ids are drawn from (Unix ms).
    #[doc(hidden)]
    pub prompt_clock: Option<PromptClock>,
    /// The pause between a `term.submit` reply's paste and the first look at whether Enter
    /// may go (50 ms), so the agent reads them apart.
    pub submit_enter_delay: Duration,
    /// How long what a reply depends on must stay unchanged after the agent's answer to the
    /// paste before Enter (100 ms): Claude Code draws its file menu 29 ms after the pasted
    /// text, Codex its menus with it.
    pub submit_settle_quiet: Duration,
    /// How long Enter waits for that (1 s); then it is withheld (`unconfirmed`).
    pub submit_settle_max: Duration,
    /// Whether Enter waits for the screen to settle at all (on). Off only for tests whose
    /// fake agents echo nothing of a paste: Enter then goes after `submit_enter_delay` on a
    /// recognised composer, as before the settle.
    pub submit_settle: bool,
    /// A reply whose PTY takes nothing of it for this long is ended (10 s).
    pub submit_stall: Duration,
    /// Whether this Host takes Chat View replies (`term.submit`). Off (tests): the capability
    /// is not offered and a reply is refused with `SUBMIT_UNSUPPORTED`.
    pub submit: bool,
    /// Whether a reply may carry files (`term.submit-files`). Off (tests): the capability is
    /// not offered and a reply with files is refused before any file is held.
    pub submit_files: bool,
    /// Test hook: how replies are written.
    #[doc(hidden)]
    pub submit_probe: SubmitProbe,
    /// How long a queued Chat View reply waits for its agent before it is returned
    /// (`expired`, 30 min).
    pub reply_wait: Duration,
    /// How long an agent known not to work may show no composer a waiting reply can be
    /// typed into before the replies are returned (`not-ready`, 20 s, continuous).
    pub reply_idle: Duration,
    /// How long a Terminal's output and input must have been quiet before a waiting reply
    /// is typed (150 ms): the agent has read what it was sent and drawn what it shows.
    pub reply_settle: Duration,
    /// How often the drop directory (`save_dropped_file`) is swept of old files while the
    /// Daemon runs (1 h), besides once at start: a Persistent Daemon may run for weeks, and
    /// `$XDG_RUNTIME_DIR` is memory.
    pub drop_sweep: Duration,
    /// The age past which the sweep removes a dropped file (3 days).
    pub drop_max_age: Duration,
    /// How long after a `term.submit` reply's outcome its files stay out of the sweep
    /// (10 min), for the agent to read them.
    pub drop_grace: Duration,
    /// How long a `term.submit` reply waits after a file's paste for the agent to show it
    /// attached (10 s); past it, nothing more is typed.
    pub submit_attach_timeout: Duration,
    /// Test hook: the notices are those that a Desktop puts there (`notices::TEST_CALL`), and not
    /// what the rules say. `OTTIRID_TEST_NOTICES=1` sets it.
    #[doc(hidden)]
    pub test_notices: bool,
    /// Test hook: capabilities left out of `hello`, as an older Daemon would.
    #[doc(hidden)]
    pub hide_capabilities: Vec<String>,
    /// ADR-0012 Peers: a Peer connection with nothing in flight and nothing received for this
    /// long is closed ([`ottiri_protocol::peer::PEER_IDLE_RESPONDER`]; tests shorten it).
    pub peer_idle_responder: Duration,
    /// This Host closes its own link to another Host after this long with nothing in flight
    /// ([`ottiri_protocol::peer::PEER_IDLE_INITIATOR`]; tests shorten it).
    pub peer_idle_initiator: Duration,
    /// After a failed dial, another Host is answered from the failure for this long
    /// ([`ottiri_protocol::peer::PEER_DIAL_BACKOFF`]).
    pub peer_dial_backoff: Duration,
    /// Requests one Peer connection may have in flight
    /// ([`ottiri_protocol::peer::PEER_INFLIGHT_MAX`]).
    pub peer_inflight: usize,
    /// Workers one Peer Host may hold at once, over all its sessions (a replacement session
    /// included, while the workers of the one it replaced still end).
    pub peer_host_workers: usize,
    /// Workers all Peers together may hold at once.
    pub peer_workers: usize,
    /// Requests per minute this Host takes from one Peer Host
    /// ([`ottiri_protocol::peer::PEER_OPS_PER_MINUTE`]).
    pub peer_ops_per_minute: u32,
    /// Frames per minute one Peer connection may send, whatever they are (counted before
    /// they are decoded; past it the connection is closed `rate_limited`).
    pub peer_frames_per_minute: u32,
    /// How often cleanup owed to other Hosts (a closed Terminal's Links and Control there)
    /// is offered again to those that are online.
    pub peer_owed_retry: Duration,
    /// Closed Terminals whose cleanup may be owed to one other Host before a close is refused
    /// (`peer_rights::OWED_MAX`; lower in tests).
    pub peer_owed_max: usize,
    /// Closed Terminals of other Hosts kept as a barrier here (`peer_rights::CLOSED_MAX`;
    /// tests lower it).
    pub peer_closed_max: usize,
    /// Bytes per minute one Peer connection may send (likewise).
    pub peer_bytes_per_minute: usize,
    /// Test hook: the range offered in `hello` and negotiated against, as an older or newer
    /// Daemon would.
    #[doc(hidden)]
    pub protocol: ottiri_protocol::msg::ProtocolRange,
    /// Test hook: replaces crash-leftover cleanup during restore.
    #[doc(hidden)]
    pub cleanup_override: Option<fn(&Leader, Duration) -> Cleanup>,
    /// Test hook: runs at the documented Terminal, Ring and counterpart [`TestPoint`]s.
    #[doc(hidden)]
    pub test_hook: Option<TestHook>,
}

/// Where a [`TestHook`] runs, on the thread doing the work. Points whose documentation
/// names held locks must not re-enter the Daemon; other points may block to order a race.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestPoint {
    /// Typed input is not known yet and is about to be written. No locks held; may block.
    InputIsNew,
    /// A real Relay Noise session reached the Host worker, before Host hello. No locks
    /// held; tests may pause this worker to exercise cancellation and late Link fencing.
    /// Returning `true` refuses the session (it closes before Host hello).
    RelayHostAccepted,
    /// Decoded companion request before store admission; no handler locks held.
    CompanionRequestAdmitted,
    /// Admitted roster callback before any persistence/runtime guard; `true` drops it
    /// (a Daemon that never received that roster).
    RosterCallbackAdmitted,
    /// Actual roster write after prerequisite reads (ring.lock held); true injects a write error.
    BeforeRingRosterWrite,
    /// Actual roster temp bytes are written and synced, before rename (file/owner locks
    /// held). Returning true injects commit failure; must not re-enter Ring/session APIs.
    RingRosterTempSynced,
    /// Standalone recovery installed its store, before the final journal lock. No locks
    /// held; may order concurrent recovery without supplying authority or a receipt.
    StandaloneInstalledBeforeJournal,
    /// Protected command preparation before validation; no locks held. Test ordering
    /// only, never signing or confirmation authority.
    StandaloneCommandBeforePrepare,
    /// Conservative preparation is durable, before its reply; no locks held. A test
    /// may delay delivery to exercise loss of the acknowledgment under the original budget.
    StandaloneCommandPreparedBeforeReply,
    /// The maintenance loop is about to reconcile or abandon an unfinished standalone
    /// obligation: the pair command has exited (or its code expired), the offer lock is
    /// held by this step. Returning `true` defers the step (as if the command still ran).
    StandaloneMaintenanceActs,
    /// A running owner's `InstallStandaloneAccepted` handler installed the accepted chain,
    /// before its final receipt. No locks held; a test may pause it to overlap with
    /// maintenance after the command exited.
    StandaloneHandoffInstalled,
    /// That handler has ended; `installed`: it replied with an installation receipt. No
    /// locks held.
    StandaloneHandoffEnded { installed: bool },
    /// Selected-update worker reservation (registry locked); true refuses its spawn.
    UpgradeWorker,
    /// Selected-update commit has been acknowledged; on its worker, outside all locks.
    UpgradeCommitted,
    /// A Relaunch was accepted and is about to start its worker thread (registry locked: do
    /// not block). Returning `true` makes the thread start fail.
    StartWorker,
    /// The Relaunch worker of an agent surface's Relaunch is about to check the caller's right
    /// again and signal the old process (registry locked: a hook may block, but must not
    /// touch the Daemon).
    RelaunchRecheck,
    /// The Relaunch worker signalled the old process.
    Signalled,
    /// The Relaunch worker stopped waiting for the old process; `exited` says whether it
    /// ended in time. Returning `true` treats it as a timeout.
    Waited { exited: bool },
    /// A Relaunch started the replacement process `pid` and persisted its identity; none of
    /// its threads run yet (registry locked: do not block on the Daemon).
    ReplacementSpawned { pid: u32 },
    /// A Terminal's reader and waiter threads are running and its input thread is next.
    /// Returning `true` makes that thread start fail.
    StartInput,
    /// A process's exit was handled: published, held for a Relaunch, or dropped because its
    /// Terminal was never listed.
    ExitHandled { pid: Option<u32> },
    /// Restore is about to relaunch this persisted Terminal (registry locked: the Daemon does
    /// not serve yet, so a hook may block to stall the start).
    Restore,
    /// A `term.open` passed its own checks and is about to lock the registry to look for the
    /// Terminal that holds its agent session (no lock held; a hook may block).
    OpenDecide,
    /// A `term.attach` before registry admission (no locks held; tests may order attempts).
    AttachDecide,
    /// A `term.open` that resumes an agent session found no Terminal holding it and is about
    /// to start its own (registry locked: do not block on the Daemon).
    OpenLooked,
    /// A `term.open`'s started Terminal is not kept (it could not be saved, or its threads
    /// did not start); it is about to be ended (on the thread that waits for it, no lock held).
    RefusedOpen,
    /// The last-line worker read this Terminal's session file and is about to store and
    /// publish the result (no lock held).
    LastLineRead,
    /// Another Host answered a message of this Terminal (no lock held); `true` loses the answer.
    LetterAnswered,
    /// The last-line worker checked the session a Codex hook reported for this Terminal and
    /// is about to link it, keep it for the retry or drop it (no lock held).
    LinkChecked,
    /// The last-line worker linked, kept or dropped that report, or found it replaced (no
    /// lock held). Follows every [`TestPoint::LinkChecked`].
    LinkDone,
    /// A stop or an update (terminal nil), or a Relaunch (its Terminal), closed session
    /// reports and is about to resolve the waiting ones (no lock held).
    LinksClosed,
    /// A save of the state file put the new file in place and is about to sync its
    /// directory (`saves` held; terminal nil): `true` fails the sync (installed, not
    /// durable).
    StateDirectorySync,
    /// The session-stream worker read this Terminal's session file (a page, a reset or an
    /// append) and is about to check and queue the result (no lock held).
    SessionRead,
    /// The prompt worker read this Terminal's screen and is about to commit the result (no
    /// lock held).
    PromptRead,
    /// The prompt worker is about to write a snapshot with a new prompt-id floor; the prompt
    /// waiting for it is not listed yet (no lock held).
    PromptPersist,
    /// Custom-name replacement succeeded and Unix directory sync follows (registry and
    /// saves locked). Returning true injects a sync failure; do not block or call the Daemon.
    CustomTitleDirectorySync,
    /// An answer was checked against the screen and is about to be queued, with this
    /// Terminal's screen and prompt locked: a hook may block, but must not touch the Terminal.
    AnswerChecked,
    /// The input thread is about to check that the agent still accepts a `term.submit` reply
    /// and then write (a piece of) its paste (no lock held).
    SubmitPaste,
    /// A real positive Paste write returned, after all readiness locks were released.
    /// Observation only: the hook's return value is ignored. Excludes Close and Enter.
    SubmitPasteWritten,
    /// A reply's screen try-lock actually would block, before its blocking acquisition.
    /// No Terminal locks held; observation only, return value ignored.
    SubmitScreenWait,
    /// The paste was written and the pause is over: the input thread is about to check again
    /// and then write Enter (no lock held).
    SubmitEnter,
    /// A reply's readiness was checked and its next write follows, with this Terminal's
    /// screen, prompt and status locked: a hook may block, but must not touch the Terminal.
    SubmitChecked,
    /// A message of the agent surface passed its rights check and its write follows, with
    /// the rights fence's read side held and none of the Terminal's locks: a hook may block
    /// (a rights change then waits), but must not touch the Daemon.
    SubmitRightsChecked,
    /// A prompt answer of the agent surface passed its rights check and its write follows,
    /// the rights fence's read side held, nothing else: as [`TestPoint::SubmitRightsChecked`].
    KeysRightsChecked,
    /// A rights change set its candidate rights and is about to save them (registry locked,
    /// rights fence held): a hook may block, but must not touch the Daemon.
    RightsStaged,
    /// A `term.submit` reply's outcome is known and about to be answered (no lock held).
    Submitted,
    /// A stopped reply's paste is about to be completed with its end marker (no lock held).
    SubmitClose,
    /// The input thread is about to check whether a reply's file shows attached in the
    /// agent's composer (after its paste; again every 10 ms until it does; no lock held).
    SubmitAttach,
    /// A Peer connection's worker is about to serve a request (no lock held, may block).
    /// Returning `true` makes the worker, instead, wait for the session's end as a long
    /// operation would (at most 30 s; then it answers `failed: cancelled`): what a test of
    /// the cut needs before the rights engine serves anything that long.
    PeerWorker,
    /// A Peer connection's reader decoded a request and is about to admit it (no lock held,
    /// may block: the requests after it stay buffered). `terminal`: the caller's Terminal.
    PeerAdmit,
    /// The calling Host has the target Host's `peer.links` answer and has not dropped any
    /// display copy yet (the holder's id).
    PeerReconcileAnswered,
    /// A Terminal's PTY is open and its input thread will get a descriptor for replies'
    /// non-blocking writes (registry locked: do not block). Returning `true` leaves it
    /// without one.
    ReplyDescriptor,
    /// The reader fed a Terminal's output to its screen model, with that Terminal's screen
    /// locked: a hook may block, but must not touch the Terminal.
    ScreenFed,
    /// The reader read `len` bytes of a Terminal's output (at most `READ_BUF`, 16 KiB), before
    /// it feeds them. No lock held; a hook must not block for long.
    OutputRead { len: usize },
    /// A live Ghostty query reply was staged and elected its ordered drainer, before the drainer
    /// takes the input lock. No lock is held; a test may block to order concurrent reply sources.
    ReplyDrain,
    /// Ordinary terminal input holds its prompt and input locks immediately before its
    /// nonblocking queue send. A test may block, but must not touch the Terminal or Daemon.
    InputLocked,
    /// A reply's write passed its early lifecycle check, before it takes the Terminal's
    /// locks and the reply write fences (nothing held: may block).
    SubmitLifeChecked,
    /// A Chat View reply passed its admission's checks, before it is put in its Terminal's
    /// queue (no lock held but the admission's own: may block, must not submit).
    ReplyChecked,
    /// A Chat View reply was admitted to its Terminal's queue, before its answer is sent
    /// (no lock held but the admission's own: may block, must not submit).
    ReplyQueued,
    /// The reply worker claimed a queue's head (queued to typing), before handing it to the
    /// input thread (no lock held, may block).
    ReplyClaimed,
}

/// Where a [`PushHooks::at`] hook runs: on a push thread, with no lock held.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushPoint {
    /// About to write `push.json` (a registration, or a push's `seq`).
    Save,
    /// A reserved push is persisted and sealed, and about to be checked once more and
    /// queued.
    Submit,
}

/// Test hooks for the push pipeline.
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct PushHooks {
    /// Runs at each [`PushPoint`]; may block to order a race.
    pub at: Option<Arc<dyn Fn(PushPoint) + Send + Sync>>,
    /// While set, every write of `push.json` fails.
    pub fail_saves: Option<Arc<AtomicBool>>,
    /// Replaces the clock a push's `seq` is drawn from (unix ms).
    pub clock: Option<fn() -> u64>,
}

impl std::fmt::Debug for PushHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PushHooks")
    }
}

/// Test hook: how a reply is written, so a probe can split it where it likes.
#[doc(hidden)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubmitProbe {
    /// At most this many bytes per write of the paste (`SUBMIT_CHUNK` when `None`).
    pub max_piece: Option<usize>,
    /// The gate refuses the paste and Enter once this many bytes of the paste were written,
    /// as if the agent stopped accepting the reply there.
    pub stop_after: Option<usize>,
}

/// How long the Daemon waits for its local Desktop in an agent's Ring operation (An agent's
/// call outlasts the Daemon's wait, which outlasts the Desktop's action).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingAdminWaits {
    /// For the nonce of one operation, per Desktop asked.
    pub nonce: Duration,
    pub status: Duration,
    pub approve: Duration,
    /// For the Desktop's removal after a person's grant.
    pub remove: Duration,
    /// How long a removal request waits for a person (its deadline, which a grant does not
    /// extend).
    pub removal: Duration,
}

impl Default for RingAdminWaits {
    fn default() -> Self {
        RingAdminWaits {
            nonce: Duration::from_secs(5),
            status: Duration::from_secs(10),
            approve: Duration::from_secs(45),
            remove: Duration::from_secs(40),
            removal: Duration::from_millis(ottiri_protocol::ring_admin::REMOVAL_TTL_MS),
        }
    }
}

/// Stops a `serve` from any thread (signals, the parent watch): before the server is up the
/// trigger is remembered, so a start in progress gives up; afterwards it is a
/// [`Stopper::shutdown`].
#[derive(Default)]
pub struct StopLatch(Mutex<(bool, Option<Weak<Daemon>>)>);

impl StopLatch {
    pub fn trigger(&self) {
        let d = {
            let mut g = self.0.lock().unwrap();
            g.0 = true;
            g.1.as_ref().and_then(Weak::upgrade)
        };
        if let Some(d) = d {
            d.exit(ExitReason::Shutdown);
        }
    }

    pub fn is_set(&self) -> bool {
        self.0.lock().unwrap().0
    }

    /// From now on a trigger shuts `h` down; at once when one came already.
    fn arm(&self, h: &ServerHandle) {
        let set = {
            let mut g = self.0.lock().unwrap();
            g.1 = Some(Arc::downgrade(&h.d));
            g.0
        };
        if set {
            h.d.exit(ExitReason::Shutdown);
        }
    }
}

impl std::fmt::Debug for StopLatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "StopLatch({})", self.is_set())
    }
}

/// A test hook: the clock prompt ids are drawn from (Unix ms), one per server.
#[doc(hidden)]
#[derive(Clone)]
pub struct PromptClock(pub Arc<dyn Fn() -> u64 + Send + Sync>);

impl std::fmt::Debug for PromptClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PromptClock")
    }
}

/// A test hook: called with the Terminal and the point reached.
#[doc(hidden)]
#[derive(Clone)]
pub struct TestHook(pub Arc<dyn Fn(Uuid, TestPoint) -> bool + Send + Sync>);

impl std::fmt::Debug for TestHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TestHook")
    }
}

impl Config {
    pub fn new(home: PathBuf, paths: Paths) -> Self {
        Self {
            home,
            paths,
            idle_timeout: None,
            kill_grace: Duration::from_secs(2),
            refused_open_wait: None,
            write_stall_timeout: Duration::from_secs(60),
            hello_timeout: Duration::from_secs(30),
            surface_idle: Duration::from_secs(300),
            held_waits_max: rights_ops::HELD_WAITS_MAX,
            ring_admin_wait: RingAdminWaits::default(),
            replay_capacity: ottiri_core::terminal::replay::DEFAULT_REPLAY_CAPACITY,
            conn_output_cap: 8 * 1024 * 1024,
            conn_total_cap: 16 * 1024 * 1024,
            mobile_frame_idle: Duration::from_secs(1),
            mobile_frame_burst: Duration::from_millis(100),
            mobile_burst_window: Duration::from_secs(3),
            relay_frame_idle: Duration::from_millis(500),
            relay_frame_burst: Duration::from_millis(50),
            relay_burst_window: Duration::from_secs(5),
            mobile_replay_cap: 256 * 1024,
            max_calls_per_conn: 32,
            resize_persist_delay: Duration::from_secs(1),
            max_terminal_bytes: 256 * 1024,
            max_list_bytes: 16 * 1024 * 1024,
            session_settings_max: 1024,
            session_settings_max_bytes: 512 * 1024,
            event_exe: std::env::current_exe().ok(),
            abort: None,
            ring_backoff_unit: Duration::from_secs(1),
            ring_timeouts: Default::default(),
            push_window: Duration::from_secs(10),
            push_timeout: Duration::from_secs(20),
            push_retry: Duration::from_secs(2),
            push_hold: Duration::from_secs(60),
            push_hooks: PushHooks::default(),
            last_line_retry: Duration::from_secs(1),
            session_poll: Duration::from_secs(1),
            max_session_subs: 8,
            max_session_requests: 16,
            max_session_queue: 256,
            prompt_settle: Duration::from_millis(150),
            prompt_grace: Duration::from_secs(1),
            manager_back: Duration::from_secs(60),
            manager_answers: Duration::from_secs(600),
            slow: Default::default(),
            receipts_every: Duration::from_secs(15),
            prompt_recheck: Duration::from_millis(1500),
            background_poll: Duration::from_secs(2),
            background_times: Default::default(),
            prompt_clock: None,
            submit_enter_delay: Duration::from_millis(50),
            submit_settle_quiet: Duration::from_millis(100),
            submit_settle_max: terminal::SUBMIT_SETTLE_MAX,
            submit_settle: true,
            test_notices: false,
            submit_stall: terminal::SUBMIT_STALL,
            submit: true,
            submit_files: true,
            submit_probe: SubmitProbe::default(),
            reply_wait: Duration::from_secs(30 * 60),
            reply_idle: Duration::from_secs(20),
            reply_settle: Duration::from_millis(150),
            drop_sweep: Duration::from_secs(60 * 60),
            drop_max_age: ottiri_core::files::DROPPED_FILE_MAX_AGE,
            drop_grace: Duration::from_secs(10 * 60),
            submit_attach_timeout: Duration::from_secs(10),
            hide_capabilities: Vec::new(),
            peer_idle_responder: ottiri_protocol::peer::PEER_IDLE_RESPONDER,
            peer_idle_initiator: ottiri_protocol::peer::PEER_IDLE_INITIATOR,
            peer_dial_backoff: ottiri_protocol::peer::PEER_DIAL_BACKOFF,
            peer_inflight: ottiri_protocol::peer::PEER_INFLIGHT_MAX,
            peer_host_workers: ottiri_protocol::peer::PEER_INFLIGHT_MAX,
            peer_workers: 4 * ottiri_protocol::peer::PEER_INFLIGHT_MAX,
            peer_ops_per_minute: ottiri_protocol::peer::PEER_OPS_PER_MINUTE,
            peer_frames_per_minute: 2 * ottiri_protocol::peer::PEER_OPS_PER_MINUTE,
            peer_owed_retry: Duration::from_secs(30),
            peer_owed_max: peer_rights::OWED_MAX,
            peer_closed_max: peer_rights::CLOSED_MAX,
            peer_bytes_per_minute: 32 * 1024 * 1024,
            protocol: ottiri_protocol::PROTOCOL,
            cleanup_override: None,
            test_hook: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitReason {
    /// No Terminals and no connections for `idle_timeout`.
    Idle,
    /// `daemon.upgrade`: state persisted, Terminals ended.
    Upgrade,
    /// SIGTERM/SIGINT/SIGHUP or [`ServerHandle::shutdown`]: Terminals ended, state file kept.
    Shutdown,
}

impl ExitReason {
    /// The goodbye this exit says to the Relay.
    pub fn bye_reason(self) -> ottiri_protocol::ring::relay::ByeReason {
        use ottiri_protocol::ring::relay::ByeReason;
        match self {
            ExitReason::Idle => ByeReason::idle(),
            ExitReason::Upgrade => ByeReason::upgrade(),
            // GUI quit, SIGTERM, the parent's death.
            ExitReason::Shutdown => ByeReason::quit(),
        }
    }
}

#[derive(Debug)]
pub enum StartError {
    /// Another `serve` holds the lock.
    AlreadyRunning,
    /// [`Config::abort`] fired while starting: the restored Terminals were ended and the
    /// state file kept.
    Aborted,
    Io(io::Error),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartError::AlreadyRunning => write!(f, "another ottirid serve is running"),
            StartError::Aborted => write!(f, "stopped while starting"),
            StartError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<io::Error> for StartError {
    fn from(e: io::Error) -> Self {
        StartError::Io(e)
    }
}

pub struct Server;

impl Server {
    /// Lock, bind, restore the persisted Terminals, then serve in background threads.
    pub fn start(mut cfg: Config) -> Result<ServerHandle, StartError> {
        cfg.paths.ring_dir = ring::ownership::canonical_store(&cfg.paths.ring_dir)?;
        let ownership = match ring::ownership::StoreOwnershipLease::acquire(&cfg.paths.ring_dir)
            .map_err(io::Error::other)?
        {
            ring::ownership::StoreOwnership::Acquired(lease) => lease,
            ring::ownership::StoreOwnership::Busy => return Err(StartError::AlreadyRunning),
        };
        let paths = cfg.paths.clone();
        check_endpoint(&paths.socket)?;
        ensure_private_dir(paths.lock.parent().unwrap_or(Path::new("/")))?;
        if let Some(dir) = paths.state.parent() {
            ensure_private_dir(dir)?;
        }
        ensure_private_dir(&paths.tmp)?;

        let lock = private_file(
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false),
        )
        .open(&paths.lock)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Err(StartError::AlreadyRunning),
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        let mut starting = Starting {
            paths: &paths,
            lock: Some(lock),
            ownership: Some(ownership),
            pid: false,
            socket: false,
            endpoint: false,
            owner: None,
        };
        // Holding the lock makes the socket ours: a leftover one is stale.
        let mut pidf = private_file(
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true),
        )
        .open(&paths.pid)?;
        starting.pid = true;
        writeln!(pidf, "{}", std::process::id())?;
        transport::remove_endpoint(&paths.socket)?;
        let listener = transport::bind(&paths.socket)?;
        starting.socket = true;
        // Every client of this home finds this socket, whatever its XDG_RUNTIME_DIR: the
        // owner lock first (blocking: clients only probe it with a momentary shared lock),
        // then the record, so a record is trusted only while its owner holds the lock.
        {
            let owner = crate::paths::owner_path(&cfg.home);
            if let Some(dir) = owner.parent() {
                ensure_private_dir(dir)?;
            }
            let f = private_file(
                fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false),
            )
            .open(&owner)?;
            f.lock()?;
            starting.owner = Some(f);
            crate::paths::write_endpoint(&paths.endpoint, std::process::id(), &paths.socket)
                .map_err(|e| {
                    io::Error::new(
                        e.kind(),
                        format!("cannot write {}: {e}", paths.endpoint.display()),
                    )
                })?;
            starting.endpoint = true;
        }

        let ctx = HostCtx::with_home(agents_home(&cfg), paths.tmp.clone());
        ottiri_core::files::sweep_dropped_files(&ctx, cfg.drop_max_age, SystemTime::now());
        let hooks = agent::hooks(&cfg);
        let browser = agent::browser(&cfg);
        let surface = agent::surface(&cfg);
        let ring = ring::Ring::new(
            paths.ring_dir.clone(),
            cfg.ring_backoff_unit,
            cfg.ring_timeouts,
            cfg.write_stall_timeout,
        );
        if let Some(hook) = &cfg.test_hook {
            ring.set_test_hook(hook.clone());
        }
        let push = Arc::new(push::Push::new(
            paths.ring_dir.clone(),
            push::PushConfig {
                window: cfg.push_window,
                timeout: cfg.push_timeout,
                retry: cfg.push_retry,
                hold: cfg.push_hold,
                hooks: cfg.push_hooks.clone(),
            },
        ));
        let peers = Arc::new(peer_dial::Peers::default());
        {
            let p = push.clone();
            let on_head = peers.clone();
            ring.set_on_head(Arc::new(move |epoch, c| {
                p.on_head(epoch, c);
                on_head.on_membership(Some(epoch), c);
            }));
            let on_members = peers.clone();
            ring.set_on_members(Arc::new(move |c| on_members.on_membership(None, c)));
            let on_aside = peers.clone();
            ring.set_on_aside(Arc::new(move || on_aside.drop_all()));
        }
        let last_lines = last_line::LastLines::new(cfg.last_line_retry);
        let prompts = prompts::Prompts::new(cfg.prompt_settle, cfg.prompt_recheck);
        let backgrounds = background::Backgrounds::new(cfg.background_poll);
        let session_streams = session_stream::SessionStreams::new(
            cfg.session_poll,
            cfg.max_session_subs,
            cfg.max_session_requests,
            cfg.max_session_queue,
        );
        let drops = drops::Drops::new(cfg.drop_grace);
        let replies = replies::Replies::new(replies::Bounds {
            wait: cfg.reply_wait,
            idle: cfg.reply_idle,
            settle: cfg.reply_settle,
        });
        let cfg_settings = (cfg.session_settings_max, cfg.session_settings_max_bytes);
        let attribution = attribution::Attribution::load(Some(
            cfg.paths.state.with_file_name("attribution.json"),
        ));
        let letters = cfg.paths.state.with_file_name("letters.json");
        let letters = letters::Letters::load(letters, cfg.slow);
        let artifacts =
            ottiri_core::artifacts::Store::open(cfg.paths.state.with_file_name("artifacts"));
        artifacts.sweep(registry::now_ms());
        let projects = projects::Store::open(cfg.paths.state.with_file_name("projects.json"))?;
        let d = Arc::new(Daemon {
            artifacts,
            projects,
            started: Default::default(),
            notices: Default::default(),
            letters: Arc::new(letters),
            inbox: Default::default(),
            agent_ops: Default::default(),
            peers,
            peer_budget: Default::default(),
            attribution,
            mobile_list: Default::default(),
            cfg,
            drops,
            replies,
            reply_fence: std::sync::RwLock::new(false),
            reply_pauses: Default::default(),
            reply_watches: Default::default(),
            ctx: Arc::new(ctx),
            reg: Mutex::new(Registry::default()),
            exiting: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            exit: Mutex::new(None),
            exit_cv: Condvar::new(),
            lock_file: Mutex::new(starting.lock.take()),
            owner_file: Mutex::new(starting.owner.take()),
            store_admission: ring::ownership::StoreAdmission::new(
                starting.ownership.take().unwrap(),
            ),
            companion: Mutex::new(None),
            next_conn: AtomicU64::new(1),
            hooks,
            browser,
            surface,
            // Runs are told apart across restarts too: a hook of the previous Daemon's
            // process never matches a restored Terminal's run.
            next_run: AtomicU64::new(registry::now_ms()),
            escalations: Default::default(),
            ring,
            push,
            last_lines,
            prompts,
            backgrounds,
            saves: Mutex::new(registry::SaveStatus::default()),
            snap_seq: AtomicU64::new(0),
            session_streams,
            session_settings: Mutex::new(session_settings::SessionSettings::new(
                cfg_settings.0,
                cfg_settings.1,
            )),
        });
        d.ring.bind_store_admission(&d.store_admission);
        // Sessions through the Relay are served by this Daemon.
        d.ring.hub().bind(Arc::downgrade(&d));
        d.push.bind(Arc::downgrade(&d));
        d.projects.bind(Arc::downgrade(&d));
        d.peers.bind(Arc::downgrade(&d));
        d.last_lines.bind(Arc::downgrade(&d));
        d.prompts.bind(Arc::downgrade(&d));
        d.backgrounds.bind(Arc::downgrade(&d));
        d.replies.bind(Arc::downgrade(&d));
        d.session_streams.bind(Arc::downgrade(&d));
        let refused = match d.restore() {
            Ok(true) => None,
            Ok(false) => {
                crate::log!("INFO", "stopped while restoring Terminals; exiting");
                Some(StartError::Aborted)
            }
            Err(error) => Some(error.into()),
        };
        if let Some(refused) = refused {
            d.exit(ExitReason::Shutdown);
            return Err(refused);
        }
        // The existing Daemon owner lock also owns the distinct private counterpart
        // endpoint. Bind before resuming any Relay client; a second owner fails closed.
        let companion = match companion::serve(Arc::downgrade(&d)) {
            Ok(server) => server,
            Err(error) => {
                d.exit(ExitReason::Shutdown);
                return Err(error.into());
            }
        };
        *d.companion.lock().unwrap() = Some(companion);
        // A member of a Ring connects to its Relay; the Relay socket is not a connection for
        // idle tracking.
        d.ring.resume();
        // Cleanup owed to other Hosts is delivered once they are online.
        peer_rights::start_delivery(&d, d.cfg.peer_owed_retry);
        // Removal detection and unfinished standalone pairing are finished in the background.
        ring::start_membership_maintenance(&d);
        let da = d.clone();
        let ds = d.clone();
        let threads = std::thread::Builder::new()
            .name("accept".into())
            .spawn(move || da.accept_loop(listener))
            .and_then(|_| {
                std::thread::Builder::new()
                    .name("supervisor".into())
                    .spawn(move || ds.supervise())
            })
            .and_then(|_| {
                let dw = d.clone();
                std::thread::Builder::new()
                    .name("drop-sweep".into())
                    .spawn(move || dw.sweep_drops())
            })
            .and_then(|_| {
                let (weak, letters) = (Arc::downgrade(&d), d.letters.clone());
                std::thread::Builder::new()
                    .name("letters".into())
                    .spawn(move || letters::run(weak, letters))
            })
            .and_then(|_| {
                let (weak, letters) = (Arc::downgrade(&d), d.letters.clone());
                std::thread::Builder::new()
                    .name("letters-away".into())
                    .spawn(move || letters_away::run(weak, letters))
            });
        if let Err(e) = threads {
            d.exit(ExitReason::Shutdown);
            return Err(e.into());
        }
        crate::log!(
            "INFO",
            "ottirid {} serving {} (pid {})",
            env!("CARGO_PKG_VERSION"),
            paths.socket.display(),
            std::process::id()
        );
        drop(starting);
        Ok(ServerHandle {
            socket: paths.socket,
            d,
        })
    }
}

/// A start in progress: if it fails, the pidfile and socket it created are removed and the
/// lock is released, explicitly (a child forked meanwhile may still share the lock's file).
struct Starting<'a> {
    paths: &'a Paths,
    /// Taken by the Daemon once it exists; from then on its `exit` cleans up.
    lock: Option<fs::File>,
    ownership: Option<ring::ownership::StoreOwnershipLease>,
    pid: bool,
    socket: bool,
    /// The endpoint record was written.
    endpoint: bool,
    /// The home's owner lock, held from before the record is written.
    owner: Option<fs::File>,
}

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        let Some(lock) = self.lock.take() else {
            return;
        };
        if self.endpoint {
            crate::paths::remove_endpoint_of(&self.paths.endpoint, std::process::id());
        }
        if let Some(o) = self.owner.take() {
            let _ = o.unlock();
        }
        if self.socket {
            let _ = transport::remove_endpoint(&self.paths.socket);
        }
        if self.pid {
            let _ = fs::remove_file(&self.paths.pid);
        }
        let _ = lock.unlock();
    }
}

/// A running server. Dropping it without waiting shuts the server down (Terminals ended,
/// state file kept), so a failing test never leaves processes behind.
pub struct ServerHandle {
    pub socket: PathBuf,
    d: Arc<Daemon>,
}

/// Requests a shutdown from another thread (the signal handler).
#[derive(Clone)]
pub struct Stopper(Arc<Daemon>);

impl Stopper {
    pub fn shutdown(&self) {
        self.0.exit(ExitReason::Shutdown);
    }
}

impl ServerHandle {
    /// Protected local counterpart, derived from the separately retained Daemon store.
    pub fn companion_endpoint(&self) -> io::Result<PathBuf> {
        let store = ottiri_core::local_ipc::canonical_store(&self.d.cfg.paths.ring_dir)?;
        let path = ottiri_core::local_ipc::companion_endpoint(&store)?;
        ottiri_core::local_ipc::check_path(&path)?;
        Ok(path)
    }

    pub fn wait(self) -> ExitReason {
        let mut g = self.d.exit.lock().unwrap();
        loop {
            if let Some(r) = *g {
                return r;
            }
            g = self.d.exit_cv.wait(g).unwrap();
        }
    }

    pub fn wait_timeout(&self, d: Duration) -> Option<ExitReason> {
        let deadline = Instant::now() + d;
        let mut g = self.d.exit.lock().unwrap();
        loop {
            if let Some(r) = *g {
                return Some(r);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            g = self.d.exit_cv.wait_timeout(g, left).unwrap().0;
        }
    }

    /// Like SIGTERM: end every Terminal, keep the state file, stop serving.
    pub fn shutdown(self) -> ExitReason {
        self.d.exit(ExitReason::Shutdown);
        self.wait()
    }

    /// Test hook: connections remembered by the Terminals' size arbiters, summed.
    #[doc(hidden)]
    pub fn size_tracked(&self) -> usize {
        let reg = self.d.reg.lock().unwrap();
        reg.terminals.values().map(|t| t.size_tracked()).sum()
    }

    /// Test hook: connections attached to the Terminals' output, summed.
    #[doc(hidden)]
    pub fn attached(&self) -> usize {
        let reg = self.d.reg.lock().unwrap();
        reg.terminals.values().map(|t| t.attached()).sum()
    }

    /// Test hook: the screen-model revision of Terminal `t` (bumped by its output and
    /// resizes).
    #[doc(hidden)]
    pub fn screen_rev(&self, t: Uuid) -> Option<u64> {
        let reg = self.d.reg.lock().unwrap();
        reg.terminals.get(&t).map(|t| t.screen_rev())
    }

    /// Test hook: whether Terminal `t` would take a `term.submit` reply now, and the refusal
    /// if not (its screen and status, not the text).
    #[doc(hidden)]
    pub fn reply_ready(&self, t: Uuid) -> Option<Result<(), String>> {
        let t = self.d.reg.lock().unwrap().terminals.get(&t).cloned();
        t.map(|t| t.check_reply())
    }

    /// Test hook: the Chat View replies waiting for Terminal `t` (queued or being typed).
    #[doc(hidden)]
    pub fn queued_replies(&self, t: Uuid) -> usize {
        self.d.replies.waiting(t)
    }

    /// Test hook: fence reply writes as an update's freeze does (`on`), or lift the fence
    /// as its thaw does, which resumes delivery. The registry itself is not frozen.
    #[doc(hidden)]
    pub fn set_reply_fence(&self, on: bool) {
        self.d.fence_replies(on);
        if !on {
            self.d.replies.kick_all();
        }
    }

    /// Test hook: session subscriptions held, over all connections.
    #[doc(hidden)]
    pub fn session_subs(&self) -> usize {
        self.d.session_streams.count()
    }

    /// Test hook: the connections registered (local, SSH and Relay sessions alike).
    #[doc(hidden)]
    pub fn connections(&self) -> usize {
        self.d.reg.lock().unwrap().conns.len()
    }

    /// Test hook: the workers serving Peer requests right now, over all Peer connections.
    #[doc(hidden)]
    pub fn peer_workers(&self) -> usize {
        self.d.peer_budget.workers()
    }

    /// Test hook: the Peer connections served right now.
    #[doc(hidden)]
    pub fn peer_connections(&self) -> usize {
        self.d.peer_budget.connections()
    }

    /// Test hook: an agent operation this Host forwards to the Daemon `host` (its sign key)
    /// over its Peer link, as the rights engine will: `peer.op` for `caller`.
    #[doc(hidden)]
    pub fn peer_call(
        &self,
        host: &str,
        caller: Option<ottiri_protocol::peer::PeerCaller>,
        op: ottiri_protocol::agent_control::AgentOp,
        timeout: Duration,
    ) -> Result<serde_json::Value, ottiri_protocol::agent_control::AgentError> {
        self.peer_send(
            host,
            ottiri_protocol::msg::ClientMsg::PeerOp {
                caller,
                write: None,
                op,
            },
            timeout,
            &AtomicBool::new(false),
        )
    }

    /// Test hook: any Peer request (`peer.op`, `peer.forget`, `peer.links`) this Host sends
    /// the Daemon `host`, given up when `cancel` is set.
    #[doc(hidden)]
    pub fn peer_send(
        &self,
        host: &str,
        msg: ottiri_protocol::msg::ClientMsg,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<serde_json::Value, ottiri_protocol::agent_control::AgentError> {
        let host = ottiri_protocol::ring::SignKey::parse(host).map_err(|e| {
            ottiri_protocol::agent_control::AgentError::new(
                ottiri_protocol::agent_control::ErrorCode::BadRequest,
                e.to_string(),
            )
        })?;
        self.d.peers.call(&host, msg, timeout, cancel)
    }

    /// Test hook: how many times this Host's membership was set aside (every Peer link,
    /// session and cross-Host right dropped with it).
    #[doc(hidden)]
    pub fn peer_asides(&self) -> u64 {
        self.d.peers.asides()
    }

    /// Test hook: how many dials this Host started to other Hosts so far.
    #[doc(hidden)]
    pub fn peer_dials(&self) -> u64 {
        self.d.peers.dials()
    }

    /// Test hook: whether the Relay reports the Daemon `host` (its sign key), an effective
    /// member of this Host's Ring, online.
    #[doc(hidden)]
    pub fn peer_online(&self, host: &str) -> bool {
        self.d
            .peers
            .hosts()
            .iter()
            .any(|h| h.online && h.key.to_b64() == host)
    }

    /// Test hook: ends every Peer session this Host serves, from this side and at once (a
    /// receiver-side hard cut, as a revocation kills them).
    #[doc(hidden)]
    pub fn peer_abort_inbound(&self) {
        self.d.peer_budget.abort_all();
    }

    /// Test hook: the Hosts this Host holds a live Peer link to.
    #[doc(hidden)]
    pub fn peer_links(&self) -> usize {
        self.d.peers.live()
    }

    /// Test hook: a connection served in this process with `role`, as a transport other than
    /// the socket would hand it over. Returns the client's end.
    #[doc(hidden)]
    pub fn connect_in_process(&self, role: Role) -> io::Result<transport::Stream> {
        let (client, server) = transport::pair()?;
        let id = self.d.next_conn.fetch_add(1, Ordering::SeqCst);
        let d = self.d.clone();
        std::thread::Builder::new()
            .name(format!("conn-{id}-r"))
            .spawn(move || conn::handle(d, server, id, role, None, conn::Ingress::InProcess))?;
        Ok(client)
    }

    /// Test hook: [`ServerHandle::connect_in_process`] as if from process `pid` (the client
    /// process a named pipe reports): with `--owner-updates`, the owning Desktop's process
    /// is `GuiBound::parent_pid`.
    #[doc(hidden)]
    pub fn connect_in_process_from(&self, role: Role, pid: u32) -> io::Result<transport::Stream> {
        let (client, server) = transport::pair()?;
        let id = self.d.next_conn.fetch_add(1, Ordering::SeqCst);
        let d = self.d.clone();
        std::thread::Builder::new()
            .name(format!("conn-{id}-r"))
            .spawn(move || {
                conn::handle_from(
                    d,
                    server,
                    id,
                    role,
                    None,
                    conn::Ingress::InProcess,
                    Some(pid),
                )
            })?;
        Ok(client)
    }

    /// Test hook: an in-process connection that arrives like the SSH bridge
    /// (`ottirid connect`).
    #[doc(hidden)]
    pub fn connect_bridged_for_test(&self) -> io::Result<transport::Stream> {
        let (client, server) = transport::pair()?;
        let id = self.d.next_conn.fetch_add(1, Ordering::SeqCst);
        let d = self.d.clone();
        std::thread::Builder::new()
            .name(format!("conn-{id}-r"))
            .spawn(move || {
                conn::handle(d, server, id, Role::Desktop, None, conn::Ingress::Bridged)
            })?;
        Ok(client)
    }

    pub fn stopper(&self) -> Stopper {
        Stopper(self.d.clone())
    }

    /// What an update trial asks of this server.
    pub fn probe(&self) -> DaemonProbe {
        DaemonProbe(self.d.clone())
    }
}

/// A running server's answers for an update trial.
#[derive(Clone)]
pub struct DaemonProbe(Arc<Daemon>);

impl DaemonProbe {
    /// Connected to (authenticated at) its Ring's Relay now.
    pub fn ring_connected(&self) -> bool {
        ring_connected(&self.0)
    }

    pub fn exiting(&self) -> bool {
        self.0.exiting.load(Ordering::SeqCst)
    }

    /// Something in the list of Terminals changed.
    fn tell(&self) {
        artifacts::changed(&self.0);
    }
}

/// Whether `d` is connected to its Ring's Relay now (`ring.identity`'s state).
pub(crate) fn ring_connected(d: &Daemon) -> bool {
    d.store_admission
        .admit()
        .and_then(|_operation| d.ring.identity())
        .ok()
        .is_some_and(|v| v["ring"]["state"] == "connected")
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        if self.d.exit.lock().unwrap().is_none() {
            self.d.exit(ExitReason::Shutdown);
        }
    }
}

/// Serve until `stop` fires (see [`watch_exit_signals`]) or the Host ends; the exit code.
pub fn run_serve(mut cfg: Config, stop: Arc<StopLatch>) -> i32 {
    cfg.abort = Some(stop.clone());
    let h = match Server::start(cfg) {
        Ok(h) => h,
        Err(StartError::AlreadyRunning) => {
            crate::log!("INFO", "another ottirid serve holds the lock; exiting");
            return 3;
        }
        Err(StartError::Aborted) => return 0,
        Err(e) => {
            crate::log!("ERROR", "cannot start: {e}");
            return 1;
        }
    };
    stop.arm(&h);
    host_update::serving(h.probe());
    agent_updates::serving(h.probe());
    let reason = h.wait();
    crate::log!("INFO", "exiting: {reason:?}");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ADR-0002: a Daemon is always on; only a test's `--idle-timeout-ms` lets it go idle.
    #[test]
    fn default_config_has_no_idle_exit() {
        let paths = crate::paths::resolve(Path::new("/h"), None, None);
        let cfg = Config::new(PathBuf::from("/h"), paths);
        assert_eq!(cfg.idle_timeout, None);
    }
}
