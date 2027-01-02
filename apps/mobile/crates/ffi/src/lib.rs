//! The Mobile's Rust core, exported to the app through UniFFI (ADR-0011). Everything
//! the phone and the dev machine must agree on comes from `ottiri-protocol`; this crate only
//! keeps the phone's state (its keys, wrapped by the hardware; its Roster chain), runs
//! Pairing, the Relay connection and one session per Host, and turns all of it into a
//! snapshot for the app.
//!
//! No call blocks the JavaScript thread: network and keystore work is `async` (a Promise in
//! JavaScript) and runs on threads of its own. JavaScript is called back only through
//! [`RingListener`], from one dispatcher thread.

uniffi::setup_scaffolding!();

mod artifact;
mod attention;
mod caps;
mod channel;
mod chat;
mod commands;
mod control;
mod entitlement;
mod error;
mod events;
mod history;
mod hosts;
mod live;
mod newchat;
pub mod notices;
mod offered;
mod photo;
mod projects;
mod prompt;
pub mod push;
mod rename;
mod reply;
mod reply_book;
mod request;
mod rights;
mod ring;
mod roles;
mod stop;
pub mod store;
mod types;
mod usage;
pub mod vault;

pub use caps::HostFeatures;
pub use commands::AgentCommandView;
pub use error::FfiError;
pub use live::{LiveEvent, LiveState, TypingLost, TypingState};
pub use prompt::AnswerOutcome;
pub use rights::{RightsBasis, RightsChangeView};
pub use ring::{Config, Phase};
pub use stop::StopOutcome;
pub use types::*;
pub use usage::UsageRead;

use std::path::PathBuf;
use std::sync::Arc;

/// Told about every change, at most once per 100 ms, from one thread. Returning an error
/// (a stale handle after a reload) stops the calls.
#[uniffi::export(with_foreign)]
pub trait RingListener: Send + Sync {
    fn on_snapshot(&self, snapshot: RingSnapshot) -> Result<(), FfiError>;
}

/// Told about one opened conversation, in order, from one thread. Returning an error (a
/// stale handle after a reload) closes it.
#[uniffi::export(with_foreign)]
pub trait ChatListener: Send + Sync {
    fn on_chat(&self, event: ChatEvent) -> Result<(), FfiError>;
}

/// Told about the open Terminal View, in order, from one thread. Returning an error (a stale
/// handle after a reload) closes it.
#[uniffi::export(with_foreign)]
pub trait LiveListener: Send + Sync {
    fn on_event(&self, event: LiveEvent) -> Result<(), FfiError>;
}

/// Where a Chat View reply is while it waits on its Host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ReplyProgress {
    /// Held in the Terminal's reply queue until the agent can take it.
    Queued,
    /// Being typed into the agent's chat composer.
    Typing,
}

/// Told where one reply is ([`RingHandle::send_reply`]), in order, from one thread, until
/// its outcome. Returning an error (a stale handle after a reload) changes nothing.
#[uniffi::export(with_foreign)]
pub trait ReplyListener: Send + Sync {
    fn on_progress(&self, progress: ReplyProgress) -> Result<(), FfiError>;
}

/// A new id for one attempt to send a Chat View reply ([`RingHandle::send_reply`]): a
/// random UUID. A retry gets a new one.
#[uniffi::export]
pub fn new_reply_id() -> Result<String, FfiError> {
    newchat::random_uuid().map(|u| u.to_string())
}

/// What a pairing code says, without its secret.
#[uniffi::export]
pub fn parse_offer(text: String) -> Result<OfferPreview, FfiError> {
    ring::preview(&text)
}

/// `text` as a Terminal name would be saved (trimmed), or `InvalidName` with why not: the
/// shared rules of ottiri-protocol (`normalize_custom_title`), the ones the Daemon applies.
#[uniffi::export]
pub fn check_terminal_name(text: String) -> Result<String, FfiError> {
    rename::check_name(&text)
}

/// `text` as a Project's name would be kept (trimmed), or `InvalidName` with why not.
#[uniffi::export]
pub fn check_project_name(text: String) -> Result<String, FfiError> {
    projects::check_name(&text)
}

/// Whether `text` is eight Device Code words (the code a machine shows while it waits to
/// be added). `Ring { code }`: `invalid_code` (not eight words) or `unknown_word`. Never
/// echoes the words.
/// `text` as a Startup Parameter would be stored (trimmed), or `InvalidParameter` with why
/// not (`empty`, `too-long`, `control`): the shared rules of ottiri-protocol, the ones the
/// Daemon applies first. The rules per agent stay on the Host.
#[uniffi::export]
pub fn check_startup_parameter(text: String) -> Result<String, FfiError> {
    control::check_parameter(&text)
}

#[uniffi::export]
pub fn check_device_code(text: String) -> Result<(), FfiError> {
    let text = zeroize::Zeroizing::new(text);
    ring::check_code(&text)
}

/// This phone's Ring. One owner per store directory in a process: opening the same
/// directory again returns the same owner with the new listener (the old one is never called
/// again).
#[derive(uniffi::Object)]
pub struct RingHandle {
    core: Arc<ring::Core>,
    /// This attachment; `dispose` from a superseded one does nothing.
    lease: u64,
    disposed: std::sync::atomic::AtomicBool,
}

#[uniffi::export]
impl RingHandle {
    /// Opens the store in `data_dir` (app-private) with the push directory `push_dir` (the
    /// directory the push opener shares: the App Group container's on iOS). No network, no
    /// keystore.
    #[uniffi::constructor]
    pub fn open(
        data_dir: String,
        push_dir: String,
        listener: Arc<dyn RingListener>,
    ) -> Result<Arc<Self>, FfiError> {
        Self::open_with(
            Config::with_push_dir(PathBuf::from(data_dir), PathBuf::from(push_dir)),
            listener,
        )
    }

    pub fn status(&self) -> DeviceStatus {
        self.core.status()
    }

    pub fn snapshot(&self) -> RingSnapshot {
        self.core.snapshot()
    }

    /// Pairs with the Desktop whose pairing code (the QR text, `osp1.…`) this is, as a
    /// `mobile` named `device_name`.
    pub async fn pair(&self, offer: String, device_name: String) -> Result<RingSummary, FfiError> {
        self.core
            .pair(self.lease, offer, device_name)?
            .await
            .map_err(FfiError::internal)?
    }

