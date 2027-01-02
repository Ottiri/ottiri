// What the Inbox, the Board and the Terminals show of the Ring's sessions. Pure: no React.
// The stages are the native desktop's (overview.rs): a session needs the person, works, is
// ready, or is none of these (offline, ended, no status).
import { strings } from '../strings';
import type { Host, Project, Snapshot, Terminal } from '../ring/types';
import type { Palette } from '../theme/palette';
import type { IconName } from './Icon';
import { inboxRows, inboxRowAt, lastLineText, priorityRequestText, projectLabel, type InboxRow } from './inbox';
import { agentAndRole, terminalName, withBackground } from './terminalName';

export type Lane = 'attention' | 'progress' | 'ready' | 'other';

export function laneOf(row: InboxRow): Lane {
  if (row.stale) return 'other';
  switch (row.group) {
    case 'needs-you':
    case 'asks-access':
    case 'stopped':
      return 'attention';
    case 'working':
      return 'progress';
    case 'unread':
    case 'read':
      return 'ready';
    default:
      return 'other';
  }
}

export type StateTone = 'attention' | 'progress' | 'ready' | 'quiet';

/** What a session does now, in a word, and what a tap does about it. */
export interface RowState {
  label: string;
  /** The action the person has to take; absent: the state's word stands for it. */
  action?: string;
  tone: StateTone;
  icon: IconName;
}

export function rowState(row: InboxRow): RowState {
  const s = strings.overview.state;
  const t = row.terminal;
  if (row.stale) return { label: s.offline, tone: 'attention', icon: 'offline' };
  if (row.group === 'stopped') return { label: s.stopped, tone: 'attention', icon: 'terminal' };
  if (t.exitCode !== undefined && t.exitCode !== null) {
    return { label: strings.inbox.exited(t.exitCode), tone: 'quiet', icon: 'terminal' };
  }
  switch (row.group) {
    case 'needs-you':
      if (!t.prompt && t.agentStatus !== 'needs-you') return { label: s.needsYou, tone: 'attention', icon: 'question' };
      return { label: s.needsInput, ...(t.prompt ? { action: strings.overview.answerPrompt } : {}), tone: 'attention', icon: 'question' };
    case 'asks-access':
      return { label: s.asksAccess, action: strings.inbox.reviewRequest, tone: 'attention', icon: 'question' };
    case 'working':
      return { label: t.agentStatus === 'finished' && t.waitsFor ? t.waitsFor : withBackground(t, s.running), tone: 'progress', icon: 'progress' };
    case 'unread':
      return { label: withBackground(t, s.finished), tone: 'ready', icon: 'done' };
    case 'read':
      return { label: withBackground(t, s.ready), tone: 'quiet', icon: 'done' };
    case 'ended':
      return { label: s.ended, tone: 'quiet', icon: 'terminal' };
    default:
      return { label: s.open, tone: 'quiet', icon: 'terminal' };
  }
}

export function stateColor(palette: Palette, tone: StateTone): string {
  return tone === 'quiet' ? palette.text2 : palette[tone];
}

/**
 * A prompt in one line: what the agent wants to run, without the question under it
 * ("Do you want to proceed?"), which the state says already.
 */
export function promptLine(text: string): string {
  const lines = text.split('\n').map((l) => l.trim()).filter((l) => l !== '');
  const said = lines.length > 1 && lines[lines.length - 1].endsWith('?') ? lines.slice(0, -1) : lines;
  return said.join(' · ');
}

/** The block under a session that needs the person: its prompt, or why it asks for access. */
export function requestLine(row: InboxRow): string | null {
  const text = priorityRequestText(row);
  return text === null ? null : promptLine(text);
}

// ---- What is shown -------------------------------------------------------------------------

export interface Shown {
  /** A Project's id, empty for the sessions without one; `null`: all of them. */
  project: string | null;
  query: string;
}

export function matches(row: { terminal: Terminal; hostName: string }, shown: Shown, more = ''): boolean {
  const t = row.terminal;
  if (shown.project !== null && (t.project ?? '') !== shown.project) return false;
  const words = shown.query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return true;
  const text = [terminalName(t), t.title, agentAndRole(t), projectLabel(t), t.cwd, row.hostName, more].join(' ').toLowerCase();
  return words.every((w) => text.includes(w));
}

export function shownRows(rows: InboxRow[], shown: Shown): InboxRow[] {
  return rows.filter((r) => matches(r, shown, `${lastLineText(r.terminal)} ${r.words ?? ''} ${priorityRequestText(r) ?? ''}`));
}

