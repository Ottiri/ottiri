//! What the app sees: records and enums with no key material in them. Public keys are b64u
//! strings, times are Unix seconds unless the name says `_ms`.

use crate::caps::HostFeatures;
use ottiri_protocol::agent_control;
use ottiri_protocol::msg::{self, AgentStatus, ProtocolRange, TerminalInfo};
use ottiri_protocol::ring::relay::{LinkState, MemberPresence};
use ottiri_protocol::ring::{Member, Role};
use std::time::Duration;

/// What a pairing code says, shown before the user confirms. No secret.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct OfferPreview {
    pub ring_id: String,
    pub relay_url: String,
    pub desktop_sign_key: String,
    /// Unix seconds; shown only, the Desktop enforces it.
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RingSummary {
    pub ring_id: String,
    pub relay_url: String,
    pub roster_version: u64,
    pub me: MemberView,
}

/// How the key that wraps this phone's private keys is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum KeyProtection {
    StrongBox,
    Tee,
    SecureEnclave,
    Software,
}

impl KeyProtection {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            KeyProtection::StrongBox => "strongbox",
            KeyProtection::Tee => "tee",
            KeyProtection::SecureEnclave => "secure-enclave",
            KeyProtection::Software => "software",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<KeyProtection> {
        [
            KeyProtection::StrongBox,
            KeyProtection::Tee,
            KeyProtection::SecureEnclave,
            KeyProtection::Software,
        ]
        .into_iter()
        .find(|p| p.as_str() == s)
    }
}

#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum DeviceStatus {
    /// Not in a Ring. `notice`: why this phone left one by itself (its verified
    /// removal, or a join that did not happen), until it pairs again. `joining`: this phone's own
    /// interrupted join is being finished against the Relay ("Finishing…"; pairing again
    /// waits for it).
    Unpaired {
        notice: Option<AsideNotice>,
        joining: bool,
    },
    Paired {
        ring: RingSummary,
        protection: KeyProtection,
    },
    /// The wrapped keys are on disk but the hardware key that unwraps them is gone (a
    /// restore to another phone, a reset keystore). Only "reset this phone" and pairing
    /// again help.
    KeysUnavailable { ring: Option<RingSummary> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum RosterRole {
    Desktop,
    Daemon,
    Mobile,
}

impl From<Role> for RosterRole {
    fn from(r: Role) -> Self {
        match r {
            Role::Desktop => RosterRole::Desktop,
            Role::Daemon => RosterRole::Daemon,
            Role::Mobile => RosterRole::Mobile,
        }
    }
}

/// A member's presence, as the Relay reports it.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum PresenceView {
    Online {
        since: Option<u64>,
    },
    NeverConnected,
    /// It said goodbye ("ottiri closed").
    Closed {
        reason: String,
        at: Option<u64>,
    },
    /// It dropped without a goodbye.
    Unreachable {
        at: Option<u64>,
    },
    /// Not connected to the Relay: nothing known.
    Unknown,
}

impl From<&MemberPresence> for PresenceView {
    fn from(p: &MemberPresence) -> Self {
        match p {
            MemberPresence::Online { since, .. } => PresenceView::Online { since: *since },
            MemberPresence::NeverConnected => PresenceView::NeverConnected,
            MemberPresence::Closed { reason, at } => PresenceView::Closed {
                reason: reason.clone(),
                at: *at,
            },
            MemberPresence::Unreachable { at } => PresenceView::Unreachable { at: *at },
        }
    }
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct MemberView {
    pub sign_key: String,
    pub name: String,
    pub role: RosterRole,
    pub presence: PresenceView,
    pub is_me: bool,
}

impl MemberView {
    pub(crate) fn new(m: &Member, presence: PresenceView, is_me: bool) -> Self {
        MemberView {
            sign_key: m.sign_key.to_b64(),
            name: m.name.clone(),
            role: m.role.into(),
            presence,
            is_me,
        }
    }
}

/// The Relay connection.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum Link {
    /// Not connecting (unpaired, or disconnected while in the background).
    Idle,
    Connecting {
        attempt: u32,
    },
    /// `limited`: a Hosted Relay without a Hosted entitlement routes nothing.
    Connected {
        limited: bool,
    },
    Waiting {
        retry_in_ms: u64,
        error: String,
    },
    /// This phone is no longer in the Ring.
    Removed {
        error: String,
    },
    Stopped,
}

impl From<&LinkState> for Link {
    fn from(s: &LinkState) -> Self {
        match s {
            LinkState::Connecting { attempt } => Link::Connecting { attempt: *attempt },
            LinkState::Connected { limited } => Link::Connected { limited: *limited },
            LinkState::Waiting { retry_in, error } => Link::Waiting {
                retry_in_ms: ms(*retry_in),
                error: error.clone(),
            },
            LinkState::Stopped { error: Some(e) } => Link::Removed { error: e.clone() },
            LinkState::Stopped { error: None } => Link::Stopped,
        }
    }
}

pub(crate) fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum UpdateSide {
    /// The app is too old for this Daemon.
    App,
    /// The Daemon is too old for this app.
    Daemon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct Range {
    pub min: u32,
    pub max: u32,
}

impl From<ProtocolRange> for Range {
    fn from(r: ProtocolRange) -> Self {
        Range {
            min: r.min,
            max: r.max,
        }
    }
}

/// This phone's session with one Host's Daemon.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum HostSession {
    /// The Daemon is not online (or the Relay connection is not up).
    Offline,
    Opening,
    Ready,
    /// No common protocol version. Final until the Host reconnects, this phone connects to
    /// the Relay again or the app restarts.
    NeedsUpdate {
        update: UpdateSide,
        ours: Range,
        theirs: Range,
        /// The Ottiri version the Daemon reported in its `hello`.
        daemon_version: String,
    },
    Refused {
        reason: String,
    },
    /// The session failed; it is opened again while the Host is online.
    Failed {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct DaemonInfo {
    pub version: String,
    pub protocol: u32,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum AgentState {
    Working,
    NeedsYou,
    Finished,
    Ended,
}

impl From<AgentStatus> for AgentState {
    fn from(s: AgentStatus) -> Self {
        match s {
            AgentStatus::Working => AgentState::Working,
            AgentStatus::NeedsYou => AgentState::NeedsYou,
            AgentStatus::Finished => AgentState::Finished,
            AgentStatus::Ended => AgentState::Ended,
        }
    }
}

/// Who wrote a Terminal's last line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Speaker {
    User,
    Agent,
}

impl From<msg::Speaker> for Speaker {
    fn from(s: msg::Speaker) -> Self {
        match s {
            msg::Speaker::User => Speaker::User,
            msg::Speaker::Agent => Speaker::Agent,
        }
    }
}

/// The newest user or agent text message of an agent Terminal's session (one line, at most
/// 200 characters), as the Daemon reads it. In memory only: never written to the phone's
/// disk.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct LastLineView {
    pub from: Speaker,
    pub text: String,
    /// A user message the Daemon typed for an agent or `ottirid mcp` (ADR-0012): who sent it.
    pub sender: Option<ChatSenderView>,
    /// How many characters (Unicode scalar values) at the start of `text` the sender line
    /// takes, with the space after it: the app shows `text` without them. `0` without a
    /// sender, or when `text` does not begin with the line.
    pub sender_skip: u32,
}

// ---- Rights per Terminal (ADR-0012) -------------------------------------

/// A Terminal a right names: its id, and the Host it lives on when that is not the Host
/// that listed it (b64u sign key; `None`: the same Host).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TerminalRefView {
    pub host: Option<String>,
    pub terminal: String,
}

