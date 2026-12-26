// Push enrollment, framework-free: the OS permission and the device token, this
// phone's registration at the Push Gateway (through the gateway controller, the one
// registration path: ADR-0010), and the commit into the Rust core, which writes the
// push snapshot and registers with every `push` Host. Decryption never runs here.
//
// Push belongs to this phone's own entitlement (a store purchase of this phone, or a grant).
// The Ring's Hosted time from another device gives this phone no push.
//
// A sync captures the Ring, identity and revision (`pushState()`) before it asks anything;
// the commit names them, and the core refuses it when they moved on (Forget, pairing again,
// a newer sync): a superseded sync writes nothing. `isCurrent()` drops its result in the app
// too.
import type { DeviceRegistration, PushDevice } from '../gateway/controller';
import { RingError, type PushEnrollment, type PushSyncState, type PushTexts, type PushTriggers, type RingClient } from '../ring/types';
import type { PushPermission, PushToken } from '../../modules/ottiri-push/src';

/** A registration is renewed when it is older than this (refresh on open). */
/** Whether any trigger is on: needs you, finished, or an access request (absent: on). */
export function anyTrigger(t: PushTriggers): boolean {
  return t.needsYou || t.finished || t.asksAccess !== false;
}

export const REFRESH_AFTER_MS = 24 * 3600_000;
/**
 * …or when the push blob expires within this (its own expiry: at most 30 days, or the end of
 * this phone's entitlement when that is sooner).
 */
export const EXPIRES_WITHIN_S = 24 * 3600;

export type Enrollment =
  /** Not paired, or the OS permission was never asked. */
  | 'off'
  /** The OS permission is denied. */
  | 'permission-off'
  /** No push service (no token) or no gateway configured. */
  | 'unavailable'
  | 'needs-access'
  | 'registering'
  | 'active'
  /** The last registration failed; it is tried again later. */
  | 'error';

export interface PushStatus {
  permission: PushPermission;
  enrollment: Enrollment;
  triggers: PushTriggers;
}

export interface PushNative {
  permission(): Promise<PushPermission>;
  getToken(): Promise<PushToken | null>;
}

export interface SyncDeps {
  native: PushNative;
  client: Pick<RingClient, 'pushState' | 'setPushEnrollment' | 'clearPushEnrollment'>;
  /**
   * Registers this phone's push destination with its own entitlement
   * (`GatewayController.registerDevice`); `null`: no gateway controller.
   */
  register: ((device: PushDevice) => Promise<DeviceRegistration>) | null;
  texts: PushTexts;
  /** Unix ms. */
  now: () => number;
  /** False once a newer sync started or the Ring changed: this one's result is dropped. */
  isCurrent: () => boolean;
  /** Register even when the last registration is still good (the token changed). */
  force?: boolean;
}

/** FNV-1a 64 (hex) of the token: tells a changed token apart without keeping it. */
export function tokenDigest(t: PushToken): string {
  const s = `${t.platform}\n${t.apnsEnv ?? ''}\n${t.token}`;
  let h = 0xcbf29ce484222325n;
  for (let i = 0; i < s.length; i++) {
    h ^= BigInt(s.charCodeAt(i));
    h = (h * 0x100000001b3n) & 0xffffffffffffffffn;
  }
  return h.toString(16).padStart(16, '0');
}

/** Whether the gateway must be asked again: a new token, a stale or expiring registration. */
export function shouldRegister(e: PushEnrollment | undefined, digest: string, nowMs: number): boolean {
  if (!e) {
    return true;
  }
  if (e.tokenDigest !== digest) {
    return true;
  }
  if (nowMs - e.registeredAtMs >= REFRESH_AFTER_MS) {
    return true;
  }
  return e.expiresAtS - Math.floor(nowMs / 1000) < EXPIRES_WITHIN_S;
}

/** The registration still counts (it has not expired). */
function usable(e: PushEnrollment | undefined, nowMs: number): boolean {
  return !!e && e.expiresAtS > Math.floor(nowMs / 1000);
}

/**
 * One sync. Resolves with the status to show, or `null` when it was superseded (nothing it
 * did is kept). Never throws.
 */
export async function syncPush(d: SyncDeps): Promise<PushStatus | null> {
  const start: PushSyncState = d.client.pushState();
  const triggers = start.triggers;
  const status = (permission: PushPermission, enrollment: Enrollment): PushStatus => ({
    permission,
    enrollment,
    triggers,
  });
  if (!start.ringId || !start.identity) {
    return status('undetermined', 'off');
  }
  let permission: PushPermission;
  try {
    permission = await d.native.permission();
  } catch {
    permission = 'undetermined';
  }
  if (!d.isCurrent()) {
    return null;
  }
  if (permission === 'denied') {
    // Revoked or refused: the Hosts stop pushing and the gateway quota is spared.
    if (start.enrollment) {
      try {
        await d.client.clearPushEnrollment();
      } catch {
        // Tried again on the next sync.
      }
    }
    return status(permission, 'permission-off');
  }
  if (permission !== 'granted') {
    return status(permission, 'off');
  }
  if (!anyTrigger(triggers)) {
    // All off: the Hosts have false/false/false (the core registers what is set); the
    // gateway is not asked. Access requests alone keep push on.
    return status(permission, start.enrollment ? 'active' : 'off');
  }
  let token: PushToken | null;
  try {
    token = await d.native.getToken();
  } catch {
    token = null;
  }
  if (!d.isCurrent()) {
    return null;
  }
  if (!token) {
    return status(permission, 'unavailable');
  }
  const digest = tokenDigest(token);
  const now = d.now();
  if (!d.force && !shouldRegister(start.enrollment, digest, now)) {
    return status(permission, 'active');
  }
  if (!d.register) {
    return status(permission, 'unavailable');
  }
  let res: DeviceRegistration;
  try {
    res = await d.register({
      ringId: start.ringId,
      token: token.token,
      ...(token.platform === 'ios' && token.apnsEnv ? { apnsEnv: token.apnsEnv } : {}),
    });
  } catch {
    res = { kind: 'error' };
  }
  if (!d.isCurrent() || res.kind === 'dropped') {
    return null;
  }
  switch (res.kind) {
    case 'needs-access':
      return status(permission, 'needs-access');
    case 'unavailable':
      return status(permission, 'unavailable');
    case 'error':
      // A network error, an outage or a refusal keeps the registration there is.
      return status(permission, usable(start.enrollment, now) ? 'active' : 'error');
    default:
      break;
  }
  // The answer is for the Ring and the identity this sync started for, or it is dropped.
  if (res.ringId !== start.ringId || res.signKey !== start.identity) {
    return null;
  }
  try {
    await d.client.setPushEnrollment({
      ringId: start.ringId,
      identity: start.identity,
      revision: start.revision,
      blob: res.blob,
      expiresAtS: res.blobExpiresAtS,
      tokenDigest: digest,
      texts: d.texts,
    });
  } catch (e) {
    if (e instanceof RingError && e.failure.kind === 'stale') {
      // Superseded (Forget, pairing again, a newer sync): nothing was written.
      return null;
    }
    return status(permission, usable(start.enrollment, now) ? 'active' : 'error');
  }
  return d.isCurrent() ? status(permission, 'active') : null;
}
