// Not named after TerminalActions.tsx with another case: on a case-insensitive file system (macOS,
// Windows) an extensionless import of one would resolve to the other.
// What the Terminal actions sheet (Close and the skip-permissions switch) may do, and what it
// says. Pure: TerminalActions.tsx renders it.
import type { Host, RingFailure, Terminal } from '../ring/types';
import { strings } from '../strings';
import { agentName } from './inbox';
import { daemonText } from './daemonText';

/** The agents with a skip-permissions flag. */
export const RELAUNCH_AGENTS = ['claude', 'codex'];

export type RelaunchState = 'enabled' | 'needs-session' | 'unsupported-agent' | 'old-daemon' | 'offline' | 'ended';

/** Whether a Terminal's process ended (it is listed until it is removed). */
export function ended(t: Terminal): boolean {
  return t.exitCode !== undefined && t.exitCode !== null;
}

/**
 * Whether the skip-permissions switch may be used now. Only on a current list: a value seen
 * before a reconnect is never acted on.
 */
export function relaunchState(host: Host | undefined, t: Terminal | undefined): RelaunchState {
  if (!host || !t || host.session.kind !== 'ready' || host.stale || !host.terminals.some((x) => x.id === t.id)) {
    return 'offline';
  }
  if (ended(t)) {
    return 'ended';
  }
  if (!t.agent || !RELAUNCH_AGENTS.includes(t.agent)) {
    return 'unsupported-agent';
  }
  // Not known yet (no `hello` from this Host): as when it is not connected.
  if (!host.features) {
    return 'offline';
  }
  if (!host.features.relaunch) {
    return 'old-daemon';
  }
  if (t.hasSession !== true) {
    return 'needs-session';
  }
  return 'enabled';
}

/** Why the switch is off, for a state that is not `enabled`. */
export function relaunchNote(state: RelaunchState, host: Host | undefined, t: Terminal | undefined): string | null {
  const name = host?.member.name ?? '';
  switch (state) {
    case 'enabled':
      return null;
    case 'needs-session':
      return strings.terminalActions.needsSession;
    case 'unsupported-agent':
      return strings.terminalActions.unsupportedAgent(agentName(t?.agent) || strings.agent.none);
    case 'old-daemon':
      return strings.terminalActions.oldDaemon(name);
    case 'ended':
      return strings.terminalActions.ended;
    default:
      return strings.terminalActions.notConnected(name);
  }
}

/** Close for a running Terminal, Remove for an ended one. */
export function closeLabel(t: Terminal): string {
  return ended(t) ? strings.terminalActions.remove : strings.terminalActions.close;
}

/** Sent, but no answer came: the Daemon may have acted. The next list shows what happened. */
export function sentUnknown(f: RingFailure): boolean {
  return f.kind === 'indeterminate';
}

export function reason(f: RingFailure): string {
  switch (f.kind) {
    case 'daemon':
      return daemonText(f);
    case 'network':
    case 'internal':
    case 'keystore':
      return f.message;
    case 'unsupported':
      return f.capability;
    case 'indeterminate':
      return f.reason;
    default:
      return f.kind;
  }
}

/**
 * What the sheet says after a failed Relaunch; `null` when it may have happened (the switch
 * then waits for the next list, which shows the value, instead of inviting a retry).
 */
export function relaunchError(f: RingFailure, hostName: string): string | null {
  switch (f.kind) {
    case 'indeterminate':
      return null;
    case 'host-offline':
    case 'unknown-host':
    case 'stale':
      return strings.terminalActions.notConnected(hostName);
    case 'unsupported':
      return strings.terminalActions.oldDaemon(hostName);
    default:
      return strings.terminalActions.relaunchFailed(reason(f));
  }
}

/** What the sheet says after a failed Close. Closing twice is harmless, so any failure says so. */
export function closeError(f: RingFailure, hostName: string): string {
  switch (f.kind) {
    case 'host-offline':
    case 'unknown-host':
    case 'stale':
      return strings.newChat.error.offline(hostName);
    default:
      return strings.terminalActions.closeFailed(reason(f));
  }
}

/** What a confirmation is for: one Terminal of one Host, in one session to it. */
export interface OpKey {
  hostKey: string;
  terminalId: string;
  /** The Host's sessionEpoch when the user tapped. */
  epoch: number | undefined;
}

/**
 * One operation at a time for a sheet (single flight): reserved synchronously when the user
 * taps, before anything is awaited, and held through the confirmation and the request.
 * Dismissing the sheet, losing the focus, the app going to the background or the session
 * being replaced invalidates it: it then sends nothing, and the reservation ends when its
 * steps return.
 */
export class OpFence {
  private seq = 0;
  private current: { token: number; key: OpKey; valid: boolean } | null = null;

  /** A token for a new operation on `key`; `null` while one is in flight. */
  reserve(key: OpKey): number | null {
    if (this.current) {
      return null;
    }
    this.seq += 1;
    this.current = { token: this.seq, key, valid: true };
    return this.seq;
  }

  /** Operation `token` is the current one, still valid, and still for `key`. */
  valid(token: number, key: OpKey): boolean {
    const c = this.current;
    return (
      c !== null &&
      c.valid &&
      c.token === token &&
      c.key.hostKey === key.hostKey &&
      c.key.terminalId === key.terminalId &&
      c.key.epoch === key.epoch
    );
  }

  /** The key of the operation in flight. */
  key(): OpKey | null {
    return this.current?.key ?? null;
  }

  /** An operation is in flight (valid or not). */
  busy(): boolean {
    return this.current !== null;
  }

  /** The operation in flight may no longer send. */
  invalidate() {
    if (this.current) {
      this.current.valid = false;
    }
  }

  /** Operation `token` is over. */
  finish(token: number) {
    if (this.current?.token === token) {
      this.current = null;
    }
  }
}