impl From<&agent_control::TerminalRef> for TerminalRefView {
    fn from(r: &agent_control::TerminalRef) -> Self {
        TerminalRefView {
            host: r.host.clone(),
            terminal: r.terminal.to_string(),
        }
    }
}

/// Who gave a right.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum GrantorView {
    Desktop,
    Mobile,
    /// A Terminal that holds Control, shown to this phone.
    Terminal {
        terminal: TerminalRefView,
    },
    /// The user on the Host (`ottirid mcp` outside any Terminal).
    User,
    /// A Terminal this phone is not shown: no name, Host or id.
    OtherAgent,
}

impl From<&agent_control::Grantor> for GrantorView {
    fn from(g: &agent_control::Grantor) -> Self {
        use agent_control::Grantor as G;
        match g {
            G::Desktop => GrantorView::Desktop,
            G::Mobile => GrantorView::Mobile,
            G::Terminal { terminal } => GrantorView::Terminal {
                terminal: terminal.into(),
            },
            G::User => GrantorView::User,
            G::OtherAgent => GrantorView::OtherAgent,
        }
    }
}

/// A Link the Terminal holds: it may message `target`, read its conversation and wait for it;
/// `answer_prompts`: also answer its Permission Prompts.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LinkView {
    pub target: TerminalRefView,
    pub answer_prompts: bool,
    pub by: GrantorView,
    pub at_ms: u64,
}

/// A Link to the Terminal, held by `holder`.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct InboundView {
    pub holder: TerminalRefView,
    pub answer_prompts: bool,
    pub by: GrantorView,
    pub at_ms: u64,
}

/// What a request asks for. A Link request without `target` is "pick one": the person picks
/// the Terminal (`target_hint` describes it in the agent's words, when it gave one).
/// `RingRemove`: an agent asks to remove device `device` (its name in the Ring) from the
/// Ring until `expires_at_ms`; a person at a computer gives it, this phone may only decline
/// it (the Daemon refuses its grant, `person_only`). `Other`: a kind this phone does not
/// know (`kind` as the Daemon names it, at most 64 characters): Decline only. Neither is
/// ever read as Control or a Link.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum RequestedRightView {
    Link {
        target: Option<TerminalRefView>,
        target_hint: Option<String>,
        answer_prompts: bool,
    },
    Control,
    RingRemove {
        device: String,
        expires_at_ms: u64,
    },
    Other {
        kind: String,
    },
}

impl From<&agent_control::RequestedRight> for RequestedRightView {
    fn from(r: &agent_control::RequestedRight) -> Self {
        match r {
            agent_control::RequestedRight::Link {
                target,
                target_hint,
                answer_prompts,
            } => RequestedRightView::Link {
                target: target.as_ref().map(Into::into),
                target_hint: target_hint.clone(),
                answer_prompts: *answer_prompts,
            },
            agent_control::RequestedRight::Control => RequestedRightView::Control,
            agent_control::RequestedRight::RingRemove {
                member,
                expires_at_ms,
                ..
            } => RequestedRightView::RingRemove {
                device: member.name.clone(),
                expires_at_ms: *expires_at_ms,
            },
            agent_control::RequestedRight::Other { kind } => {
                RequestedRightView::Other { kind: kind.clone() }
            }
        }
    }
}

/// A pending request of the Terminal: a person gives or declines it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RequestView {
    pub id: String,
    pub right: RequestedRightView,
    pub reason: Option<String>,
    pub at_ms: u64,
}

/// How a request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum RequestStateView {
    Given,
    Declined,
    Expired,
}

/// What came of a given request carried out afterwards (a Ring removal).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum OutcomeStateView {
    Removed,
    Failed,
    Uncertain,
}

/// A given request's outcome: its state, and the error code of a failed one.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OutcomeView {
    pub state: OutcomeStateView,
    pub code: Option<String>,
}

/// A request of the Terminal that has ended (kept a while by the Daemon). `outcome`: what came
/// of a given Ring removal once the computer carried it out (absent while it runs and for
/// other kinds).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AnsweredView {
    pub id: String,
    pub right: RequestedRightView,
    pub state: RequestStateView,
    pub at_ms: u64,
    pub answered_at_ms: u64,
    pub outcome: Option<OutcomeView>,
}

/// A Terminal's rights as the Daemon shows them to this phone (projected: a Terminal this
/// phone is not shown never appears in it).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RightsView {
    pub links: Vec<LinkView>,
    pub inbound: Vec<InboundView>,
    pub control: bool,
    pub requests: Vec<RequestView>,
    pub answered: Vec<AnsweredView>,
}

impl From<&agent_control::TerminalRights> for RightsView {
    fn from(r: &agent_control::TerminalRights) -> Self {
        RightsView {
            links: r
                .links
                .iter()
                .map(|l| LinkView {
                    target: (&l.target).into(),
                    answer_prompts: l.answer_prompts,
                    by: (&l.by).into(),
                    at_ms: l.at_ms,
                })
                .collect(),
            inbound: r
                .inbound
                .iter()
                .map(|l| InboundView {
                    holder: (&l.holder).into(),
                    answer_prompts: l.answer_prompts,
                    by: (&l.by).into(),
                    at_ms: l.at_ms,
                })
                .collect(),
            control: r.control,
            requests: r
                .requests
                .iter()
                .map(|q| RequestView {
                    id: q.id.to_string(),
                    right: (&q.right).into(),
                    reason: q.reason.clone(),
                    at_ms: q.at_ms,
                })
                .collect(),
            answered: r
                .answered
                .iter()
                .map(|a| AnsweredView {
                    id: a.id.to_string(),
                    right: (&a.right).into(),
                    state: match a.state {
                        agent_control::RequestState::Given => RequestStateView::Given,
                        agent_control::RequestState::Declined => RequestStateView::Declined,
                        agent_control::RequestState::Expired => RequestStateView::Expired,
                    },
                    at_ms: a.at_ms,
                    answered_at_ms: a.answered_at_ms,
                    outcome: a.outcome.as_ref().map(|o| OutcomeView {
                        state: match o.state {
                            agent_control::OutcomeState::Removed => OutcomeStateView::Removed,
                            agent_control::OutcomeState::Failed => OutcomeStateView::Failed,
                            agent_control::OutcomeState::Uncertain => OutcomeStateView::Uncertain,
                        },
                        code: o.code.clone(),
                    }),
                })
                .collect(),
        }
    }
}

/// Who a user message came from when the Daemon typed it for an agent (ADR-0012). A message a
/// person typed has none.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum ChatSenderView {
    /// An Ottiri Terminal shown to this phone: its Tab name, agent and Host name as its
    /// sender line named them.
    Terminal {
        terminal: TerminalRefView,
        name: String,
        agent: String,
        host_name: String,
    },
    /// The user, through `ottirid mcp` on Host `host_name`.
    User { host_name: String },
    /// An agent Terminal this phone is not shown: no name, Host or id.
    OtherAgent,
}