    /// Stops a pairing in flight; it fails with `Pairing { code: "cancelled" }`.
    pub fn cancel_pairing(&self) {
        self.core.cancel_pairing(self.lease);
    }

    /// Unwraps the keys and connects to the Relay. Returns once the connection is started;
    /// the snapshot follows it.
    pub async fn connect(&self) -> Result<(), FfiError> {
        self.core.connect().await.map_err(FfiError::internal)?
    }

    /// The person asks for the newest state: retries now what waits, and connects again what no
    /// longer answers. Resolves when that is over, after 10 s at the latest, and never fails:
    /// the snapshot says what came of it. Does nothing while disconnected.
    pub async fn refresh(&self) {
        let _ = self.core.refresh().await;
    }

    /// Says goodbye to the Relay and drops the keys from memory (the app went to the
    /// background).
    pub async fn disconnect(&self) {
        let _ = self.core.disconnect().await;
    }

    /// Adds the machine showing these eight Device Code words to the Ring (this phone
    /// approves; the machine confirms nothing). The app asks for a fresh confirmation by
    /// the owner first. Needs the Relay connection: `Ring { code: "offline" }` sends
    /// nothing. One Ring change at a time (`busy`). `uncertain`: sent without an answer; it
    /// is settled by itself (the snapshot's `pending`), never sent again as a new change.
    pub async fn approve_device_code(&self, code: String) -> Result<ApprovedView, FfiError> {
        self.core
            .approve_device_code(code)?
            .await
            .map_err(FfiError::internal)?
    }

    /// Stops a Ring change before it publishes (`cancelled`); after that it settles.
    pub fn cancel_approval(&self) {
        self.core.cancel_approval();
    }

    /// Removes one enrollment unit (a machine, a phone, this phone itself) from the Ring.
    /// The app asks for a fresh confirmation by the owner first. Offline: `Ring { code:
    /// "offline" }`, nothing sent or queued. Removing this phone sets its membership aside
    /// (status Unpaired without a notice; the next pairing makes new keys).
    pub async fn remove_machine(&self, enrollment_id: String) -> Result<(), FfiError> {
        self.core
            .remove_machine(enrollment_id)?
            .await
            .map_err(FfiError::internal)?
    }

    /// Try again: checks the pending Ring change, this phone's interrupted join and a
    /// refused connection now. Never sends a change again.
    pub fn check_pending(&self) {
        self.core.check_pending();
    }

    /// The snapshot's `outcome` was shown.
    pub fn dismiss_outcome(&self) {
        self.core.dismiss_outcome();
    }

    /// Forgets the Ring on this phone: the files and the hardware key. It stays in the
    /// Roster (Remove on this phone's row takes it out); only for a phone whose keys are
    /// unusable. The Hosts it can reach are told to stop pushing
    /// first (at most 2 s); the push snapshot and the seal key go too.
    pub async fn forget(&self) -> Result<(), FfiError> {
        self.core.forget().await.map_err(FfiError::internal)?
    }

    /// The app became active (`true`) or resigned it (`false`, iOS `inactive`): the Relay
    /// holds the Ring's pushes back only while a phone is in front. Never blocks.
    pub fn set_foreground(&self, foreground: bool) {
        self.core.set_foreground(foreground);
    }

    /// What a push sync starts from: the Ring, this phone's identity, the enrollment's
    /// revision, the registration and the triggers.
    pub fn push_state(&self) -> PushStateView {
        push::state(&self.core)
    }

    /// What pushes: an agent that needs you, one that finished its turn, one that asks for
    /// access (all on by default). Resolves once written, then every Ready `push` Host is
    /// registered again. `NotPaired` without a Ring, `Storage` when the write failed.
    pub async fn set_push_triggers(
        &self,
        needs_you: bool,
        finished: bool,
        asks_access: bool,
    ) -> Result<(), FfiError> {
        self.core
            .enqueue(move |core| push::set_triggers(core, needs_you, finished, asks_access))
            .await
            .map_err(FfiError::internal)?
    }

    /// Whether a notification shows what an agent wrote ("Messages from agents", on by default).
    /// Resolves once written. `NotPaired` without a Ring, `Storage` when the write failed.
    pub async fn set_agent_words(&self, on: bool) -> Result<(), FfiError> {
        self.core
            .enqueue(move |core| push::set_agent_words(core, on))
            .await
            .map_err(FfiError::internal)?
    }

    /// The user saw this notice of a session; `done`: what the agent needed is dealt with. It
    /// counts here at once and goes to the Host now or with the next connection.
    pub fn notice_seen(
        &self,
        host_sign_key: String,
        terminal_id: String,
        notice: String,
        done: bool,
    ) {
        notices::seen(&self.core, &host_sign_key, &terminal_id, &notice, done);
    }

    /// Commits the Push Gateway's answer: the push blob `blob` (expiring at `expires_at_s`)
    /// for the device token whose digest is `token_digest`, and the notification templates.
    /// Makes a seal when there is none, writes the push snapshot and registers with every
    /// Ready `push` Host. `Stale { reason: "enrollment" }` (nothing written) unless `ring_id`,
    /// `identity` and `revision` are still those of [`RingHandle::push_state`].
    #[allow(clippy::too_many_arguments)]
    pub async fn set_push_enrollment(
        &self,
        ring_id: String,
        identity: String,
        revision: u64,
        blob: String,
        expires_at_s: u64,
        token_digest: String,
        texts: PushTexts,
    ) -> Result<(), FfiError> {
        self.core
            .enqueue(move |core| {
                push::set_enrollment(
                    core,
                    &ring_id,
                    &identity,
                    revision,
                    blob,
                    expires_at_s,
                    token_digest,
                    texts,
                )
            })
            .await
            .map_err(FfiError::internal)?
    }

    /// Turns push off on this phone (no OS permission): `push.unregister` to the Ready
    /// Hosts, then the registration, the snapshot and the seals go.
    pub async fn clear_push_enrollment(&self) -> Result<(), FfiError> {
        self.core
            .enqueue(push::clear_enrollment)
            .await
            .map_err(FfiError::internal)?
    }

    /// What the notification with tap handle `handle` opens, once, and only while its
    /// enrollment is current. `None` for a handle this phone did not make.
    pub fn take_push_tap(&self, handle: String) -> Option<PushTapView> {
        push::take_tap(&self.core, &handle)
    }

