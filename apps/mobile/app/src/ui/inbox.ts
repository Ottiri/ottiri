import { agentName, projectLabel, terminalName, terminalNameA11y } from './terminalName';
export { agentName, projectLabel, statusLabel } from './terminalName';
import { markdownPreview } from './markdownSubset';
import { strings } from '../strings';
import type { AccessRequest, ChatSender, Host, Notice, Snapshot, Terminal } from '../ring/types';
import type { Palette } from '../theme/palette';

/** The Inbox's order of groups: what needs the user first, what ended last. */
export type Group = 'needs-you' | 'asks-access' | 'stopped' | 'unread' | 'working' | 'read' | 'no-status' | 'ended';

/**
 * An agent that asks for access ranks with the ones that need the user:
 * the two groups mix, newest first (a request's time, a status's time).
 */
const groupOrder: Record<Group, number> = {
  'needs-you': 0,
  'asks-access': 0,
  stopped: 0,
  unread: 1,
  working: 2,
  read: 3,
  'no-status': 4,
  ended: 5,
};

/** The colour of a Terminal's status in its group, the same on the Inbox and the Chat header. */
export function groupColors(palette: Palette): Record<Group, string> {
  return { 'needs-you': palette.attention, 'asks-access': palette.attention, stopped: palette.attention, unread: palette.ready, working: palette.progress, read: palette.text2, 'no-status': palette.text2, ended: palette.text2 };
}

export interface InboxRow {
  /** Unique across Hosts. */
  key: string;
  hostKey: string;
  hostName: string;
  terminal: Terminal;
  group: Group;
  /** Last known data from a Host without a current session. */
  stale: boolean;
  /** What its agent wrote for the user that still counts. */
  words?: string;
}

/** What the agent says it needs from the user, each until that is done, the oldest first. */
export function neededOf(t: Terminal): Notice[] {
  return t.notices?.filter((n) => n.kind === 'needed') ?? [];
}

export function groupOf(t: Terminal): Group {
  if (t.notices?.some((n) => n.kind === 'stopped' && !n.seen)) {
    return 'stopped';
  }
  if ((t.exitCode !== undefined && t.exitCode !== null) || t.agentStatus === 'ended') {
    return 'ended';
  }
  // Needs you wins when both apply: a Permission Prompt blocks the agent. One that is still open
  // counts whatever the status says: an agent can ignore an answer and go on asking.
  if (t.agentStatus === 'needs-you' || t.prompt || neededOf(t).length > 0) {
    return 'needs-you';
  }
  if ((t.rights?.requests.length ?? 0) > 0) {
    return 'asks-access';
  }
  if (t.waitsFor && t.agentStatus === 'finished') {
    return 'working';
  }
  switch (t.agentStatus) {
    case 'finished':
      return t.unread ? 'unread' : 'read';
    case 'working':
      return 'working';
    default:
      return 'no-status';
  }
}

const newestFirst = (a?: number, b?: number) => (b ?? -Infinity) - (a ?? -Infinity);

/** The time a row sorts by in its group: the newest request's for an access request. */
function sortAt(r: InboxRow): number | undefined {
  return r.group === 'asks-access' ? newestRequest(r.terminal)?.atMs : r.terminal.statusAtMs;
}

function newestRequest(t: Terminal): AccessRequest | undefined {
  return t.rights?.requests.reduce<AccessRequest | undefined>(
    (latest, request) => (!latest || request.atMs > latest.atMs ? request : latest),
    undefined,
  );
}

function compare(a: InboxRow, b: InboxRow): number {
  return (
    Number(a.stale) - Number(b.stale) ||
    groupOrder[a.group] - groupOrder[b.group] ||
    newestFirst(sortAt(a), sortAt(b)) ||
    newestFirst(a.terminal.createdAtMs, b.terminal.createdAtMs) ||
    (a.terminal.id < b.terminal.id ? -1 : a.terminal.id > b.terminal.id ? 1 : 0) ||
    (a.hostKey < b.hostKey ? -1 : a.hostKey > b.hostKey ? 1 : 0)
  );
}

