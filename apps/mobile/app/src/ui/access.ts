// Agent access: what the Agent access screen, its picker, the request card
// and the marks show, and what a rights change needs. Pure: the screens render it, the
// controller (useAccessChange.ts) acts on it.
//
// A Terminal's rights live on its Host (the Daemon); this phone shows them from the
// Terminal list and changes them with one `term.rights` change at a time. Every change that
// gives more access (isEnabling) needs a fresh confirmation by the phone's owner, naming that
// exact change; taking access away needs only the unlocked app.
import type {
  AccessLink,
  AccessRequest,
  AnsweredRequest,
  Host,
  RequestedRight,
  RightsChange,
  RingFailure,
  Rights,
  Snapshot,
  Terminal,
  TerminalRef,
} from '../ring/types';
import { strings } from '../strings';
import { ended } from './terminalActionRules';
import { agentAndRole, projectLabel, terminalName } from './terminalName';
import { daemonText } from './daemonText';

const a = strings.access;

// ---- Whether the screen can be used --------------------------------------------------------

/**
 * - `enabled`: rights can be shown and changed.
 * - `read-only`: the Host shows rights but takes no changes from a phone (an older Ottiri).
 * - `unsupported`: the Host keeps no rights (no `agent.control`).
 * - `offline`: no current list from the Host.
 * - `gone`: the Terminal left the list, or its agent ended.
 * - `not-agent`: no agent runs in it.
 */
export type AccessAvailability = 'enabled' | 'read-only' | 'unsupported' | 'offline' | 'gone' | 'not-agent';

export function hostCurrent(host: Host | undefined): boolean {
  return !!host && host.session.kind === 'ready' && !host.stale;
}

export function accessAvailability(host: Host | undefined, t: Terminal | undefined): AccessAvailability {
  if (!host || !t) {
    return 'gone';
  }
  if (!t.agent) {
    return 'not-agent';
  }
  if (!hostCurrent(host) || !host.features) {
    return 'offline';
  }
  if (!host.terminals.some((x) => x.id === t.id) || ended(t)) {
    return 'gone';
  }
  if (!host.features.rights) {
    return 'unsupported';
  }
  return host.features.rightsEdit ? 'enabled' : 'read-only';
}

/** What the screen says for an availability other than `enabled`. */
export function availabilityNote(av: AccessAvailability): string | null {
  switch (av) {
    case 'enabled':
      return null;
    case 'read-only':
      return a.updateNeeded;
    case 'unsupported':
      return a.unavailable.unsupported;
    case 'offline':
      return a.unavailable.offline;
    case 'not-agent':
      return a.unavailable.notAgent;
    default:
      return a.unavailable.gone;
  }
}

/** What came of a given Ring removal, as its answered row says it; `null`: no outcome (yet). */
export function outcomeLabel(o: AnsweredRequest['outcome']): string | null {
  if (!o) {
    return null;
  }
  switch (o.state) {
    case 'removed':
      return a.request.outcome.removed;
    case 'uncertain':
      return a.request.outcome.uncertain;
    default:
      return o.code === 'member_changed' ? a.err.memberChanged : a.request.outcome.failed;
  }
}

/** Whether the Agent access item belongs in a Terminal's actions: an agent on a Host with rights. */
export function accessOffered(host: Host | undefined, t: Terminal | undefined): boolean {
  return !!t?.agent && !!host?.features?.rights;
}

// ---- Names ---------------------------------------------------------------------------------

/** A ref on the holder's own Host (no `host`, or the holder's Host named). */
export function sameHost(ref: TerminalRef, holderHost: Host): boolean {
  return ref.host === undefined || ref.host === holderHost.member.signKey;
}

/** The Host a ref lives on, when this phone knows it. */
export function hostOfRef(ref: TerminalRef, holderHost: Host, snapshot: Snapshot): Host | undefined {
  return sameHost(ref, holderHost) ? holderHost : snapshot.hosts.find((h) => h.member.signKey === ref.host);
}

/** The listed Terminal a ref names, when this phone sees it. */
export function terminalOfRef(ref: TerminalRef, holderHost: Host, snapshot: Snapshot): Terminal | undefined {
  return hostOfRef(ref, holderHost, snapshot)?.terminals.find((t) => t.id === ref.terminal);
}