    /// Local-only read of the observed completion UUID (and the status time, 0 without
    /// one). Core validates against the current/last-known list; never sends to a Host.
    pub fn mark_read(
        &self,
        host_sign_key: String,
        terminal_id: String,
        status_at_ms: u64,
        completion_id: Option<String>,
    ) {
        self.core
            .mark_read(&host_sign_key, &terminal_id, status_at_ms, completion_id);
    }

    /// A genuine unsent native insertion; no text, resize, persistence or reconnect retry.
    pub async fn acknowledge_input(
        &self,
        host_sign_key: String,
        terminal_id: String,
        completion_id: String,
        session_epoch: u64,
    ) -> Result<(), FfiError> {
        attention::acknowledge_input(
            self.core.clone(),
            host_sign_key,
            terminal_id,
            completion_id,
            session_epoch,
        )
        .await
    }

    /// Opens the conversation of agent Terminal `terminal_id` of Host `host_sign_key` (the
    /// Chat View). Never blocks: the listener gets its state and, once the Host's session is
    /// Ready, the newest page (`Reset`) and then every new entry (`Append`). It keeps
    /// following across sessions (the next session sends a `Reset`) until `close`.
    pub fn open_chat(
        &self,
        host_sign_key: String,
        terminal_id: String,
        listener: Arc<dyn ChatListener>,
    ) -> Result<Arc<ChatHandle>, FfiError> {
        let host = ottiri_protocol::ring::SignKey::parse(&host_sign_key)
            .map_err(|_| FfiError::internal("not a Host key"))?;
        let terminal: uuid::Uuid = terminal_id
            .parse()
            .map_err(|_| FfiError::internal("not a Terminal id"))?;
        let watch = self.core.chats.open(host, terminal, listener);
        Ok(Arc::new(ChatHandle {
            core: Arc::downgrade(&self.core),
            watch,
        }))
    }

    /// The Projects Host `host_sign_key` can start a new chat in (its Claude Code and Codex
    /// history), the most recently used first. Needs the Host's session to be Ready.
    pub async fn list_projects(&self, host_sign_key: String) -> Result<Vec<ProjectView>, FfiError> {
        newchat::list_projects(self.core.clone(), host_sign_key).await
    }

    /// Starts `agent` (`claude` or `codex`) in Project `cwd` of Host `host_sign_key` with
    /// `first_message`; returns the new Terminal's id. Needs the Host's `term.first-message`.
    /// `project`: the Project a person chose (its id; empty: none), which needs the Host's
    /// `projects`; without it the chat follows its folder.
    /// `role`: the role its agent gets ([`RingSnapshot::roles`]), which needs the Host's `roles`.
    /// An error with `is_indeterminate` means the chat may have started: check the Inbox.
    #[allow(clippy::too_many_arguments)]
    pub async fn start_chat(
        &self,
        host_sign_key: String,
        cwd: String,
        agent: String,
        first_message: String,
        project_name: String,
        project: Option<String>,
        role: Option<String>,
    ) -> Result<String, FfiError> {
        newchat::start_chat(
            self.core.clone(),
            host_sign_key,
            cwd,
            agent,
            first_message,
            project_name,
            project,
            role,
        )
        .await
    }

    /// Closes Terminal `terminal_id` of Host `host_sign_key` on every computer (an ended one
    /// is removed). An error with `is_indeterminate` means it may have closed: the next list
    /// shows it.
    ///
    /// `session_epoch`: the Host's `session_epoch` the user confirmed in. A request goes out
    /// only on that session, for a Terminal its current list has; otherwise `Stale` and
    /// nothing is sent.
    ///
    /// `persistent`: the user confirmed that this ends a persistent Terminal. Without it the
    /// Host refuses to close one. Needs the Host's `term.persistent`.
    pub async fn close_terminal(
        &self,
        host_sign_key: String,
        terminal_id: String,
        persistent: bool,
        session_epoch: u64,
    ) -> Result<(), FfiError> {
        let core = self.core.clone();
        control::close_terminal(core, host_sign_key, terminal_id, persistent, session_epoch).await
    }

    /// Marks a Terminal as persistent on every device (closing it then needs its own
    /// confirmation), or removes the mark. Needs the Host's `term.persistent`.
    /// `session_epoch` as for [`RingHandle::close_terminal`].
    pub async fn persist_terminal(
        &self,
        host_sign_key: String,
        terminal_id: String,
        on: bool,
        session_epoch: u64,
    ) -> Result<(), FfiError> {
        let core = self.core.clone();
        control::persist_terminal(core, host_sign_key, terminal_id, on, session_epoch).await
    }

    /// Puts a Terminal into Project `project` (its id; empty: none) on every device. The Host
    /// learns the Project first, and a deleted one is there again. Needs the Host's `projects`.
    /// `session_epoch` as for [`RingHandle::close_terminal`].
    pub async fn move_terminal(
        &self,
        host_sign_key: String,
        terminal_id: String,
        project: String,
        session_epoch: u64,
    ) -> Result<(), FfiError> {
        let core = self.core.clone();
        projects::move_terminal(core, host_sign_key, terminal_id, project, session_epoch).await
    }

    /// Gives a Terminal's agent role `role` (its id; empty: none) on every device. The Host learns
    /// the role first. Needs the Host's `roles`.
    /// `session_epoch` as for [`RingHandle::close_terminal`].
    pub async fn set_role(
        &self,
        host_sign_key: String,
        terminal_id: String,
        role: String,
        session_epoch: u64,
    ) -> Result<(), FfiError> {
        let core = self.core.clone();
        roles::give(core, host_sign_key, terminal_id, role, session_epoch).await
    }

    /// The Project each of `folders` (at most 200) on Host `host_sign_key` suggests, in their
    /// order. Needs the Host's `projects`.
    pub async fn projects_at(
        &self,
        host_sign_key: String,
        folders: Vec<String>,
    ) -> Result<Vec<Option<NamedProject>>, FfiError> {
        projects::projects_at(self.core.clone(), host_sign_key, folders).await
    }

    /// A new Project called `name`; its id. This and the changes below are done on this phone at
    /// once, and each Host gets them as soon as it is connected.
    pub fn create_project(&self, name: String) -> Result<String, FfiError> {
        projects::create(&self.core, &name)
    }

    pub fn rename_project(&self, project: String, name: String) -> Result<(), FfiError> {
        let name = projects::check_name(&name)?;
        projects::change(&self.core, |list, now| list.rename(&project, &name, now))
    }