impl From<&agent_control::ChatSender> for ChatSenderView {
    fn from(s: &agent_control::ChatSender) -> Self {
        match s {
            agent_control::ChatSender::Terminal {
                terminal,
                name,
                agent,
                host_name,
            } => ChatSenderView::Terminal {
                terminal: terminal.into(),
                name: name.clone(),
                agent: agent.clone(),
                host_name: host_name.clone(),
            },
            agent_control::ChatSender::User { host_name } => ChatSenderView::User {
                host_name: host_name.clone(),
            },
            agent_control::ChatSender::OtherAgent => ChatSenderView::OtherAgent,
        }
    }
}

/// A Permission Prompt the Terminal's agent shows (from Daemons with `agent.prompt`). The
/// text and labels come from the agent's screen: show them as plain text only.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PromptView {
    /// Names this showing of the prompt: an answer must name it
    /// ([`crate::RingHandle::answer_prompt`]). Below 2^53.
    pub id: u64,
    pub text: String,
    /// The option labels in order; empty: a text-only prompt (no buttons, answer it in the
    /// Terminal View).
    pub options: Vec<String>,
}

/// FFI mirror of the shared protocol record; no independent wire codec.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct CompletionAttentionView {
    pub completion_id: String,
    pub input_handled: bool,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct TerminalView {
    pub id: String,
    /// The agent the Terminal runs directly (`claude` when its launch names none). `None`:
    /// not a directly run agent (a shell, an agent inside a wrapping shell or behind a
    /// launch prefix).
    pub agent: Option<String>,
    pub cwd: String,
    /// The latest automatic conversation title, independent of the custom Tab name.
    pub title: Option<String>,
    pub custom_title: Option<String>,
    /// Closing it needs its own confirmation.
    pub persistent: bool,
    /// The id of its Project ([`RingSnapshot::projects`]); `None`: it has none.
    pub project: Option<String>,
    pub project_name: Option<String>,
    /// The Project of its folder's repository, also one that was deleted.
    pub suggested_project: Option<NamedProject>,
    /// The id of its agent's role ([`RingSnapshot::roles`]); `None`: it has none.
    pub role: Option<String>,
    pub role_name: Option<String>,
    /// An agent started it: what that one is called, empty when it is not there any more.
    pub started_by: Option<String>,
    /// That agent is the project manager now: it may close this session, and it is told when this
    /// one finishes, in place of the user (ADR-0020).
    pub managed: bool,
    /// The permission prompts that a project manager answered here, the newest first.
    pub answered: Vec<AnsweredPrompt>,
    pub agent_status: Option<AgentState>,
    /// Unix ms of the last Agent Status change (the Daemon's clock); present exactly when
    /// `agent_status` is, from Daemons with `agent.status` that send it.
    pub status_at_ms: Option<u64>,
    /// What the agent left running when its turn ended.
    pub background: Option<BackgroundView>,
    pub completion_attention: Option<CompletionAttentionView>,
    /// From Daemons with `agent.last-line`.
    pub last_line: Option<LastLineView>,
    /// Finished, and not opened on this phone since it finished.
    pub unread: bool,
    pub exit_code: Option<i32>,
    pub created_at_ms: u64,
    /// The agent runs with its permission prompts skipped (`skipPermissions`). Changing it is
    /// a Relaunch.
    pub skip_permissions: bool,
    /// The Terminal has an agent session to resume (a Codex chat no Desktop has linked yet
    /// has none): a Relaunch needs one.
    pub has_session: bool,
    /// The Terminal's Startup Parameters (`spec.startupParameters`), as typed and trimmed, in
    /// the spec's order. Empty: none. Changing them is a Relaunch.
    pub startup_parameters: Vec<String>,
    /// The Permission Prompt the agent shows now, if the Daemon read one.
    pub prompt: Option<PromptView>,
    /// The agent's own input box holds text that nobody sent: a reply waits until it is empty.
    pub input_held: bool,
    /// The agent shows a screen of its own in place of its input: only the Terminal View can
    /// show and close it.
    pub own_screen: bool,
    /// The session has a Chat View, as far as its Host says.
    pub talks: bool,
    /// The agent takes replies from the Chat View.
    pub takes_replies: bool,
    /// That agent session's id (`has_session`): a past session open in this Terminal is
    /// resumed here instead of in a second agent.
    pub session_id: Option<String>,
    /// The Terminal's rights (capability `agent.control`), as projected for this phone;
    /// `None`: it has none (or the Daemon does not keep them).
    pub rights: Option<RightsView>,
    /// The pages its agent made (capability `artifact`), the newest change first.
    pub artifacts: Vec<ArtifactView>,
    /// What the user is told about it, from Daemons with `notice`.
    pub notices: Vec<NoticeView>,
    /// "Waits for Tester and 1 more": what the user asked for goes on in other sessions, so this one
    /// is not ready although its agent has finished.
    pub waits_for: Option<String>,
    /// What the agent said about the result already, while it waits.
    pub waits_text: Option<String>,
}

/// Something the user is told about a session.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NoticeView {
    pub id: String,
    /// `question`, `access`, `needed`, `finished`, `stopped`, `no-news` or `still-going`.
    pub kind: String,
    pub at_ms: u64,
    /// The user saw it, on any device.
    pub seen: bool,
    /// What it says beside the name of its session, and the lines below it.
    pub title: String,
    pub below: Vec<String>,
    /// What a list says of it on one line: what is missing in the result, and the agent's words, older
    /// ones with their time.
    pub text: Option<String>,
    /// The work is over, but not all of it ended well.
    pub gap: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AnsweredPrompt {
    pub question: String,
    pub answer: String,
}

/// What an agent left running when its turn ended.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct BackgroundView {
    /// The agent waits for it and still works. Otherwise it stays on, and the agent has finished.
    pub works: bool,
    pub label: String,
    /// How many more there are.
    pub more: u32,
}

/// An Artifact in a Terminal's list.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ArtifactView {
    pub id: String,
    pub title: String,
    pub version: u32,
    pub changed_at_ms: u64,
    /// The user has neither opened nor dismissed this version, on any device.
    pub unseen: bool,
}

fn artifacts(t: &TerminalInfo) -> Vec<ArtifactView> {
    let mut list: Vec<_> = t.artifacts.iter().collect();
    list.sort_by_key(|one| std::cmp::Reverse(one.changed_at_ms));
    let view = |one: &ottiri_protocol::artifact::ArtifactInfo| ArtifactView {
        id: one.id.to_string(),
        title: one.title.clone(),
        version: one.version,
        changed_at_ms: one.changed_at_ms,
        unseen: one.unseen,
    };
    list.into_iter().map(view).collect()
}

