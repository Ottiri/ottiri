// The app's view of the Rust core (crates/ffi). Screens use only these types; the native
// adapter (native.ts) converts the generated bindings, the fake (fake.ts) scripts them.
import type { RegisterProof, SignedRegistration } from '../gateway/gateway';

export type KeyProtection = 'strongbox' | 'tee' | 'secure-enclave' | 'software';
export type Role = 'desktop' | 'daemon' | 'mobile';

export type Presence =
  | { kind: 'online'; since?: number }
  | { kind: 'never-connected' }
  | { kind: 'closed'; reason: string; at?: number }
  | { kind: 'unreachable'; at?: number }
  | { kind: 'unknown' };

export interface Member {
  signKey: string;
  name: string;
  role: Role;
  presence: Presence;
  isMe: boolean;
}

export type Link =
  | { kind: 'idle' }
  | { kind: 'connecting'; attempt: number }
  | { kind: 'connected'; limited: boolean }
  | { kind: 'waiting'; retryInMs: number; error: string }
  | { kind: 'removed'; error: string }
  | { kind: 'stopped' };

export interface ProtocolRange {
  min: number;
  max: number;
}

export type HostSession =
  | { kind: 'offline' }
  | { kind: 'opening' }
  | { kind: 'ready' }
  | {
      kind: 'needs-update';
      update: 'app' | 'daemon';
      ours: ProtocolRange;
      theirs: ProtocolRange;
      /** The Ottiri version the Host's Daemon reported. */
      daemonVersion: string;
    }
  | { kind: 'refused'; reason: string }
  | { kind: 'failed'; reason: string };

export type AgentState = 'working' | 'needs-you' | 'finished' | 'ended';

export type Speaker = 'user' | 'agent';

export interface LastLine {
  from: Speaker;
  text: string;
  /** A user message the Host typed for an agent or `ottirid mcp`: who sent it. */
  sender?: ChatSender;
  /**
   * How many characters (code points) at the start of `text` the sender line takes, with the
   * space after it: show `text` without them. 0 without a sender.
   */
  senderSkip?: number;
}

// ---- Agent access (rights per Terminal) ----------------------------------

/** A Terminal a right names; `host` set: a Terminal on another Host (not changeable here yet). */
export interface TerminalRef {
  host?: string;
  terminal: string;
}

/** Who gave a right. `other-agent`: a Terminal this phone is not shown (no name or id). */
export type Grantor =
  | { kind: 'desktop' }
  | { kind: 'mobile' }
  | { kind: 'terminal'; terminal: TerminalRef }
  | { kind: 'user' }
  | { kind: 'other-agent' };

/** A Link this Terminal holds: it may message `target`, read its conversation, wait for it. */
export interface AccessLink {
  target: TerminalRef;
  answerPrompts: boolean;
  by: Grantor;
  atMs: number;
}

/** A Link to this Terminal, held by `holder`. */
export interface InboundLink {
  holder: TerminalRef;
  answerPrompts: boolean;
  by: Grantor;
  atMs: number;
}

/** What a request asks for. A Link without `target` is "pick one" (the person picks). */
export type RequestedRight =
  | { kind: 'link'; target?: TerminalRef; targetHint?: string; answerPrompts: boolean }
  | { kind: 'control' }
  /**
   * An agent asks to remove device `device` (its name in the Ring) from the Ring, until
   * `expiresAtMs`. Given only at a computer: read-only here, Decline only.
   */
  | { kind: 'ring-remove'; device: string; expiresAtMs: number }
  /** A kind this phone does not know (`what` as the Host names it): read-only, Decline only. */
  | { kind: 'other'; what: string };

export interface AccessRequest {
  id: string;
  right: RequestedRight;
  reason?: string;
  atMs: number;
}

export interface AnsweredRequest {
  id: string;
  right: RequestedRight;
  state: 'given' | 'declined' | 'expired';
  atMs: number;
  answeredAtMs: number;
  /** What came of a given Ring removal once the computer carried it out (absent while it runs). */
  outcome?: { state: 'removed' | 'failed' | 'uncertain'; code?: string };
}

/** A Terminal's rights as its Host shows them to this phone. */
export interface Rights {
  links: AccessLink[];
  inbound: InboundLink[];
  control: boolean;
  requests: AccessRequest[];
  answered: AnsweredRequest[];
}

/** Who a user message came from when the Host typed it for an agent (absent: a person). */
export type ChatSender =
  | { kind: 'terminal'; terminal: TerminalRef; name: string; agent: string; hostName: string }
  | { kind: 'user'; hostName: string }
  | { kind: 'other-agent' };

/** One rights change, frozen when the person confirms it (Terminal ids on the holder's Host). */
export type RightsChange =
  | { op: 'link-add'; target: string; answerPrompts: boolean }
  | { op: 'link-set-answer'; target: string; answerPrompts: boolean }
  | { op: 'link-remove'; target: string }
  | { op: 'control'; on: boolean }
  | { op: 'grant'; request: string; target?: string; answerPrompts: boolean }
  | { op: 'decline'; request: string };

/** What a rights change was confirmed against: the Host's session and rights revision. */
export interface RightsBasis {
  sessionEpoch: number;
  rightsRevision: number;
}

/**
 * A Permission Prompt the agent shows, read from its screen by the Host (`agent.prompt`).
 * Text and labels are the agent's: plain text only.
 */
export interface PermissionPrompt {
  /** This showing of the prompt; an answer names it. */
  id: number;
  text: string;
  /** The option labels in order; empty: a text-only prompt (answer it in the Terminal View). */
  options: string[];
}

