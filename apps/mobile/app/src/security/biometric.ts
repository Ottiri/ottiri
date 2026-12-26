// A fresh confirmation by the phone's owner: Face ID, a fingerprint, or the phone's PIN,
// pattern or password. No cache: every call prompts again (the PRD wants a fresh
// confirmation for every skip-permissions change). Nothing is logged.
//
// This is a gate in the app only: the Daemon cannot observe it (ADR-0004: the Mobile
// role limits what a stolen phone gets directly, not what an agent can do).
//
// **The prompt's own lifecycle.** The system's prompt can take the app out of the
// foreground (Android's PIN or pattern screen is another activity; iOS reports `inactive`
// during Face ID). While a confirmation is in flight (`authInProgress`), listeners of the
// app's state hold back what a background means (ending the Relay connection, dropping a
// confirmation) until it settles; it settles once the app is active again, or after
// `RESUME_GRACE_MS`. A background still in effect then is real, and is processed then
// (`onAuthSettled`).
//
// **Bounded.** Each call holds for at most `AUTH_HOLD_MAX_MS` from its start, whatever the
// native prompt does: then it settles as `expired` (a late answer is ignored), and so does
// a call whose `signal` aborts (its screen went away). Calls overlap with a deadline each.
// The deadline is absolute (the wall clock and a monotonic one, see `elapsed`): a timer may
// not run while the app is away, so it is also checked when the app is active again and
// before any answer is accepted. An answer that arrives past it is `expired`, never
// `confirmed`.
import * as LocalAuthentication from 'expo-local-authentication';
import { AppState } from 'react-native';
import { strings } from '../strings';

/**
 * - `confirmed`: the owner confirmed.
 * - `cancelled`: the user (or the system, or the app) dismissed the prompt, or the caller
 *   aborted it.
 * - `no-credential`: this phone has verifiably no biometric and no screen lock set up (its
 *   enrolled level is NONE): there is no owner secret to check.
 * - `unavailable`: the system reports no usable biometric or screen lock, unverified (an
 *   error code, not the enrolled level).
 * - `failed`: not recognised, locked out, or any other error.
 * - `expired`: no answer within `AUTH_HOLD_MAX_MS` (a late one is ignored).
 */
export type Confirmation = 'confirmed' | 'cancelled' | 'no-credential' | 'unavailable' | 'failed' | 'expired';

const CANCELLED = new Set(['user_cancel', 'system_cancel', 'app_cancel', 'user_fallback']);
const UNAVAILABLE = new Set(['not_enrolled', 'passcode_not_set', 'not_available']);

/** How long a settled prompt waits for the app to be active again (its own resume). */
export const RESUME_GRACE_MS = 1500;
/** The most one confirmation holds, from its start. */
export const AUTH_HOLD_MAX_MS = 60_000;

/** A point in time: the wall clock and, where available, a monotonic one. */
export interface Instant {
  /** Date.now(). */
  wall: number;
  /** performance.now(), when there is one. */
  mono?: number;
}

export function instant(): Instant {
  const p = (globalThis as { performance?: { now?: () => number } }).performance;
  return { wall: Date.now(), mono: typeof p?.now === 'function' ? p.now() : undefined };
}

/**
 * Time from `since` to `now`: the larger of the two clocks; Infinity when the wall clock went
 * backwards. Moving either clock can only make it longer.
 */
export function elapsed(since: Instant, now: Instant): number {
  if (now.wall < since.wall) {
    return Infinity;
  }
  const wall = now.wall - since.wall;
  const mono = since.mono !== undefined && now.mono !== undefined ? now.mono - since.mono : 0;
  return Math.max(wall, mono);
}

/** The confirmations in flight, with when each started. */
const holds = new Map<object, Instant>();
const settled = new Set<() => void>();

/** A confirmation (its prompt, and the app's return from it) is in flight. */
export function authInProgress(): boolean {
  return holds.size > 0;
}

/** When the oldest confirmation in flight started (undefined: none). */
export function authHeldSince(): Instant | undefined {
  let oldest: Instant | undefined;
  holds.forEach((at) => {
    if (!oldest || at.wall < oldest.wall) {
      oldest = at;
    }
  });
  return oldest;
}

