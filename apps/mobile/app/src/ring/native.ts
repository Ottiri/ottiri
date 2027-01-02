// The only file that imports the generated bindings (ottiri-ffi). It converts them into the
// app's types (types.ts): numbers for bigints, tagged unions with string kinds.
import {
  AgentState as FfiAgentState,
  AsideReason as FfiAsideReason,
  MachineKind as FfiMachineKind,
  OpOutcome_Tags,
  PendingOpKind as FfiPendingOpKind,
  AnswerOutcome as FfiAnswerOutcome,
  StopOutcome as FfiStopOutcome,
  ChatEvent_Tags,
  ChatItemView_Tags,
  ChatSenderView_Tags,
  ChatState_Tags,
  GrantorView_Tags,
  RequestStateView,
  RequestedRightView_Tags,
  OutcomeStateView,
  type OutcomeView,
  RightsChangeView,
  DeviceStatus_Tags,
  FfiError,
  FfiError_Tags,
  HostSession_Tags,
  KeyProtection as FfiKeyProtection,
  Link_Tags,
  LiveEvent_Tags,
  LiveState_Tags,
  TypingLost,
  TypingState_Tags,
  PresenceView_Tags,
  PushHostState_Tags,
  PutOutcome_Tags,
  RelayNotice_Tags,
  ReplyProgress as FfiReplyProgress,
  RingHandle,
  RosterRole,
  Tier as FfiTier,
  Speaker as FfiSpeaker,
  StepKind as FfiStepKind,
  UpdateSide,
  checkDeviceCode as ffiCheckDeviceCode,
  checkProjectName as ffiCheckProjectName,
  checkTerminalName as ffiCheckTerminalName,
  checkStartupParameter as ffiCheckStartupParameter,
  newReplyId as ffiNewReplyId,
  parseOffer as ffiParseOffer,
  type ApprovedView,
  type AsideNotice as FfiAsideNotice,
  type MachineView,
  type OpOutcome as FfiOpOutcome,
  type PendingOpView,
  type ChatEntryView,
  type ChatSenderView,
  type StepView,
  type GrantorView,
  type RequestedRightView,
  type RightsView,
  type TerminalRefView,
  type ChatEvent as FfiChatEvent,
  type ChatState as FfiChatState,
  type DeviceStatus as FfiDeviceStatus,
  type FavouriteView,
  ApnsEnvironment,
  GatewayPlatform,
  GatewayProof,
  type EntitlementView,
  type OwnEntitlement as FfiOwnEntitlement,
  type HostSession as FfiHostSession,
  type HostView,
  type Link as FfiLink,
  type LiveEvent as FfiLiveEvent,
  type LiveState as FfiLiveState,
  type TypingState as FfiTypingState,
  type MemberView,
  type PastSessionsPageView,
  type PresenceView,
  type PromptView,
  type PushHostState as FfiPushHostState,
  type PushStateView,
  type PutOutcome as FfiPutOutcome,
  type RelayNotice as FfiRelayNotice,
  type ProjectView,
  type RingHandleLike,
  type RingSnapshot,
  type RingSummary as FfiRingSummary,
  type TerminalView,
  UsageRead as FfiUsageRead,
} from 'ottiri-ffi';
import OttiriPush from '../../modules/ottiri-push/src';
import OttiriVault from '../../modules/ottiri-vault/src';
import {
  RingError,
  type AgentState,
  type ApprovedMachine,
  type AsideNotice,
  type DeviceCodeCheck,
  type Machine,
  type MachineKind,
  type OpOutcome,
  type PendingOp,
  type RingOpKind,
  type AnswerOutcome,
  type StopOutcome,
  type ChatEntry,
  type ChatEvent,
  type ChatItem,
  type ChatState,
  type ChatStep,
  type StepKind,
  type ChatSubscription,
  type DeviceStatus,
  type Favourite,
  type Entitlement,
  type GatewayRequestInput,
  type OwnEntitlement,
  type Host,
  type HostSession,
  type KeyProtection,
  type Link,
  type LiveEvent,
  type LiveState,
  type TypingState,
  type LiveTerminal,
  type Member,
  type NameCheck,
  type ParamCheck,
  type ParamInvalidReason,
  type OfferPreview,
  type PastSessionsPage,
  type PermissionPrompt,
  type Presence,
  type ProjectChoice,
  type PushHostState,
  type PushSyncState,
  type PutOutcome,
  type RelayNotice,
  type RingClient,
  type InvalidReply,
  type ReplyProgress,
  type ReplyRefusal,
  type RingFailure,
  type SessionRefusal,
  type RingSummary,
  type Role,
  type AnsweredRequest,
  type ChatSender,
  type Grantor,
  type RequestedRight,
  type Rights,
  type RightsChange,
  type TerminalRef,
  type Notice,
  type Snapshot,
  type Terminal,
  type UsageRead,
} from './types';

const num = (n: bigint | undefined): number | undefined => (n === undefined ? undefined : Number(n));

function role(r: RosterRole): Role {
  switch (r) {
    case RosterRole.Desktop:
      return 'desktop';
    case RosterRole.Daemon:
      return 'daemon';
    default:
      return 'mobile';
  }
}

function presence(p: PresenceView): Presence {
  switch (p.tag) {
    case PresenceView_Tags.Online:
      return { kind: 'online', since: num(p.inner.since) };
    case PresenceView_Tags.NeverConnected:
      return { kind: 'never-connected' };
    case PresenceView_Tags.Closed:
      return { kind: 'closed', reason: p.inner.reason, at: num(p.inner.at) };
    case PresenceView_Tags.Unreachable:
      return { kind: 'unreachable', at: num(p.inner.at) };
    default:
      return { kind: 'unknown' };
  }
}

function member(m: MemberView): Member {
  return {
    signKey: m.signKey,
    name: m.name,
    role: role(m.role),
    presence: presence(m.presence),
    isMe: m.isMe,
  };
}

function link(l: FfiLink): Link {
  switch (l.tag) {
    case Link_Tags.Connecting:
      return { kind: 'connecting', attempt: l.inner.attempt };
    case Link_Tags.Connected:
      return { kind: 'connected', limited: l.inner.limited };
    case Link_Tags.Waiting:
      return { kind: 'waiting', retryInMs: Number(l.inner.retryInMs), error: l.inner.error };
    case Link_Tags.Removed:
      return { kind: 'removed', error: l.inner.error };
    case Link_Tags.Stopped:
      return { kind: 'stopped' };
    default:
      return { kind: 'idle' };
  }
}

function session(s: FfiHostSession): HostSession {
  switch (s.tag) {
    case HostSession_Tags.Opening:
      return { kind: 'opening' };
    case HostSession_Tags.Ready:
      return { kind: 'ready' };
    case HostSession_Tags.NeedsUpdate:
      return {
        kind: 'needs-update',
        update: s.inner.update === UpdateSide.App ? 'app' : 'daemon',
        ours: { ...s.inner.ours },
        theirs: { ...s.inner.theirs },
        daemonVersion: s.inner.daemonVersion,
      };
    case HostSession_Tags.Refused:
      return { kind: 'refused', reason: s.inner.reason };
    case HostSession_Tags.Failed:
      return { kind: 'failed', reason: s.inner.reason };
    default:
      return { kind: 'offline' };
  }
}