export interface Terminal {
  /** The pages its agent made, the newest change first. */
  artifacts?: Artifact[];
  id: string;
  /** The agent the Terminal runs directly; absent for shells. */
  agent?: string;
  cwd: string;
  /** The automatic conversation title, independent of the custom Tab name. */
  title?: string;
  customTitle?: string;
  /** Closing it needs its own confirmation. */
  persistent?: boolean;
  /** The id of its Project; absent: it has none. */
  project?: string;
  projectName?: string;
  /** The Project of its folder's repository, also one that was deleted. */
  suggestedProject?: NamedProject;
  /** The id of its agent's role; absent: it has none. */
  role?: string;
  roleName?: string;
  /** An agent started it: what that one is called, empty when it is not there any more. */
  startedBy?: string;
  /** That agent is the project manager now: it is told when this session finishes, not the user. */
  managed?: boolean;
  /** The Permission Prompts a project manager answered here, the newest first. */
  answered?: { question: string; answer: string }[];
  agentStatus?: AgentState;
  /** Unix ms of the last Agent Status change (the Host's clock). */
  statusAtMs?: number;
  /** What the agent left running when its turn ended: it waits for it (`works`), or it stays on. */
  background?: { works: boolean; label: string; more: number };
  completionAttention?: { completionId: string; inputHandled: boolean };
  /** The newest user or agent message (memory only). */
  lastLine?: LastLine;
  /** Finished and not opened on this phone since. */
  unread: boolean;
  exitCode?: number;
  createdAtMs: number;
  /** The agent runs with its permission prompts skipped. */
  skipPermissions?: boolean;
  /** It has an agent session to resume (a Relaunch needs one). */
  hasSession?: boolean;
  /**
   * Its Startup Parameters, as typed and trimmed, in the spec's order (the native core always
   * sets it; absent counts as none). Changing them is a Relaunch.
   */
  startupParameters?: string[];
  /** The Permission Prompt the agent shows now, if the Host read one. */
  prompt?: PermissionPrompt;
  /** The agent's own input box holds text that nobody sent: a reply waits until it is empty. */
  inputHeld?: boolean;
  /** The agent shows a screen of its own in place of its input: only the Terminal View has it. */
  ownScreen?: boolean;
  /** It has a Chat View, as far as its Host says. */
  talks?: boolean;
  /** Its agent takes replies from the Chat View. */
  takesReplies?: boolean;
  /** That agent session's id: a past session open here is opened, not resumed again. */
  sessionId?: string;
  /** Its rights (Links, Control, access requests), as its Host shows them; absent: none. */
  rights?: Rights;
  /** What the user is told about it (a Host with `features.notices`). */
  notices?: Notice[];
  /** "Waits for Tester and 1 more": what the user asked for goes on in other sessions. */
  waitsFor?: string;
  /** What the agent said about the result already, while it waits. */
  waitsText?: string;
}

/** Something the user is told about a session. The Rust core has the texts. */
export interface Notice {
  id: string;
  kind: 'question' | 'access' | 'needed' | 'finished' | 'stopped' | 'no-news' | 'still-going';
  atMs: number;
  /** The user saw it, on any device. */
  seen: boolean;
  title: string;
  below: string[];
  /** What a list says of it on one line: what is missing in the result, and the agent's words, older ones with their time. */
  text?: string;
  /** The work is over, but not all of it ended well. */
  gap?: boolean;
}

export interface NamedProject {
  id: string;
  name: string;
}

/** What an agent is there for, such as Reviewer. The list is edited on a computer. */
export interface AgentRole {
  id: string;
  name: string;
  /** Written for the agent. */
  purpose: string;
}

/** A Project across Hosts (ADR-0018). The Rust core has the rules. */
export interface Project extends NamedProject {
  /** False: only a folder on a computer whose Ottiri is too old for Projects. */
  changeable: boolean;
  /** What was joined to it and can be separated; `place`: the folder or repository it is. */
  parts: (NamedProject & { place?: string })[];
  /** Its agents may message each other. */
  communicates?: boolean;
  /** Its project manager may answer the prompts of what it started; absent: it has none. */
  managerAnswers?: boolean;
}

export type ProjectChange =
  | { kind: 'rename'; project: string; name: string }
  | { kind: 'join'; project: string; into: string }
  | { kind: 'separate'; part: string }
  | { kind: 'communicate'; project: string; on: boolean }
  | { kind: 'answers'; project: string; on: boolean }
  | { kind: 'delete'; project: string };

export interface DaemonInfo {
  version: string;
  protocol: number;
  capabilities: string[];
}

/**
 * What a Host's Ottiri supports, from the capabilities it advertises (the Rust core's
 * `HostFeatures`, the only place that reads capability names). Every gate on a view,
 * subscription or action reads this; fields such as `agentStatus` degrade by their absence.
 */
export interface HostFeatures {
  /** The Chat View (`session.stream`). */
  chatView: boolean;
  /** The Terminal View (`term.mobile`). */
  terminalView: boolean;
  /** A new chat with a first message (`term.first-message`, Unix Hosts only). */
  newChat: boolean;
  /** Relaunch (`term.relaunch`). */
  relaunch: boolean;
  /** Permission Prompt buttons (`agent.prompt`). */
  promptButtons: boolean;
  /** Replies from the Chat View (`term.submit`, Unix Hosts only). */
  reply: boolean;
  /** A Project's past sessions (`project.sessions`). */
  pastSessions: boolean;
  /** A photo with a reply (`term.submit` and `term.submit-files`, Unix Hosts only). */
  photo: boolean;
  /**
   * A resume asks the computer for the Terminal that already runs the session
   * (`term.open-existing`), so two devices resuming it at once share one agent.
   */
  atomicResume: boolean;
  /** Push notifications from the Host (`push`): this phone registers on every session. */
  push: boolean;
  /** Exact completion tokens; absence in older adapters means unsupported. */
  completionAttention?: boolean;
  /** The Host says what the user is told, and hears what they saw (`notice`). */
  notices?: boolean;
  /**
   * Rename a Terminal and restore its automatic name (`term.custom-title.mobile`).
   * Absent or false: an older computer, the actions are not offered.
   */
  rename?: boolean;
  /** The Host keeps rights per Terminal (`agent.control`): Agent access can be shown. */
  rights?: boolean;
  /** Rights can be changed from this phone (`term.rights.mobile`). */
  rightsEdit?: boolean;
  /** Pages the agents made can be opened (`artifact`). */
  artifacts?: boolean;
  /** A working agent can be stopped from the Chat View (`term.stop`). */
  stop?: boolean;
  /** The skills an agent offers can be listed (`term.commands`). */
  commands?: boolean;
  /** A Terminal can be marked as persistent (`term.persistent`). */
  persistent?: boolean;
  /** Its Terminals have a Project and can be moved to another one (`projects`). */
  projects?: boolean;
  /** Its agents can have a role (`roles`). */
  roles?: boolean;
  /** An agent can be the project manager (`project-manager`). */
  manager?: boolean;
  /** Pi as the other agents (`agent.pi`): its Chat View, a new chat, past sessions. */
  pi?: boolean;
}

/** A skill or an own command that an agent offers. */
export interface AgentCommand {
  /** What it is called: `tidy`, `plugin:tidy`. */
  name: string;
  /** What a message starts with to call it: `/tidy`, or `$tidy` for Codex. */
  text: string;
  /** What it says about itself, or empty. */
  about: string;
}

/** A page an agent made, in its Terminal's list. */
export interface Artifact {
  id: string;
  title: string;
  version: number;
  changedAtMs: number;
  /** Nobody opened or dismissed this version yet, on any device. */
  unseen?: boolean;
}

/** This phone's push registration with one Host. */
export type PushHostState =
  /** The Host's Ottiri is too old to send notifications. */
  | { kind: 'unsupported' }
  /** Not registered: push is not set up here, or no session yet. */
  | { kind: 'off' }
  | { kind: 'pending' }
  | { kind: 'registered' }
  /** The Host refused it (or no answer); `message` is for diagnostics only. */
  | { kind: 'failed'; message: string };

