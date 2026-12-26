// What the Settings and the Inbox say about the Ring's access to Ottiri's Relay and about this
// phone's notifications, from the snapshot. Pure: no React. Access is set up on a computer:
// nothing here sells anything, asks for a code or links to a place that does.
import type { Entitlement, OwnEntitlement, Snapshot } from '../ring/types';
import { strings } from '../strings';
import type { Notice } from '../gateway/controller';

export function formatDate(unixS: number): string {
  return new Date(unixS * 1000).toLocaleDateString();
}

export function formatTime(unixS: number): string {
  return new Date(unixS * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
}

/** The Ring's routing pass while it still counts (unexpired). */
export function activeEntitlement(s: Snapshot, nowMs: number): Entitlement | undefined {
  const e = s.entitlement;
  return e && !e.expired && e.expiresAt * 1000 > nowMs ? e : undefined;
}

/**
 * Whether the Ring is on hold on the Hosted Relay: the link is limited, or
 * it is connected to the Hosted Relay and no unexpired Hosted token this phone knows covers
 * the Ring (`hostedUntil`, verified or not, has passed or there is none). No guess while no
 * token is known at all, while not connected, or on the Ring's own Relay. Only a forecast for
 * the notice and the refresh: the Relay's `limited` alone routes traffic.
 */
export function hostedHold(s: Snapshot, nowMs: number): boolean {
  if (s.link.kind !== 'connected') {
    return false;
  }
  if (s.link.limited) {
    return true;
  }
  if (!s.relayHosted || !s.entitlement) {
    return false;
  }
  const until = s.entitlement.hostedUntil;
  return until === undefined || until * 1000 <= nowMs;
}

/** When `hostedHold` turns true by itself (Unix ms): the covering Hosted expiry; else `null`. */
export function holdChangesAt(s: Snapshot, nowMs: number): number | null {
  if (s.link.kind !== 'connected' || s.link.limited || !s.relayHosted) {
    return null;
  }
  const until = s.entitlement?.hostedUntil;
  return until !== undefined && until * 1000 > nowMs ? until * 1000 : null;
}

/** This phone's own entitlement while it still counts: what gives it push. */
export function ownEntitlement(s: Snapshot, nowMs: number): OwnEntitlement | undefined {
  const e = s.ownEntitlement;
  return e && e.entitledUntil * 1000 > nowMs ? e : undefined;
}

/** The Ring's routing pass while it gives Hosted time (unexpired). */
export function ringHosted(s: Snapshot, nowMs: number): Entitlement | undefined {
  const e = activeEntitlement(s, nowMs);
  return e?.tier === 'hosted' ? e : undefined;
}

/**
 * Whether notifications cannot arrive although this phone may be registered: the Hosted
 * Relay limits the Ring (no Hosted time), so a Host's registration and pushes do not pass.
 */
export function notificationsNeedHosted(s: Snapshot, nowMs: number): boolean {
  return hostedHold(s, nowMs) && !ringHosted(s, nowMs);
}

export interface RingAccessModel {
  /** The Ring can use its Relay. */
  ok: boolean;
  status: string;
  /** What to do about it, when something is missing. */
  detail?: string;
  /** Whether asking the gateway again can change something (Ottiri's Relay only). */
  canCheck: boolean;
  notice?: string;
}

/** The Ring's access, in the words of the Settings. */
export function ringAccess(
  s: Snapshot,
  nowMs: number,
  notice?: Notice,
  fmt: (unixS: number) => string = formatDate,
): RingAccessModel {
  const t = strings.ringAccess;
  if (!s.relayHosted) {
    return { ok: true, status: s.link.kind === 'connected' ? t.ownRelay : t.notConnected, canCheck: false };
  }
  const told = noticeText(notice);
  const more = { canCheck: true, ...(told ? { notice: told } : {}) };
  const own = ownEntitlement(s, nowMs);
  if (ringHosted(s, nowMs) && !hostedHold(s, nowMs)) {
    const until = own?.tier === 'hosted' && !own.lifetime ? own.entitledUntil : undefined;
    // Only the gateway's word on this Ring's own access has an end worth showing: the pass
    // itself is always a short one and renews by itself.
    return {
      ok: true,
      status: until !== undefined ? t.until(fmt(until)) : t.active,
      ...more,
    };
  }
  if (s.link.kind !== 'connected') {
    return { ok: false, status: t.notConnected, ...more };
  }
  return hostedHold(s, nowMs) ? { ok: false, status: t.none, detail: t.setUp, ...more } : { ok: true, status: t.unknown, ...more };
}

function noticeText(n: Notice | undefined): string | undefined {
  const t = strings.ringAccess.notice;
  if (!n) return undefined;
  switch (n.kind) {
    case 'membership':
      return n.final ? t.membershipFinal : t.membership;
    default:
      return t[n.kind];
  }
}

/** The Inbox's quota banner; `null` while there is none. It names the hosted relay only there. */
export function quotaBanner(s: Snapshot, nowMs: number, fmt: (unixS: number) => string = formatTime): string | null {
  const n = s.notice;
  if (!n || n.kind !== 'quota' || n.resetAt * 1000 <= nowMs) {
    return null;
  }
  return s.relayHosted ? strings.link.quota(fmt(n.resetAt)) : strings.link.quotaOwnRelay(fmt(n.resetAt));
}