impl From<&TerminalInfo> for TerminalView {
    fn from(t: &TerminalInfo) -> Self {
        let meta = |k: &str| t.meta.get(k).and_then(|v| v.as_str()).map(str::to_string);
        let name = ottiri_protocol::terminal_meta::custom_title(&t.meta)
            .map(str::to_string)
            .or_else(|| meta("title"))
            .unwrap_or_else(|| crate::notices::agent_name(t.spec.direct_agent()).to_owned());
        TerminalView {
            id: t.terminal.to_string(),
            agent: t.spec.direct_agent().map(str::to_string),
            cwd: t.spec.cwd.clone(),
            title: meta("title"),
            custom_title: ottiri_protocol::terminal_meta::custom_title(&t.meta).map(str::to_string),
            persistent: ottiri_protocol::terminal_meta::persistent(&t.meta),
            // Filled in with the Ring's list (projects.rs).
            project: None,
            project_name: None,
            suggested_project: None,
            role: None,
            role_name: None,
            started_by: None,
            managed: false,
            answered: Vec::new(),
            agent_status: t.agent_status.map(Into::into),
            status_at_ms: t.status_at_ms,
            background: t.background.as_ref().map(|b| BackgroundView {
                works: b.works,
                label: b.label.clone(),
                more: b.more,
            }),
            completion_attention: t.completion_attention.as_ref().map(|a| {
                CompletionAttentionView {
                    completion_id: a.completion_id.to_string(),
                    input_handled: a.input_handled,
                }
            }),
            last_line: t.last_line.as_ref().map(|l| LastLineView {
                from: l.from.into(),
                text: l.text.clone(),
                sender: l.sender.as_ref().map(|s| (&s.from).into()),
                sender_skip: l
                    .sender
                    .as_ref()
                    .map_or(0, |s| s.skip.min(l.text.chars().count() as u32)),
            }),
            unread: false,
            artifacts: artifacts(t),
            notices: crate::notices::views(t, &name),
            waits_for: t
                .waits_for
                .as_ref()
                .map(ottiri_protocol::notice_text::waits_for),
            waits_text: t.waits_for.as_ref().and_then(|w| w.text.clone()),
            exit_code: t.exit_code,
            created_at_ms: t.created_at_ms,
            skip_permissions: t.spec.skip_permissions == Some(true),
            has_session: t.spec.session_id.as_deref().is_some_and(|s| !s.is_empty()),
            startup_parameters: t.spec.startup_parameters.clone().unwrap_or_default(),
            prompt: t.permission_prompt.as_ref().map(|p| PromptView {
                id: p.id,
                text: p.text.clone(),
                options: p.options.iter().map(|o| o.label.clone()).collect(),
            }),
            input_held: t.input_held,
            own_screen: t.own_screen,
            talks: t.talks().is_some(),
            takes_replies: t.talks().is_some_and(|it| it.replies),
            session_id: t.spec.session_id.clone().filter(|s| !s.is_empty()),
            rights: t.rights.as_ref().filter(|r| !r.is_empty()).map(Into::into),
        }
    }
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct HostView {
    pub member: MemberView,
    pub session: HostSession,
    pub daemon: Option<DaemonInfo>,
    /// What the Daemon in `daemon` supports (the gates of the Chat View, the Terminal View,
    /// a new chat and Relaunch); `None` exactly when `daemon` is.
    pub features: Option<HostFeatures>,
    /// The Terminals of the newest list this phone got from the Host. While the session is
    /// not Ready or has not listed them yet, these are the last known ones (`stale`).
    pub terminals: Vec<TerminalView>,
    /// `terminals` are from an earlier session, not the current one.
    pub stale: bool,
    /// Unix ms (this phone's clock) of the newest list; `None`: none since the app started.
    pub synced_at_ms: Option<u64>,
    /// Counts the Host's sessions that became Ready since the app started: a new value is a
    /// new session. The app fences a confirmation to the session it was given in.
    pub session_epoch: u64,
    /// Counts the Terminal lists received from the Host since the app started: a new value
    /// is a newer list (of this session or a later one).
    pub list_revision: u64,
    /// Counts the lists of this Host that changed what a rights change is confirmed against
    /// (which Terminals are listed, whether each runs an agent or has ended, and any
    /// Terminal's rights). A rights change carries the value it was confirmed at
    /// ([`crate::rights::RightsBasis`]); the core refuses it when the value moved.
    pub rights_revision: u64,
    /// This phone's push registration with the Host.
    pub push: PushHostState,
    /// What its notifications are kept together by.
    pub push_thread: String,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RingSnapshot {
    pub link: Link,
    pub me: Option<MemberView>,
    pub members: Vec<MemberView>,
    /// One per `daemon` member of the Roster, in Roster order.
    pub hosts: Vec<HostView>,
    pub roster_version: u64,
    /// The Ring's routing pass on the Hosted Relay as this phone knows it best (the Relay's
    /// slot, or the token cached in `entitlement.json`); `None`: none known. It says whether
    /// the Ring has Hosted time and until when. It never gives this phone push (ADR-0010).
    pub entitlement: Option<EntitlementView>,
    /// This phone's own entitlement (a store purchase of this phone, or a grant), as the Push
    /// Gateway last answered for this identity in this Ring; `None`: none known.
    pub own_entitlement: Option<OwnEntitlement>,
    /// `<ringId>.<signKey>`: the Ring and this phone's public member key, for the project's
    /// support. No secret. `None` while unpaired.
    pub support_id: Option<String>,
    /// The Ring's Relay is the Hosted Relay (the Roster's Relay URL has the Hosted origin),
    /// or the link is limited (only a Hosted Relay limits).
    pub relay_hosted: bool,
    /// A notice from the Relay about the whole Ring (its daily quota).
    pub notice: Option<RelayNotice>,
    /// The Ring's id; `None` while unpaired.
    pub ring_id: Option<String>,
    /// The Ring's enrollment units (machines and phones), in Roster order; empty while
    /// unpaired.
    pub machines: Vec<MachineView>,
    /// A Ring change this phone started whose outcome is not settled yet ("Finishing…").
    pub pending: Option<PendingOpView>,
    /// How the last settled Ring change ended when it was settled later (by a resume), until
    /// [`crate::RingHandle::dismiss_outcome`].
    pub outcome: Option<OpOutcome>,
    /// The Startup Parameters this phone offers per agent (`prefs.json`), sorted by agent;
    /// empty while unpaired.
    pub offered_parameters: Vec<OfferedParameters>,
    /// The Projects that a person named and those of the listed Terminals, in the order they
    /// are shown.
    pub projects: Vec<ProjectInfo>,
    /// The roles that an agent can get, in the order they are shown; empty while unpaired.
    pub roles: Vec<AgentRole>,
}

/// What an agent is there for, such as Reviewer.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentRole {
    pub id: String,
    pub name: String,
    pub purpose: String,
}

/// A Project across Hosts (ADR-0018).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ProjectInfo {
    pub id: String,
    pub name: String,
    /// `false`: only a folder on a Host that is too old for Projects.
    pub changeable: bool,
    /// What was joined to it and can be separated.
    pub parts: Vec<ProjectPart>,
    /// Its agents may message each other (ADR-0019).
    pub communicates: bool,
    /// Whether its project manager may answer the permission prompts of the sessions that it
    /// started; `None`: it has no project manager.
    pub manager_answers: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ProjectPart {
    pub id: String,
    pub name: String,
    /// The folder or the repository it is; `None` for a Project that a person made.
    pub place: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NamedProject {
    pub id: String,
    pub name: String,
}

/// The Startup Parameters offered for one agent, in the order first seen or added.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OfferedParameters {
    /// `claude`, `codex`, `pi`, …
    pub agent: String,
    pub entries: Vec<String>,
}

// ---- Machines and Ring changes --------------------------------------

/// What an enrollment unit is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum MachineKind {
    /// A computer: its Desktop and its Daemon.
    Computer,
    /// A headless machine: a Daemon alone.
    Daemon,
    Mobile,
}