export interface Host {
  member: Member;
  session: HostSession;
  daemon?: DaemonInfo;
  /** Absent until the Host's Ottiri has said what it supports (and while it cannot be used). */
  features?: HostFeatures;
  /** With `stale`, the last known Terminals of an earlier session. */
  terminals: Terminal[];
  stale: boolean;
  /** Unix ms (this phone's clock) of the newest Terminal list. */
  syncedAtMs?: number;
  /** Changes with every new session to the Host (a confirmation is fenced to one). */
  sessionEpoch?: number;
  /** Grows with every Terminal list from the Host: a larger value is a newer list. */
  listRevision?: number;
  /**
   * Grows with every list that changes what a rights change is confirmed against (which
   * Terminals are listed, whether each runs an agent or ended, anyone's rights).
   */
  rightsRevision?: number;
  /** This phone's push registration with the Host (absent: off). */
  push?: PushHostState;
  /** What its notifications are kept together by. */
  pushThread?: string;
}

export interface Snapshot {
  link: Link;
  me?: Member;
  members: Member[];
  hosts: Host[];
  rosterVersion: number;
  /**
   * The Ring's routing pass on the Hosted Relay as this phone knows it best (the Relay's, or
   * the cached one): whether the Ring has Hosted time and until when. It never gives this
   * phone push (ADR-0010).
   */
  entitlement?: Entitlement;
  /** This phone's own entitlement, as the Push Gateway last answered for it in this Ring. */
  ownEntitlement?: OwnEntitlement;
  /** `<ringId>.<signKey>`: the Ring and this phone's public key. No secret. Absent while unpaired. */
  supportId?: string;
  /** The Ring's Relay is the Hosted Relay (absent: no). */
  relayHosted?: boolean;
  /** A notice from the Relay about the whole Ring. */
  notice?: RelayNotice;
  /** The Ring's id; absent while unpaired. */
  ringId?: string;
  /** The Ring's enrollment units (machines and phones), in Roster order; absent: none. */
  machines?: Machine[];
  /** A Ring change this phone started whose outcome is still being checked ("Finishing…"). */
  pending?: PendingOp;
  /** How a pending Ring change ended once it was settled: show once, then `dismissOutcome()`. */
  outcome?: OpOutcome;
  /**
   * The Startup Parameters this phone offers per agent (kept on this phone, cleared when it
   * forgets the Ring), each list in the order first seen or added. Absent: none.
   */
  offeredParameters?: Record<string, string[]>;
  /** The Projects a person named and those of the listed Terminals, in the order they are shown. */
  projects?: Project[];
  /** The roles an agent can get, in the order they are shown. */
  roles?: AgentRole[];
}

// ---- Machines and Ring changes ----------------------------------------

/** What an enrollment unit is: a computer (Desktop and Daemon), a headless Daemon, a phone. */
export type MachineKind = 'computer' | 'daemon' | 'mobile';

/** One enrollment unit of the Ring: what Remove removes. */
export interface Machine {
  enrollmentId: string;
  kind: MachineKind;
  name: string;
  /** Its members' public keys. */
  memberKeys: string[];
  /** This phone is a member of it. */
  isMe: boolean;
  presence: Presence;
}

export type RingOpKind = 'approve' | 'remove';

/** A Ring change whose outcome is being checked: Try again checks, never sends it again. */
export interface PendingOp {
  kind: RingOpKind;
  /** The machine's name, when known. */
  targetName?: string;
  /** A removal of this phone itself. */
  selfRemoval: boolean;
}

export type OpOutcome =
  /** It happened. `names`: the added machine's names (approve). */
  | { kind: 'done'; op: RingOpKind; names: string[] }
  /** It did not happen. `standaloneRemoved`: the machine's earlier membership was removed. */
  | { kind: 'not-done'; op: RingOpKind; standaloneRemoved: boolean };

/** Why this phone left a Ring by itself: a verified removal, or a join that did not happen. */
export interface AsideNotice {
  /** `join-not-done`: this phone's own interrupted join was checked and did not happen. */
  reason: 'removed' | 'join-not-done';
  ringId: string;
  /** Unix ms. */
  atMs: number;
}

/** A machine added by approving its Device Code. */
export interface ApprovedMachine {
  enrollmentId: string;
  kind: MachineKind;
  names: string[];
  /** Its earlier standalone (headless) membership was replaced in the same approval. */
  replacedStandalone: boolean;
}

/** Device Code words checked by the shared rules (`invalid_code`, `unknown_word`). Never echoes them. */
export type DeviceCodeCheck = { ok: true } | { ok: false; code: string };

// ---- Access of the Ring and this phone ----------------------------------------------------------------------

export type Tier = 'push' | 'hosted';

/** The Ring's routing pass (a Push Gateway entitlement token) and what it says. */
export interface Entitlement {
  /** The token (what a `hosted` proof renews the pass with). */
  token: string;
  tier: Tier;
  /**
   * The gateway's identity of the entitlement that credits the Ring (`grant:…`): equal to `OwnEntitlement.ref` when the Hosted time comes from this phone.
   */
  purchaseRef: string;
  /** Unix seconds. */
  issuedAt: number;
  /** Unix seconds; invalid from this instant on. */
  expiresAt: number;
  /** Signed by a gateway key this app knows, for this Ring. */
  verified: boolean;
  expired: boolean;
  /**
   * Unix seconds: the latest expiry among all the Hosted tokens of this Ring the phone knows
   * (the Relay's slot and its cache, verified or not); can be later than `expiresAt`. Absent:
   * no Hosted token known.
   */
  hostedUntil?: number;
}

/** This phone's own entitlement (push belongs to it, not to the Ring). */
export interface OwnEntitlement {
  /** `grant:ring:…` or `grant:phone:…`. */
  ref: string;
  tier: Tier;
  /** Unix seconds: the end of the grant. */
  entitledUntil: number;
  /** For life: `entitledUntil` is only a rolling number then, never to be shown. */
  lifetime?: boolean;
}

/** What `RingClient.gatewayRequest` signs. */
export interface GatewayRequestInput {
  /** The Ring the caller means: refused (`stale`) when it is not this phone's Ring any more. */
  ringId: string;
  platform: 'ios' | 'android';
  deviceToken?: string;
  /** iOS only, with a `deviceToken`. */
  apnsEnv?: 'production' | 'development';
  /** Unix seconds, now. */
  atS: number;
  proof: RegisterProof;
}

/** A signed registration and the Ring it is for. */
export interface GatewayRegistration extends SignedRegistration {
  ringId: string;
}

/** The Ring's daily quota on the Relay is used up until `resetAt` (Unix seconds). */
export type RelayNotice = { kind: 'quota'; resetAt: number };

/** What became of putting an entitlement token on the Relay. */
export type PutOutcome =
  | { kind: 'stored' }
  /** The Relay already holds a token at least as good: nothing was sent. */
  | { kind: 'kept-better' }
  /** Not connected: nothing was sent (the token is kept and put on the next connection). */
  | { kind: 'not-connected' }
  | { kind: 'refused'; detail: string }
  /** Not a token for this Ring: nothing was sent or kept. */
  | { kind: 'invalid'; reason: string };