    /// `project` becomes a part of `into`.
    pub fn join_project(&self, project: String, into: String) -> Result<(), FfiError> {
        projects::change(&self.core, |list, now| list.join(&project, &into, now))
    }

    /// `part` ([`ProjectInfo::parts`]) is on its own again.
    pub fn separate_project(&self, part: String) -> Result<(), FfiError> {
        projects::change(&self.core, |list, now| list.separate(&part, now))
    }

    /// Whether the agents of `project` may message each other.
    pub fn let_project_communicate(&self, project: String, on: bool) -> Result<(), FfiError> {
        projects::change(&self.core, |list, now| list.set_talk(&project, on, now))
    }

    /// Whether the project manager of `project` may answer the permission prompts of the sessions
    /// that it started.
    pub fn let_manager_answer(&self, project: String, on: bool) -> Result<(), FfiError> {
        projects::change(&self.core, |list, now| list.set_answers(&project, on, now))
    }

    /// Its Terminals stay and have no Project.
    pub fn delete_project(&self, project: String) -> Result<(), FfiError> {
        projects::change(&self.core, |list, now| list.delete(&project, now))
    }

    /// Restarts agent Terminal `terminal_id` of Host `host_sign_key` with skip-permissions
    /// set to `skip_permissions`, resuming its session. Needs the Host's `term.relaunch`.
    /// `false`: the Terminal already had that value and nothing restarted. An error with
    /// `is_indeterminate` means it may have restarted: the next list shows the value.
    /// `session_epoch` as for [`RingHandle::close_terminal`] (the Terminal must also be one a
    /// Relaunch can restart).
    pub async fn relaunch_terminal(
        &self,
        host_sign_key: String,
        terminal_id: String,
        skip_permissions: bool,
        session_epoch: u64,
    ) -> Result<bool, FfiError> {
        control::relaunch_terminal(
            self.core.clone(),
            host_sign_key,
            terminal_id,
            skip_permissions,
            session_epoch,
        )
        .await
    }

    /// Relaunches agent Terminal `terminal_id` of Host `host_sign_key` with exactly
    /// `parameters` as its Startup Parameters (`[]` clears them), resuming its session;
    /// skip-permissions stays. Any direct agent with a session, also an ended Terminal (it
    /// starts again). `false`: nothing changed. `InvalidParameter`: an entry breaks the shared
    /// rules, nothing sent. `ParameterRefused`: the Daemon refused one entry and changed
    /// nothing. `Indeterminate` (`ended`, `timeout`: no answer; `not-durable`: relaunched but
    /// not confirmed saved): the next list shows the parameters. `Timeout`: it waited past
    /// its short send deadline, nothing sent.
    ///
    /// `agent_session`: the Terminal's agent session the user confirmed for, and
    /// `session_epoch` as for [`RingHandle::close_terminal`]: otherwise `Stale`, nothing sent.
    /// `op`: from [`RingHandle::begin_startup_parameters`], for
    /// [`RingHandle::cancel_startup_parameters`]; an id not begun is an `Internal` error.
    pub async fn apply_startup_parameters(
        &self,
        host_sign_key: String,
        terminal_id: String,
        parameters: Vec<String>,
        agent_session: String,
        session_epoch: u64,
        op: u64,
    ) -> Result<bool, FfiError> {
        control::apply_startup_parameters(
            self.core.clone(),
            host_sign_key,
            terminal_id,
            parameters,
            agent_session,
            session_epoch,
            op,
        )
        .await
    }

    /// Withdraws [`RingHandle::apply_startup_parameters`] call `op` (the sheet closed, the App
    /// lock, the app left the foreground). True: withdrawn before the send: a call not started
    /// yet never sends, and one still queued for the session's writer is never written; it ends
    /// with `Stale { cancelled }`. False: it went out already (the next list shows what
    /// happened), or the call has ended.
    pub fn cancel_startup_parameters(&self, op: u64) -> bool {
        control::cancel_apply(&self.core, op)
    }

    /// A new id for one [`RingHandle::apply_startup_parameters`] call, registered at once:
    /// a [`RingHandle::cancel_startup_parameters`] from now on is kept until that call
    /// consumes it.
    pub fn begin_startup_parameters(&self) -> u64 {
        control::begin_apply(&self.core)
    }

    /// Offers `entries` for `agent` (the typed entries of an Apply), each one not offered yet,
    /// in order. Resolves once written. `NotPaired` without a Ring, `Storage` when the write
    /// failed. Never sent anywhere.
    pub async fn add_offered_parameters(
        &self,
        agent: String,
        entries: Vec<String>,
    ) -> Result<(), FfiError> {
        self.core
            .add_offered_parameters(agent, entries)
            .await
            .map_err(FfiError::internal)?
    }

    /// Removes `entry` from the Startup Parameters offered for `agent`. `false`: a Terminal of
    /// that agent in a Host's list holds it now, nothing changed. `NotPaired`, `Storage` as
    /// for [`RingHandle::add_offered_parameters`].
    pub async fn remove_offered_parameter(
        &self,
        agent: String,
        entry: String,
    ) -> Result<bool, FfiError> {
        self.core
            .remove_offered_parameter(agent, entry)
            .await
            .map_err(FfiError::internal)?
    }

    /// Renames Terminal `terminal_id` of Host `host_sign_key` to `name`, or restores its
    /// automatic name (`None`), on every computer and phone. Needs the Host's
    /// `term.custom-title.mobile` (else `Unsupported`, nothing sent). `InvalidName`: the name
    /// breaks the shared rules ([`check_terminal_name`]). `Ok`: the Daemon saved it; the new
    /// name shows when the Terminal list carries it. `Indeterminate` (`not-durable`: saved but
    /// not confirmed on disk; `ended`, `timeout`: no answer): check the list before retrying.
    /// `session_epoch` as for [`RingHandle::close_terminal`].
    pub async fn rename_terminal(
        &self,
        host_sign_key: String,
        terminal_id: String,
        name: Option<String>,
        session_epoch: u64,
    ) -> Result<(), FfiError> {
        rename::rename_terminal(
            self.core.clone(),
            host_sign_key,
            terminal_id,
            name,
            session_epoch,
        )
        .await
    }