impl From<&ottiri_protocol::ring::membership::EnrollmentKind> for MachineKind {
    fn from(k: &ottiri_protocol::ring::membership::EnrollmentKind) -> Self {
        use ottiri_protocol::ring::membership::EnrollmentKind as K;
        match k {
            K::Computer => MachineKind::Computer,
            K::Daemon => MachineKind::Daemon,
            K::Mobile => MachineKind::Mobile,
        }
    }
}

/// One enrollment unit of the Ring: what Remove removes.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct MachineView {
    pub enrollment_id: String,
    pub kind: MachineKind,
    /// Its Desktop member's name, else its first member's.
    pub name: String,
    /// Its members' public keys (b64u).
    pub member_keys: Vec<String>,
    /// This phone is a member of it.
    pub is_me: bool,
    /// Its Daemon's presence (a Computer, a headless machine), else its first member's.
    pub presence: PresenceView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum PendingOpKind {
    /// Approving a Device Code (adding a machine).
    Approve,
    Remove,
}

/// A Ring change whose outcome is being checked (read-only: nothing is sent again as a new
/// change).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PendingOpView {
    pub kind: PendingOpKind,
    /// The machine's name, when known.
    pub target_name: Option<String>,
    /// A removal of this phone itself.
    pub self_removal: bool,
}

/// How a pending Ring change ended once it was settled.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum OpOutcome {
    /// It happened. `names`: the added machine's names (approve).
    Done {
        kind: PendingOpKind,
        names: Vec<String>,
    },
    /// It did not happen and never can. `standalone_removed`: approving removed the
    /// machine's earlier standalone membership before failing.
    NotDone {
        kind: PendingOpKind,
        standalone_removed: bool,
    },
}

/// Why this phone is no longer in a Ring by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum AsideReason {
    /// The Relay's signed history shows this phone removed.
    Removed,
    /// This phone's own interrupted join was checked: it did not happen (the code expired
    /// without this phone in the Ring). Pair again with a new code.
    JoinNotDone,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct AsideNotice {
    pub reason: AsideReason,
    pub ring_id: String,
    /// Unix ms.
    pub at_ms: u64,
}

/// A machine added by approving its Device Code.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ApprovedView {
    pub enrollment_id: String,
    pub kind: MachineKind,
    pub names: Vec<String>,
    /// Its earlier standalone (headless) membership was replaced in the same approval.
    pub replaced_standalone: bool,
}

// ---- Subscriptions ----------------------------------------------------------------------

/// A Push Gateway entitlement's tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Tier {
    Push,
    /// Includes Push.
    Hosted,
}

/// The Ring's routing pass (an entitlement token) and what it says. `verified`: its signature
/// checks out with a gateway key this app knows (`set_gateway_keys`) and it names this Ring;
/// otherwise the claims are the token's own word.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct EntitlementView {
    /// The token itself (what a `hosted` proof renews it with at the Push Gateway).
    pub token: String,
    pub tier: Tier,
    /// The gateway's identity of the entitlement that credits the Ring
    /// (`ios:<originalTransactionId>`, `play:<lineage root>`, `grant:…`): equal to
    /// [`OwnEntitlement::entitlement_ref`] when the Hosted time comes from this phone.
    pub purchase_ref: String,
    /// Unix seconds.
    pub issued_at: u64,
    /// Unix seconds; the token is invalid from this instant on (no grace).
    pub expires_at: u64,
    pub verified: bool,
    /// `expires_at` has passed (at the snapshot's time).
    pub expired: bool,
    /// Unix seconds: the latest expiry among all the Hosted tokens of this Ring this phone
    /// knows (the Relay's slot and its cache, verified or not), which can be later than this
    /// token's; `None`: no Hosted token known. Whether a Hosted entitlement still covers the
    /// Ring, without waiting for a Relay refusal.
    pub hosted_until: Option<u64>,
}

/// What a store says about this phone's purchase, through the Push Gateway.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct StoreDates {
    /// Unix seconds: when the Subscription ends or renews.
    pub expires_at: u64,
    pub auto_renew: bool,
}

/// This phone's own entitlement as the Push Gateway answered a registration signed with
/// this phone's key (ADR-0010): push belongs to it, not to the Ring.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OwnEntitlement {
    /// `ios:…`, `play:…`, `grant:ring:…` or `grant:phone:…`.
    pub entitlement_ref: String,
    pub tier: Tier,
    /// Unix seconds: the end of the entitled period, or of the grant.
    pub entitled_until: u64,
    /// A grant for life: `entitled_until` is a rolling date that means nothing to a person.
    pub lifetime: bool,
    /// It came from a store proof of this phone (not from a grant).
    pub store_purchase: bool,
    /// Store proofs only.
    pub subscription: Option<StoreDates>,
}

/// The phone's platform, for a registration at the Push Gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum GatewayPlatform {
    Ios,
    Android,
}

/// The APNs environment a device token belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ApnsEnvironment {
    Production,
    Development,
}

/// What entitles a registration at the Push Gateway. `Hosted` only renews the Ring's routing
/// pass (`token`).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum GatewayProof {
    AppStore { signed_transaction: String },
    Play { purchase_token: String },
    Grant,
    Hosted { token: String },
}

/// A signed registration: the body of the Push Gateway's `POST /v2/register`, and the Ring
/// it is for.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GatewayRegistration {
    pub ring_id: String,
    /// b64u of the request JSON; the signature covers this string as it is.
    pub request: String,
    /// This phone's public member key.
    pub sign_key: String,
    pub sig: String,
    /// The Ring's whole Roster chain, version 1 first.
    pub rosters: Vec<String>,
}

/// A notice the Relay gave about the whole Ring.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum RelayNotice {
    /// The Ring's daily frame quota is used up until `reset_at` (Unix seconds, the next UTC
    /// midnight).
    Quota { reset_at: u64 },
}

/// What became of [`crate::RingHandle::put_entitlement`].
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum PutOutcome {
    /// The Relay took it.
    Stored,
    /// The Relay's slot already holds a token at least as good: nothing was sent.
    KeptBetter,
    /// Not connected to the Relay: nothing was sent (a verified token is kept, and put on
    /// the next connection).
    NotConnected,
    /// The Relay refused it; `detail` is its reason (`unknown_kid`, `expired`, …).
    Refused { detail: String },
    /// Not a token for this Ring (`reason`: `malformed`, `ring_mismatch`, `not_paired`):
    /// nothing was sent or kept.
    Invalid { reason: String },
}

// ---- The Chat View ----------------------------------------------------------------------