const agentStates: Record<number, AgentState> = {
  [FfiAgentState.Working]: 'working',
  [FfiAgentState.NeedsYou]: 'needs-you',
  [FfiAgentState.Finished]: 'finished',
  [FfiAgentState.Ended]: 'ended',
};

export function permissionPrompt(p: PromptView): PermissionPrompt {
  return { id: Number(p.id), text: p.text, options: [...p.options] };
}

export function answerOutcome(o: FfiAnswerOutcome): AnswerOutcome {
  return o === FfiAnswerOutcome.Answered ? 'answered' : 'already-answered';
}

export function stopOutcome(o: FfiStopOutcome): StopOutcome {
  switch (o) {
    case FfiStopOutcome.Asked:
      return 'asked';
    case FfiStopOutcome.NotNow:
      return 'not-now';
    default:
      return 'not-working';
  }
}

// ---- Agent access ----------------------------------------------------

function terminalRef(r: TerminalRefView): TerminalRef {
  return r.host !== undefined ? { host: r.host, terminal: r.terminal } : { terminal: r.terminal };
}

function grantor(g: GrantorView): Grantor {
  switch (g.tag) {
    case GrantorView_Tags.Desktop:
      return { kind: 'desktop' };
    case GrantorView_Tags.Mobile:
      return { kind: 'mobile' };
    case GrantorView_Tags.Terminal:
      return { kind: 'terminal', terminal: terminalRef(g.inner.terminal) };
    case GrantorView_Tags.User:
      return { kind: 'user' };
    default:
      return { kind: 'other-agent' };
  }
}

function requestedRight(r: RequestedRightView): RequestedRight {
  if (r.tag === RequestedRightView_Tags.Link) {
    return {
      kind: 'link',
      ...(r.inner.target ? { target: terminalRef(r.inner.target) } : {}),
      ...(r.inner.targetHint !== undefined ? { targetHint: r.inner.targetHint } : {}),
      answerPrompts: r.inner.answerPrompts,
    };
  }
  if (r.tag === RequestedRightView_Tags.Control) {
    return { kind: 'control' };
  }
  if (r.tag === RequestedRightView_Tags.RingRemove) {
    return { kind: 'ring-remove', device: r.inner.device, expiresAtMs: Number(r.inner.expiresAtMs) };
  }
  // Any other kind is read-only here: never read as Control.
  return { kind: 'other', what: r.tag === RequestedRightView_Tags.Other ? r.inner.kind : 'unknown' };
}

function outcome(o: OutcomeView): NonNullable<AnsweredRequest['outcome']> {
  const state = o.state === OutcomeStateView.Removed ? 'removed' : o.state === OutcomeStateView.Failed ? 'failed' : 'uncertain';
  return { state, ...(o.code !== undefined ? { code: o.code } : {}) };
}

function requestState(s: RequestStateView): AnsweredRequest['state'] {
  switch (s) {
    case RequestStateView.Given:
      return 'given';
    case RequestStateView.Declined:
      return 'declined';
    default:
      return 'expired';
  }
}

export function rights(r: RightsView): Rights {
  return {
    links: r.links.map((l) => ({
      target: terminalRef(l.target),
      answerPrompts: l.answerPrompts,
      by: grantor(l.by),
      atMs: Number(l.atMs),
    })),
    inbound: r.inbound.map((l) => ({
      holder: terminalRef(l.holder),
      answerPrompts: l.answerPrompts,
      by: grantor(l.by),
      atMs: Number(l.atMs),
    })),
    control: r.control,
    requests: r.requests.map((q) => ({
      id: q.id,
      right: requestedRight(q.right),
      ...(q.reason !== undefined ? { reason: q.reason } : {}),
      atMs: Number(q.atMs),
    })),
    answered: r.answered.map((q) => ({
      id: q.id,
      right: requestedRight(q.right),
      state: requestState(q.state),
      atMs: Number(q.atMs),
      answeredAtMs: Number(q.answeredAtMs),
      ...(q.outcome ? { outcome: outcome(q.outcome) } : {}),
    })),
  };
}

export function chatSender(c: ChatSenderView): ChatSender {
  switch (c.tag) {
    case ChatSenderView_Tags.Terminal:
      return {
        kind: 'terminal',
        terminal: terminalRef(c.inner.terminal),
        name: c.inner.name,
        agent: c.inner.agent,
        hostName: c.inner.hostName,
      };
    case ChatSenderView_Tags.User:
      return { kind: 'user', hostName: c.inner.hostName };
    default:
      return { kind: 'other-agent' };
  }
}

export function rightsChange(c: RightsChange): RightsChangeView {
  switch (c.op) {
    case 'link-add':
      return new RightsChangeView.LinkAdd({ target: c.target, answerPrompts: c.answerPrompts });
    case 'link-set-answer':
      return new RightsChangeView.LinkSetAnswer({ target: c.target, answerPrompts: c.answerPrompts });
    case 'link-remove':
      return new RightsChangeView.LinkRemove({ target: c.target });
    case 'control':
      return new RightsChangeView.Control({ on: c.on });
    case 'grant':
      return new RightsChangeView.Grant({ request: c.request, target: c.target, answerPrompts: c.answerPrompts });
    case 'decline':
      return new RightsChangeView.Decline({ request: c.request });
  }
}

function terminal(t: TerminalView): Terminal {
  return {
    id: t.id,
    agent: t.agent,
    cwd: t.cwd,
    title: t.title,
    customTitle: t.customTitle,
    persistent: t.persistent,
    project: t.project,
    projectName: t.projectName,
    suggestedProject: t.suggestedProject ? { ...t.suggestedProject } : undefined,
    role: t.role,
    roleName: t.roleName,
    ...(t.startedBy === undefined ? {} : { startedBy: t.startedBy, managed: t.managed }),
    ...(t.answered?.length ? { answered: t.answered.map((x) => ({ ...x })) } : {}),
    agentStatus: t.agentStatus === undefined ? undefined : agentStates[t.agentStatus],
    statusAtMs: num(t.statusAtMs),
    ...(t.background ? { background: { works: t.background.works, label: t.background.label, more: Number(t.background.more) } } : {}),
    completionAttention: t.completionAttention ? { ...t.completionAttention } : undefined,
    lastLine: t.lastLine
      ? {
          from: t.lastLine.from === FfiSpeaker.User ? 'user' : 'agent',
          text: t.lastLine.text,
          ...(t.lastLine.sender
            ? { sender: chatSender(t.lastLine.sender), senderSkip: t.lastLine.senderSkip }
            : {}),
        }
      : undefined,
    unread: t.unread,
    exitCode: t.exitCode,
    createdAtMs: Number(t.createdAtMs),
    skipPermissions: t.skipPermissions,
    hasSession: t.hasSession,
    startupParameters: [...(t.startupParameters ?? [])],
    prompt: t.prompt ? permissionPrompt(t.prompt) : undefined,
    ...(t.inputHeld ? { inputHeld: true } : {}),
    ...(t.ownScreen ? { ownScreen: true } : {}),
    talks: t.talks,
    takesReplies: t.takesReplies,
    sessionId: t.sessionId,
    ...(t.rights ? { rights: rights(t.rights) } : {}),
    ...(t.notices?.length
      ? { notices: t.notices.map((n) => ({ ...n, kind: n.kind as Notice['kind'], atMs: Number(n.atMs), below: [...n.below] })) }
      : {}),
    ...(t.waitsFor === undefined ? {} : { waitsFor: t.waitsFor, waitsText: t.waitsText }),
    ...(t.artifacts?.length
      ? { artifacts: t.artifacts.map((a) => ({ id: a.id, title: a.title, version: Number(a.version), changedAtMs: Number(a.changedAtMs), ...(a.unseen ? { unseen: true } : {}) })) }
      : {}),
  };
}

