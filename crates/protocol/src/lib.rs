//! The Desktop ↔ Daemon protocol: framing, messages, version negotiation and request
//! correlation. Sans-IO apart from the blocking `read_frame`/`write_frame` helpers, so any
//! runtime can drive it. With the `ring` feature (on by default) also the [`ring`] module: device
//! keys, the Roster and the Relay protocol; `relay-client` adds the Relay client.

pub mod agent_control;
pub mod agent_updates;
pub mod artifact;
pub mod backoff;
pub mod build;
pub mod correlate;
pub mod diag;
pub mod frame;
pub mod launch;
pub mod link;
pub mod msg;
pub mod negotiate;
pub mod notice;
pub mod notice_text;
pub mod peer;
pub mod projects;
#[cfg(feature = "ring")]
pub mod ring;
pub mod ring_admin;
pub mod roles;
pub mod startup_params;
pub mod terminal_input;
pub mod terminal_meta;
pub mod typing;

pub use launch::LaunchSpec;
use msg::ProtocolRange;

/// Support window (PRD): a Mobile release speaks every protocol version that
/// any Desktop release from the last 12 months could install. The Mobile pins this crate, so
/// raising `PROTOCOL_MIN` (or narrowing the range in any other way) drops older Daemons for the
/// Mobile too: before doing so, check the protocol ranges of the Desktop releases from the last
/// 12 months.
pub const PROTOCOL_MIN: u32 = 1;
pub const PROTOCOL_MAX: u32 = 1;
pub const PROTOCOL: ProtocolRange = ProtocolRange {
    min: PROTOCOL_MIN,
    max: PROTOCOL_MAX,
};
/// Feature gates advertised in `hello` (additive; peers ignore unknown entries). Each is
/// documented at its constant in [`cap`].
pub const CAPABILITIES: &[&str] = &[
    cap::CALL,
    cap::TERM,
    cap::TERM_CUSTOM_TITLE,
    cap::TERM_CUSTOM_TITLE_MOBILE,
    cap::TERM_PERSISTENT,
    cap::TERM_COMPLETION_ATTENTION,
    cap::TERM_ATTENDED,
    cap::TERM_OPEN_URL,
    cap::TERM_SIZE_DESKTOP,
    cap::TERM_RELAUNCH,
    cap::AGENT_STATUS,
    cap::AGENT_LAST_LINE,
    cap::RING,
    cap::PUSH,
    cap::SESSION_STREAM,
    cap::TERM_MOBILE,
    cap::AGENT_PROMPT,
    cap::TERM_FIRST_MESSAGE,
    cap::PROJECT_SESSIONS,
    cap::TERM_OPEN_EXISTING,
    cap::FILE_TRANSFER,
    cap::TERM_SUBMIT,
    cap::TERM_SUBMIT_FILES,
    cap::AGENT_CONTROL,
    cap::AGENT_PEER,
    cap::TERM_RIGHTS_READ,
    cap::TERM_CONTROL_DEBT,
    cap::RING_ADMIN,
    cap::TERM_RIGHTS_MOBILE,
    cap::ARTIFACT,
    cap::TERM_STOP,
    cap::TERM_COMMANDS,
    cap::PROJECTS,
    cap::ROLES,
    cap::MANAGER,
    cap::AGENT_PI,
    cap::NOTICE,
    cap::TYPED,
];