    /// Changes the rights of agent Terminal `holder_id` of Host `host_sign_key` by exactly
    /// `change` (Agent access). The app asks for a fresh confirmation of an
    /// enabling change first, then takes `op` ([`RingHandle::begin_rights_change`]) and calls
    /// this once. `basis`: the session and rights revision the change was confirmed against;
    /// if either moved, or the holder, the target or the request is no longer as the change
    /// expects, it is `Stale` (`session`, `rights`, `terminal`, `target`, `request`) and
    /// nothing is sent. `Stale { cancelled }`: withdrawn ([`RingHandle::cancel_rights_change`],
    /// or the app left the foreground); `Stale { used }`: `op` already sent a change.
    /// `Unsupported`: the Host lacks `agent.control` or `term.rights.mobile`. `Rights { code }`:
    /// the Daemon refused it (`already_held`, `limit_reached`, `not_found`, `unknown_terminal`,
    /// `self_target`, `not_agent`, `remote_unsupported`, `bad_request`, …); `Timeout`: it waited
    /// past its short send deadline, nothing sent; `Indeterminate`: sent without an answer.
    /// `Ok`: the holder's rights after the change (the list shows it too).
    pub async fn change_rights(
        &self,
        host_sign_key: String,
        holder_id: String,
        change: RightsChangeView,
        basis: RightsBasis,
        op: u64,
    ) -> Result<RightsView, FfiError> {
        rights::change_rights(
            self.core.clone(),
            host_sign_key,
            holder_id,
            change,
            basis,
            op,
        )
        .await
    }

    /// A confirmation token for one [`RingHandle::change_rights`] call of exactly `change`
    /// to `holder_id` on `host_sign_key`, minted by the app's confirmation step after the
    /// person confirmed that change; the call consumes it (single use) and refuses any
    /// other change (`Stale { mismatch }`). A [`RingHandle::cancel_rights_change`] from now
    /// on is kept until the call takes it. The Rust state fence and this token prove the
    /// app's gate let this exact change through once, against the state it showed; they are
    /// not proof of a biometric check, which is the app's alone.
    pub fn begin_rights_change(
        &self,
        host_sign_key: String,
        holder_id: String,
        change: RightsChangeView,
    ) -> u64 {
        rights::begin(&self.core, &host_sign_key, &holder_id, &change)
    }

    /// Withdraws [`RingHandle::change_rights`] call `op` (the App lock, the app left the
    /// foreground, the sheet closed). True: it is never written. False: it went out already
    /// (the next list shows what happened), or the call has ended.
    pub fn cancel_rights_change(&self, op: u64) -> bool {
        rights::cancel(&self.core, op)
    }

    /// Answers Permission Prompt `prompt_id` of agent Terminal `terminal_id` of Host
    /// `host_sign_key` with its option `option` (0-based): the Daemon types that option's key,
    /// without taking the Terminal's size. Needs the Host's `agent.prompt`.
    /// `AlreadyAnswered`: the prompt is no longer the one shown (answered or typed at first,
    /// or gone), nothing was typed. An error with `is_indeterminate` means the key may have
    /// been typed: the next list shows it. `session_epoch` as for
    /// [`RingHandle::close_terminal`]; a prompt or option the current list does not show is
    /// `AlreadyAnswered` without sending anything.
    pub async fn answer_prompt(
        &self,
        host_sign_key: String,
        terminal_id: String,
        prompt_id: u64,
        option: u32,
        session_epoch: u64,
    ) -> Result<AnswerOutcome, FfiError> {
        prompt::answer_prompt(
            self.core.clone(),
            host_sign_key,
            terminal_id,
            prompt_id,
            option,
            session_epoch,
        )
        .await
    }

    /// Stops the turn that agent Terminal `terminal_id` of Host `host_sign_key` works on since
    /// `status_at_ms` (its listed stamp): the Daemon types Esc, without taking the Terminal's
    /// size. Needs the Host's `term.stop`. `session_epoch` as for
    /// [`RingHandle::close_terminal`].
    pub async fn stop_agent(
        &self,
        host_sign_key: String,
        terminal_id: String,
        status_at_ms: u64,
        session_epoch: u64,
    ) -> Result<StopOutcome, FfiError> {
        stop::stop_agent(
            self.core.clone(),
            host_sign_key,
            terminal_id,
            status_at_ms,
            session_epoch,
        )
        .await
    }

    /// The skills and own commands that the agent of Terminal `terminal_id` offers, for the
    /// completion of a reply. Needs the Host's `term.commands`.
    pub async fn agent_commands(
        &self,
        host_sign_key: String,
        terminal_id: String,
    ) -> Result<Vec<AgentCommandView>, FfiError> {
        commands::agent_commands(self.core.clone(), host_sign_key, terminal_id).await
    }