export function pushHostState(p: FfiPushHostState | undefined): PushHostState {
  switch (p?.tag) {
    case PushHostState_Tags.Unsupported:
      return { kind: 'unsupported' };
    case PushHostState_Tags.Pending:
      return { kind: 'pending' };
    case PushHostState_Tags.Registered:
      return { kind: 'registered' };
    case PushHostState_Tags.Failed:
      return { kind: 'failed', message: p!.inner.message };
    default:
      return { kind: 'off' };
  }
}

export function pushSyncState(s: PushStateView): PushSyncState {
  return {
    ringId: s.ringId,
    identity: s.identity,
    revision: Number(s.revision),
    enrollment: s.enrollment
      ? {
          registeredAtMs: Number(s.enrollment.registeredAtMs),
          expiresAtS: Number(s.enrollment.expiresAtS),
          tokenDigest: s.enrollment.tokenDigest,
        }
      : undefined,
    triggers: { needsYou: s.triggers.needsYou, finished: s.triggers.finished, asksAccess: s.triggers.asksAccess },
    agentWords: s.agentWords,
  };
}

function host(h: HostView): Host {
  return {
    member: member(h.member),
    session: session(h.session),
    daemon: h.daemon ? { ...h.daemon, capabilities: [...h.daemon.capabilities] } : undefined,
    features: h.features ? { ...h.features } : undefined,
    terminals: h.terminals.map(terminal),
    stale: h.stale,
    syncedAtMs: num(h.syncedAtMs),
    sessionEpoch: Number(h.sessionEpoch),
    listRevision: Number(h.listRevision),
    rightsRevision: Number(h.rightsRevision),
    push: pushHostState(h.push),
    pushThread: h.pushThread,
  };
}

export function entitlement(e: EntitlementView): Entitlement {
  return {
    token: e.token,
    tier: e.tier === FfiTier.Hosted ? 'hosted' : 'push',
    purchaseRef: e.purchaseRef,
    issuedAt: Number(e.issuedAt),
    expiresAt: Number(e.expiresAt),
    verified: e.verified,
    expired: e.expired,
    ...(e.hostedUntil !== undefined ? { hostedUntil: Number(e.hostedUntil) } : {}),
  };
}

export function ownEntitlement(e: FfiOwnEntitlement): OwnEntitlement {
  return {
    ref: e.entitlementRef,
    tier: e.tier === FfiTier.Hosted ? 'hosted' : 'push',
    entitledUntil: Number(e.entitledUntil),
    ...(e.lifetime ? { lifetime: true } : {}),
  };
}

const sec = (n: number) => BigInt(Number.isFinite(n) && n > 0 ? Math.floor(n) : 0);

function ffiOwnEntitlement(e: OwnEntitlement): FfiOwnEntitlement {
  return {
    entitlementRef: e.ref,
    tier: e.tier === 'hosted' ? FfiTier.Hosted : FfiTier.Push,
    entitledUntil: sec(e.entitledUntil),
    lifetime: e.lifetime === true,
    // The shared core also knows store purchases; this app has none.
    storePurchase: false,
    subscription: undefined,
  };
}

function ffiProof(p: GatewayRequestInput['proof']): GatewayProof {
  switch (p.type) {
    case 'grant':
      return GatewayProof.Grant.new();
    case 'hosted':
      return GatewayProof.Hosted.new({ token: p.token });
  }
}

function relayNotice(n: FfiRelayNotice): RelayNotice | undefined {
  return n.tag === RelayNotice_Tags.Quota ? { kind: 'quota', resetAt: Number(n.inner.resetAt) } : undefined;
}

export function putOutcome(o: FfiPutOutcome): PutOutcome {
  switch (o.tag) {
    case PutOutcome_Tags.Stored:
      return { kind: 'stored' };
    case PutOutcome_Tags.KeptBetter:
      return { kind: 'kept-better' };
    case PutOutcome_Tags.NotConnected:
      return { kind: 'not-connected' };
    case PutOutcome_Tags.Refused:
      return { kind: 'refused', detail: o.inner.detail };
    default:
      return { kind: 'invalid', reason: o.inner.reason };
  }
}

export function machineKind(k: FfiMachineKind): MachineKind {
  switch (k) {
    case FfiMachineKind.Computer:
      return 'computer';
    case FfiMachineKind.Daemon:
      return 'daemon';
    case FfiMachineKind.Mobile:
      return 'mobile';
  }
}

function machine(m: MachineView): Machine {
  return {
    enrollmentId: m.enrollmentId,
    kind: machineKind(m.kind),
    name: m.name,
    memberKeys: [...m.memberKeys],
    isMe: m.isMe,
    presence: presence(m.presence),
  };
}

const opKind = (k: FfiPendingOpKind): RingOpKind => (k === FfiPendingOpKind.Approve ? 'approve' : 'remove');

function pendingOp(p: PendingOpView): PendingOp {
  return {
    kind: opKind(p.kind),
    ...(p.targetName !== undefined ? { targetName: p.targetName } : {}),
    selfRemoval: p.selfRemoval,
  };
}

export function opOutcome(o: FfiOpOutcome): OpOutcome {
  return o.tag === OpOutcome_Tags.Done
    ? { kind: 'done', op: opKind(o.inner.kind), names: [...o.inner.names] }
    : { kind: 'not-done', op: opKind(o.inner.kind), standaloneRemoved: o.inner.standaloneRemoved };
}

function asideNotice(n: FfiAsideNotice): AsideNotice {
  return {
    reason: n.reason === FfiAsideReason.JoinNotDone ? 'join-not-done' : 'removed',
    ringId: n.ringId,
    atMs: Number(n.atMs),
  };
}

export function approvedMachine(a: ApprovedView): ApprovedMachine {
  return {
    enrollmentId: a.enrollmentId,
    kind: machineKind(a.kind),
    names: [...a.names],
    replacedStandalone: a.replacedStandalone,
  };
}