/// The names in [`CAPABILITIES`], so peers gate on a constant instead of a string literal.
pub mod cap {
    /// The Host takes each numbered piece of input once (`typed` of `term.input`) and says which
    /// was the last ([`crate::msg::ClientMsg::TermTyped`], [`crate::typing`]), for a Desktop and a
    /// Mobile.
    pub const TYPED: &str = "term.typed";
    /// Pi does what Claude Code and Codex do: its conversation is read, and it takes messages,
    /// files, commands, a Stop and a first message. From a Mobile: it also lists past sessions
    /// of Pi and formats its notifications.
    pub const AGENT_PI: &str = "agent.pi";
    /// Artifacts ([`crate::artifact`]): `TerminalInfo.artifacts`, and the calls
    /// `artifact_open`, `artifact_read` and `artifact_delete`, for a Desktop and a Mobile. For
    /// one that is `unseen` also `artifact_seen`.
    pub const ARTIFACT: &str = "artifact";
    /// Projects ([`crate::projects`]): the calls `projects_*`, `TerminalInfo.place` and
    /// `TerminalInfo.projects`, and the choice for a Terminal in `term.open` and `term.update`,
    /// for a Desktop and a Mobile.
    pub const PROJECTS: &str = "projects";
    /// Roles ([`crate::roles`]) and the agents of a Project that work together (ADR-0019): `roles`
    /// in the calls `projects_*`, and the role of a Terminal in `term.open` and `term.update`, for a
    /// Desktop and a Mobile.
    pub const ROLES: &str = "roles";
    /// The project manager (ADR-0020): the role [`crate::roles::MANAGER`] in `term.open` and
    /// `term.update`, and `TerminalInfo.quiet`, for a Desktop and a Mobile.
    pub const MANAGER: &str = "project-manager";
    /// `term.stop`: stop the turn an agent works on ([`crate::msg::ClientMsg::TermStop`]), for a
    /// Desktop and a Mobile. Without it no Stop is offered.
    pub const TERM_STOP: &str = "term.stop";
    /// `term.commands`: the skills and own commands an agent offers
    /// ([`crate::msg::ClientMsg::TermCommands`]), for a Desktop and a Mobile.
    pub const TERM_COMMANDS: &str = "term.commands";
    /// `call` requests.
    pub const CALL: &str = "call";
    /// Terminal requests (`term.*`).
    pub const TERM: &str = "term";
    /// Exact transient completion tokens, optional input metadata and `term.input-handled`.
    pub const TERM_COMPLETION_ATTENTION: &str = "term.completion-attention";
    /// `term.attended`: a Desktop reports the Terminals a person is attending on it, as a
    /// lease ([`crate::msg::ClientMsg::TermAttended`]). The Daemon sends no push for a
    /// Terminal while such a lease runs. Without the capability nothing is sent and every
    /// Agent Status change pushes as before.
    pub const TERM_ATTENDED: &str = "term.attended";
    /// `term.open-url` both ways: a program in a Terminal asks, through the Daemon's
    /// `BROWSER` helper on the local socket ([`crate::msg::ClientMsg::TermOpenUrl`]), to open
    /// a link, and the Daemon sends it ([`crate::msg::ServerMsg::TermOpenUrl`]) to the one
    /// Desktop connection attending that Terminal ([`TERM_ATTENDED`]) whose hello lists this
    /// capability. That Desktop opens it with its own opener. Only links that pass
    /// [`crate::link::checked_url`] travel, and the Desktop checks again. Never sent to a
    /// Mobile; without the capability on either side nothing is sent.
    pub const TERM_OPEN_URL: &str = "term.open-url";
    /// `term.size` for Desktops. A Desktop that lists it in its `hello`
    /// gets a `term.size` notice ([`crate::msg::ServerMsg::TermSize`]) whenever the PTY size
    /// of a Terminal it is attached to changes, like a Mobile ([`TERM_MOBILE`]); the attach
    /// `res` (`{exitCode, cols, rows}`) gives the size at attach. A Daemon lists it when it
    /// sends them. The Desktop then shows a Terminal sized by another connection at that
    /// size, scaled to fit, instead of reflowing it. Without it on both sides: no notices,
    /// and a Desktop treats the PTY size as unknown.
    pub const TERM_SIZE_DESKTOP: &str = "term.size.desktop";
    /// A Desktop can move this Ottiri Host to a newer build, with the calls
    /// `host_update_*`. Listed like [`TERM_NATIVE_REPLIES`].
    pub const HOST_UPDATE: &str = "host.update";
    /// This Host keeps its agents up to date: the calls `agent_updates_*`, for a Desktop, and
    /// `TerminalInfo.olderAgent`. Listed like [`TERM_NATIVE_REPLIES`].
    pub const AGENT_UPDATES: &str = "agent.updates";
    /// Followed by the kind of computer the Host was built for, as in
    /// `host.platform.windows-x86_64`. Hosts up to 0.3.18 do not say it.
    pub const HOST_PLATFORM: &str = "host.platform.";
    /// Durable custom-name updates and clears through `term.update` (computer Desktop only).
    /// See [`crate::terminal_meta`] for validation. Success confirms the native atomic-state
    /// save: synced file and atomic replacement, plus parent-directory sync on Unix.
    /// An installed but unconfirmed save returns [`crate::CUSTOM_TITLE_NOT_DURABLE`].
    pub const TERM_CUSTOM_TITLE: &str = "term.custom-title";
    /// A Mobile may rename a Terminal it sees: `term.update` with no session id and `meta`
    /// holding only `customTitle` (string or null), see
    /// [`crate::terminal_meta::is_mobile_custom_title_update`]. Validation, durable save,
    /// errors and the resulting `terminals` broadcast are those of [`TERM_CUSTOM_TITLE`]. Any
    /// other `term.update` from a Mobile, and one for a Terminal it does not see, is refused.
    pub const TERM_CUSTOM_TITLE_MOBILE: &str = "term.custom-title.mobile";
    /// A Terminal can be marked as persistent (`term.update` with
    /// [`crate::terminal_meta::PERSISTENT_KEY`], alone from a Mobile). `term.close` is refused
    /// for it with [`crate::msg::PERSISTENT`]; `term.end-persistent` ends it. Only a person
    /// can set or remove the mark and end such a Terminal.
    pub const TERM_PERSISTENT: &str = "term.persistent";
    /// `term.relaunch`.
    pub const TERM_RELAUNCH: &str = "term.relaunch";
    /// `TerminalInfo.agentStatus`.
    pub const AGENT_STATUS: &str = "agent.status";
    /// `TerminalInfo.lastLine`: the newest text message of an agent Terminal's session.
    pub const AGENT_LAST_LINE: &str = "agent.last-line";
    /// Ring identity and join (Desktop only).
    pub const RING: &str = "ring";
    /// `push.register` and `push.unregister` (from a Mobile).
    pub const PUSH: &str = "push";
    /// `session.subscribe`, `session.page`, `session.unsubscribe` and `session.append`: an
    /// agent Terminal's conversation for the Chat View.
    pub const SESSION_STREAM: &str = "session.stream";
    /// The Mobile's Terminal View: a Mobile's `term.resize` records its size without applying
    /// it, and its `term.input` claims it; `term.size` notices to attached Mobiles; output to a
    /// Mobile paced (at most one frame per Terminal per second, ten per second for three
    /// seconds after its input); the attach `res` carries `{exitCode, cols, rows}`; a Mobile's
    /// attach nudges only when nobody else is attached; a Mobile's replay is a shorter tail;
    /// the size goes back to the last Desktop that held it when an owning Mobile leaves.
    pub const TERM_MOBILE: &str = "term.mobile";
    /// Permission Prompt buttons: `TerminalInfo.permissionPrompt`, the prompt an agent
    /// Terminal shows, read from a screen model of its output; and `term.answer`, which answers
    /// it. The Daemon types the option's key (its index digit) into the Terminal without taking
    /// the Terminal's size. Input that may answer the prompt (anything but focus reports,
    /// cursor-position replies and cursor keys) makes it stale first: an answer to a prompt
    /// someone answered or typed at is refused with `already answered`.
    pub const AGENT_PROMPT: &str = "agent.prompt";
    /// `term.open` takes `firstMessage`: a new Claude Code or Codex chat starts with that
    /// prompt.
    pub const TERM_FIRST_MESSAGE: &str = "term.first-message";
    /// `call get_project_sessions`: one Project's Claude Code and Codex sessions, newest
    /// first, paged (`msg::PastSessionsPage`).
    pub const PROJECT_SESSIONS: &str = "project.sessions";
    /// A Host runs an agent session in at most one live Terminal. A `term.open` that resumes
    /// a session (`LaunchSpec::agent_session`) a listed Terminal runs, is relaunching or
    /// holds unresolved never starts a second agent: with `adoptExisting` it answers that
    /// Terminal (`msg::OpenReply` with `existed: true`), otherwise it is refused with
    /// `msg::SESSION_OPEN`; while that Terminal is closing it is refused with the retryable
    /// `msg::SESSION_CLOSING`. The lookup and the start are one step under the Daemon's lock.
    pub const TERM_OPEN_EXISTING: &str = "term.open-existing";
    /// `term.submit`: a reply from the Chat View, held in the Terminal's reply queue and
    /// typed into the agent's chat composer as one bracketed paste and Enter once a settled
    /// screen shows the composer, never taking the Terminal's size; refused while the agent
    /// needs you, returned when it starts to while the reply waits
    /// (`msg::ClientMsg::TermSubmit`). With it come `term.submit-status`,
    /// `term.submit-cancel` and the `term.submit-state` event; there is
    /// no capability of their own: a Daemon that offers `term.submit` queues.
    pub const TERM_SUBMIT: &str = "term.submit";
    /// `term.submit` takes `files`: photos a Mobile saved with `save_dropped_file` (at most
    /// `msg::MOBILE_DROP_MAX_BYTES`, an image name), typed as their paths before the reply's
    /// text, each its own bracketed paste; the text may then be blank. The drop directory is
    /// private to the Daemon's user and swept of files older than three days.
    pub const TERM_SUBMIT_FILES: &str = "term.submit-files";
    /// Not offered: the SSH bridge (`ottirid connect`) adds it to the hello it relays, so
    /// the Daemon knows the connection comes through the bridge whatever the bridge's file
    /// is called (ADR-0012). Such a connection is never the agent surface.
    pub const LINK_BRIDGED: &str = "link.bridged";
    /// The agent surface (ADR-0012): `agent.op` from `ottirid mcp` on the
    /// local socket, rights per Terminal (`TerminalInfo.rights`) and a Desktop's
    /// `term.rights`.
    pub const AGENT_CONTROL: &str = "agent.control";
    /// A Mobile may change rights with `term.rights` (ADR-0012): every
    /// `change` a Desktop may send, on the Terminals it is shown. The Daemon records the
    /// grantor as `{"kind":"mobile"}`; the biometric confirmation is the app's alone.
    pub const TERM_RIGHTS_MOBILE: &str = "term.rights.mobile";
    /// Listed in a Mobile's hello: the app reads the push status `asks-access`, so its
    /// `push.register` may turn on `triggers.asksAccess`. Never in a Daemon's hello.
    pub const PUSH_ASKS_ACCESS: &str = "push.asks-access";
    /// The Host decides what the user is told ([`crate::notice`]): `TerminalInfo.notices` and
    /// `TerminalInfo.waitsFor`, and `notice.seen`, for a Desktop and a Mobile. Without it a device
    /// decides from the Agent Status.
    pub const NOTICE: &str = "notice";
    /// Listed in a Mobile's hello: the app reads `notice`, `others` and `seen` in a push, and the
    /// push statuses `stopped` and `note`. Never in a Daemon's hello.
    pub const PUSH_NOTICE: &str = "push.notice";
    /// Listed in a Mobile's hello: a push with the status `seen` removes notifications there and
    /// shows none. Never in a Daemon's hello.
    pub const PUSH_SEEN: &str = "push.seen";
    /// Listed in the hello of an agent-surface client (`ottirid mcp`), never
    /// in a Daemon's: the connection carries `agent.op` only, and is sent nothing else.
    pub const AGENT_SURFACE: &str = "agent.surface";
    /// Daemons meet as Peers (ADR-0012): in the hello of every Daemon that serves a
    /// Peer connection (`peer.op`, `peer.forget`, `peer.links`) and takes `ring.control`,
    /// and in the hello of the Peer client a Daemon sends over a session it opened to
    /// another Daemon. A Daemon whose hello lacks it needs an update (`host_needs_update`).
    pub const AGENT_PEER: &str = "agent.peer";
    /// `term.rights.read`: one Terminal's rights as the Daemon holds them now, read under
    /// its registry lock (for a person's client to verify its writes): a Desktop
    /// for any Terminal, a Mobile for the Terminals it sees (without requests).
    pub const TERM_RIGHTS_READ: &str = "term.rights.read";
    /// Control removals owed by the holder's Host (final review): the
    /// `heldControl` of a Desktop's `term.rights.read`, `term.control.removed` and
    /// `term.control.sent`.
    pub const TERM_CONTROL_DEBT: &str = "term.control.debt";
    /// Ring administration by agents: a Daemon that lists it serves the
    /// `ring-*` operations of the agent surface and asks a local Desktop that lists it
    /// (`desktop.ring-admin`, [`crate::ring_admin`]); such a Desktop answers
    /// (`desktop.ring-admin-result`).
    pub const RING_ADMIN: &str = "ring.admin";
    /// The file-transfer `call` methods: `file_stat`, `file_read`, `make_dir` and
    /// `upload_begin`/`upload_chunk`/`upload_commit`/`upload_abort` (Desktop only).
    pub const FILE_TRANSFER: &str = "file.transfer";
}