    /// Replies to agent Terminal `terminal_id` of Host `host_sign_key` from the Chat View:
    /// the Daemon holds the reply until the agent's chat composer shows,
    /// then types `text` as one bracketed paste, then Enter, without taking the Terminal's
    /// size. Needs the Host's `term.submit`. `reply_id`: this attempt's own id
    /// ([`new_reply_id`]; a retry gets a new one). `progress` hears `Queued` and `Typing`
    /// while the reply waits, also across a new session of the Host.
    ///
    /// `Ok`: paste and Enter were typed. `InvalidReply`: the text breaks the shared rules
    /// (blank, over 16 KiB, control characters), nothing was sent. `ReplyRefused`: nothing
    /// was typed; `returned: false` when refused at once (`needs-you`, `queue-full`, …),
    /// `returned: true` when it waited and came back (`needs-you`, `ended`, `expired`,
    /// `not-ready`, `cancelled`, `stopping`, …). An error with `is_indeterminate` means the
    /// reply may be in the agent's composer or typed (`unconfirmed`, `unknown`, `ended`,
    /// `timeout`): check the conversation before sending again. `session_epoch` as for
    /// [`RingHandle::close_terminal`].
    ///
    /// `photo_jpeg_b64`: a photo to send with it, standard base64 of a JPEG of at most
    /// 2 MiB once its metadata is stripped here; then `text` may be blank, and the Host needs
    /// `term.submit-files` too. The photo is uploaded into the Daemon's drop directory and its
    /// path typed before the text. `InvalidReply` `photo` or `photo-too-large`: nothing was
    /// sent. An upload that gets no answer is `HostOffline` or `Timeout`: nothing was typed.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_reply(
        &self,
        host_sign_key: String,
        terminal_id: String,
        text: String,
        photo_jpeg_b64: Option<String>,
        session_epoch: u64,
        handled_completion_id: Option<String>,
        reply_id: String,
        progress: Arc<dyn ReplyListener>,
    ) -> Result<(), FfiError> {
        reply::send_reply(
            self.core.clone(),
            self.lease,
            host_sign_key,
            terminal_id,
            text,
            photo_jpeg_b64,
            session_epoch,
            handled_completion_id,
            reply_id,
            progress,
        )
        .await
    }

    /// Takes Chat View reply `reply_id` to Terminal `terminal_id` of Host `host_sign_key`
    /// back while it is still queued on the Host. True: taken back (now or before), nothing
    /// will be typed (its `send_reply` ends `ReplyRefused { cancelled }`); false: it is being
    /// typed or has another outcome, which its `send_reply` gets. Needs the Host's `term.submit`
    /// and a Ready session.
    pub async fn cancel_reply(
        &self,
        host_sign_key: String,
        terminal_id: String,
        reply_id: String,
    ) -> Result<bool, FfiError> {
        reply::cancel_reply(self.core.clone(), host_sign_key, terminal_id, reply_id).await
    }

    /// One page of Project `cwd`'s past sessions on Host `host_sign_key` (Claude Code and
    /// Codex), newest first, starting after `before` (`None`: the newest). Needs the Host's
    /// `project.sessions`. In memory only: never written to this phone's disk.
    pub async fn list_past_sessions(
        &self,
        host_sign_key: String,
        cwd: String,
        before: Option<PastSessionsCursorView>,
    ) -> Result<PastSessionsPageView, FfiError> {
        history::list_past_sessions(self.core.clone(), host_sign_key, cwd, before).await
    }

    /// Fetches Artifact `id` of Host `host_sign_key` and answers the address that shows it: on
    /// this phone, for the WebView only, and it works once. Needs the Host's `artifact`. A
    /// deleted Artifact, or one of a session that is closed, answers `Daemon`.
    pub async fn open_artifact(
        &self,
        host_sign_key: String,
        id: String,
    ) -> Result<String, FfiError> {
        artifact::open(self.core.clone(), host_sign_key, id).await
    }

    /// How far Artifact `id` is while [`RingHandle::open_artifact`] or its page gets it. `None`:
    /// it is not on its way. `host_name` is used in the words.
    pub fn artifact_progress(
        &self,
        host_sign_key: String,
        id: String,
        host_name: String,
    ) -> Option<artifact::ArtifactProgressView> {
        artifact::progress(&self.core, &host_sign_key, &id, &host_name)
    }

    /// Get no more of Artifact `id`: its [`RingHandle::open_artifact`] fails. It can be opened
    /// again at once.
    pub fn stop_artifact(&self, host_sign_key: String, id: String) {
        artifact::stop(&self.core, &host_sign_key, &id);
    }

    /// Takes the notice of version `version` of Artifact `id` away, on every device. Only for
    /// one that is `unseen`.
    pub async fn dismiss_artifact(
        &self,
        host_sign_key: String,
        id: String,
        version: u32,
    ) -> Result<(), FfiError> {
        artifact::seen(self.core.clone(), host_sign_key, id, version).await
    }

    /// Deletes Artifact `id` on Host `host_sign_key`, for every device.
    pub async fn delete_artifact(&self, host_sign_key: String, id: String) -> Result<(), FfiError> {
        artifact::delete(self.core.clone(), host_sign_key, id).await
    }

    /// What Host `host_sign_key`'s Daemon reads about agent-subscription usage (`read`), as
    /// the JSON it answered. Needs the Host's session to be Ready. An older Daemon that does
    /// not allow it for a phone answers with an error (`Daemon`).
    pub async fn read_usage(
        &self,
        host_sign_key: String,
        read: UsageRead,
    ) -> Result<String, FfiError> {
        usage::read_usage(self.core.clone(), host_sign_key, read).await
    }

    /// Resumes past session `session_id` of `agent` (`claude` or `codex`) in Project `cwd`
    /// of Host `host_sign_key`, in a new agent Terminal titled `title` ("Resumed chat" when
    /// blank). When the Host's current list has it open already (the same agent and session,
    /// not ended), that Terminal (`existing`) and nothing is sent. `Stale { reason: "list" }`:
    /// the Host's session has not listed its Terminals yet; nothing was sent. An error with
    /// `is_indeterminate` means it may have started: check the Inbox.
    #[allow(clippy::too_many_arguments)]
    pub async fn resume_session(
        &self,
        host_sign_key: String,
        cwd: String,
        agent: String,
        session_id: String,
        title: String,
        project_name: String,
    ) -> Result<ResumeOutcome, FfiError> {
        history::resume_session(
            self.core.clone(),
            host_sign_key,
            cwd,
            agent,
            session_id,
            title,
            project_name,
        )
        .await
    }

    /// The starred Projects, oldest first (`prefs.json`; never sent anywhere).
    pub fn favourites(&self) -> Vec<FavouriteView> {
        self.core.favourites()
    }

    /// Stars (`on`) or unstars Project `path` (named `name`) of Host `host_sign_key`; resolves
    /// once written, with the favourites now. Idempotent. `NotPaired` without a Ring (they
    /// go with it), `Internal` past 200, `Storage` when the write failed.
    pub async fn set_favourite(
        &self,
        host_sign_key: String,
        path: String,
        name: String,
        on: bool,
    ) -> Result<Vec<FavouriteView>, FfiError> {
        self.core
            .set_favourite(host_sign_key, path, name, on)
            .await
            .map_err(FfiError::internal)?
    }

    /// The Host the last new chat started on, if any.
    pub fn last_chat_host(&self) -> Option<String> {
        self.core.last_chat_host()
    }

    /// The App lock's timeout in seconds: 300 when none is set (or the file is unreadable).
    pub fn app_lock_after_s(&self) -> u32 {
        self.core.app_lock_after_s()
    }

    /// Sets the App lock's timeout: one of 0, 60, 300, 900 or 3600 seconds. Resolves once it
    /// is written; `NotPaired` without a Ring, `Storage` when the write failed.
    pub async fn set_app_lock_after_s(&self, s: u32) -> Result<(), FfiError> {
        self.core
            .set_app_lock_after_s(s)
            .await
            .map_err(FfiError::internal)?
    }

    /// The Push Gateway's public keys (b64u raw Ed25519, its `/v1/keys` `x` values) that
    /// entitlement tokens are verified with. Until set, no token counts as verified.
    pub fn set_gateway_keys(&self, keys: Vec<String>) -> Result<(), FfiError> {
        self.core.set_gateway_keys(keys)
    }

    /// The Hosted Relay's URL (default: ottiri-protocol's `HOSTED_RELAY_URL`): a Ring whose
    /// Relay has its origin is on the Hosted Relay (`RingSnapshot.relay_hosted`). An invalid
    /// URL matches no Relay.
    pub fn set_hosted_relay_url(&self, url: String) {
        self.core.set_hosted_relay_url(&url);
    }

    /// Puts entitlement token `token` (from the Push Gateway) on the Relay, unless the Relay's
    /// slot already holds one at least as good (`KeptBetter`): a Push token never replaces
    /// a Hosted one, an earlier expiry never a later one. A token that verifies is cached
    /// first (also when not connected: it goes on the next connection). `Invalid` for a token
    /// of another Ring or a malformed one: nothing is sent or kept.
    pub async fn put_entitlement(&self, token: String) -> Result<PutOutcome, FfiError> {
        self.core
            .put_entitlement(token)
            .await
            .map_err(FfiError::internal)?
    }

    /// Builds and signs this phone's registration for the Push Gateway (the body of
    /// `POST /v2/register`, ADR-0010) with its own member key, carrying the Ring's whole
    /// Roster chain. `at` is the current time in Unix seconds. `apns_env` counts only for iOS
    /// with a `device_token`. `Stale { reason: "ring-changed" }` unless this phone's Ring is
    /// `ring_id` and this handle and its generation are still the ones of the call: a Forget,
    /// a new pairing, a verified removal, a disconnect (the app left the foreground) or a
    /// dispose meanwhile yields no registration. `Stale { reason: "not_a_member" }` when this phone is not a Mobile of its newest Roster, `NotPaired`,
    /// `KeysUnavailable` or `Keystore` when the keys cannot be used. Nothing else can be
    /// signed through this call.
    pub async fn gateway_request(
        &self,
        ring_id: String,
        platform: GatewayPlatform,
        device_token: Option<String>,
        apns_env: Option<ApnsEnvironment>,
        at: u64,
        proof: GatewayProof,
    ) -> Result<GatewayRegistration, FfiError> {
        use ottiri_protocol::ring::gateway as gw;
        // The generation is taken first, then the handle is checked: a dispose that completes
        // anywhere after this line either shows in the flag below or has advanced the
        // generation this call carries. A call never adopts a generation from after its own
        // handle's disposal (the lease stays the Core's until the next attach, so it alone
        // would not tell).
        let generation = self.core.generation();
        self.core.hook(Phase::GatewayAdmitting);
        if self.disposed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(FfiError::Stale {
                reason: "ring-changed".into(),
            });
        }
        self.core.hook(Phase::GatewayAdmitted);
        let platform = match platform {
            GatewayPlatform::Ios => gw::Platform::Ios,
            GatewayPlatform::Android => gw::Platform::Android,
        };
        let apns_env = apns_env
            .filter(|_| platform == gw::Platform::Ios && device_token.is_some())
            .map(|e| match e {
                ApnsEnvironment::Production => gw::ApnsEnv::Production,
                ApnsEnvironment::Development => gw::ApnsEnv::Development,
            });
        let req = gw::RegisterRequest {
            platform,
            device_token,
            apns_env,
            at,
            proof: match proof {
                GatewayProof::AppStore { signed_transaction } => {
                    gw::RegisterProof::AppStore { signed_transaction }
                }
                GatewayProof::Play { purchase_token } => gw::RegisterProof::Play { purchase_token },
                GatewayProof::Grant => gw::RegisterProof::Grant,
                GatewayProof::Hosted { token } => gw::RegisterProof::Hosted { token },
            },
        };
        self.core
            .gateway_request(self.lease, generation, ring_id, req)
            .await
            .map_err(FfiError::internal)?
    }

    /// Keeps this phone's own entitlement as the Push Gateway answered the registration that
    /// `sign_key` signed for `ring_id` (`None`: the gateway said there is none): the
    /// snapshot's `own_entitlement`. `Stale { reason: "ring-changed" }` (nothing written) unless
    /// they are still this phone's identity and Ring; `NotPaired` without a Ring.
    pub async fn note_own_entitlement(
        &self,
        ring_id: String,
        sign_key: String,
        entitlement: Option<OwnEntitlement>,
    ) -> Result<(), FfiError> {
        self.core
            .note_own_entitlement(ring_id, sign_key, entitlement)
            .await
            .map_err(FfiError::internal)?
    }

    /// Reads the Ring's Roster chain from its Relay now and takes a newer one (the Push
    /// Gateway answered `roster_stale`). Resolves with the head's version. `Connect` or
    /// `Timeout` when the Relay cannot be reached, `Stale { reason: "not_a_member" }` when
    /// this phone was removed.
    pub async fn refresh_roster(&self) -> Result<u64, FfiError> {
        self.core
            .refresh_roster()
            .await
            .map_err(FfiError::internal)?
    }

    /// Opens the Terminal View of agent Terminal `terminal_id` of Host `host_sign_key`,
    /// closing the one open before. Never blocks: the listener gets `Waiting`, and once the
    /// Host's session is Ready and its Daemon attached this phone, the PTY's size, `Live`
    /// and the output (a replay first). It attaches again after every reconnect until
    /// `close`. Viewing never changes the Terminal's size; the first input claims it.
    pub fn open_live(
        &self,
        host_sign_key: String,
        terminal_id: String,
        listener: Arc<dyn LiveListener>,
    ) -> Result<Arc<LiveTerminal>, FfiError> {
        let host = ottiri_protocol::ring::SignKey::parse(&host_sign_key)
            .map_err(|_| FfiError::internal("not a Host key"))?;
        let terminal: uuid::Uuid = terminal_id
            .parse()
            .map_err(|_| FfiError::internal("not a Terminal id"))?;
        let slot = self.core.lives.open(host, terminal, listener);
        Ok(Arc::new(LiveTerminal {
            core: Arc::downgrade(&self.core),
            slot,
        }))
    }

    /// The app is done with this handle: the listener is never called again and the
    /// connection stops.
    pub fn dispose(&self) {
        self.disposed
            .store(true, std::sync::atomic::Ordering::Release);
        self.core.dispose(self.lease);
    }
}