export interface RingSummary {
  ringId: string;
  relayUrl: string;
  rosterVersion: number;
  me: Member;
}

export type DeviceStatus =
  /**
   * `notice`: why this phone left a Ring by itself, until it pairs again. `joining`: this
   * phone's own interrupted join is being finished (no new pairing meanwhile).
   */
  | { kind: 'unpaired'; notice?: AsideNotice; joining?: boolean }
  | { kind: 'paired'; ring: RingSummary; protection: KeyProtection }
  | { kind: 'keys-unavailable'; ring?: RingSummary };

export interface OfferPreview {
  ringId: string;
  relayUrl: string;
  desktopSignKey: string;
  /** Unix seconds. */
  expiresAt: number;
}

/** Why the computer refused to resume a session (see `RingFailure` `daemon`). */
export type SessionRefusal = 'open' | 'closing';

/**
 * A usage read a Host can answer: Claude Code's statusline setup, Claude's rate limits, or
 * Codex's limits from its last run.
 */
export type UsageRead = 'statusline' | 'claude' | 'codex';

export type RingFailure =
  | { kind: 'invalid-offer'; message: string }
  /** `code`: ottiri-protocol's PairError code (expired, used, pin, cancelled, …). */
  | { kind: 'pairing'; code: string }
  | { kind: 'already-paired' }
  | { kind: 'not-paired' }
  | { kind: 'busy' }
  | { kind: 'keys-unavailable' }
  | { kind: 'keystore'; message: string }
  | { kind: 'network'; message: string }
  | { kind: 'internal'; message: string }
  // Requests to a Host (a new chat). Nothing reached the Daemon:
  | { kind: 'unknown-host' }
  | { kind: 'host-offline' }
  /** The Host's Ottiri lacks `capability` (an older version). */
  | { kind: 'unsupported'; capability: string }
  /**
   * The Daemon answered with an error. `forbidden`: refused for this phone (an unknown
   * Project). `indeterminate`: a Terminal may have started anyway. `session`: a resume was
   * refused because the session runs in another Terminal (`open`) or that Terminal is
   * still closing (`closing`, retryable); nothing started.
   */
  | {
      kind: 'daemon';
      /** Its English message, without the error code it may start with (`code`). */
      message: string;
      /** The ottiri-protocol error code its message started with (`<code>: …`), if any. */
      code?: string;
      forbidden: boolean;
      indeterminate: boolean;
      session?: SessionRefusal;
    }
  /** Sent, but no answer came (`ended` or `timeout`): the Daemon may have acted on it. */
  | { kind: 'indeterminate'; reason: string }
  /**
   * Checked against an out-of-date view (`session`: the Host's session changed; `terminal`:
   * the Terminal is no longer listed or eligible): nothing was sent.
   */
  | { kind: 'stale'; reason: string }
  /** A Chat View reply the computer (or the phone's own check) refused: nothing was typed. */
  | { kind: 'reply-refused'; reason: ReplyRefusal; returned: boolean }
  /** A Chat View reply whose text cannot be sent (the shared rules): nothing was sent. */
  | { kind: 'invalid-reply'; reason: InvalidReply }
  /**
   * A Terminal name the shared rules refuse (`blank`, `too-long`, `controls`; from a computer
   * also `type`, `non-canonical`). `maxChars`: the limit in Unicode characters.
   */
  | { kind: 'invalid-name'; reason: string; maxChars: number }
  /** A Startup Parameter the shared rules refuse, checked on the phone: nothing was sent. */
  | { kind: 'invalid-parameter'; reason: ParamInvalidReason }
  /**
   * The computer refused one Startup Parameter and changed nothing. `entry`: as it wrote it
   * (a credential, inline or shell-valued entry shows only its option and key); `code`: the
   * reason code; `reason`: its English text.
   */
  | { kind: 'parameter-refused'; entry: string; code: string; reason: string }
  /**
   * A Ring change (adding a machine, removing one) failed. `code`: `invalid_code`,
   * `unknown_word`, `not_found`, `closed`, `expired`, `already_used`, `not_approver`,
   * `not_authorized`, `offline`, `cancelled`, `conflict`, `refused`, `uncertain` (sent, the
   * outcome is checked by itself: `snapshot.pending`), `busy`, `not_done_standalone`.
   */
  | { kind: 'ring-change'; code: string }
  /**
   * The computer refused a rights change with its code (`already_held`, `limit_reached`,
   * `not_found`, `unknown_terminal`, `self_target`, `not_agent`, `remote_unsupported`,
   * `bad_request`, `person_only`, `exited`, …) and its English `message`.
   */
  | { kind: 'rights'; code: string; message: string };

/** Why the shared rules refuse a Startup Parameter (or a list of them). */
export type ParamInvalidReason = 'empty' | 'too-long' | 'control' | 'too-many' | 'duplicate';

/** A typed Startup Parameter as it would be stored (trimmed), or why it cannot be one. */
export type ParamCheck = { ok: true; entry: string } | { ok: false; reason: 'empty' | 'too-long' | 'control' };

/** A Terminal name as the computer would save it (trimmed), or why it cannot be one. */
export type NameCheck = { ok: true; name: string } | { ok: false; reason: string; maxChars: number };

/**
 * Why a reply was not typed. Refused when it was sent (`returned` false): `needs-you` (a
 * Permission Prompt or question is current), `queue-full` (eight replies wait already),
 * `not-chat`, `ended` (the agent exited), `backlog-full`, `stuck`, `no-nonblock` (the
 * Terminal cannot take replies), `unsupported` (the Host has no replies), `gone` (no such
 * Terminal). Came back after it waited on the computer (`returned` true): `needs-you`,
 * `ended`, `expired` (30 minutes), `not-ready` (the agent's input never showed), `cancelled`
 * (taken back), `stopping` (Ottiri stopped or updated), `stuck`, `other` (a reason
 * this app does not know).
 */
export type ReplyRefusal =
  | 'needs-you'
  | 'queue-full'
  | 'not-ready'
  | 'not-chat'
  | 'ended'
  | 'backlog-full'
  | 'stuck'
  | 'no-nonblock'
  | 'unsupported'
  | 'gone'
  | 'expired'
  | 'cancelled'
  | 'stopping'
  | 'other';

/** Where a reply is while it waits on the computer: held (`queued`), or being typed. */
export type ReplyProgress = 'queued' | 'typing';

/**
 * Why a reply cannot be sent: its text is blank, over 16 KiB, or has control characters;
 * its photo is not a JPEG the core can read (`photo`) or is over 2 MiB (`photo-too-large`).
 */
export type InvalidReply = 'blank' | 'too-long' | 'control' | 'photo' | 'photo-too-large';

/** A photo to send with a reply: standard base64 of a JPEG (see `src/ui/photo.ts`). */
export interface ReplyPhoto {
  b64: string;
}

export class RingError extends Error {
  constructor(readonly failure: RingFailure) {
    super(failure.kind);
    this.name = 'RingError';
  }
}