export function snapshot(s: RingSnapshot): Snapshot {
  return {
    machines: (s.machines ?? []).map(machine),
    offeredParameters: offeredParameters(s.offeredParameters ?? []),
    ...(s.pending ? { pending: pendingOp(s.pending) } : {}),
    ...(s.outcome ? { outcome: opOutcome(s.outcome) } : {}),
    link: link(s.link),
    me: s.me ? member(s.me) : undefined,
    members: s.members.map(member),
    hosts: s.hosts.map(host),
    rosterVersion: Number(s.rosterVersion),
    entitlement: s.entitlement ? entitlement(s.entitlement) : undefined,
    ...(s.ownEntitlement ? { ownEntitlement: ownEntitlement(s.ownEntitlement) } : {}),
    ...(s.supportId ? { supportId: s.supportId } : {}),
    relayHosted: s.relayHosted,
    notice: s.notice ? relayNotice(s.notice) : undefined,
    ringId: s.ringId,
    projects: (s.projects ?? []).map((p) => ({ id: p.id, name: p.name, changeable: p.changeable, parts: p.parts.map((x) => ({ ...x })),
      communicates: p.communicates, managerAnswers: p.managerAnswers })),
    roles: (s.roles ?? []).map((r) => ({ ...r })),
  };
}

function summary(r: FfiRingSummary): RingSummary {
  return {
    ringId: r.ringId,
    relayUrl: r.relayUrl,
    rosterVersion: Number(r.rosterVersion),
    me: member(r.me),
  };
}

const protections: Record<number, KeyProtection> = {
  [FfiKeyProtection.StrongBox]: 'strongbox',
  [FfiKeyProtection.Tee]: 'tee',
  [FfiKeyProtection.SecureEnclave]: 'secure-enclave',
  [FfiKeyProtection.Software]: 'software',
};

function status(s: FfiDeviceStatus): DeviceStatus {
  switch (s.tag) {
    case DeviceStatus_Tags.Paired:
      return {
        kind: 'paired',
        ring: summary(s.inner.ring),
        protection: protections[s.inner.protection] ?? 'software',
      };
    case DeviceStatus_Tags.KeysUnavailable:
      return { kind: 'keys-unavailable', ring: s.inner.ring ? summary(s.inner.ring) : undefined };
    default: {
      // An older core (or a test double) may send no fields.
      const inner = (s as { inner?: { notice?: FfiAsideNotice; joining?: boolean } }).inner;
      return {
        kind: 'unpaired',
        ...(inner?.notice ? { notice: asideNotice(inner.notice) } : {}),
        ...(inner?.joining ? { joining: true } : {}),
      };
    }
  }
}

const STEP_KINDS: Record<FfiStepKind, StepKind> = {
  [FfiStepKind.Read]: 'read',
  [FfiStepKind.Search]: 'search',
  [FfiStepKind.Run]: 'run',
  [FfiStepKind.Edit]: 'edit',
  [FfiStepKind.Write]: 'write',
  [FfiStepKind.Web]: 'web',
  [FfiStepKind.WebSearch]: 'web-search',
  [FfiStepKind.Agent]: 'agent',
  [FfiStepKind.Wait]: 'wait',
  [FfiStepKind.Plan]: 'plan',
  [FfiStepKind.Question]: 'question',
  [FfiStepKind.Other]: 'other',
};

function chatStep(s: StepView): ChatStep {
  return { kind: STEP_KINDS[s.kind] ?? 'other', target: s.target, about: s.about, added: s.added, removed: s.removed };
}

function chatItem(i: ChatEntryView['item']): ChatItem {
  switch (i.tag) {
    case ChatItemView_Tags.User:
      return {
        kind: 'user',
        text: i.inner.text,
        truncated: i.inner.truncated,
        ...(i.inner.from ? { from: chatSender(i.inner.from) } : {}),
        ...(i.inner.uncertain ? { uncertain: true } : {}),
      };
    case ChatItemView_Tags.Agent:
      return { kind: 'agent', text: i.inner.text, truncated: i.inner.truncated };
    case ChatItemView_Tags.ToolCall:
      return {
        kind: 'tool-call',
        call: i.inner.call,
        name: i.inner.name,
        summary: i.inner.summary,
        input: i.inner.input,
        truncated: i.inner.truncated,
        ...(i.inner.step ? { step: chatStep(i.inner.step) } : {}),
      };
    case ChatItemView_Tags.CommandFailed:
      return { kind: 'command-failed', command: i.inner.command };
    case ChatItemView_Tags.Compacted:
      return { kind: 'compacted', summary: i.inner.summary, truncated: i.inner.truncated };
    default:
      return {
        kind: 'tool-result',
        call: i.inner.call,
        text: i.inner.text,
        error: i.inner.error,
        truncated: i.inner.truncated,
        ...(i.inner.declined ? { declined: true } : {}),
      };
  }
}

function chatEntry(e: ChatEntryView): ChatEntry {
  return { id: e.id, atMs: num(e.atMs), item: chatItem(e.item) };
}

function chatState(s: FfiChatState): ChatState {
  switch (s.tag) {
    case ChatState_Tags.Live:
      return { kind: 'live' };
    case ChatState_Tags.Unsupported:
      return { kind: 'unsupported' };
    case ChatState_Tags.Unavailable:
      return { kind: 'unavailable', reason: s.inner.reason };
    case ChatState_Tags.Gone:
      return { kind: 'gone' };
    default:
      return { kind: 'connecting' };
  }
}

export function chatEvent(e: FfiChatEvent): ChatEvent {
  switch (e.tag) {
    case ChatEvent_Tags.Reset:
      return {
        kind: 'reset',
        session: e.inner.session,
        entries: e.inner.entries.map(chatEntry),
        hasOlder: e.inner.hasOlder,
      };
    case ChatEvent_Tags.Append:
      return { kind: 'append', entries: e.inner.entries.map(chatEntry) };
    case ChatEvent_Tags.Older:
      return { kind: 'older', entries: e.inner.entries.map(chatEntry), hasOlder: e.inner.hasOlder };
    case ChatEvent_Tags.OlderFailed:
      return { kind: 'older-failed' };
    case ChatEvent_Tags.AgentSend:
      return {
        kind: 'agent-send',
        reply: e.inner.reply,
        from: chatSender(e.inner.from),
        leftInInput: e.inner.leftInInput,
      };
    default:
      return { kind: 'state', state: chatState(e.inner.state) };
  }
}

function liveState(s: FfiLiveState): LiveState {
  switch (s.tag) {
    case LiveState_Tags.Live:
      return { kind: 'live' };
    case LiveState_Tags.Unsupported:
      return { kind: 'unsupported' };
    case LiveState_Tags.Refused:
      return { kind: 'refused', reason: s.inner.reason };
    case LiveState_Tags.Gone:
      return { kind: 'gone' };
    default:
      return { kind: 'waiting' };
  }
}