/** The Projects with a session, in the order they are shown; the sessions without one last. */
export function projectCounts(snapshot: Snapshot): { id: string; name: string; count: number }[] {
  const counts = new Map<string, number>();
  for (const r of inboxRows(snapshot)) {
    const id = r.terminal.project ?? '';
    counts.set(id, (counts.get(id) ?? 0) + 1);
  }
  return [...(snapshot.projects ?? []), { id: '', name: strings.project.none }]
    .map(({ id, name }) => ({ id, name, count: counts.get(id) ?? 0 }))
    .filter((p) => p.count > 0);
}

/** The latest change first. */
function latestFirst(a: InboxRow, b: InboxRow): number {
  return inboxRowAt(b) - inboxRowAt(a) || (a.key < b.key ? -1 : a.key > b.key ? 1 : 0);
}

// ---- Inbox ---------------------------------------------------------------------------------

export type InboxFilter = 'all' | 'attention' | 'ready' | 'running';
export const INBOX_FILTERS: readonly InboxFilter[] = ['all', 'attention', 'ready', 'running'];

const filterLane: Record<Exclude<InboxFilter, 'all'>, Lane> = { attention: 'attention', ready: 'ready', running: 'progress' };

export function filterCount(rows: InboxRow[], filter: InboxFilter): number {
  return filter === 'all' ? rows.length : rows.filter((r) => laneOf(r) === filterLane[filter]).length;
}

export interface Section {
  lane: Lane;
  data: InboxRow[];
}

const inboxOrder: readonly Lane[] = ['attention', 'ready', 'progress', 'other'];

/** The Inbox: what needs the person, what is ready, what works, the rest; empty ones left out. */
export function inboxSections(rows: InboxRow[], filter: InboxFilter): Section[] {
  return inboxOrder
    .filter((lane) => filter === 'all' || filterLane[filter] === lane)
    .map((lane) => ({ lane, data: rows.filter((r) => laneOf(r) === lane).sort(latestFirst) }))
    .filter((s) => s.data.length > 0);
}

// ---- Board ---------------------------------------------------------------------------------

const boardOrder: readonly Lane[] = ['attention', 'progress', 'ready', 'other'];

/** The Board's stages in the order work moves through them; empty ones left out. */
export function boardLanes(rows: InboxRow[]): Section[] {
  return boardOrder
    .map((lane) => ({ lane, data: rows.filter((r) => laneOf(r) === lane).sort(latestFirst) }))
    .filter((s) => s.data.length > 0);
}

export const laneMark: Record<Lane, { icon: IconName; tone: StateTone }> = {
  attention: { icon: 'attention', tone: 'attention' },
  progress: { icon: 'progress', tone: 'progress' },
  ready: { icon: 'done', tone: 'ready' },
  other: { icon: 'terminal', tone: 'quiet' },
};

// ---- Terminals -----------------------------------------------------------------------------

export interface HostGroup {
  host: Host;
  rows: InboxRow[];
  /** Terminals without an agent: the computer keeps them to itself, so they cannot be opened here. */
  shells: Terminal[];
}

/** They keep their place. */
const oldest = (a: Terminal, b: Terminal) => a.createdAtMs - b.createdAtMs || (a.id < b.id ? -1 : 1);

/** Every computer with its terminals, oldest first. */
export function hostGroups(snapshot: Snapshot, shown: Shown): HostGroup[] {
  const rows = shownRows(inboxRows(snapshot), shown);
  const filtered = shown.project !== null || shown.query.trim() !== '';
  return snapshot.hosts
    .map((host) => ({
      host,
      rows: rows.filter((r) => r.hostKey === host.member.signKey).sort((a, b) => oldest(a.terminal, b.terminal)),
      shells: host.session.kind === 'refused' ? [] : host.terminals
        .filter((t) => !t.agent && matches({ terminal: t, hostName: host.member.name }, shown)).sort(oldest),
    }))
    .filter((g) => !filtered || g.rows.length + g.shells.length > 0);
}

export interface ProjectGroup {
  /** `null`: the sessions without one. */
  project: Project | null;
  rows: InboxRow[];
  shells: { terminal: Terminal; hostKey: string; hostName: string }[];
}

/**
 * Every Project with its terminals on all computers: computer by computer, oldest first. A
 * computer that is offline changes nothing about their place. Those without a Project come last.
 */
export function projectGroups(snapshot: Snapshot, shown: Shown): ProjectGroup[] {
  const hosts = hostGroups(snapshot, shown);
  const filtered = shown.project !== null || shown.query.trim() !== '';
  return [...(snapshot.projects ?? []), null]
    .map((project) => {
      const has = (t: Terminal) => (t.project ?? '') === (project?.id ?? '');
      return {
        project,
        rows: hosts.flatMap((g) => g.rows.filter((r) => has(r.terminal))),
        shells: hosts.flatMap((g) => g.shells.filter(has)
          .map((terminal) => ({ terminal, hostKey: g.host.member.signKey, hostName: g.host.member.name }))),
      };
    })
    .filter((g) => g.rows.length + g.shells.length > 0 || (g.project !== null && !filtered));
}