function hasAgent(t: Terminal): boolean {
  return t.agent !== undefined && t.agent !== null && t.agent !== '';
}

/**
 * `agentWords`: the switch "Messages from agents". Without it a result says at most that something is
 * missing in it.
 */
function wordsOf(t: Terminal, group: Group, agentWords: boolean): string | undefined {
  if (group === 'unread' || group === 'read') {
    const over = t.notices?.filter((n) => n.kind === 'finished').pop();
    return agentWords ? over?.text : over?.gap ? over.title : undefined;
  }
  // The newest first: the line can be cut.
  const needed = neededOf(t).flatMap((n) => n.text ?? []).reverse().join(' · ');
  return needed || t.waitsText;
}

/** Every Host's agent Terminals in the Inbox's group order, with last-known rows after live rows. */
export function inboxRows(snapshot: Snapshot, agentWords = true): InboxRow[] {
  const rows: InboxRow[] = [];
  for (const h of snapshot.hosts) {
    // A Host that refused this phone shows nothing of its own.
    if (h.session.kind === 'refused') {
      continue;
    }
    for (const t of h.terminals) {
      if (!hasAgent(t)) {
        continue;
      }
      const group = groupOf(t);
      const stale = h.stale || h.session.kind !== 'ready' || snapshot.link.kind !== 'connected';
      rows.push({
        key: `${h.member.signKey}/${t.id}`,
        hostKey: h.member.signKey,
        hostName: h.member.name,
        terminal: t,
        group,
        stale,
        words: stale ? undefined : wordsOf(t, group, agentWords),
      });
    }
  }
  return rows.sort(compare);
}

/** The most characters of a sender's name the Inbox shows before its text. */
export const SENDER_NAME_MAX = 18;

/** Who sent a message an agent typed, as the Inbox prefixes it (at most 18 characters). */
export function senderName(from: ChatSender): string {
  const name =
    from.kind === 'terminal'
      ? from.name
      : from.kind === 'user'
        ? strings.chat.agentMessage.user(from.hostName)
        : strings.chat.agentMessage.hidden;
  const cs = [...name];
  return cs.length <= SENDER_NAME_MAX ? name : `${cs.slice(0, SENDER_NAME_MAX - 1).join('')}…`;
}

/**
 * The row's second line: the last message, else the Terminal's title. A message an agent sent
 * shows its sender's name instead of "You", without the sender line the Host put there.
 */
export function lastLineText(t: Terminal): string {
  const l = t.lastLine;
  if (l) {
    if (l.from === 'user' && l.sender) {
      const text = [...l.text].slice(l.senderSkip ?? 0).join('');
      return strings.inbox.lastLineFrom(senderName(l.sender), markdownPreview(text));
    }
    return l.from === 'user' ? strings.inbox.lastLineYou(markdownPreview(l.text)) : markdownPreview(l.text);
  }
  return t.title ?? '';
}

/** Cached status is not a request the phone can review live. */
export function priorityRequestText(row: InboxRow): string | null {
  if (row.stale) return null;
  const t = row.terminal;
  if (row.group === 'needs-you') {
    if (!t.prompt && t.agentStatus !== 'needs-you') return null;
    return t.prompt?.text.trim() || strings.inbox.promptDetail;
  }
  if (row.group === 'asks-access') {
    return newestRequest(t)?.reason?.trim() || strings.inbox.accessDetail;
  }
  return null;
}

/** When the row changed last (Unix ms). */
export function inboxRowAt(row: InboxRow): number {
  return sortAt(row) ?? row.terminal.createdAtMs;
}

export function inboxRowAge(row: InboxRow, now: number): string {
  return relativeTime(inboxRowAt(row), now);
}