function typingState(s: FfiTypingState): TypingState {
  switch (s.tag) {
    case TypingState_Tags.Kept:
      return { kind: 'kept' };
    case TypingState_Tags.Sent:
      return { kind: 'sent' };
    default: {
      const { why, part } = s.inner;
      return { kind: 'lost', why: why === TypingLost.Asks ? 'asks' : why === TypingLost.Restarted ? 'restarted' : 'too-long', part };
    }
  }
}

export function liveEvent(e: FfiLiveEvent): LiveEvent {
  switch (e.tag) {
    case LiveEvent_Tags.Size:
      return { kind: 'size', cols: e.inner.cols, rows: e.inner.rows };
    case LiveEvent_Tags.Output:
      return { kind: 'output', b64: e.inner.b64 };
    case LiveEvent_Tags.Exit:
      return { kind: 'exit', code: e.inner.code };
    case LiveEvent_Tags.Typing:
      return { kind: 'typing', state: typingState(e.inner.state) };
    default:
      return { kind: 'state', state: liveState(e.inner.state) };
  }
}

export function failure(e: unknown): RingFailure {
  if (!FfiError.instanceOf(e)) {
    return { kind: 'internal', message: String(e) };
  }
  switch (e.tag) {
    case FfiError_Tags.InvalidOffer:
      return { kind: 'invalid-offer', message: e.inner.message };
    case FfiError_Tags.Pairing:
      return { kind: 'pairing', code: e.inner.code };
    case FfiError_Tags.AlreadyPaired:
      return { kind: 'already-paired' };
    case FfiError_Tags.NotPaired:
      return { kind: 'not-paired' };
    case FfiError_Tags.Busy:
      return { kind: 'busy' };
    case FfiError_Tags.KeysUnavailable:
      return { kind: 'keys-unavailable' };
    case FfiError_Tags.Keystore:
      return { kind: 'keystore', message: e.inner.message };
    case FfiError_Tags.Relay:
      return { kind: 'network', message: e.inner.code };
    case FfiError_Tags.Connect:
      return { kind: 'network', message: e.inner.message };
    case FfiError_Tags.Timeout:
      return { kind: 'network', message: 'timeout' };
    case FfiError_Tags.Session:
      return { kind: 'network', message: e.inner.kind };
    case FfiError_Tags.Storage:
    case FfiError_Tags.Internal:
      return { kind: 'internal', message: e.inner.message };
    case FfiError_Tags.UnknownHost:
      return { kind: 'unknown-host' };
    case FfiError_Tags.HostOffline:
      return { kind: 'host-offline' };
    case FfiError_Tags.Unsupported:
      return { kind: 'unsupported', capability: e.inner.capability };
    case FfiError_Tags.Daemon:
      return daemonFailure(e.inner.message);
    case FfiError_Tags.Indeterminate:
      return { kind: 'indeterminate', reason: e.inner.reason };
    case FfiError_Tags.Stale:
      return { kind: 'stale', reason: e.inner.reason };
    case FfiError_Tags.ReplyRefused:
      return replyRefused(e.inner.reason, e.inner.returned);
    case FfiError_Tags.InvalidReply:
      return invalidReply(e.inner.reason);
    case FfiError_Tags.InvalidName:
      return { kind: 'invalid-name', reason: e.inner.reason, maxChars: e.inner.maxChars };
    case FfiError_Tags.InvalidParameter:
      return invalidParameter(e.inner.reason);
    case FfiError_Tags.ParameterRefused:
      return { kind: 'parameter-refused', entry: e.inner.entry, code: e.inner.code, reason: e.inner.reason };
    case FfiError_Tags.Ring:
      return { kind: 'ring-change', code: e.inner.code };
    case FfiError_Tags.Rights:
      return { kind: 'rights', code: e.inner.code, message: e.inner.message };
    default:
      return { kind: 'internal', message: String(e) };
  }
}

const REPLY_REFUSALS: readonly ReplyRefusal[] = [
  'needs-you',
  'queue-full',
  'not-chat',
  'ended',
  'backlog-full',
  'stuck',
  'no-nonblock',
  'unsupported',
  'gone',
];

const REPLY_RETURNS: readonly ReplyRefusal[] = [
  'needs-you',
  'ended',
  'expired',
  'not-ready',
  'cancelled',
  'stopping',
  'stuck',
  'other',
];

/**
 * A reply the core refused (`returned` false) or that came back after it waited on the
 * computer (`returned` true; `reply.rs`). An unknown refusal from a newer core is internal;
 * an unknown return is `other` (it was not typed).
 */
export function replyRefused(reason: string, returned = false): RingFailure {
  if (returned) {
    const r = (REPLY_RETURNS as readonly string[]).includes(reason) ? (reason as ReplyRefusal) : 'other';
    return { kind: 'reply-refused', reason: r, returned: true };
  }
  return (REPLY_REFUSALS as readonly string[]).includes(reason)
    ? { kind: 'reply-refused', reason: reason as ReplyRefusal, returned: false }
    : { kind: 'internal', message: `reply refused: ${reason}` };
}

/** A reply's progress as the app sees it. */
export function replyProgress(p: FfiReplyProgress): ReplyProgress {
  return p === FfiReplyProgress.Queued ? 'queued' : 'typing';
}

const INVALID_REPLIES: readonly InvalidReply[] = ['blank', 'too-long', 'control', 'photo', 'photo-too-large'];

export function invalidReply(reason: string): RingFailure {
  return (INVALID_REPLIES as readonly string[]).includes(reason)
    ? { kind: 'invalid-reply', reason: reason as InvalidReply }
    : { kind: 'internal', message: `invalid reply: ${reason}` };
}

/**
 * The Daemon's refusal prefixes (ottiri-host role.rs; ottiri-protocol OPEN_INDETERMINATE,
 * SESSION_OPEN, which may be followed by ": <terminal>", and SESSION_CLOSING).
 */
const FORBIDDEN = 'forbidden for mobile';
const OPEN_INDETERMINATE = 'open-indeterminate:';
const SESSION_OPEN = 'session is open in another terminal';
const SESSION_CLOSING = 'session is still closing; try again';

/** `<code>: <message>`: an ottiri-protocol ErrorCode (snake_case) and its English message. */
const CODED = /^([a-z]+(?:_[a-z]+)*): ([\s\S]*)$/;

export function daemonFailure(message: string): RingFailure {
  const coded = CODED.exec(message);
  const f: RingFailure = {
    kind: 'daemon',
    message: coded ? coded[2] : message,
    ...(coded ? { code: coded[1] } : {}),
    forbidden: message.startsWith(FORBIDDEN),
    indeterminate: message.startsWith(OPEN_INDETERMINATE),
  };
  const session = sessionRefusal(message);
  return session ? { ...f, session } : f;
}

function sessionRefusal(message: string): SessionRefusal | undefined {
  if (message.startsWith(SESSION_OPEN)) {
    return 'open';
  }
  return message.startsWith(SESSION_CLOSING) ? 'closing' : undefined;
}

const PARAM_INVALID: readonly ParamInvalidReason[] = ['empty', 'too-long', 'control', 'too-many', 'duplicate'];

