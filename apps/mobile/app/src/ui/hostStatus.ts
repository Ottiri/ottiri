import { strings } from '../strings';
import type { Host, Link, Member } from '../ring/types';
import type { Palette } from '../theme/palette';
import { relativeTime } from './inbox';

export type Tone = 'ok' | 'busy' | 'warn' | 'off';

/** One colour per tone, the same on the Inbox, Projects and Your devices. */
export function toneColors(palette: Palette): Record<Tone, string> {
  return { ok: palette.success, busy: palette.accentText, warn: palette.attention, off: palette.text2 };
}

/** A device's connection to the Relay, for a device that is not a Host (no session). */
export function deviceConnection(member: Member, link: Link): { label: string; tone: Tone } {
  const d = strings.devices;
  if (link.kind !== 'connected') return { label: d.unknown, tone: 'off' };
  switch (member.presence.kind) {
    case 'online': return { label: d.online, tone: 'ok' };
    case 'closed': return { label: d.closed, tone: 'off' };
    case 'unreachable': return { label: d.unreachable, tone: 'off' };
    case 'never-connected': return { label: d.never, tone: 'off' };
    default: return { label: d.unknown, tone: 'off' };
  }
}

/**
 * A Host's status as the Inbox shows it: its presence and this phone's session with it.
 * With `link`, a presence the phone cannot know yet (it is not connected to the Relay) says
 * so.
 */
export function hostStatus(host: Host, link?: Link): { label: string; tone: Tone } {
  const s = host.session;
  if (s.kind === 'needs-update') {
    return { label: s.update === 'app' ? strings.host.updateApp : strings.host.updateDaemon, tone: 'warn' };
  }
  if (link && link.kind !== 'connected') return { label: strings.host.waiting, tone: 'busy' };
  switch (host.member.presence.kind) {
    case 'online':
      switch (s.kind) {
        case 'ready':
          return { label: strings.host.online, tone: 'ok' };
        case 'failed':
          return { label: strings.host.sessionFailed, tone: 'warn' };
        case 'refused':
          return { label: strings.host.refused, tone: 'warn' };
        default:
          return { label: strings.host.connecting, tone: 'busy' };
      }
    case 'closed':
      return { label: strings.host.closed, tone: 'off' };
    case 'unreachable':
      return { label: strings.host.unreachable, tone: 'off' };
    case 'never-connected':
      return { label: strings.host.neverConnected, tone: 'off' };
    default:
      if (link && link.kind !== 'connected') {
        return { label: strings.host.waiting, tone: 'busy' };
      }
      return { label: strings.host.unknown, tone: 'off' };
  }
}

/** What a view of one of the Host's Terminals says about the Host while it cannot be used. */
export interface HostNotice {
  title: string;
  /** What to do, for a Host that needs an update. */
  detail?: string;
  /** The Host's Ottiri version, for a Host that needs an update. */
  version?: string;
  tone: Tone;
}

/**
 * The notice for `host`; `null` while its session is Ready. A Host that needs an update says
 * which side and how; the phone never updates Ottiri itself (no action).
 */
export function hostNotice(host: Host, link?: Link): HostNotice | null {
  const s = host.session;
  if (s.kind === 'ready') {
    return null;
  }
  const { label, tone } = hostStatus(host, link);
  if (s.kind !== 'needs-update') {
    return { title: label, tone };
  }
  return {
    title: label,
    detail: s.update === 'app' ? strings.host.updateAppDetail : strings.host.updateDaemonDetail(host.member.name),
    version: s.daemonVersion ? strings.host.versionDetail(s.daemonVersion) : undefined,
    tone,
  };
}

/** When a Host's last known Terminals were updated; `null` while they are current. */
export function hostStale(host: Host, now: number): string | null {
  if (!host.stale || host.syncedAtMs === undefined || host.syncedAtMs === null) {
    return null;
  }
  return strings.inbox.staleSince(relativeTime(host.syncedAtMs, now));
}

/**
 * The banner above the Hosts; `null` when connected normally. `hold`: no Hosted entitlement
 * is known to cover the Ring (`hostedHold`), so a connected link shows the on-hold notice.
 */
export function linkBanner(link: Link, hold = false): string | null {
  switch (link.kind) {
    case 'connected':
      return link.limited || hold ? strings.link.limited : null;
    case 'connecting':
      return strings.link.connecting;
    case 'waiting':
      return strings.link.waiting(Math.max(1, Math.round(link.retryInMs / 1000)));
    case 'removed':
      return strings.link.removed;
    case 'stopped':
      return strings.link.stopped;
    default:
      return strings.link.idle;
  }
}