/** A row's accessibility label: what it shows, and whether it is unread or last known. */
export function rowLabel(row: InboxRow, age: string, preview: string): string {
  const t = row.terminal;
  const parts = [terminalNameA11y(t, row.hostName)];
  if (row.group === 'asks-access') {
    parts.push(`${strings.inbox.state.asksAccess}.`);
  }
  // The Agent access marks (counted here: the row's own marks are not read separately).
  const r = t.rights;
  if (r && !(t.exitCode !== undefined && t.exitCode !== null)) {
    if (r.requests.length > 0) {
      parts.push(`${strings.access.mark.asks(r.requests.length)}.`);
    }
    if (r.control) {
      parts.push(`${strings.access.mark.control}.`);
    }
    if (r.links.length > 0) {
      parts.push(`${strings.access.mark.links(r.links.length)}.`);
    }
  }
  if (t.unread) {
    parts.push(`${strings.inbox.unread}.`);
  }
  if (row.stale) {
    parts.unshift(`${strings.overview.state.offline}. ${strings.inbox.staleRow}.`);
  }
  parts.push(`${age}.`);
  if (preview) parts.push(preview);
  return parts.join(' ');
}

/** How long ago `ms` was, as a short relative time. */
export function relativeTime(ms: number, now: number): string {
  const s = Math.max(0, Math.floor((now - ms) / 1000));
  if (s < 60) {
    return strings.time.justNow;
  }
  const m = Math.floor(s / 60);
  if (m < 60) {
    return strings.time.minutesAgo(m);
  }
  const h = Math.floor(m / 60);
  if (h < 24) {
    return strings.time.hoursAgo(h);
  }
  return strings.time.daysAgo(Math.floor(h / 24));
}

/** The row a route names, if the snapshot has it. */
export function findTerminal(snapshot: Snapshot, hostKey: string, id: string): { host: Host; terminal: Terminal } | null {
  const host = snapshot.hosts.find((h) => h.member.signKey === hostKey);
  const terminal = host?.terminals.find((t) => t.id === id);
  return host && terminal ? { host, terminal } : null;
}

/** What the Inbox says while it has no rows. */
export type InboxEmpty =
  /** Not connected to the Relay, or the Roster is not known yet. */
  | { kind: 'waiting-relay' }
  | { kind: 'no-hosts' }
  /** A Host that is online has not sent its current Terminals yet. */
  | { kind: 'waiting-hosts'; offline: string[]; unusable: string[] }
  /** Every Host that can answer has answered: no agents there. */
  | { kind: 'no-agents'; offline: string[]; unusable: string[] }
  /** Hosts are connected, but none can show agents here (refused, failed, needs an update). */
  | { kind: 'none-usable'; offline: string[]; unusable: string[] }
  /** No Host is connected, so nothing is known to be running or not. */
  | { kind: 'none-connected'; offline: string[]; unusable: string[] };

/**
 * The empty Inbox's state. It decides from the Hosts that can answer now: a Host that is not
 * connected (Ottiri closed, unreachable) or cannot be used here (refused, failed, needs an
 * update) never keeps it waiting, and is named separately, so "no agents" is never claimed
 * for it.
 */
export function inboxEmpty(snapshot: Snapshot): InboxEmpty {
  if (snapshot.link.kind !== 'connected') {
    return { kind: 'waiting-relay' };
  }
  if (snapshot.hosts.length === 0) {
    return snapshot.rosterVersion > 0 ? { kind: 'no-hosts' } : { kind: 'waiting-relay' };
  }
  const offline: string[] = [];
  const unusable: string[] = [];
  let current = 0;
  let pending = 0;
  for (const h of snapshot.hosts) {
    const s = h.session.kind;
    if (s === 'ready' && !h.stale) {
      current += 1;
    } else if (s === 'failed' || s === 'refused' || s === 'needs-update') {
      unusable.push(h.member.name);
    } else if (h.member.presence.kind === 'online' || h.member.presence.kind === 'unknown' || s === 'ready') {
      // Connected or about to be: its current Terminals are on the way.
      pending += 1;
    } else {
      offline.push(h.member.name);
    }
  }
  if (pending > 0) {
    return { kind: 'waiting-hosts', offline, unusable };
  }
  if (current > 0) {
    return { kind: 'no-agents', offline, unusable };
  }
  return unusable.length > 0 ? { kind: 'none-usable', offline, unusable } : { kind: 'none-connected', offline, unusable };
}