/** A Startup Parameter the core's shared check refused; an unknown reason is internal. */
export function invalidParameter(reason: string): RingFailure {
  return (PARAM_INVALID as readonly string[]).includes(reason)
    ? { kind: 'invalid-parameter', reason: reason as ParamInvalidReason }
    : { kind: 'internal', message: `invalid parameter: ${reason}` };
}

/** The offered lists of the snapshot, by agent. */
export function offeredParameters(list: readonly { agent: string; entries: string[] }[]): Record<string, string[]> {
  const out: Record<string, string[]> = {};
  for (const o of list) {
    if (o.entries.length > 0) {
      out[o.agent] = [...o.entries];
    }
  }
  return out;
}

/** The core's entry check as a ParamCheck: `invalid-parameter` is the answer, anything else internal. */
export function paramCheck(check: () => string): ParamCheck {
  try {
    return { ok: true, entry: check() };
  } catch (e) {
    const f = failure(e);
    if (f.kind === 'invalid-parameter' && (f.reason === 'empty' || f.reason === 'too-long' || f.reason === 'control')) {
      return { ok: false, reason: f.reason };
    }
    return { ok: false, reason: 'control' };
  }
}

/** The core's name check as a NameCheck: `invalid-name` is the answer, anything else internal. */
export function nameCheck(check: () => string): NameCheck {
  try {
    return { ok: true, name: check() };
  } catch (e) {
    const f = failure(e);
    return f.kind === 'invalid-name'
      ? { ok: false, reason: f.reason, maxChars: f.maxChars }
      : { ok: false, reason: 'internal', maxChars: 0 };
  }
}

/** The core's name for a usage read. */
export function usageRead(r: UsageRead): FfiUsageRead {
  switch (r) {
    case 'statusline':
      return FfiUsageRead.StatuslineSetup;
    case 'claude':
      return FfiUsageRead.ClaudeRateLimits;
    case 'codex':
      return FfiUsageRead.CodexUsage;
    default: {
      const unknown: never = r;
      throw new RingError({ kind: 'internal', message: `unknown usage read ${String(unknown)}` });
    }
  }
}

/** Device Code words checked by the core: its Ring-change code (never the words), anything else internal. */
export function deviceCodeCheck(check: () => void): DeviceCodeCheck {
  try {
    check();
    return { ok: true };
  } catch (e) {
    const f = failure(e);
    return { ok: false, code: f.kind === 'ring-change' ? f.code : 'invalid_code' };
  }
}

/** An operation id for the core. */
function opArg(n: number): bigint {
  return BigInt(Number.isFinite(n) && n > 0 ? Math.floor(n) : 0);
}

/** A Host session number for the core (0 matches no session). */
function epochArg(n: number): bigint {
  return BigInt(Number.isFinite(n) && n > 0 ? Math.floor(n) : 0);
}

function project(p: ProjectView): ProjectChoice {
  return { path: p.path, name: p.name, lastActive: p.lastActive, agents: [...p.agents] };
}

export function pastSessionsPage(p: PastSessionsPageView): PastSessionsPage {
  return {
    sessions: p.sessions.map((s) => ({
      id: s.id,
      agent: s.agent,
      title: s.title,
      modifiedMs: Number(s.modifiedMs),
      messageCount: s.messageCount,
      gitBranch: s.gitBranch,
    })),
    next: p.next ? { modifiedMs: Number(p.next.modifiedMs), agent: p.next.agent, id: p.next.id } : undefined,
  };
}

export function favourite(f: FavouriteView): Favourite {
  return { hostKey: f.host, path: f.path, name: f.name, addedAtMs: Number(f.addedAtMs) };
}

async function guarded<T>(f: () => Promise<T>): Promise<T> {
  try {
    return await f();
  } catch (e) {
    throw new RingError(failure(e));
  }
}

function guardedSync<T>(f: () => T): T {
  try {
    return f();
  } catch (e) {
    throw new RingError(failure(e));
  }
}