/** Called each time a confirmation settles; returns the unsubscribe function. */
export function onAuthSettled(cb: () => void): () => void {
  settled.add(cb);
  return () => {
    settled.delete(cb);
  };
}

/** Resolves once the app is active, or after `ms`. */
function untilActive(ms: number): Promise<void> {
  if (AppState.currentState === 'active') {
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    let done = false;
    const finish = () => {
      if (!done) {
        done = true;
        clearTimeout(timer);
        sub.remove();
        resolve();
      }
    };
    const sub = AppState.addEventListener('change', (s) => {
      if (s === 'active') {
        finish();
      }
    });
    const timer = setTimeout(finish, ms);
  });
}

async function ask(reason: string): Promise<Confirmation> {
  try {
    // Not hasHardwareAsync: a phone without biometric hardware can still have a PIN.
    const level = await LocalAuthentication.getEnrolledLevelAsync();
    if (level === LocalAuthentication.SecurityLevel.NONE) {
      return 'no-credential';
    }
    const r = await LocalAuthentication.authenticateAsync({
      promptMessage: reason,
      cancelLabel: strings.biometric.cancel,
      disableDeviceFallback: false,
      biometricsSecurityLevel: 'strong',
    });
    if (r.success) {
      return 'confirmed';
    }
    if (CANCELLED.has(r.error)) {
      return 'cancelled';
    }
    return UNAVAILABLE.has(r.error) ? 'unavailable' : 'failed';
  } catch {
    return 'failed';
  }
}

/**
 * Asks the owner to confirm, with `reason` as the prompt's title. Resolves once the app is
 * active again (or the grace ran out): `AppState.currentState` then tells whether the app
 * really left the foreground. At most `AUTH_HOLD_MAX_MS`; `signal` ends it early
 * (`cancelled`).
 */
export function confirmFresh(reason: string, signal?: AbortSignal): Promise<Confirmation> {
  const hold = {};
  const started = instant();
  holds.set(hold, started);
  const overdue = () => elapsed(started, instant()) >= AUTH_HOLD_MAX_MS;
  return new Promise<Confirmation>((resolve) => {
    let done = false;
    const finish = (c: Confirmation) => {
      if (done) {
        return;
      }
      done = true;
      clearTimeout(cap);
      resumed.remove();
      signal?.removeEventListener('abort', onAbort);
      holds.delete(hold);
      // Past the deadline nothing counts, a late success least of all.
      resolve(overdue() ? 'expired' : c);
      settled.forEach((cb) => cb());
    };
    const onAbort = () => finish('cancelled');
    const cap = setTimeout(() => finish('expired'), AUTH_HOLD_MAX_MS);
    // Timers may not have run while the app was away: the deadline is checked on return.
    const resumed = AppState.addEventListener('change', (st) => {
      if (st === 'active' && overdue()) {
        finish('expired');
      }
    });
    if (signal?.aborted) {
      onAbort();
      return;
    }
    signal?.addEventListener('abort', onAbort);
    void ask(reason)
      .then(async (c) => {
        await untilActive(RESUME_GRACE_MS);
        return c;
      })
      .then(finish, () => finish('failed'));
  });
}

/** What unlocks the app on this phone, for a caption only; `null` when it cannot be told. */
export type UnlockMethod = 'face' | 'fingerprint' | 'iris' | 'screen-lock';

export async function unlockMethod(): Promise<UnlockMethod | null> {
  try {
    const level = await LocalAuthentication.getEnrolledLevelAsync();
    if (level === LocalAuthentication.SecurityLevel.NONE) {
      return null;
    }
    // Prompts ask for strong biometrics; anything else falls back to the screen lock.
    if (level !== LocalAuthentication.SecurityLevel.BIOMETRIC_STRONG) {
      return 'screen-lock';
    }
    const types = await LocalAuthentication.supportedAuthenticationTypesAsync();
    const T = LocalAuthentication.AuthenticationType;
    // Fingerprint first: an Android phone with both usually unlocks by fingerprint.
    if (types.includes(T.FINGERPRINT)) return 'fingerprint';
    if (types.includes(T.FACIAL_RECOGNITION)) return 'face';
    if (types.includes(T.IRIS)) return 'iris';
    return 'screen-lock';
  } catch {
    return null;
  }
}