export const emptySnapshot: Snapshot = {
  link: { kind: 'idle' },
  members: [],
  hosts: [],
  rosterVersion: 0,
};

// ---- The Chat View ---------------------------------------------------------------------

/** One item of an agent conversation. Memory only: never stored on the phone. */
export type ChatItem =
  /**
   * `from`: the Host typed it for an agent (its text still begins with the sender line, which
   * the row hides). `uncertain`: no `from`, yet it begins with a sender line: never counted as
   * this phone's reply, shown whole.
   */
  | { kind: 'user'; text: string; truncated: boolean; from?: ChatSender; uncertain?: boolean }
  | { kind: 'agent'; text: string; truncated: boolean }
  /** `step`: what it does, from a Host that says so. For a change `input` is its lines (`+`, `-`, ` `, or `@` before a place). */
  | { kind: 'tool-call'; call?: string; name: string; summary: string; input?: string; truncated: boolean; step?: ChatStep }
  /** `declined`: the person said no, or stopped it. */
  | { kind: 'tool-result'; call?: string; text: string; error: boolean; truncated: boolean; declined?: boolean }
  /** A command of a call before it failed, whatever the call's result says. */
  | { kind: 'command-failed'; command: string }
  /** The agent replaced what came before by its own summary (blank: it keeps that to itself). Nobody said this. */
  | { kind: 'compacted'; summary: string; truncated: boolean };

export type StepKind =
  | 'read' | 'search' | 'run' | 'edit' | 'write' | 'web' | 'web-search' | 'agent' | 'wait' | 'plan' | 'question' | 'other';

export interface ChatStep {
  kind: StepKind;
  target: string;
  /** What the agent says it is for. */
  about?: string;
  /** Lines of a change. */
  added?: number;
  removed?: number;
}

export interface ChatEntry {
  /** Unique and stable until the next reset. */
  id: string;
  /** Unix ms (the Host's clock). */
  atMs?: number;
  item: ChatItem;
}

export type ChatState =
  | { kind: 'connecting' }
  | { kind: 'live' }
  /** The Host's Ottiri has no session stream (too old). */
  | { kind: 'unsupported' }
  | { kind: 'unavailable'; reason: string }
  /** The Terminal was closed. */
  | { kind: 'gone' };

export type ChatEvent =
  /** Replaces everything shown (oldest entry first). `session` absent: none linked yet. */
  | { kind: 'reset'; session?: string; entries: ChatEntry[]; hasOlder: boolean }
  | { kind: 'append'; entries: ChatEntry[] }
  /** The page before everything shown, after loadOlder(). */
  | { kind: 'older'; entries: ChatEntry[]; hasOlder: boolean }
  /** Asking for older entries did not succeed (or made no progress): ask again only on request. */
  | { kind: 'older-failed' }
  | { kind: 'state'; state: ChatState }
  /**
   * Where a message an agent (or `ottirid mcp`) sent into this Terminal is. `leftInInput`: its
   * Enter was withheld, the text may wait in the input box. A later event for the same
   * `reply` replaces it.
   */
  | { kind: 'agent-send'; reply: string; from: ChatSender; leftInInput: boolean };

export interface ChatSubscription {
  /** Asks for the page before everything shown; ignored while one is on its way. */
  loadOlder(): void;
  /**
   * The person dismissed the left-in-input notice: the core forgets it (it keeps it per
   * Terminal and session, also while no Chat View is open).
   */
  dismissLeftInInput(): void;
  /** No more events. Idempotent. */
  close(): void;
}

// ---- New chat ---------------------------------------------------------------------------

/** A Project a new chat can start in, from the Host's agent history. */
export interface ProjectChoice {
  /** The directory on the Host. */
  path: string;
  name: string;
  /** ISO 8601 (the Host's clock); empty when unknown. */
  lastActive: string;
  /** Agents with history there (`claude`, `codex`), the most recently used first. */
  agents: string[];
}

export interface StartChat {
  hostKey: string;
  /** A ProjectChoice's path. */
  cwd: string;
  agent: string;
  /** The first message (not blank, at most 16 KiB). */
  message: string;
  projectName: string;
  /** The id of the Project the user chose, empty for none; absent: the one its folder suggests. */
  project?: string;
  /** The id of the role its agent gets; absent: none. */
  role?: string;
}

// ---- Past sessions and favourites ---------------------------------------------------------

/** One past Claude Code or Codex session of a Project. Memory only: never stored on the phone. */
export interface PastSession {
  id: string;
  /** `claude` or `codex`. */
  agent: string;
  /** The session's name or first prompt; empty when it has none. */
  title: string;
  /** When the session last changed (Unix ms, the Host's clock). */
  modifiedMs: number;
  messageCount: number;
  gitBranch?: string;
}

/** Where the next page starts (the last session of the page before). */
export interface PastSessionsCursor {
  modifiedMs: number;
  agent: string;
  id: string;
}

export interface PastSessionsPage {
  /** Newest first. */
  sessions: PastSession[];
  /** Absent on the last page. */
  next?: PastSessionsCursor;
}

export interface ResumeSession {
  hostKey: string;
  /** The Project's directory on the Host. */
  cwd: string;
  agent: string;
  sessionId: string;
  /** The session's title ("" for none: the computer names it). */
  title: string;
  projectName: string;
}

export interface ResumeResult {
  /** The Terminal that runs the session. */
  terminal: string;
  /** It was open already there; nothing was started. */
  existing: boolean;
}

/** A starred Project, kept on this phone only (cleared by Forget). */
export interface Favourite {
  hostKey: string;
  /** The Project's directory on the Host (exact). */
  path: string;
  /** Its name when starred (shown while the Host is offline). */
  name: string;
  addedAtMs: number;
}

// ---- The Terminal View ---------------------------------------------------------------

export type LiveState =
  /** No session with the Host yet, or reconnecting: attaches when there is one. */
  | { kind: 'waiting' }
  | { kind: 'live' }
  /** The Host's Ottiri has no Terminal View (too old). */
  | { kind: 'unsupported' }
  | { kind: 'refused'; reason: string }
  /** The Terminal no longer exists. */
  | { kind: 'gone' };

export type LiveEvent =
  | { kind: 'state'; state: LiveState }
  /** The size applied to the Terminal (on attach, and whenever it changes). */
  | { kind: 'size'; cols: number; rows: number }
  /** Raw terminal bytes, standard base64. */
  | { kind: 'output'; b64: string }
  /** The agent exited; no output follows. */
  | { kind: 'exit'; code: number }
  /** What became of typing that could not be sent at once. */
  | { kind: 'typing'; state: TypingState };

export type TypingState =
  /** It waits for the connection. */
  | { kind: 'kept' }
  | { kind: 'sent' }
  /** It was not sent, or only a `part` of it, and never will be. */
  | { kind: 'lost'; why: 'too-long' | 'restarted' | 'asks'; part: boolean };