/** The Rust core, with the vault installed and the store in the app's private directory. */
export function createNativeRingClient(): RingClient {
  const dataDir = OttiriVault.ensureInstalled();
  // The push opener's directory (the App Group container on iOS); next to the store where
  // the push module is not built in.
  const pushDir = OttiriPush?.pushDir() ?? `${dataDir}/push`;
  const subscribers = new Set<(s: Snapshot) => void>();
  // One listener per attachment. A disposed one is revoked: a delivery Rust queued before
  // the dispose finds it revoked when it finally runs on the JS thread.
  let current: { revoked: boolean } | null = null;
  // The open conversations' tokens, with their Host: dispose and forget revoke them all, a
  // Host refusing this phone (or this phone leaving the Ring) revokes its own, like the
  // snapshot listener. A delivery Rust queued before finds its token revoked.
  const chats = new Map<{ revoked: boolean }, string>();
  // The open Terminal View's token (also in `chats`).
  let currentLive: { revoked: boolean } | null = null;
  const revokeChats = (pred: (hostKey: string) => boolean) => {
    chats.forEach((hostKey, t) => {
      if (pred(hostKey)) {
        t.revoked = true;
        chats.delete(t);
      }
    });
  };
  // Opening the same store again returns the same native owner with the new listener, so
  // a disposed client (an unmount, a reload) opens again on its next use.
  let handle: RingHandleLike | null = null;
  const h = (): RingHandleLike => {
    if (!handle) {
      const token = { revoked: false };
      const listener = {
        onSnapshot(s: RingSnapshot) {
          if (token.revoked) {
            return;
          }
          const converted = snapshot(s);
          if (converted.link.kind === 'removed') {
            revokeChats(() => true);
          } else {
            const refused = new Set(
              converted.hosts.filter((x) => x.session.kind === 'refused').map((x) => x.member.signKey),
            );
            if (refused.size > 0) {
              revokeChats((k) => refused.has(k));
            }
          }
          subscribers.forEach((cb) => cb(converted));
        },
      };
      handle = guardedSync(() => RingHandle.open(dataDir, pushDir, listener));
      current = token;
    }
    return handle;
  };
  return {
    status: () => status(h().status()),
    snapshot: () => snapshot(h().snapshot()),
    parseOffer(text: string): OfferPreview {
      const o = guardedSync(() => ffiParseOffer(text));
      return {
        ringId: o.ringId,
        relayUrl: o.relayUrl,
        desktopSignKey: o.desktopSignKey,
        expiresAt: Number(o.expiresAt),
      };
    },
    pair: (offer, deviceName) => guarded(async () => summary(await h().pair(offer, deviceName))),
    cancelPairing: () => h().cancelPairing(),
    connect: () => guarded(() => h().connect()),
    refresh: () =>
      guarded(async () => {
        await h().connect();
        await h().refresh();
      }),
    disconnect: () => h().disconnect(),
    forget: () => {
      revokeChats(() => true);
      return guarded(() => h().forget());
    },
    noticeSeen: (hostKey, terminalId, notice, done) => h().noticeSeen(hostKey, terminalId, notice, done),
    markRead: (hostKey, terminalId, statusAtMs, completionId) =>
      h().markRead(hostKey, terminalId, BigInt(Math.max(0, Math.floor(statusAtMs))), completionId),
    acknowledgeInput: (hostKey, terminalId, completionId, sessionEpoch) =>
      guarded(() => h().acknowledgeInput(hostKey, terminalId, completionId, epochArg(sessionEpoch))),
    openChat(hostKey, terminalId, cb): ChatSubscription {
      const token = { revoked: false };
      const listener = {
        onChat(e: FfiChatEvent) {
          if (token.revoked) {
            return;
          }
          cb(chatEvent(e));
        },
      };
      let handle: ReturnType<RingHandleLike['openChat']>;
      try {
        handle = h().openChat(hostKey, terminalId, listener);
      } catch (e) {
        // A malformed key or id: nothing to follow.
        const reason = failure(e);
        queueMicrotask(() => {
          if (!token.revoked) {
            cb({ kind: 'state', state: { kind: 'unavailable', reason: reason.kind } });
          }
        });
        return {
          loadOlder() {},
          dismissLeftInInput() {},
          close() {
            token.revoked = true;
          },
        };
      }
      chats.set(token, hostKey);
      return {
        loadOlder() {
          if (!token.revoked) {
            handle.loadOlder();
          }
        },
        dismissLeftInInput() {
          if (!token.revoked) {
            handle.dismissLeftInInput();
          }
        },
        close() {
          if (token.revoked) {
            return;
          }
          token.revoked = true;
          chats.delete(token);
          handle.close();
        },
      };
    },
    listProjects: (hostKey, signal) =>
      guarded(async () => (await h().listProjects(hostKey, signal ? { signal } : undefined)).map(project)),
    startChat: (req) =>
      guarded(() => h().startChat(req.hostKey, req.cwd, req.agent, req.message, req.projectName, req.project, req.role)),
    lastChatHost: () => h().lastChatHost(),
    listPastSessions: (hostKey, cwd, before, signal) =>
      guarded(async () =>
        pastSessionsPage(
          await h().listPastSessions(
            hostKey,
            cwd,
            before
              ? { modifiedMs: BigInt(Math.max(0, Math.floor(before.modifiedMs))), agent: before.agent, id: before.id }
              : undefined,
            signal ? { signal } : undefined,
          ),
        ),
      ),
    resumeSession: (req) =>
      guarded(async () => {
        const r = await h().resumeSession(req.hostKey, req.cwd, req.agent, req.sessionId, req.title, req.projectName);
        return { terminal: r.terminal, existing: r.existing };
      }),
    openArtifact: (hostKey, artifact) => guarded(() => h().openArtifact(hostKey, artifact)),
    artifactProgress: (hostKey, artifact, hostName) =>
      guardedSync(() => {
        const now = h().artifactProgress(hostKey, artifact, hostName);
        return now ? { words: now.words, part: now.part ?? null } : null;
      }),
    stopArtifact: (hostKey, artifact) => guardedSync(() => h().stopArtifact(hostKey, artifact)),
    dismissArtifact: (hostKey, artifact, version) => guarded(() => h().dismissArtifact(hostKey, artifact, version)),
    deleteArtifact: (hostKey, artifact) => guarded(() => h().deleteArtifact(hostKey, artifact)),
    readUsage: (hostKey, read, signal) =>
      guarded(() => h().readUsage(hostKey, usageRead(read), signal ? { signal } : undefined)),
    favourites: () => guardedSync(() => h().favourites().map(favourite)),
    setFavourite: (fav, on) =>
      guarded(async () => (await h().setFavourite(fav.hostKey, fav.path, fav.name, on)).map(favourite)),
    appLockAfterS: () => h().appLockAfterS(),
    setAppLockAfterS: (s) => guarded(() => h().setAppLockAfterS(s)),
    openLive(hostKey, terminalId, cb): LiveTerminal {
      // Revoked like a conversation: dispose, forget and a refusing Host end it, and a
      // delivery Rust queued before finds it revoked. One view at a time, as in the core:
      // opening another revokes the one before's listener (its close() still closes it).
      if (currentLive) {
        currentLive.revoked = true;
        chats.delete(currentLive);
      }
      const token = { revoked: false };
      currentLive = token;
      const listener = {
        onEvent(e: FfiLiveEvent) {
          if (token.revoked) {
            return;
          }
          cb(liveEvent(e));
        },
      };
      let handle: ReturnType<RingHandleLike['openLive']>;
      try {
        handle = h().openLive(hostKey, terminalId, listener);
      } catch {
        // A malformed key or id: nothing to show.
        queueMicrotask(() => {
          if (!token.revoked) {
            cb({ kind: 'state', state: { kind: 'gone' } });
          }
        });
        return {
          input: () => false,
          resize() {},
          close() {
            token.revoked = true;
          },
        };
      }
      chats.set(token, hostKey);
      let closed = false;
      return {
        input: (s, completionId, epoch) => !token.revoked && handle.input(s, completionId, epochArg(epoch ?? 0)),
        resize(cols, rows) {
          if (!token.revoked) {
            const c = (n: number) => Math.min(1000, Math.max(2, Math.floor(n)));
            handle.resize(c(cols), c(rows));
          }
        },
        close() {
          // An older handle never touches a newer view's token.
          if (currentLive === token) {
            currentLive = null;
          }
          token.revoked = true;
          chats.delete(token);
          // Its listener may have been revoked already (another view opened, a dispose),
          // but the native view is closed here, once: a replacement that failed to open
          // never replaced it in the core.
          if (!closed) {
            closed = true;
            handle.close();
          }
        },
      };
    },
    closeTerminal: (hostKey, terminalId, sessionEpoch, persistent = false) =>
      guarded(() => h().closeTerminal(hostKey, terminalId, persistent, epochArg(sessionEpoch))),
    persistTerminal: (hostKey, terminalId, on, sessionEpoch) =>
      guarded(() => h().persistTerminal(hostKey, terminalId, on, epochArg(sessionEpoch))),
    moveTerminal: (hostKey, terminalId, project, sessionEpoch) =>
      guarded(() => h().moveTerminal(hostKey, terminalId, project, epochArg(sessionEpoch))),
    setRole: (hostKey, terminalId, role, sessionEpoch) =>
      guarded(() => h().setRole(hostKey, terminalId, role, epochArg(sessionEpoch))),
    projectsAt: (hostKey, folders, signal) =>
      guarded(async () => (await h().projectsAt(hostKey, folders, signal ? { signal } : undefined)).map((p) => (p ? { ...p } : undefined))),
    checkProjectName: (text) => nameCheck(() => ffiCheckProjectName(text)),
    createProject: (name) => guarded(async () => h().createProject(name)),
    changeProject: (c) =>
      guarded(async () => {
        switch (c.kind) {
          case 'rename':
            return h().renameProject(c.project, c.name);
          case 'join':
            return h().joinProject(c.project, c.into);
          case 'separate':
            return h().separateProject(c.part);
          case 'communicate':
            return h().letProjectCommunicate(c.project, c.on);
          case 'answers':
            return h().letManagerAnswer(c.project, c.on);
          case 'delete':
            return h().deleteProject(c.project);
        }
      }),
    relaunch: (hostKey, terminalId, skip, sessionEpoch) =>
      guarded(() => h().relaunchTerminal(hostKey, terminalId, skip, epochArg(sessionEpoch))),
    checkTerminalName: (text) => nameCheck(() => ffiCheckTerminalName(text)),
    applyStartupParameters: (hostKey, terminalId, parameters, agentSession, sessionEpoch, op) =>
      guarded(() =>
        h().applyStartupParameters(hostKey, terminalId, parameters, agentSession, epochArg(sessionEpoch), opArg(op)),
      ),
    beginStartupParameters: () => {
      try {
        return Number(h().beginStartupParameters());
      } catch {
        // No core: the call that follows fails the same way.
        return 0;
      }
    },
    cancelStartupParameters: (op) => {
      try {
        return h().cancelStartupParameters(opArg(op));
      } catch {
        return false;
      }
    },
    checkStartupParameter: (text) => paramCheck(() => ffiCheckStartupParameter(text)),
    changeRights: (hostKey, holderId, change, basis, op) =>
      guarded(async () =>
        rights(
          await h().changeRights(
            hostKey,
            holderId,
            rightsChange(change),
            { sessionEpoch: epochArg(basis.sessionEpoch), rightsRevision: BigInt(Math.max(0, Math.trunc(basis.rightsRevision))) },
            opArg(op),
          ),
        ),
      ),
    beginRightsChange: (hostKey, holderId, change) => {
      try {
        return Number(h().beginRightsChange(hostKey, holderId, rightsChange(change)));
      } catch {
        // No core: the call that follows fails the same way.
        return 0;
      }
    },
    cancelRightsChange: (op) => {
      try {
        return h().cancelRightsChange(opArg(op));
      } catch {
        return false;
      }
    },
    addOfferedParameters: (agent, entries) => guarded(() => h().addOfferedParameters(agent, entries)),
    removeOfferedParameter: (agent, entry) => guarded(() => h().removeOfferedParameter(agent, entry)),
    renameTerminal: (hostKey, terminalId, name, sessionEpoch) =>
      guarded(() => h().renameTerminal(hostKey, terminalId, name ?? undefined, epochArg(sessionEpoch))),
    answerPrompt: (hostKey, terminalId, promptId, option, sessionEpoch) =>
      guarded(async () =>
        answerOutcome(
          await h().answerPrompt(
            hostKey,
            terminalId,
            BigInt(Number.isFinite(promptId) && promptId > 0 ? Math.floor(promptId) : 0),
            Number.isFinite(option) && option >= 0 ? Math.min(Math.floor(option), 0xffffffff) : 0xffffffff,
            epochArg(sessionEpoch),
          ),
        ),
      ),
    stopAgent: (hostKey, terminalId, statusAtMs, sessionEpoch) =>
      guarded(async () =>
        stopOutcome(await h().stopAgent(hostKey, terminalId, BigInt(Math.max(0, Math.floor(statusAtMs))), epochArg(sessionEpoch))),
      ),
    agentCommands: (hostKey, terminalId) =>
      guarded(async () =>
        (await h().agentCommands(hostKey, terminalId)).map(({ name, text, about }) => ({ name, text, about })),
      ),
    sendReply: (hostKey, terminalId, text, sessionEpoch, photo, completionId, replyId, onProgress) =>
      guarded(() =>
        h().sendReply(hostKey, terminalId, text, photo?.b64, epochArg(sessionEpoch), completionId, replyId, {
          onProgress(p: FfiReplyProgress) {
            onProgress?.(replyProgress(p));
          },
        }),
      ),
    newReplyId: () => guardedSync(() => ffiNewReplyId()),
    cancelReply: (hostKey, terminalId, replyId) => guarded(() => h().cancelReply(hostKey, terminalId, replyId)),
    putEntitlement: (token) => guarded(async () => putOutcome(await h().putEntitlement(token))),
    gatewayRequest: (req) =>
      guarded(async () => {
        const r = await h().gatewayRequest(
          req.ringId,
          req.platform === 'ios' ? GatewayPlatform.Ios : GatewayPlatform.Android,
          req.deviceToken,
          req.deviceToken !== undefined && req.platform === 'ios' && req.apnsEnv
            ? req.apnsEnv === 'development'
              ? ApnsEnvironment.Development
              : ApnsEnvironment.Production
            : undefined,
          sec(req.atS),
          ffiProof(req.proof),
        );
        return { ringId: r.ringId, request: r.request, signKey: r.signKey, sig: r.sig, rosters: [...r.rosters] };
      }),
    noteOwnEntitlement: (ringId, signKey, e) =>
      guarded(() => h().noteOwnEntitlement(ringId, signKey, e ? ffiOwnEntitlement(e) : undefined)),
    refreshRoster: () => guarded(async () => Number(await h().refreshRoster())),
    setGatewayKeys: (keys) => guardedSync(() => h().setGatewayKeys(keys)),
    setHostedRelayUrl: (url) => h().setHostedRelayUrl(url),
    setForeground: (on) => h().setForeground(on),
    pushState: () => pushSyncState(h().pushState()),
    setPushTriggers: (t) => guarded(() => h().setPushTriggers(t.needsYou, t.finished, t.asksAccess ?? true)),
    setAgentWords: (on) => guarded(() => h().setAgentWords(on)),
    setPushEnrollment: (c) =>
      guarded(() =>
        h().setPushEnrollment(
          c.ringId,
          c.identity,
          BigInt(Math.max(0, Math.floor(c.revision))),
          c.blob,
          BigInt(Math.max(0, Math.floor(c.expiresAtS))),
          c.tokenDigest,
          c.texts,
        ),
      ),
    clearPushEnrollment: () => guarded(() => h().clearPushEnrollment()),
    checkDeviceCode: (text) => deviceCodeCheck(() => ffiCheckDeviceCode(text)),
    approveDeviceCode: (code) => guarded(async () => approvedMachine(await h().approveDeviceCode(code))),
    cancelApproval: () => h().cancelApproval(),
    removeMachine: (enrollmentId) => guarded(() => h().removeMachine(enrollmentId)),
    checkPending: () => h().checkPending(),
    dismissOutcome: () => h().dismissOutcome(),
    takePushTap(handle) {
      const t = h().takePushTap(handle);
      return t ? { hostKey: t.host, terminalId: t.terminal, status: t.status } : undefined;
    },
    subscribe(cb) {
      h();
      subscribers.add(cb);
      return () => {
        subscribers.delete(cb);
      };
    },
    dispose() {
      if (current) {
        current.revoked = true;
        current = null;
      }
      revokeChats(() => true);
      handle?.dispose();
      handle = null;
    },
  };
}