/// One item of an agent conversation (ottiri-protocol's `ChatItem`). Text is cut by the
/// Daemon (`truncated`); nothing is HTML. In memory only: never written to the phone's disk.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum ChatItemView {
    /// What the user typed. `from`: the Daemon typed it for an agent or `ottirid mcp`
    /// (ADR-0012); `text` still begins with the sender line, which the app hides. `uncertain`:
    /// no `from`, yet `text` begins with a sender line (an agent's message whose attribution
    /// could not be bound, or a person who typed one): the app never counts it as one of this
    /// phone's replies, and shows its text whole.
    User {
        text: String,
        truncated: bool,
        from: Option<ChatSenderView>,
        uncertain: bool,
    },
    /// The agent's reply (Markdown as the agent wrote it).
    Agent { text: String, truncated: bool },
    /// The agent called a tool; `call` pairs it with its result.
    ToolCall {
        call: Option<String>,
        name: String,
        summary: String,
        input: Option<String>,
        truncated: bool,
        /// The same call for people. A Host before 0.3.12 sends none.
        step: Option<StepView>,
    },
    /// A command of the newest call before this that holds `command` did not succeed.
    CommandFailed { command: String },
    /// The agent replaced what came before by a summary of its own. Nobody said this. `summary`
    /// is empty when the agent keeps it to itself.
    Compacted { summary: String, truncated: bool },
    /// A tool's output; `error` when the tool failed, `declined` when the person said no to it
    /// or stopped it.
    ToolResult {
        call: Option<String>,
        text: String,
        error: bool,
        truncated: bool,
        declined: bool,
    },
}

/// What a tool call does (ottiri-protocol's `Step`). `added` and `removed`: the call's `input`
/// is the change itself, a line each with `+`, `-`, a space or `@` before it.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct StepView {
    pub kind: StepKind,
    pub target: String,
    pub about: Option<String>,
    pub added: Option<u32>,
    pub removed: Option<u32>,
}

/// ottiri-protocol's `StepKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum StepKind {
    Read,
    Search,
    Run,
    Edit,
    Write,
    Web,
    WebSearch,
    Agent,
    Wait,
    Plan,
    Question,
    Other,
}

impl From<msg::Step> for StepView {
    fn from(s: msg::Step) -> Self {
        StepView {
            kind: match s.kind {
                msg::StepKind::Read => StepKind::Read,
                msg::StepKind::Search => StepKind::Search,
                msg::StepKind::Run => StepKind::Run,
                msg::StepKind::Edit => StepKind::Edit,
                msg::StepKind::Write => StepKind::Write,
                msg::StepKind::Web => StepKind::Web,
                msg::StepKind::WebSearch => StepKind::WebSearch,
                msg::StepKind::Agent => StepKind::Agent,
                msg::StepKind::Wait => StepKind::Wait,
                msg::StepKind::Plan => StepKind::Plan,
                msg::StepKind::Question => StepKind::Question,
                msg::StepKind::Other => StepKind::Other,
            },
            target: s.target,
            about: s.about,
            added: s.added,
            removed: s.removed,
        }
    }
}

impl From<&msg::ChatItem> for ChatItemView {
    fn from(i: &msg::ChatItem) -> Self {
        match i.clone() {
            msg::ChatItem::User {
                text,
                truncated,
                from,
            } => ChatItemView::User {
                uncertain: from.is_none() && agent_control::starts_with_sender_line(&text),
                from: from.as_ref().map(Into::into),
                text,
                truncated,
            },
            msg::ChatItem::Agent { text, truncated } => ChatItemView::Agent { text, truncated },
            msg::ChatItem::ToolCall {
                call,
                name,
                summary,
                input,
                truncated,
                step,
            } => ChatItemView::ToolCall {
                call,
                name,
                summary,
                input,
                truncated,
                step: step.map(Into::into),
            },
            msg::ChatItem::CommandFailed { command } => ChatItemView::CommandFailed { command },
            msg::ChatItem::Compacted { summary, truncated } => {
                ChatItemView::Compacted { summary, truncated }
            }
            msg::ChatItem::ToolResult {
                call,
                text,
                error,
                truncated,
                declined,
            } => ChatItemView::ToolResult {
                call,
                text,
                error,
                truncated,
                declined,
            },
        }
    }
}

/// A [`ChatItemView`] with its id (unique and stable within one reset of the conversation)
/// and when the agent recorded it (Unix ms, the Host's clock).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ChatEntryView {
    pub id: String,
    pub at_ms: Option<u64>,
    pub item: ChatItemView,
}

impl From<&msg::ChatEntry> for ChatEntryView {
    fn from(e: &msg::ChatEntry) -> Self {
        ChatEntryView {
            id: e.id.clone(),
            at_ms: e.at_ms,
            item: (&e.item).into(),
        }
    }
}

/// Where an opened conversation stands.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum ChatState {
    /// No session to the Host right now (it is opening, the Host is offline, the app is in
    /// the background). The entries shown are the last loaded ones.
    Connecting,
    /// Following the conversation: new entries arrive as `Append`.
    Live,
    /// The Host's Daemon has no session stream (an older Ottiri).
    Unsupported,
    /// The Daemon refused or failed (an unknown Terminal, an agent without a session stream,
    /// this phone refused).
    Unavailable { reason: String },
    /// The Terminal is no longer in the Host's list (closed).
    Gone,
}

/// What an opened conversation tells the app, in order, from one thread.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum ChatEvent {
    /// Replaces everything shown: the newest page of the conversation (oldest entry first).
    /// `session`: the agent session shown, `None` while the Terminal has none linked yet.
    Reset {
        session: Option<String>,
        entries: Vec<ChatEntryView>,
        has_older: bool,
    },
    /// New entries, after everything shown.
    Append {
        entries: Vec<ChatEntryView>,
    },
    /// The page before everything shown (oldest entry first), after `load_older`.
    Older {
        entries: Vec<ChatEntryView>,
        has_older: bool,
    },
    /// Asking for the page before everything shown did not succeed (refused, failed, timed
    /// out, or no progress). Ask again only when the user does.
    OlderFailed,
    State {
        state: ChatState,
    },
    /// Where a message an agent (or `ottirid mcp`) sent into this Terminal is
    /// (`term.submit-state` with `from`). `left_in_input`: its paste went in but its Enter
    /// was withheld, so the text may wait in the agent's input box (and this phone's replies
    /// come back not-ready until it is dealt with). A later event for the same `reply`
    /// without it replaces it.
    AgentSend {
        reply: String,
        from: ChatSenderView,
        left_in_input: bool,
    },
}

// ---- New chat ---------------------------------------------------------------------------

/// A Project a new chat can start in: a directory a Host's Claude Code or Codex history
/// knows.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ProjectView {
    /// The directory on the Host.
    pub path: String,
    pub name: String,
    /// When an agent last used it (ISO 8601, the Host's clock); empty when unknown.
    pub last_active: String,
    /// The agents with history there (`claude`, `codex`), the most recently used first.
    pub agents: Vec<String>,
}

// ---- Past sessions and favourites ------------------------------------------------------