/// A custom-name snapshot was installed but its durability could not be confirmed.
/// Observed memory follows the installed file; explicit equal-value retries must save again.
pub const CUSTOM_TITLE_NOT_DURABLE: &str = "custom_title_not_durable:";

/// Prefix of a `term.open` error after which the Terminal may still be running: the Daemon
/// could not save it, ended it, and could not confirm in time that its processes are gone.
/// Every other `term.open` error is a refusal (no Terminal exists).
pub const OPEN_INDETERMINATE: &str = "open-indeterminate:";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_admin_cap_listed() {
        assert!(CAPABILITIES.contains(&cap::RING_ADMIN));
        assert_eq!(cap::RING_ADMIN, "ring.admin");
    }

    #[test]
    fn capabilities_include_term_open_url() {
        assert!(CAPABILITIES.contains(&cap::TERM_OPEN_URL));
        assert_eq!(cap::TERM_OPEN_URL, "term.open-url");
    }

    #[test]
    fn capabilities_include_term_custom_title() {
        assert!(CAPABILITIES.contains(&cap::TERM_CUSTOM_TITLE));
        assert!(CAPABILITIES.contains(&"term.custom-title.mobile"));
    }

    #[test]
    fn capabilities_include_term_relaunch() {
        assert!(CAPABILITIES.contains(&"term.relaunch"));
    }

    #[test]
    fn capabilities_include_agent_status() {
        assert!(CAPABILITIES.contains(&"agent.status"));
    }

    #[test]
    fn capabilities_include_agent_last_line() {
        assert!(CAPABILITIES.contains(&"agent.last-line"));
    }

    #[test]
    fn capabilities_include_ring() {
        assert!(CAPABILITIES.contains(&"ring"));
    }

    #[test]
    fn capabilities_include_push() {
        assert!(CAPABILITIES.contains(&"push"));
    }

    #[test]
    fn capabilities_include_session_stream() {
        assert!(CAPABILITIES.contains(&"session.stream"));
    }

    #[test]
    fn capabilities_include_term_mobile() {
        assert!(CAPABILITIES.contains(&"term.mobile"));
    }

    #[test]
    fn capabilities_include_term_first_message() {
        assert!(CAPABILITIES.contains(&"term.first-message"));
    }

    #[test]
    fn capabilities_include_term_open_existing() {
        assert!(CAPABILITIES.contains(&"term.open-existing"));
        assert_eq!(cap::TERM_OPEN_EXISTING, "term.open-existing");
    }

    #[test]
    fn capabilities_include_project_sessions() {
        assert!(CAPABILITIES.contains(&"project.sessions"));
        assert_eq!(cap::PROJECT_SESSIONS, "project.sessions");
    }

    #[test]
    fn capabilities_include_agent_prompt() {
        assert!(CAPABILITIES.contains(&"agent.prompt"));
        assert_eq!(cap::AGENT_PROMPT, "agent.prompt");
    }

    #[test]
    fn capabilities_include_term_submit() {
        assert!(CAPABILITIES.contains(&"term.submit"));
        assert_eq!(cap::TERM_SUBMIT, "term.submit");
    }

    #[test]
    fn capabilities_include_term_submit_files() {
        assert!(CAPABILITIES.contains(&"term.submit-files"));
        assert_eq!(cap::TERM_SUBMIT_FILES, "term.submit-files");
    }
}