export interface LiveTerminal {
  /** Types into the Terminal: now, or when the connection is back within a few seconds (a `typing`
   *  event says so). False when neither. The first input claims the size. */
  input(s: string, handledCompletionId?: string, sessionEpoch?: number): boolean;
  /** The size that fits this phone; applied only once this phone types. */
  resize(cols: number, rows: number): void;
  /** Leaves the Terminal (the computer detaches this phone). Idempotent. */
  close(): void;
}

/** What became of a Permission Prompt answer the computer could have typed. */
export type AnswerOutcome = 'answered' | 'already-answered';

/**
 * What became of a Stop: `asked` (the key was typed), `not-working` (that turn is over),
 * `not-now` (the agent shows something else: only the Terminal View can stop it).
 */
export type StopOutcome = 'asked' | 'not-working' | 'not-now';

// ---- Push notifications ------------------------------------------------------------

/** Which Agent Status changes push to this phone. */
export interface PushTriggers {
  needsYou: boolean;
  finished: boolean;
  /** An agent asks for access (a Link or Control). Absent counts as on. */
  asksAccess?: boolean;
}

/** This phone's registration with the Push Gateway, without the blob. */
export interface PushEnrollment {
  registeredAtMs: number;
  /** Unix seconds. */
  expiresAtS: number;
  /** A digest of the device token it was made for. */
  tokenDigest: string;
}

/** What a push sync starts from; its commit must name the same Ring, identity and revision. */
export interface PushSyncState {
  ringId?: string;
  identity?: string;
  revision: number;
  enrollment?: PushEnrollment;
  triggers: PushTriggers;
  /** Notifications show what an agent wrote. Absent counts as on. */
  agentWords?: boolean;
}

/** The notification templates (strings.push), formatted in Rust when a push opens. */
export interface PushTexts {
  needsYou: string;
  finished: string;
  body: string;
  bodyWithTitle: string;
  moreNeedYou: string;
  more: string;
  publicTitle: string;
  publicBody: string;
  dropped: string;
  channelNeedsYou: string;
  channelFinished: string;
  asksAccess: string;
  channelAsksAccess: string;
  agentClaude: string;
  agentCodex: string;
}

/** A gateway registration to commit (see `RingClient.setPushEnrollment`). */
export interface PushEnrollmentCommit {
  ringId: string;
  identity: string;
  revision: number;
  blob: string;
  expiresAtS: number;
  tokenDigest: string;
  texts: PushTexts;
}

/** What a notification tap opens (resolved from its handle). */
export interface PushTap {
  hostKey: string;
  terminalId: string;
  /** The push's status (`needs-you`, `finished`, `asks-access`; empty: not known). */
  status: string;
}