/// One opened conversation ([`RingHandle::open_chat`]).
#[derive(uniffi::Object)]
pub struct ChatHandle {
    core: std::sync::Weak<ring::Core>,
    watch: u64,
}

#[uniffi::export]
impl ChatHandle {
    /// Asks for the page before everything shown (an `Older` event follows). Never blocks;
    /// ignored while one is on its way, at the start of the conversation and while not live.
    pub fn load_older(&self) {
        if let Some(c) = self.core.upgrade() {
            c.chats.load_older(self.watch);
        }
    }

    /// Stops following: the listener is never called again. Idempotent.
    pub fn close(&self) {
        if let Some(c) = self.core.upgrade() {
            c.chats.close(self.watch);
        }
    }

    /// The person dismissed the notice that an agent's message may still be in the input box:
    /// it is forgotten (every watch of the Terminal gets `AgentSend` with `left_in_input`
    /// false).
    pub fn dismiss_left_in_input(&self) {
        if let Some(c) = self.core.upgrade() {
            c.chats.dismiss_watch_left(self.watch);
        }
    }
}

impl Drop for ChatHandle {
    fn drop(&mut self) {
        self.close();
    }
}

/// The open Terminal View ([`RingHandle::open_live`]).
#[derive(uniffi::Object)]
pub struct LiveTerminal {
    core: std::sync::Weak<ring::Core>,
    slot: u64,
}

