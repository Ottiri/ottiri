// The past-sessions screen's logic, without React: its pages (loaded in memory only, never
// stored), the live Terminal a past session is open in, and what a failed resume says.
import type { PastSession, PastSessionsCursor, PastSessionsPage, RingFailure, Snapshot, Terminal } from '../ring/types';
import { strings } from '../strings';
import { startIndeterminate } from './newChat';
import { daemonText } from './daemonText';
import { hasCurrentHostSession } from './projects';

export { LoadFence } from './newChat';

/**
 * The most rows the screen keeps loaded. Past it, the next page is loaded only on request,
 * and the oldest loaded rows make room (the newest are always reachable again from page one).
 */
export const MAX_ROWS = 500;

/** A past session's identity: the same id under two agents is two sessions. */
export function sessionKey(s: Pick<PastSession, 'agent' | 'id'>): string {
  return JSON.stringify([s.agent, s.id]);
}

export type PastState =
  | { kind: 'idle' }
  | { kind: 'loading' }
  /** The first page failed. */
  | { kind: 'failed'; failure: RingFailure }
  | {
      kind: 'ready' | 'loading-more' | 'more-failed';
      rows: PastSession[];
      next?: PastSessionsCursor;
      /** Rows dropped from the top to stay within MAX_ROWS. */
      trimmed: number;
    };

export type PastAction =
  | { type: 'reset' }
  | { type: 'load' }
  | { type: 'loaded'; page: PastSessionsPage }
  | { type: 'failed'; failure: RingFailure }
  | { type: 'load-more' }
  | { type: 'more'; page: PastSessionsPage }
  | { type: 'more-failed' }
  /** No more pages (the Project left the Host's history): the rows stay, paging stops. */
  | { type: 'end' };

export const initialPast: PastState = { kind: 'idle' };

/** `rows` then `more`, one row per (agent, id): a session seen again keeps its first place. */
function merge(rows: PastSession[], more: PastSession[]): PastSession[] {
  const seen = new Set(rows.map(sessionKey));
  const out = [...rows];
  for (const s of more) {
    const k = sessionKey(s);
    if (!seen.has(k)) {
      seen.add(k);
      out.push(s);
    }
  }
  return out;
}

export function pastReducer(s: PastState, a: PastAction): PastState {
  switch (a.type) {
    case 'reset':
      return initialPast;
    case 'load':
      return { kind: 'loading' };
    case 'loaded':
      return {
        kind: 'ready',
        rows: merge([], a.page.sessions).slice(0, MAX_ROWS),
        next: a.page.next,
        trimmed: 0,
      };
    case 'failed':
      return s.kind === 'loading' ? { kind: 'failed', failure: a.failure } : s;
    case 'load-more':
      return (s.kind === 'ready' || s.kind === 'more-failed') && s.next ? { ...s, kind: 'loading-more' } : s;
    case 'more': {
      if (s.kind !== 'loading-more') {
        return s;
      }
      const all = merge(s.rows, a.page.sessions);
      const over = Math.max(0, all.length - MAX_ROWS);
      return { kind: 'ready', rows: all.slice(over), next: a.page.next, trimmed: s.trimmed + over };
    }
    case 'more-failed':
      return s.kind === 'loading-more' ? { ...s, kind: 'more-failed' } : s;
    case 'end':
      return s.kind === 'ready' || s.kind === 'loading-more' || s.kind === 'more-failed'
        ? { ...s, kind: 'ready', next: undefined }
        : s;
    default:
      return s;
  }
}

/** Whether reaching the end of the list loads the next page by itself (not past MAX_ROWS). */
export function autoLoadMore(s: PastState): boolean {
  return s.kind === 'ready' && !!s.next && s.rows.length < MAX_ROWS;
}

/**
 * The live Terminal of Host `hostKey` that runs past session `s` (the same agent and session
 * id, not ended), from the Host's current list only: a last known list says nothing about now.
 */
export function openTerminalFor(snapshot: Snapshot, hostKey: string, s: PastSession): Terminal | null {
  const host = snapshot.hosts.find((h) => h.member.signKey === hostKey);
  if (!host || !hasCurrentHostSession(host, snapshot.link)) {
    return null;
  }
  return (
    host.terminals.find(
      (t) => t.sessionId === s.id && t.agent === s.agent && t.exitCode == null && t.agentStatus !== 'ended',
    ) ?? null
  );
}

/** Whether a failed resume may have started the agent anyway (check the Inbox first). */
export const resumeIndeterminate = startIndeterminate;

/** What the screen says when a resume failed. `forbidden`: the Project is no longer known. */
export function resumeError(f: RingFailure, hostName: string): string {
  if (resumeIndeterminate(f)) {
    return strings.pastSessions.error.indeterminate;
  }
  switch (f.kind) {
    case 'daemon':
      if (f.session === 'open') {
        return strings.pastSessions.error.sessionOpen;
      }
      if (f.session === 'closing') {
        return strings.pastSessions.error.sessionClosing;
      }
      return f.forbidden ? strings.pastSessions.unknownProject(hostName) : strings.pastSessions.error.generic(daemonText(f));
    case 'host-offline':
    case 'unknown-host':
    // Nothing was sent: the Host's session changed or has not listed its Terminals yet.
    case 'stale':
      return strings.pastSessions.error.offline(hostName);
    case 'network':
      return f.message === 'timeout' ? strings.pastSessions.error.timeout : strings.pastSessions.error.generic(f.message);
    case 'internal':
    case 'keystore':
      return strings.pastSessions.error.generic(f.message);
    default:
      return strings.pastSessions.error.generic(f.kind);
  }
}

/** What the screen says when the first page failed to load. */
export function loadError(f: RingFailure, hostName: string): string {
  if (f.kind === 'daemon' && f.forbidden) {
    return strings.pastSessions.unknownProject(hostName);
  }
  if (f.kind === 'unsupported') {
    return strings.pastSessions.unsupported(hostName);
  }
  return strings.pastSessions.loadFailed(hostName);
}