/** A Terminal's name for a ref: its Tab name when listed, else the first 8 characters of its id. */
export function nameOfRef(ref: TerminalRef, holderHost: Host, snapshot: Snapshot): string {
  const t = terminalOfRef(ref, holderHost, snapshot);
  return t ? terminalName(t) : ref.terminal.slice(0, 8);
}

/** The Link `rights` holds to Terminal `targetId` on the holder's Host. */
export function linkTo(rights: Rights | undefined, targetId: string, holderHost: Host): AccessLink | undefined {
  return rights?.links.find((l) => l.target.terminal === targetId && sameHost(l.target, holderHost));
}

/** Who gave a Link, as its row says it. */
export function grantorLabel(l: { by: AccessLink['by'] }, holderHost: Host, snapshot: Snapshot): string {
  switch (l.by.kind) {
    case 'desktop':
      return a.link.by.desktop;
    case 'mobile':
      return a.link.by.mobile;
    case 'user':
      return a.link.by.user;
    case 'terminal':
      return a.link.by.terminal(nameOfRef(l.by.terminal, holderHost, snapshot));
    default:
      return a.link.by.terminal(strings.chat.agentMessage.hidden);
  }
}

// ---- Marks ---------------------------------------------------------------------------------

export interface AccessMarks {
  control: boolean;
  links: number;
  asks: number;
}

/** What a row and the header mark: Control, the number of Links, pending requests. `null`: none. */
export function accessMarks(t: Terminal | undefined): AccessMarks | null {
  const r = t?.rights;
  if (!r || ended(t)) {
    return null;
  }
  const m = { control: r.control, links: r.links.length, asks: r.requests.length };
  return m.control || m.links > 0 || m.asks > 0 ? m : null;
}

/** The marks as their labels, in the order they show. */
export function accessMarkLabels(m: AccessMarks | null): string[] {
  if (!m) {
    return [];
  }
  const out: string[] = [];
  if (m.asks > 0) {
    out.push(a.mark.asks(m.asks));
  }
  if (m.control) {
    out.push(a.mark.control);
  }
  if (m.links > 0) {
    out.push(a.mark.links(m.links));
  }
  return out;
}

/** The newest pending request's time, for the Inbox's order. */
export function newestRequestAt(t: Terminal): number | undefined {
  const r = t.rights?.requests ?? [];
  return r.length === 0 ? undefined : Math.max(...r.map((q) => q.atMs));
}

// ---- The picker ------------------------------------------------------------------------------

export type CandidateDisabled = 'otherHost' | 'linked' | 'offline' | 'unsupported';

export interface Candidate {
  hostKey: string;
  terminal: Terminal;
  name: string;
  /** Why it cannot be picked. */
  disabled?: CandidateDisabled;
  /** The holder already has a Link to it (a grant may still pick it). */
  existing: boolean;
}

export interface CandidateGroup {
  hostKey: string;
  hostName: string;
  /** The holder's own Host (first). */
  local: boolean;
  rows: Candidate[];
}

export function disabledNote(d: CandidateDisabled): string {
  return a.picker.disabled[d];
}

function matches(t: Terminal, q: string): boolean {
  if (!q) {
    return true;
  }
  const hay = [terminalName(t), agentAndRole(t), projectLabel(t), t.title ?? ''].join(' ').toLowerCase();
  return hay.includes(q);
}

/**
 * The Terminals a Link from `holder` may go to, by Host, the holder's own Host first: agent
 * Terminals that run (no shells, no ended ones, not the holder). `add`: an existing Link is
 * disabled (`linked`); `grant`: it stays choosable (marked `existing`). On another Host every
 * row is disabled (`otherHost`: Links between Hosts come later). `query` filters by name,
 * agent and Project.
 */