/// One past Claude Code or Codex session of a Project (ottiri-protocol's `PastSession`). In
/// memory only: never written to the phone's disk.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PastSessionView {
    pub id: String,
    /// `claude` or `codex`.
    pub agent: String,
    /// The session's name or first prompt; empty when it has none.
    pub title: String,
    /// When the session last changed (Unix ms, the Host's clock).
    pub modified_ms: u64,
    /// The prompts the user typed (a lower bound for a very large session).
    pub message_count: u32,
    pub git_branch: Option<String>,
}

/// Where the next page of past sessions starts (the last session of the page before).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PastSessionsCursorView {
    pub modified_ms: u64,
    pub agent: String,
    pub id: String,
}

/// One page of a Project's past sessions, newest first.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PastSessionsPageView {
    pub sessions: Vec<PastSessionView>,
    /// The next page's start; `None` on the last page.
    pub next: Option<PastSessionsCursorView>,
}

impl From<&msg::PastSessionsCursor> for PastSessionsCursorView {
    fn from(c: &msg::PastSessionsCursor) -> Self {
        PastSessionsCursorView {
            modified_ms: c.modified_ms,
            agent: c.agent.clone(),
            id: c.id.clone(),
        }
    }
}

impl From<&PastSessionsCursorView> for msg::PastSessionsCursor {
    fn from(c: &PastSessionsCursorView) -> Self {
        msg::PastSessionsCursor {
            modified_ms: c.modified_ms,
            agent: c.agent.clone(),
            id: c.id.clone(),
        }
    }
}

/// What resuming a past session did.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ResumeOutcome {
    /// The Terminal that runs the session.
    pub terminal: String,
    /// `true`: it was already open in that Terminal, and nothing was started.
    pub existing: bool,
}

/// A Project the user starred, kept on this phone only (`prefs.json`).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FavouriteView {
    /// The Host's sign key (b64u).
    pub host: String,
    /// The Project's directory on the Host (exact).
    pub path: String,
    /// The Project's name when it was starred (shown while the Host is offline).
    pub name: String,
    pub added_at_ms: u64,
}

// ---- Push notifications ---------------------------------------------------------------

/// This phone's push registration with one Host.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum PushHostState {
    /// The Host's Ottiri has no `push` (too old): it sends this phone no notifications.
    Unsupported,
    /// Not registered: push is not set up on this phone, or no session with the Host yet.
    Off,
    /// A `push.register` is on its way.
    Pending,
    /// The Host took this phone's registration on the current (or last) session.
    Registered,
    /// The Host refused it, or it got no answer (`message`, for diagnostics only).
    Failed { message: String },
}

/// Which Agent Status changes push to this phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct PushTriggersView {
    pub needs_you: bool,
    pub finished: bool,
    /// An agent asks for access (a Link or Control).
    pub asks_access: bool,
}

/// This phone's registration with the Push Gateway, without the blob.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PushEnrollmentView {
    pub registered_at_ms: u64,
    /// Unix seconds.
    pub expires_at_s: u64,
    /// The digest of the device token it was made for.
    pub token_digest: String,
}

/// What a push sync starts from: the Ring and identity it runs for, the revision it
/// must still match when it commits, the registration and the triggers.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PushStateView {
    /// `None` while unpaired.
    pub ring_id: Option<String>,
    /// This phone's sign key (a new one after Forget and pairing again).
    pub identity: Option<String>,
    /// Changes with every enrollment change (set, clear, Forget).
    pub revision: u64,
    pub enrollment: Option<PushEnrollmentView>,
    pub triggers: PushTriggersView,
    /// Notifications show what an agent wrote.
    pub agent_words: bool,
}

/// The notification templates, from the app's strings. `{agent}`, `{project}`,
/// `{title}`, `{count}`, `{host}` are filled in when a push opens.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PushTexts {
    pub needs_you: String,
    pub finished: String,
    pub body: String,
    pub body_with_title: String,
    pub more_need_you: String,
    /// "{count} more on {host}".
    pub more: String,
    pub public_title: String,
    pub public_body: String,
    pub dropped: String,
    pub channel_needs_you: String,
    pub channel_finished: String,
    /// "{agent} asks for access".
    pub asks_access: String,
    pub channel_asks_access: String,
    pub agent_claude: String,
    pub agent_codex: String,
}

impl From<PushTexts> for crate::push::files::Texts {
    fn from(t: PushTexts) -> Self {
        crate::push::files::Texts {
            needs_you: t.needs_you,
            finished: t.finished,
            body: t.body,
            body_with_title: t.body_with_title,
            more_need_you: t.more_need_you,
            more: t.more,
            public_title: t.public_title,
            public_body: t.public_body,
            dropped: t.dropped,
            channel_needs_you: t.channel_needs_you,
            channel_finished: t.channel_finished,
            asks_access: t.asks_access,
            channel_asks_access: t.channel_asks_access,
            agent_claude: t.agent_claude,
            agent_codex: t.agent_codex,
        }
    }
}

/// What a notification's tap opens, from its handle.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PushTapView {
    pub host: String,
    pub terminal: String,
    /// The push's status (`needs-you`, `finished`, `asks-access`; empty: not known): an
    /// asks-access tap opens the Terminal's Agent access, any other its Chat View.
    pub status: String,
}

#[cfg(test)]
mod terminal_name_tests {
    use super::*;
    use ottiri_protocol::launch::LaunchSpec;
    use ottiri_protocol::terminal_meta::CUSTOM_TITLE_KEY;
    use serde_json::json;