#[uniffi::export]
impl LiveTerminal {
    /// Types `data` into the Terminal (keys, text). False when not attached. The first input
    /// makes this phone's size the Terminal's.
    pub fn input(
        &self,
        data: String,
        handled_completion_id: Option<String>,
        session_epoch: u64,
    ) -> bool {
        self.core.upgrade().is_some_and(|c| {
            c.lives
                .input(self.slot, data, handled_completion_id, session_epoch)
        })
    }

    /// The size that fits this phone's screen (2..=1000 each). The Daemon records it and
    /// applies it only once this phone types.
    pub fn resize(&self, cols: u16, rows: u16) {
        if let Some(c) = self.core.upgrade() {
            c.lives.resize(self.slot, cols, rows);
        }
    }

    /// Leaves the Terminal View: the Daemon detaches this phone and the listener is never
    /// called again. Idempotent.
    pub fn close(&self) {
        if let Some(c) = self.core.upgrade() {
            c.lives.close(self.slot);
        }
    }
}

impl Drop for LiveTerminal {
    fn drop(&mut self) {
        self.close();
    }
}

impl RingHandle {
    /// [`RingHandle::open`] with every knob (tests, the dev harness).
    pub fn open_with(cfg: Config, listener: Arc<dyn RingListener>) -> Result<Arc<Self>, FfiError> {
        let (core, lease) = ring::Core::open(cfg, listener)?;
        Ok(Arc::new(RingHandle {
            core,
            lease,
            disposed: std::sync::atomic::AtomicBool::new(false),
        }))
    }

    /// Puts this phone in a Ring without a pairing (tests, on a Relay that takes no
    /// proposals): `enroll` gets this phone's keys and returns the chain that lists them.
    #[cfg(any(test, feature = "test-support"))]
    pub fn enroll_for_tests(
        &self,
        name: &str,
        enroll: impl FnOnce(&ottiri_protocol::ring::DeviceKeys) -> ottiri_protocol::ring::RosterChain
            + Send
            + 'static,
    ) -> Result<(), FfiError> {
        futures_executor_block(self.core.enroll_for_tests(name.to_string(), enroll))
    }

    /// Whether a listener is still called (tests).
    pub fn has_listener(&self) -> bool {
        self.core.has_listener()
    }

    /// Replaces the newest push seal now, as its 30 days would (tests, the dev harness).
    #[doc(hidden)]
    pub fn rotate_push_seal(&self) -> Result<(), FfiError> {
        let rx = self.core.enqueue(move |core| {
            let r = push::ensure_seal(core, None, true).map(|_| ());
            push::reregister_all(core);
            r
        });
        futures_executor_block(rx)
    }

    /// The push directory (tests).
    #[doc(hidden)]
    pub fn push_dir(&self) -> PathBuf {
        self.core.push_dir.path().to_path_buf()
    }

    /// The protocol range offered in later `hello`s (tests: a Daemon that becomes
    /// compatible).
    #[doc(hidden)]
    pub fn set_protocol(&self, r: ottiri_protocol::msg::ProtocolRange) {
        self.core.set_protocol(r);
    }

    /// What the Host worker does when `host_sign_key`'s Daemon refuses this phone: its
    /// Chat View watches are revoked (tests; a refusal needs a Daemon that refuses).
    #[doc(hidden)]
    pub fn revoke_host_chats(&self, host_sign_key: &str) {
        if let Ok(k) = ottiri_protocol::ring::SignKey::parse(host_sign_key) {
            self.core.chats.revoke_host(k);
        }
    }

    /// Fills `host_sign_key`'s session queue with harmless frames until it refuses more
    /// (tests: with `Config::channel_hold` held, a saturated Relay). Returns how many.
    #[doc(hidden)]
    pub fn fill_host_queue(&self, host_sign_key: &str) -> u32 {
        let Ok(k) = ottiri_protocol::ring::SignKey::parse(host_sign_key) else {
            return 0;
        };
        let Some(ch) = self.core.st().hosts.get(&k).and_then(|h| h.channel()) else {
            return 0;
        };
        let filler = ottiri_protocol::msg::ClientMsg::TermDetach {
            terminal: uuid::Uuid::nil(),
        };
        let mut n = 0;
        while ch.send(&filler).is_ok() {
            n += 1;
        }
        n
    }

    /// The pure mapping from a protocol mismatch with a Daemon of `daemon_version` to what
    /// the app shows (tests).
    pub fn mismatch_session(
        ours: ottiri_protocol::msg::ProtocolRange,
        theirs: ottiri_protocol::msg::ProtocolRange,
        daemon_version: String,
    ) -> HostSession {
        hosts::needs_update(
            ottiri_protocol::negotiate::Mismatch { ours, theirs },
            daemon_version,
        )
    }
}

/// Waits for an operation-queue result on this thread (tests).
fn futures_executor_block(
    rx: futures_channel::oneshot::Receiver<Result<(), FfiError>>,
) -> Result<(), FfiError> {
    let mut rx = rx;
    loop {
        match rx.try_recv() {
            Ok(Some(r)) => return r,
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(5)),
            Err(e) => return Err(FfiError::internal(e)),
        }
    }
}