export function linkCandidates(
  holderHost: Host,
  holder: Terminal,
  snapshot: Snapshot,
  mode: 'add' | 'grant',
  query = '',
): CandidateGroup[] {
  const q = query.trim().toLowerCase();
  const groups: CandidateGroup[] = [];
  const hosts = [holderHost, ...snapshot.hosts.filter((h) => h.member.signKey !== holderHost.member.signKey)];
  for (const h of hosts) {
    if (h.session.kind === 'refused') {
      continue;
    }
    const local = h.member.signKey === holderHost.member.signKey;
    const rows: Candidate[] = [];
    for (const t of h.terminals) {
      if (!t.agent || ended(t) || (local && t.id === holder.id) || !matches(t, q)) {
        continue;
      }
      const existing = local && !!linkTo(holder.rights, t.id, holderHost);
      let disabled: CandidateDisabled | undefined;
      if (!local) {
        disabled = 'otherHost';
      } else if (!hostCurrent(h)) {
        disabled = 'offline';
      } else if (!h.features?.rightsEdit) {
        disabled = 'unsupported';
      } else if (existing && mode === 'add') {
        disabled = 'linked';
      }
      rows.push({ hostKey: h.member.signKey, terminal: t, name: terminalName(t), existing, ...(disabled ? { disabled } : {}) });
    }
    if (rows.length > 0) {
      rows.sort((x, y) => x.name.localeCompare(y.name) || (x.terminal.id < y.terminal.id ? -1 : 1));
      groups.push({ hostKey: h.member.signKey, hostName: h.member.name || a.picker.unknownHost, local, rows });
    }
  }
  return groups;
}

// ---- Requests -----------------------------------------------------------------------------------

/**
 * A pending request as the card and the screen show it:
 * - `control`: Control;
 * - `link-named`: a Link to a Terminal this phone sees on the holder's Host;
 * - `link-missing`: a Link to a Terminal it names that is not there (gone, ended, another
 *   Host): the person picks one;
 * - `link-hint`: a Link without a Terminal, described in the agent's words: the person picks.
 */
export type RequestKind =
  | { kind: 'control' }
  /** A Ring removal: given at a computer only; read-only here, Decline only. */
  | { kind: 'ring-remove'; device: string }
  /** A kind this phone does not know: read-only, Decline only. */
  | { kind: 'other'; what: string }
  | { kind: 'link-named'; target: Terminal }
  | { kind: 'link-missing'; ref?: TerminalRef }
  | { kind: 'link-hint'; hint: string };

export interface RequestView {
  id: string;
  kind: RequestKind;
  answerPrompts: boolean;
  /** The request's first line. */
  title: string;
  /** Further lines: the answer-prompts note, the missing target, the reason, the time. */
  lines: string[];
  /** The person must pick the Terminal before giving access. */
  needsTarget: boolean;
  /** It can be given from this phone (not a kind it cannot give). */
  givable: boolean;
}

export function requestKind(right: RequestedRight, holderHost: Host, holder: Terminal): RequestKind {
  if (right.kind === 'control') {
    return { kind: 'control' };
  }
  if (right.kind === 'ring-remove') {
    return { kind: 'ring-remove', device: right.device };
  }
  if (right.kind === 'other') {
    return { kind: 'other', what: right.what };
  }
  if (right.target) {
    const t =
      sameHost(right.target, holderHost) && right.target.terminal !== holder.id
        ? holderHost.terminals.find((x) => x.id === right.target!.terminal)
        : undefined;
    return t && t.agent && !ended(t) ? { kind: 'link-named', target: t } : { kind: 'link-missing', ref: right.target };
  }
  return right.targetHint ? { kind: 'link-hint', hint: right.targetHint } : { kind: 'link-missing' };
}

