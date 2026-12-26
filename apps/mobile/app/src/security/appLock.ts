// The App lock's state machine (pure: no React, no clocks of its own). The provider
// (AppLockProvider.tsx) feeds it the app's state, the owner's confirmations and the time.
//
// **What locks.** A cold start of a paired phone (a process killed in the background has no
// trustworthy idle clock), and a return to the foreground after at least the timeout away
// from the app (`background`; never iOS `inactive`, which Control Center and Face ID cause).
// Not paired: nothing to protect, so no lock; pairing during the run does not lock.
//
// **Owner confirmations take the app away by themselves** (security/biometric.ts: Android's
// PIN screen is another activity). A background while one is in flight is not a leave yet:
// it is one, counted from when the confirmation started, once the confirmation settles with
// the app still away, or once its absolute deadline (`AUTH_HOLD_MAX_MS` from its start)
// passed, whichever is first noticed (on return or at settlement; JavaScript timers may not
// run in the background).
//
// **Clocks.** Each instant has the wall clock and, where available, a monotonic one. The time
// away is the larger of the two; a wall clock that went backwards counts as forever. Moving
// either clock can only lock earlier.
import type { Confirmation, Instant } from './biometric';
import { AUTH_HOLD_MAX_MS, elapsed } from './biometric';

export type { Instant };
export { elapsed };

export type Phase = 'unlocked' | 'locked' | 'unlocking';

/** Why the lock is still on after a confirmation (the line under Unlock). */
export type Outcome = 'cancelled' | 'failed' | 'expired' | 'unavailable';

export interface LockState {
  phase: Phase;
  /** The phone is paired: only then does anything lock. */
  paired: boolean;
  /** When the app left the foreground (a real leave). */
  leftAt?: Instant;
  /**
   * The app left the foreground during an owner confirmation (not yet a leave): when that
   * confirmation started.
   */
  heldSince?: Instant;
  /** This lock cycle prompted already (the next prompt is the Unlock button's). */
  prompted: boolean;
  /** Verified: this phone has no biometric and no screen lock (no lock, a notice instead). */
  noScreenLock: boolean;
  afterMs: number;
  outcome?: Outcome;
}

export function start({ paired, afterMs }: { paired: boolean; afterMs: number }): LockState {
  return { phase: paired ? 'locked' : 'unlocked', paired, prompted: false, noScreenLock: false, afterMs };
}

/**
 * The device status changed. Unpaired (a Forget): everything starts over, unlocked, with
 * `afterMs` (the default again). Paired from unpaired: unlocked (pairing does not lock).
 * Keys unavailable: unchanged (a phone that was locked stays locked).
 */
export function ring(s: LockState, kind: 'paired' | 'unpaired' | 'keys-unavailable', afterMs: number): LockState {
  if (kind === 'unpaired') {
    return s.paired || s.phase !== 'unlocked' || s.afterMs !== afterMs || s.noScreenLock ? start({ paired: false, afterMs }) : s;
  }
  if (kind === 'paired' && !s.paired) {
    return { ...start({ paired: false, afterMs }), paired: true };
  }
  return s;
}

/**
 * The app went to the background (`inactive` is not a leave: never call this for it).
 * `heldSince`: when the oldest owner confirmation in flight started (none: undefined).
 */
export function background(s: LockState, now: Instant, heldSince: Instant | undefined): LockState {
  if (heldSince) {
    return s.heldSince ? s : { ...s, heldSince };
  }
  return s.leftAt ? s : { ...s, leftAt: now };
}

/** An owner confirmation settled; `active`: the app is in the foreground now. */
export function authSettled(s: LockState, now: Instant, active: boolean): LockState {
  if (!s.heldSince) {
    return s;
  }
  const { heldSince, ...rest } = s;
  // Still away once it settled, or away past its deadline: a real leave, from its start.
  if (!active || elapsed(heldSince, now) >= AUTH_HOLD_MAX_MS) {
    return lockIfDue({ ...rest, leftAt: s.leftAt ?? heldSince }, now, active);
  }
  return rest;
}

/** Applied at settlement while active (the `active` event came first): lock now if due. */
function lockIfDue(s: LockState, now: Instant, active: boolean): LockState {
  if (!active || !s.leftAt) {
    return s;
  }
  return arrive(s, now);
}

/** The app is in the foreground again. */
export function active(s: LockState, now: Instant, authHeld: boolean): LockState {
  let next = s;
  if (next.heldSince) {
    const { heldSince, ...rest } = next;
    if (elapsed(heldSince, now) >= AUTH_HOLD_MAX_MS || !authHeld) {
      // Away past the hold's deadline (or the hold ended unnoticed): a real leave.
      next = { ...rest, leftAt: next.leftAt ?? heldSince };
    } else {
      // Back from the confirmation's own screen: it settles next.
      return next;
    }
  }
  return arrive(next, now);
}

/** Back in the foreground with `leftAt` (if any) as the start of the time away. */
function arrive(next: LockState, now: Instant): LockState {
  if (!next.leftAt) {
    return next;
  }
  const { leftAt, ...rest } = next;
  if (!rest.paired) {
    return rest;
  }
  if (rest.phase === 'unlocked') {
    if (elapsed(leftAt, now) >= rest.afterMs) {
      return { ...rest, phase: 'locked', prompted: false, outcome: undefined };
    }
    return rest;
  }
  if (rest.phase === 'locked') {
    // Back after a real leave while locked: a new lock cycle (it prompts by itself again).
    return { ...rest, prompted: false, outcome: undefined };
  }
  return rest;
}

/** The lock's own prompt starts. */
export function unlockStart(s: LockState): LockState {
  return s.phase === 'locked' ? { ...s, phase: 'unlocking', prompted: true, outcome: undefined } : s;
}

/**
 * The lock's prompt answered. Only `confirmed` unlocks; `no-credential` (verified: no
 * biometric and no screen lock) unlocks with the notice, since there is no owner secret to
 * check. Anything else, including an unverified `unavailable`, stays locked.
 */
export function unlockResult(s: LockState, c: Confirmation): LockState {
  if (s.phase !== 'unlocking') {
    return s;
  }
  switch (c) {
    case 'confirmed':
      return { ...s, phase: 'unlocked', noScreenLock: false, outcome: undefined };
    case 'no-credential':
      return { ...s, phase: 'unlocked', noScreenLock: true, outcome: undefined };
    default:
      return { ...s, phase: 'locked', outcome: c };
  }
}

/** A new timeout; it applies to the current time away too. */
export function settings(s: LockState, afterMs: number): LockState {
  return s.afterMs === afterMs ? s : { ...s, afterMs };
}

/**
 * The lock prompts by itself: locked, not yet this cycle, the app in the foreground (the
 * systems refuse to prompt from elsewhere) and no other confirmation in flight. After a
 * cancel only the Unlock button prompts (no loops, no lockout).
 */
export function shouldAutoPrompt(s: LockState, appActive: boolean, authHeld: boolean): boolean {
  return s.phase === 'locked' && !s.prompted && appActive && !authHeld;
}

export const isLocked = (s: LockState): boolean => s.phase !== 'unlocked';
