// The new chat screen's logic, without React: which Hosts can start a chat, the defaults,
// the first message's checks, error texts, the Project filter, and the fence that keeps a
// slow Project list from landing on another Host.
import type { Host, Link, ProjectChoice, RingFailure, Snapshot } from '../ring/types';
import { strings } from '../strings';
import { hostStatus } from './hostStatus';
import { daemonText } from './daemonText';

/** The Daemon's limit on a first message (ottiri-protocol FIRST_MESSAGE_MAX_BYTES). */
export const FIRST_MESSAGE_MAX_BYTES = 16 * 1024;
/** The agents a new chat on `host` can run, in the order offered. */
export function newChatAgents(host: Host | undefined): string[] {
  return ['claude', 'codex', ...(host?.features?.pi ? ['pi'] : [])];
}

export interface HostChoice {
  host: Host;
  enabled: boolean;
  /** Why it cannot be picked (its status, or no support); null when it can. */
  reason: string | null;
}

/** Every Host, and whether a new chat can start on it now. */
export function selectableHosts(snapshot: Snapshot, link: Link = snapshot.link): HostChoice[] {
  return snapshot.hosts.map((host) => {
    if (host.session.kind !== 'ready') {
      return { host, enabled: false, reason: hostStatus(host, link).label };
    }
    if (!host.features?.newChat) {
      return { host, enabled: false, reason: strings.newChat.hostUnsupported(host.member.name) };
    }
    return { host, enabled: true, reason: null };
  });
}

/** The Host a new chat starts on: the last one used if it can be picked, else the first one that can. */
export function defaultHost(choices: HostChoice[], last: string | undefined): string | undefined {
  const usable = choices.filter((c) => c.enabled);
  return (usable.find((c) => c.host.member.signKey === last) ?? usable[0])?.host.member.signKey;
}

/**
 * The computers offered for a new chat in `project`: those that have it, unless none of them
 * can start one.
 */
export function projectHosts(choices: HostChoice[], project: string): HostChoice[] {
  const has = choices.filter((c) => c.host.terminals.some((t) => t.project === project));
  return has.some((c) => c.enabled) ? has : choices;
}

/** The folder of the newest session of `project` on `host` in which a chat can start. */
export function projectFolder(host: Host | undefined, project: string, list: ProjectChoice[]): ProjectChoice | undefined {
  const newest = [...(host?.terminals ?? [])].filter((t) => t.project === project).sort((a, b) => b.createdAtMs - a.createdAtMs);
  return newest.map((t) => list.find((p) => p.path === t.cwd)).find((p) => p !== undefined);
}

/** The agent that used the Project most recently; Claude Code when none did. */
export function defaultAgent(project: ProjectChoice | undefined, host?: Host): string {
  const agents = newChatAgents(host);
  const a = project?.agents.find((x) => agents.includes(x));
  return a ?? 'claude';
}

/** UTF-8 length of `s` (what the Daemon counts). */
export function utf8Length(s: string): number {
  let n = 0;
  for (const ch of s) {
    const c = ch.codePointAt(0) ?? 0;
    n += c < 0x80 ? 1 : c < 0x800 ? 2 : c < 0x10000 ? 3 : 4;
  }
  return n;
}

/** Why a first message cannot be sent yet: `empty`, `too-long`, or null when it can. */
export function validMessage(s: string): 'empty' | 'too-long' | null {
  if (s.trim() === '') {
    return 'empty';
  }
  if (utf8Length(s) > FIRST_MESSAGE_MAX_BYTES) {
    return 'too-long';
  }
  return null;
}

/** Whether a failed start may have started the chat anyway (check the Inbox first). */
export function startIndeterminate(f: RingFailure): boolean {
  return f.kind === 'indeterminate' || (f.kind === 'daemon' && f.indeterminate);
}

/** What the screen says when Start failed. */
export function startError(f: RingFailure, hostName: string): string {
  if (startIndeterminate(f)) {
    return strings.newChat.error.indeterminate;
  }
  switch (f.kind) {
    case 'daemon':
      return f.forbidden ? strings.newChat.error.unknownProject : strings.newChat.error.generic(daemonText(f));
    case 'host-offline':
    case 'unknown-host':
      return strings.newChat.error.offline(hostName);
    case 'unsupported':
      return strings.newChat.hostUnsupported(hostName);
    case 'network':
      return f.message === 'timeout' ? strings.newChat.error.timeout : strings.newChat.error.generic(f.message);
    case 'internal':
    case 'keystore':
      return strings.newChat.error.generic(f.message);
    default:
      return strings.newChat.error.generic(f.kind);
  }
}

/** The Projects whose name or path contains `q` (any case). */
export function filterProjects(list: ProjectChoice[], q: string): ProjectChoice[] {
  const needle = q.trim().toLowerCase();
  if (!needle) {
    return list;
  }
  return list.filter((p) => p.name.toLowerCase().includes(needle) || p.path.toLowerCase().includes(needle));
}

/** Unix ms of a Project's last use; undefined when unknown. */
export function lastActiveMs(p: ProjectChoice): number | undefined {
  const ms = p.lastActive ? Date.parse(p.lastActive) : NaN;
  return Number.isNaN(ms) ? undefined : ms;
}

/**
 * Project loads for one screen: each load is for one Host and gets a newer token; only the
 * newest load's result is applied (a slow list of another Host, or an older load of this
 * one, is dropped).
 */
export class LoadFence {
  private seq = 0;
  private current: { token: number; hostKey: string } | null = null;

  begin(hostKey: string): number {
    this.seq += 1;
    this.current = { token: this.seq, hostKey };
    return this.seq;
  }

  /** Whether load `token` for `hostKey` is still the one to show. */
  accepts(token: number, hostKey: string): boolean {
    return this.current !== null && this.current.token === token && this.current.hostKey === hostKey;
  }

  /** No load is current (the screen is gone). */
  end() {
    this.current = null;
  }
}

/**
 * Why Start chat is off, for the line under it; `null` while it can start, or while another
 * line already says why (starting, an unknown outcome).
 */
export function startHint(f: {
  hostEnabled: boolean;
  hasProject: boolean;
  message: 'empty' | 'too-long' | null;
  starting: boolean;
  unknownStart: boolean;
}): string | null {
  const n = strings.newChat;
  if (f.starting || f.unknownStart) return null;
  if (!f.hostEnabled) return n.needHost;
  if (!f.hasProject) return n.needProject;
  if (f.message === 'empty') return n.needMessage;
  return null;
}