export function requestView(
  req: AccessRequest,
  holderHost: Host,
  holder: Terminal,
  snapshot: Snapshot,
  time: (ms: number) => string,
): RequestView {
  const kind = requestKind(req.right, holderHost, holder);
  const answerPrompts = req.right.kind === 'link' && req.right.answerPrompts;
  let title: string;
  switch (kind.kind) {
    case 'control':
      title = a.request.control;
      break;
    case 'link-named':
      title = a.request.link(terminalName(kind.target));
      break;
    case 'link-hint':
      title = a.request.linkHint(kind.hint);
      break;
    case 'ring-remove':
      title = a.request.ringRemove(terminalName(holder), kind.device);
      break;
    case 'other':
      title = a.request.otherUpdate;
      break;
    default:
      title = kind.ref
        ? a.request.link(nameOfRef(kind.ref, holderHost, snapshot))
        : req.right.kind === 'link' && req.right.targetHint
          ? a.request.linkHint(req.right.targetHint)
          : a.request.link('…');
  }
  const lines: string[] = [];
  if (kind.kind === 'ring-remove') {
    lines.push(a.request.ringRemoveAnswer);
  }
  if (answerPrompts) {
    lines.push(a.request.answerPrompts);
  }
  if (kind.kind === 'link-missing') {
    lines.push(a.request.targetMissing);
  }
  if (req.reason) {
    lines.push(a.request.reason(req.reason));
  }
  lines.push(a.request.at(time(req.atMs)));
  return {
    id: req.id,
    kind,
    answerPrompts,
    title,
    lines,
    needsTarget: kind.kind === 'link-missing' || kind.kind === 'link-hint',
    givable: kind.kind !== 'other' && kind.kind !== 'ring-remove',
  };
}

/**
 * The grant of request `req`: a Control request as it is; a Link to `target` (the named one
 * unless the person picked another). `answerPrompts` is what the person left on in the sheet
 * (off unless they turn it on).
 */
export function grantOf(req: RequestView, target: string | undefined, answerPrompts: boolean): RightsChange {
  if (req.kind.kind === 'control' || req.kind.kind === 'other' || req.kind.kind === 'ring-remove') {
    // A Ring removal or an unknown kind is never given here (Decline only); the core refuses it.
    return { op: 'grant', request: req.id, answerPrompts: false };
  }
  const named = req.kind.kind === 'link-named' ? req.kind.target.id : undefined;
  const t = target ?? named;
  return { op: 'grant', request: req.id, ...(t !== undefined ? { target: t } : {}), answerPrompts };
}

// ---- What a change needs and says --------------------------------------------------------------

/**
 * Whether `change` gives more access: it then needs a fresh confirmation of that exact change.
 * Mirrors `RightsChangeView::is_enabling` in the Rust core (crates/ffi/src/rights.rs).
 */
export function isEnabling(c: RightsChange): boolean {
  switch (c.op) {
    case 'link-add':
    case 'grant':
      return true;
    case 'link-set-answer':
      return c.answerPrompts;
    case 'control':
      return c.on;
    default:
      return false;
  }
}

/** The longest a biometric prompt title may be; longer names are shortened, never dropped. */
export const BIOMETRIC_TITLE_MAX = 80;

function cut(s: string, n: number): string {
  const cs = [...s];
  return cs.length <= n ? s : `${cs.slice(0, Math.max(1, n - 1)).join('')}…`;
}

/** `make(names…)` within BIOMETRIC_TITLE_MAX: the longest name is shortened first. */
export function fitTitle(make: (...names: string[]) => string, ...names: string[]): string {
  const ns = [...names];
  let s = make(...ns);
  while ([...s].length > BIOMETRIC_TITLE_MAX) {
    let at = 0;
    ns.forEach((n, i) => {
      if ([...n].length > [...ns[at]].length) {
        at = i;
      }
    });
    const len = [...ns[at]].length;
    if (len <= 4) {
      break;
    }
    ns[at] = cut(ns[at], len - Math.max(1, [...s].length - BIOMETRIC_TITLE_MAX));
    s = make(...ns);
  }
  return s;
}

/** What the confirmation sheet and the biometric prompt say for an enabling change. */
export interface ChangeText {
  title: string;
  body: string;
  ok: string;
  biometric: string;
}

export interface ChangeNames {
  holder: string;
  /** The target's name (a Link). */
  target?: string;
  /** For a grant of a Link: the holder already has a Link to that target. */
  existing?: boolean;
  /** For a grant: it asks for Control. */
  control?: boolean;
}