/** What the app needs from the Rust core. */
export interface RingClient {
  status(): DeviceStatus;
  snapshot(): Snapshot;
  /** Throws a RingError (`invalid-offer`). */
  parseOffer(text: string): OfferPreview;
  pair(offer: string, deviceName: string): Promise<RingSummary>;
  cancelPairing(): void;
  connect(): Promise<void>;
  /**
   * The person asks for the newest state: retries what waits and connects again what no longer
   * answers. Over after 10 s at the latest; what came of it is in the snapshot.
   */
  refresh(): Promise<void>;
  disconnect(): Promise<void>;
  forget(): Promise<void>;
  /**
   * The user opened this Terminal as its row showed it: `statusAtMs` is the row's (0 when
   * absent). A newer finish stays unread.
   */
  markRead(hostKey: string, terminalId: string, statusAtMs: number, completionId?: string): void;
  /**
   * The user saw this notice; `done`: what the agent needed is dealt with. It counts at once and
   * goes to the Host now or with the next connection. Never throws.
   */
  noticeSeen(hostKey: string, terminalId: string, notice: string, done: boolean): void;
  acknowledgeInput(hostKey: string, terminalId: string, completionId: string, sessionEpoch: number): Promise<void>;
  /**
   * Follows the conversation of an agent Terminal (the Chat View) until close(): its state,
   * the newest page, then every new entry, across reconnects. Never throws.
   */
  openChat(hostKey: string, terminalId: string, cb: (e: ChatEvent) => void): ChatSubscription;
  /**
   * The Projects a Host can start a new chat in, the most recently used first. Throws a
   * RingError; `signal` abandons the request.
   */
  listProjects(hostKey: string, signal?: AbortSignal): Promise<ProjectChoice[]>;
  /**
   * Starts a new chat with its first message; the new Terminal's id. Throws a RingError
   * (`indeterminate`, or `daemon` with `indeterminate`: it may have started anyway).
   */
  startChat(req: StartChat): Promise<string>;
  /** The Host the last new chat started on. */
  lastChatHost(): string | undefined;
  /**
   * One page of a Project's past sessions on a Host, newest first, after `before` (absent:
   * the newest). Throws a RingError (`unsupported` without `project.sessions`; `daemon` with
   * `forbidden` for a Project the Host's history no longer has); `signal` abandons it.
   */
  listPastSessions(
    hostKey: string,
    cwd: string,
    before?: PastSessionsCursor,
    signal?: AbortSignal,
  ): Promise<PastSessionsPage>;
  /**
   * Resumes a past session in a new agent Terminal, or returns the live Terminal that has it
   * open already (`existing`, nothing started). Throws a RingError (`indeterminate`, or
   * `daemon` with `indeterminate`: it may have started; `stale` `list`: the Host's Terminals
   * are not current yet, nothing was sent).
   */
  resumeSession(req: ResumeSession): Promise<ResumeResult>;
  /**
   * One agent-subscription usage read from a Host's Daemon, as the JSON
   * text it answered: parse it defensively (`ui/usage`). Needs the Host's session to be Ready.
   * Throws a RingError (`host-offline`, `network`, `daemon` when an older Ottiri refuses it);
   * `signal` abandons it.
   */
  readUsage(hostKey: string, read: UsageRead, signal?: AbortSignal): Promise<string>;
  /** The starred Projects, oldest first. */
  favourites(): Favourite[];
  /**
   * Stars (`on`) or unstars a Project; resolves once stored, with the favourites now.
   * Throws a RingError (`not-paired`, `internal` past 200).
   */
  setFavourite(fav: { hostKey: string; path: string; name: string }, on: boolean): Promise<Favourite[]>;
  /** The App lock's timeout in seconds (300 when none is set). */
  appLockAfterS(): number;
  /**
   * Stores the App lock's timeout (0, 60, 300, 900 or 3600 seconds); resolves once it is
   * written. Throws a RingError (`not-paired`, `internal` for any other value or a failed
   * write).
   */
  setAppLockAfterS(s: number): Promise<void>;
  /**
   * Opens the Terminal View of an agent Terminal (closing the one open before) until
   * close(): its state, its size, then its output, across reconnects. Never throws.
   */
  openLive(hostKey: string, terminalId: string, cb: (e: LiveEvent) => void): LiveTerminal;
  /**
   * Closes a Terminal on every computer (removes an ended one), only on the Host session
   * `sessionEpoch` (the one the user confirmed in; otherwise `stale`). Throws a RingError
   * (`indeterminate`: it may have closed; the next snapshot shows it). `persistent`: the
   * user confirmed that this ends a persistent one; without it the computer refuses that.
   */
  closeTerminal(hostKey: string, terminalId: string, sessionEpoch: number, persistent?: boolean): Promise<void>;
  /** Marks a Terminal as persistent on every device, or removes the mark. Throws a RingError. */
  persistTerminal(hostKey: string, terminalId: string, on: boolean, sessionEpoch: number): Promise<void>;
  /** Puts a Terminal into a Project on every device (empty: none). Throws a RingError. */
  moveTerminal(hostKey: string, terminalId: string, project: string, sessionEpoch: number): Promise<void>;
  /** Gives a Terminal's agent a role on every device (empty: none). Throws a RingError. */
  setRole(hostKey: string, terminalId: string, role: string, sessionEpoch: number): Promise<void>;
  /** The Project each of at most 200 folders suggests, in their order. Throws a RingError. */
  projectsAt(hostKey: string, folders: string[], signal?: AbortSignal): Promise<(NamedProject | undefined)[]>;
  /** A Project's name checked by the shared rules. Never throws. */
  checkProjectName(text: string): NameCheck;
  /**
   * A new Project; its id. This and `changeProject` are done on this phone at once, and each
   * computer gets them as soon as it is connected. Throws a RingError.
   */
  createProject(name: string): Promise<string>;
  changeProject(change: ProjectChange): Promise<void>;
  /**
   * Restarts an agent Terminal with skip-permissions set to `skip`, resuming its session,
   * only on the Host session `sessionEpoch` (otherwise `stale`).
   * `false`: it already had that value. Throws a RingError (`indeterminate`: it may have
   * restarted; the next snapshot shows the value).
   */
  relaunch(hostKey: string, terminalId: string, skip: boolean, sessionEpoch: number): Promise<boolean>;
  /**
   * Relaunches an agent Terminal with exactly `parameters` as its Startup Parameters (`[]`
   * clears them), resuming its session; skip-permissions stays. Any direct agent with a
   * session, also an ended Terminal (it starts again). Only on the Host session
   * `sessionEpoch` and the agent session `agentSession` (otherwise `stale`, nothing sent).
   * `false`: nothing changed. Throws a RingError: `invalid-parameter` (nothing sent),
   * `parameter-refused` (nothing changed), `indeterminate` (it may have restarted; the next
   * snapshot shows the parameters), `stale` (`cancelled`: withdrawn by `op` before it went
   * out), `busy`/`timeout`-like `network` kinds and offline kinds.
   */
  applyStartupParameters(
    hostKey: string,
    terminalId: string,
    parameters: string[],
    agentSession: string,
    sessionEpoch: number,
    op: number,
  ): Promise<boolean>;
  /**
   * A new id for one applyStartupParameters call, registered with the core at once: a
   * cancelStartupParameters from now on is kept until that call consumes it.
   */
  beginStartupParameters(): number;
  /**
   * Withdraws applyStartupParameters call `op`. True: withdrawn before the send (it then
   * fails `stale` `cancelled`; a call not started yet never sends). False: it went out
   * already, or the call has ended.
   */
  cancelStartupParameters(op: number): boolean;
  /** A typed Startup Parameter checked by the shared rules (through the Rust core). Never throws. */
  checkStartupParameter(text: string): ParamCheck;
  /** Offers `entries` for `agent` (the typed entries of an Apply), each one not offered yet. */
  addOfferedParameters(agent: string, entries: string[]): Promise<void>;
  /**
   * Removes `entry` from the Startup Parameters offered for `agent`. `false`: a Terminal of
   * that agent holds it now, nothing changed.
   */
  removeOfferedParameter(agent: string, entry: string): Promise<boolean>;
  /**
   * Changes the rights of agent Terminal `holderId` by exactly `change`, once (Agent access).
   * An enabling change needs a fresh confirmation in the app first; `op` comes from
   * `beginRightsChange` after it. `basis`: what it was confirmed against; anything moved is
   * `stale` (`session`, `rights`, `terminal`, `target`, `request`; `cancelled`: withdrawn;
   * `used`: `op` already sent a change; `mismatch`: `op` was minted for another change),
   * nothing sent; a list that moves what it was confirmed against before its frame is
   * written stops it the same way. Throws a RingError: `unsupported`,
   * `rights` (the computer refused it, with its code), `indeterminate` (sent, no answer: the
   * next snapshot shows it), `network` `timeout` (not written in time, nothing sent), offline
   * kinds. Resolves with the holder's rights.
   */
  changeRights(hostKey: string, holderId: string, change: RightsChange, basis: RightsBasis, op: number): Promise<Rights>;
  /**
   * The core's confirmation token for one changeRights call of exactly `change` to `holderId`
   * on `hostKey`, minted by the confirmation step after the person confirmed that change and
   * registered at once (see cancelRightsChange). Single use; another change with it is
   * `stale` `mismatch`. Not proof of a biometric check: that is the app's alone.
   */
  beginRightsChange(hostKey: string, holderId: string, change: RightsChange): number;
  /** Withdraws changeRights call `op` (lock, background, sheet closed). True: never written. */
  cancelRightsChange(op: number): boolean;
  /**
   * A Terminal name checked by the shared rules (ottiri-protocol, through the Rust core),
   * the ones the computer applies. Never throws.
   */
  checkTerminalName(text: string): NameCheck;
  /**
   * Renames a Terminal on every computer and phone (`name`), or restores its automatic name
   * (`null`), only on the Host session `sessionEpoch` (otherwise `stale`). Resolves once the
   * computer saved it; the new name shows when a snapshot carries it. Throws a RingError:
   * `invalid-name`, `unsupported` (older computer), `indeterminate` (`not-durable`: saved but
   * not confirmed on disk; `ended`/`timeout`: no answer), `daemon`, offline kinds.
   */
  renameTerminal(hostKey: string, terminalId: string, name: string | null, sessionEpoch: number): Promise<void>;
  /**
   * Answers Permission Prompt `promptId` of an agent Terminal with its option `option`
   * (0-based): the computer types that option's key. Only on the Host session `sessionEpoch`
   * (otherwise `stale`). `already-answered`: the prompt is no longer the one shown (answered
   * or typed at first, or gone); nothing was typed. Throws a RingError (`indeterminate`: the
   * key may have been typed; the next snapshot shows it).
   */
  answerPrompt(
    hostKey: string,
    terminalId: string,
    promptId: number,
    option: number,
    sessionEpoch: number,
  ): Promise<AnswerOutcome>;
  /**
   * Stops the turn an agent Terminal works on since `statusAtMs`, on the Host session
   * `sessionEpoch` only (otherwise `stale`). Throws a RingError.
   */
  stopAgent(hostKey: string, terminalId: string, statusAtMs: number, sessionEpoch: number): Promise<StopOutcome>;
  /** The skills and own commands the agent of a Terminal offers. Throws a RingError. */
  agentCommands(hostKey: string, terminalId: string): Promise<AgentCommand[]>;
  /**
   * Replies to an agent Terminal from the Chat View: the computer holds
   * the reply until the agent's chat input shows, then types `text` as one paste and Enter,
   * without taking the Terminal's size. Only on the Host session `sessionEpoch` (otherwise
   * `stale`). `replyId`: this attempt's own id (`newReplyId`; a retry gets a new one).
   * `onProgress` hears `queued` (the computer holds it) and `typing` while it waits, also
   * across a new session with the computer. Resolves once paste and Enter were typed.
   * Throws a RingError: `invalid-reply`, or `reply-refused` (nothing typed: `returned`
   * false when refused at once, true when it waited and came back, `cancelled` included);
   * anything else that says nothing was sent (`host-offline`, `busy`, `stale`,
   * `unsupported`, …); or `indeterminate` (`unconfirmed`: pasted but not submitted;
   * `unknown`: the computer no longer knows it; `ended`/`timeout`: no answer): the reply may
   * be in the agent's input or typed, check the conversation. Never sent again by itself.
   *
   * With `photo` (`features.photo`): it is uploaded to the computer first and its path
   * typed before the text, which may then be blank. An upload without an answer is
   * `host-offline` or `timeout`, never `indeterminate`.
   */
  sendReply(
    hostKey: string,
    terminalId: string,
    text: string,
    sessionEpoch: number,
    photo: ReplyPhoto | undefined,
    handledCompletionId: string | undefined,
    replyId: string,
    onProgress?: (p: ReplyProgress) => void,
  ): Promise<void>;
  /**
   * Gets an Artifact from its computer and answers the address on this phone that shows it.
   * The address works once. Throws a RingError (`daemon` when it is gone, `host-offline`, …).
   */
  openArtifact(hostKey: string, artifact: string): Promise<string>;
  /** How far it is while openArtifact gets it, in words and from 0 to 1 (null: size unknown). */
  artifactProgress(hostKey: string, artifact: string, hostName: string): { words: string; part: number | null } | null;
  /** Gets no more of it. It can be opened again at once. */
  stopArtifact(hostKey: string, artifact: string): void;
  /** Takes the notice of this version away, on every device. Throws a RingError. */
  dismissArtifact(hostKey: string, artifact: string, version: number): Promise<void>;
  /** Deletes an Artifact, for every device. Throws a RingError. */
  deleteArtifact(hostKey: string, artifact: string): Promise<void>;
  /** A new id for one attempt to send a reply (a random UUID). */
  newReplyId(): string;
  /**
   * Takes reply `replyId` back while the computer still holds it: true when it was taken
   * back (its `sendReply` then throws `reply-refused` `cancelled`, returned), false when it
   * is being typed or already has an outcome. Throws a RingError (`host-offline`, …).
   */
  cancelReply(hostKey: string, terminalId: string, replyId: string): Promise<boolean>;
  /**
   * Puts an entitlement token from the Push Gateway on the Relay unless it holds a better
   * one (never a downgrade). Throws a RingError (`network`, `internal`).
   */
  putEntitlement(token: string): Promise<PutOutcome>;
  /**
   * Builds this phone's registration for the Push Gateway and signs it with its member key
   * (the body of `POST /v2/register`, with the Ring's Roster chain). Throws a RingError:
   * `stale` when the Ring is not `ringId` any more (Forget, a new pairing; reason `ring-changed`) or
   * this phone is not a Mobile of its Roster (`not_a_member`), `not-paired`,
   * `keys-unavailable`. Nothing else can be signed.
   */
  gatewayRequest(req: GatewayRequestInput): Promise<GatewayRegistration>;
  /**
   * Keeps this phone's own entitlement as the gateway answered the registration `signKey`
   * signed for `ringId` (`null`: it has none). Throws a RingError: `stale` when that is not
   * this phone's identity and Ring any more (the answer is dropped).
   */
  noteOwnEntitlement(ringId: string, signKey: string, e: OwnEntitlement | null): Promise<void>;
  /**
   * Reads the Ring's Roster from its Relay now and takes a newer one (the gateway answered
   * `roster_stale`). Resolves with the head's version. Throws a RingError.
   */
  refreshRoster(): Promise<number>;
  /** The Push Gateway's public keys (b64u) tokens are verified with. Throws a RingError. */
  setGatewayKeys(keys: string[]): void;
  /** The Hosted Relay's URL (the snapshot's `relayHosted` compares its origin). */
  setHostedRelayUrl(url: string): void;
  /**
   * The app became active (`true`) or resigned it (`false`, iOS `inactive`): while a phone is
   * in front the Ring's pushes are held back. Never throws.
   */
  setForeground(on: boolean): void;
  /** What a push sync starts from. */
  pushState(): PushSyncState;
  /**
   * Which Agent Status changes push; resolves once stored, then every Ready Host is
   * registered again. Throws a RingError (`not-paired`, `internal`).
   */
  setPushTriggers(t: PushTriggers): Promise<void>;
  /** Whether notifications show what an agent wrote. Throws like `setPushTriggers`. */
  setAgentWords(on: boolean): Promise<void>;
  /**
   * Commits a Push Gateway registration and registers with the Ready Hosts. Throws a
   * RingError: `stale` (`enrollment`) when the Ring, identity or revision moved on since
   * `pushState()` (nothing written: the sync was superseded).
   */
  setPushEnrollment(c: PushEnrollmentCommit): Promise<void>;
  /** Push off on this phone (no OS permission): unregisters, drops the blob and the seals. */
  clearPushEnrollment(): Promise<void>;
  /** The Host and Terminal of a notification tap's handle, once; `undefined` for a forged one. */
  takePushTap(handle: string): PushTap | undefined;
  /** Device Code words checked by the shared rules (ottiri-protocol). Never throws. */
  checkDeviceCode(text: string): DeviceCodeCheck;
  /**
   * Adds the machine showing these Device Code words to the Ring (this phone approves).
   * Needs the Relay connection. Throws a RingError (`ring-change` with its code; `uncertain`: it is
   * settled by itself and shows as `snapshot.pending`).
   */
  approveDeviceCode(code: string): Promise<ApprovedMachine>;
  /** Stops an approval before it publishes (`cancelled`); after that it settles. */
  cancelApproval(): void;
  /**
   * Removes one enrollment unit (a machine, a phone, this phone itself). Offline: `ring-change`
   * `offline`, nothing sent or queued. This phone's own: the status becomes unpaired.
   */
  removeMachine(enrollmentId: string): Promise<void>;
  /** Try again: checks a pending change, this phone's interrupted join, a refused connection. */
  checkPending(): void;
  /** The snapshot's `outcome` was shown. */
  dismissOutcome(): void;
  /** Called with every new snapshot; returns the unsubscribe function. */
  subscribe(cb: (s: Snapshot) => void): () => void;
  /** No more calls into the native side (unmount, reload). */
  dispose(): void;
}