    fn info() -> TerminalInfo {
        TerminalInfo {
            notices: Vec::new(),
            waits_for: None,
            rights: None,
            terminal: uuid::Uuid::nil(),
            spec: LaunchSpec {
                agent: Some("claude".into()),
                cwd: "/p".into(),
                ..LaunchSpec::default()
            },
            meta: Default::default(),
            created_at_ms: 0,
            pid: None,
            exit_code: None,
            agent_status: None,
            background: None,
            status_at_ms: None,
            completion_attention: None,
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
    fn terminal_view_keeps_custom_and_automatic_titles_separate() {
        let mut t = info();
        t.meta.insert("title".into(), json!("Automatic old"));
        t.meta
            .insert(CUSTOM_TITLE_KEY.into(), json!("Release notes 📝"));
        let named = TerminalView::from(&t);
        assert_eq!(named.custom_title.as_deref(), Some("Release notes 📝"));
        assert_eq!(named.title.as_deref(), Some("Automatic old"));
        t.meta.insert("title".into(), json!("Automatic latest"));
        let updated = TerminalView::from(&t);
        assert_eq!(updated.custom_title, named.custom_title);
        assert_eq!(updated.title.as_deref(), Some("Automatic latest"));
        // A later list/reconnect without the key clears the observed override.
        t.meta.remove(CUSTOM_TITLE_KEY);
        let cleared = TerminalView::from(&t);
        assert_eq!(cleared.custom_title, None);
        assert_eq!(cleared.title, updated.title);
        t.meta.remove("title");
        let absent = TerminalView::from(&t);
        assert_eq!(absent.custom_title, None);
        assert_eq!(absent.title, None);
    }

    #[test]
    fn terminal_view_old_or_invalid_custom_title_is_absent() {
        let mut t = info();
        assert_eq!(TerminalView::from(&t).custom_title, None);
        for invalid in [
            json!(null),
            json!(4),
            json!(""),
            json!(" padded "),
            json!("line\nbreak"),
            json!("x".repeat(257)),
        ] {
            t.meta.insert(CUSTOM_TITLE_KEY.into(), invalid);
            assert_eq!(TerminalView::from(&t).custom_title, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TerminalView;
    use ottiri_protocol::msg::TerminalInfo;

    /// The agent-origin marker (ADR-0012): `from` passes through; a user message without one
    /// that begins with a sender line is `uncertain`; anything else is a person's message.
    #[test]
    fn chat_user_items_carry_their_sender() {
        use super::{ChatItemView, ChatSenderView, TerminalRefView};
        use serde_json::json;
        let item = |v: serde_json::Value| -> ChatItemView {
            let e: ottiri_protocol::msg::ChatEntry = serde_json::from_value(v).unwrap();
            (&e.item).into()
        };
        let t = "0d681243-0000-0000-0000-000000000001";
        let line = "From Ottiri Terminal \"Lead\" (claude, framework, 0d681243):";
        assert_eq!(
            item(
                json!({"id": "1", "kind": "user", "text": format!("{line}\nrun"),
                "from": {"kind": "terminal", "terminal": {"terminal": t}, "name": "Lead",
                    "agent": "claude", "hostName": "framework"}})
            ),
            ChatItemView::User {
                text: format!("{line}\nrun"),
                truncated: false,
                from: Some(ChatSenderView::Terminal {
                    terminal: TerminalRefView {
                        host: None,
                        terminal: t.into()
                    },
                    name: "Lead".into(),
                    agent: "claude".into(),
                    host_name: "framework".into()
                }),
                uncertain: false,
            }
        );
        // A newer sender kind still marks an agent's message.
        assert!(matches!(
            item(json!({"id": "1", "kind": "user", "text": "x", "from": {"kind": "robot"}})),
            ChatItemView::User {
                from: Some(ChatSenderView::OtherAgent),
                uncertain: false,
                ..
            }
        ));
        for text in [
            format!("{line}\nrun"),
            "From another Ottiri agent:\nrun".to_string(),
            "From the user (ottirid, framework):\nrun".to_string(),
        ] {
            assert!(
                matches!(
                    item(json!({"id": "1", "kind": "user", "text": text})),
                    ChatItemView::User {
                        from: None,
                        uncertain: true,
                        ..
                    }
                ),
                "{text}"
            );
        }
        for text in [
            "run the tests",
            "From Ottiri Terminal, hi",
            "see From another Ottiri agent:",
        ] {
            assert!(
                matches!(
                    item(json!({"id": "1", "kind": "user", "text": text})),
                    ChatItemView::User {
                        from: None,
                        uncertain: false,
                        ..
                    }
                ),
                "{text}"
            );
        }
    }

    #[test]
    fn last_line_sender_and_skip() {
        use super::{ChatSenderView, Speaker};
        let mut i = info(None);
        i.last_line = serde_json::from_value(serde_json::json!({"from": "user",
            "text": "From another Ottiri agent: deploy it", "sender": {"kind": "other-agent", "skip": 27}}))
        .unwrap();
        let l = TerminalView::from(&i).last_line.unwrap();
        assert_eq!(l.from, Speaker::User);
        assert_eq!(l.sender, Some(ChatSenderView::OtherAgent));
        assert_eq!(l.sender_skip, 27);
        assert_eq!(l.text.chars().skip(27).collect::<String>(), "deploy it");
        // A skip past the text is cut to it.
        i.last_line = serde_json::from_value(serde_json::json!({"from": "user", "text": "ab",
            "sender": {"kind": "user", "hostName": "h", "skip": 99}}))
        .unwrap();
        let l = TerminalView::from(&i).last_line.unwrap();
        assert_eq!(l.sender_skip, 2);
        i.last_line =
            serde_json::from_value(serde_json::json!({"from": "agent", "text": "ok"})).unwrap();
        let l = TerminalView::from(&i).last_line.unwrap();
        assert_eq!((l.sender, l.sender_skip), (None, 0));
    }

    #[test]
    fn rights_are_mapped_and_empty_ones_are_none() {
        use super::{GrantorView, RequestStateView, RequestedRightView};
        let mut i = info(None);
        assert_eq!(TerminalView::from(&i).rights, None);
        i.rights = Some(Default::default());
        assert_eq!(TerminalView::from(&i).rights, None);
        let t = "00000000-0000-0000-0000-000000000002";
        let r = "00000000-0000-0000-0000-000000000009";
        i.rights = serde_json::from_value(serde_json::json!({
            "links": [{"target": {"terminal": t}, "answerPrompts": true, "by": {"kind": "terminal", "terminal": {"terminal": t}}, "atMs": 3}],
            "inbound": [{"holder": {"host": "hk", "terminal": t}, "by": {"kind": "other-agent"}}],
            "control": true,
            "requests": [{"id": r, "right": {"kind": "control"}, "reason": "deploy", "atMs": 4}],
            "answered": [{"id": r, "right": {"kind": "link", "target": {"terminal": t}}, "state": "expired", "atMs": 1, "answeredAtMs": 2}]
        }))
        .unwrap();
        let v = TerminalView::from(&i).rights.unwrap();
        assert!(v.control);
        assert!(
            matches!(&v.links[0].by, GrantorView::Terminal { terminal } if terminal.terminal == t)
        );
        assert_eq!(v.inbound[0].holder.host.as_deref(), Some("hk"));
        assert_eq!(v.inbound[0].by, GrantorView::OtherAgent);
        assert_eq!(v.requests[0].right, RequestedRightView::Control);
        assert_eq!(v.requests[0].reason.as_deref(), Some("deploy"));
        assert_eq!(v.answered[0].state, RequestStateView::Expired);
        assert_eq!(v.answered[0].answered_at_ms, 2);
    }

    fn info(p: Option<Vec<String>>) -> TerminalInfo {
        TerminalInfo {
            notices: Vec::new(),
            waits_for: None,
            rights: None,
            terminal: uuid::Uuid::nil(),
            spec: ottiri_protocol::LaunchSpec {
                agent: Some("claude".into()),
                shell_mode: Some("claude".into()),
                cwd: "/p".into(),
                startup_parameters: p,
                ..Default::default()
            },
            meta: Default::default(),
            created_at_ms: 1,
            pid: Some(5),
            exit_code: None,
            agent_status: None,
            background: None,
            status_at_ms: None,
            completion_attention: None,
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
    fn terminal_view_startup_parameters() {
        assert!(TerminalView::from(&info(None))
            .startup_parameters
            .is_empty());
        assert!(TerminalView::from(&info(Some(vec![])))
            .startup_parameters
            .is_empty());
        assert_eq!(
            TerminalView::from(&info(Some(vec![
                "--model opus".into(),
                "--effort high".into()
            ])))
            .startup_parameters,
            vec!["--model opus".to_string(), "--effort high".to_string()]
        );
    }
}

#[cfg(test)]
#[path = "types_properties.rs"]
mod properties;