/** The texts of an enabling change; `null` for one that takes access away (no confirmation). */
export function describeChange(c: RightsChange, n: ChangeNames): ChangeText | null {
  if (!isEnabling(c)) {
    return null;
  }
  const holder = n.holder;
  const target = n.target ?? '';
  switch (c.op) {
    // The sheet's title names the holder (and the target): the biometric title's words.
    case 'control':
      return {
        title: fitTitle(a.biometric.control, holder),
        body: a.control.confirm.body,
        ok: a.control.confirm.ok,
        biometric: fitTitle(a.biometric.control, holder),
      };
    case 'link-add':
      return {
        title: a.grant.confirm.title,
        body: c.answerPrompts ? a.grant.confirm.body.linkAnswer(holder, target) : a.grant.confirm.body.link(holder, target),
        ok: a.grant.confirm.ok,
        biometric: c.answerPrompts
          ? fitTitle(a.biometric.grantLinkAnswer, holder, target)
          : fitTitle(a.biometric.linkAdd, holder, target),
      };
    case 'link-set-answer':
      return {
        title: fitTitle(a.biometric.answerOn, holder, target),
        body: a.link.answer.confirm.body,
        ok: a.link.answer.confirm.ok,
        biometric: fitTitle(a.biometric.answerOn, holder, target),
      };
    case 'grant':
      if (n.control) {
        return {
          title: fitTitle(a.biometric.grantControl, holder),
          body: a.control.confirm.body,
          ok: a.control.confirm.ok,
          biometric: fitTitle(a.biometric.grantControl, holder),
        };
      }
      return {
        title: a.grant.confirm.title,
        body: n.existing
          ? c.answerPrompts
            ? a.grant.confirm.body.existingAnswer(holder, target)
            : a.grant.confirm.body.existing(holder, target)
          : c.answerPrompts
            ? a.grant.confirm.body.linkAnswer(holder, target)
            : a.grant.confirm.body.link(holder, target),
        ok: a.grant.confirm.ok,
        biometric: c.answerPrompts
          ? fitTitle(a.biometric.grantLinkAnswer, holder, target)
          : fitTitle(a.biometric.grantLink, holder, target),
      };
    default:
      return null;
  }
}

/**
 * Whether the holder's listed rights show `c` done (or no longer possible to do): the
 * pending state ends then. A grant or decline is done once its request is no longer pending.
 */
export function changeShown(c: RightsChange, rights: Rights | undefined, holderHost: Host): boolean {
  switch (c.op) {
    case 'link-add': {
      return !!linkTo(rights, c.target, holderHost);
    }
    case 'link-set-answer':
      return linkTo(rights, c.target, holderHost)?.answerPrompts === c.answerPrompts;
    case 'link-remove':
      return !linkTo(rights, c.target, holderHost);
    case 'control':
      return (rights?.control ?? false) === c.on;
    case 'grant':
    case 'decline':
      return !(rights?.requests ?? []).some((q) => q.id === c.request);
  }
}

/** The holder and the target a change names, for the fence's names and the texts. */
export function targetOf(c: RightsChange): string | undefined {
  switch (c.op) {
    case 'link-add':
    case 'link-set-answer':
    case 'link-remove':
      return c.target;
    case 'grant':
      return c.target;
    default:
      return undefined;
  }
}

const RIGHTS_ERRORS: Record<string, string> = {
  already_held: a.err.alreadyHeld,
  limit_reached: a.err.limit,
  not_agent: a.err.notAgent,
  self_target: a.err.self,
  unknown_terminal: a.err.unknownTerminal,
  not_found: a.err.requestGone,
  remote_unsupported: a.err.remote,
  exited: a.err.exited,
  person_only: a.err.personOnly,
  save_failed: a.err.saveFailed,
  shutting_down: a.err.shuttingDown,
};

/**
 * What the screen says after a failed change; `null` when it may have happened (sent, no
 * answer): the screen then waits for the next list (`notConfirmed` once that takes long).
 */
export function changeError(f: RingFailure): string | null {
  switch (f.kind) {
    case 'rights':
      return RIGHTS_ERRORS[f.code] ?? a.err.failed(f.message || f.code);
    case 'indeterminate':
      return null;
    case 'stale':
      return f.reason === 'locked' ? a.unavailable.locked : a.err.stale;
    case 'unsupported':
      return a.updateNeeded;
    case 'host-offline':
    case 'unknown-host':
      return a.unavailable.offline;
    case 'network':
    case 'internal':
    case 'keystore':
      return a.err.failed(f.message);
    case 'daemon':
      return a.err.failed(daemonText(f));
    default:
      return a.err.failed(f.kind);
  }
}
