import {
  active,
  authSettled,
  background,
  elapsed,
  ring,
  settings,
  shouldAutoPrompt,
  start,
  unlockResult,
  unlockStart,
  type Instant,
  type LockState,
} from '../security/appLock';
import { AUTH_HOLD_MAX_MS } from '../security/biometric';

const AFTER = 300_000;
const at = (wall: number, mono?: number): Instant => ({ wall, mono });

/** Paired and unlocked (after a confirmed unlock). */
function unlocked(afterMs = AFTER): LockState {
  return unlockResult(unlockStart(start({ paired: true, afterMs })), 'confirmed');
}

describe('App lock: what locks', () => {
  it('a cold start of a paired phone is locked; unpaired is not; pairing during the run does not lock', () => {
    expect(start({ paired: true, afterMs: AFTER }).phase).toBe('locked');
    const s = start({ paired: false, afterMs: AFTER });
    expect(s.phase).toBe('unlocked');
    const p = ring(s, 'paired', AFTER);
    expect(p.phase).toBe('unlocked');
    expect(p.paired).toBe(true);
  });

  it('back just before the timeout stays unlocked; at the timeout it locks', () => {
    const left = background(unlocked(), at(1000), undefined);
    expect(active(left, at(1000 + AFTER - 1), false).phase).toBe('unlocked');
    expect(active(left, at(1000 + AFTER), false).phase).toBe('locked');
  });

  it('with a timeout of 0 any background locks', () => {
    const left = background(unlocked(0), at(1000), undefined);
    expect(active(left, at(1000), false).phase).toBe('locked');
  });

  it('inactive followed by active never locks (inactive is not a leave)', () => {
    // The provider calls nothing for `inactive`: only `active` arrives, with no leave.
    expect(active(unlocked(0), at(10_000_000), false).phase).toBe('unlocked');
  });

  it('a wall clock earlier than the leave locks', () => {
    const left = background(unlocked(), at(5000), undefined);
    expect(active(left, at(4000), false).phase).toBe('locked');
    expect(elapsed(at(5000), at(4000))).toBe(Infinity);
  });

  it('the monotonic clock counts too (the larger of the two)', () => {
    const left = background(unlocked(), at(1000, 50), undefined);
    // The wall clock says 1 s; the monotonic clock says the full timeout.
    expect(active(left, at(2000, 50 + AFTER), false).phase).toBe('locked');
  });

  it('a new timeout applies to the current time away too', () => {
    const left = background(unlocked(), at(0), undefined);
    expect(active(settings(left, 60_000), at(60_000), false).phase).toBe('locked');
  });

  it('a lock starts a new cycle: it prompts again by itself', () => {
    let s = unlocked();
    s = background(s, at(0), undefined);
    s = active(s, at(AFTER), false);
    expect(s.prompted).toBe(false);
    expect(s.leftAt).toBeUndefined();
    expect(shouldAutoPrompt(s, true, false)).toBe(true);
  });
});

describe('App lock and the skip-permissions confirmation', () => {
  it('a background while a confirmation is held, then active, neither locks nor prompts', () => {
    let s = background(unlocked(0), at(0), at(0));
    expect(s.heldSince).toEqual(at(0));
    expect(s.leftAt).toBeUndefined();
    s = active(s, at(5000), true);
    expect(s.phase).toBe('unlocked');
    expect(shouldAutoPrompt(s, true, true)).toBe(false);
    // It settles with the app active: not a leave.
    s = authSettled(s, at(5100), true);
    expect(s.heldSince).toBeUndefined();
    expect(s.leftAt).toBeUndefined();
    expect(s.phase).toBe('unlocked');
  });

  it('settling while still away is a leave from when the hold began', () => {
    let s = background(unlocked(), at(1000), at(1000));
    s = authSettled(s, at(2000), false);
    expect(s.leftAt).toEqual(at(1000));
    expect(active(s, at(1000 + AFTER - 1), false).phase).toBe('unlocked');
    expect(active(s, at(1000 + AFTER), false).phase).toBe('locked');
  });

  it('away past the hold deadline counts as a leave even before it settles', () => {
    let s = background(unlocked(0), at(0), at(0));
    // Timers did not run in the background: the hold has not settled yet.
    s = active(s, at(AUTH_HOLD_MAX_MS), true);
    expect(s.phase).toBe('locked');
    expect(s.heldSince).toBeUndefined();
    // No prompt over the confirmation still in flight; it settles later, still locked.
    expect(shouldAutoPrompt(s, true, true)).toBe(false);
    s = authSettled(s, at(AUTH_HOLD_MAX_MS + 1), true);
    expect(s.phase).toBe('locked');
    expect(shouldAutoPrompt(s, true, false)).toBe(true);
  });

  it('the deadline holds with a wall clock moved back, and by the monotonic clock', () => {
    const s = background(unlocked(0), at(10_000, 0), at(10_000, 0));
    expect(active(s, at(5000, 1), true).phase).toBe('locked');
    expect(active(s, at(10_001, AUTH_HOLD_MAX_MS), true).phase).toBe('locked');
  });

  it('a held absence counts from when the confirmation started, not from the background', () => {
    let s = background(unlocked(), at(5000), at(1000));
    expect(s.heldSince).toEqual(at(1000));
    s = authSettled(s, at(6000), false);
    expect(s.leftAt).toEqual(at(1000));
    expect(active(s, at(1000 + AFTER), false).phase).toBe('locked');
  });

  it('a settlement noticed while active, past the deadline, is a leave from the start and locks', () => {
    // The confirmation's own resume check settled it before the app's `active` arrived here.
    let s = background(unlocked(0), at(10), at(0));
    s = authSettled(s, at(AUTH_HOLD_MAX_MS), true);
    expect(s.phase).toBe('locked');
    expect(s.heldSince).toBeUndefined();
    // Within the deadline, settled while active: no leave.
    s = authSettled(background(unlocked(0), at(10), at(0)), at(AUTH_HOLD_MAX_MS - 1), true);
    expect(s.phase).toBe('unlocked');
    expect(s.leftAt).toBeUndefined();
  });

  it('the lock never prompts while a confirmation is in flight', () => {
    const s = start({ paired: true, afterMs: AFTER });
    expect(shouldAutoPrompt(s, true, true)).toBe(false);
    expect(shouldAutoPrompt(s, true, false)).toBe(true);
  });
});

describe('App lock: unlocking', () => {
  it('cancelled, failed, expired and an unverified unavailable stay locked', () => {
    for (const c of ['cancelled', 'failed', 'expired', 'unavailable'] as const) {
      const s = unlockResult(unlockStart(start({ paired: true, afterMs: AFTER })), c);
      expect(s.phase).toBe('locked');
      expect(s.outcome).toBe(c);
      expect(s.noScreenLock).toBe(false);
    }
  });

  it('confirmed unlocks', () => {
    const s = unlocked();
    expect(s.phase).toBe('unlocked');
    expect(s.noScreenLock).toBe(false);
  });

  it('a verified absence of any credential unlocks with the notice; a later confirmation clears it', () => {
    let s = unlockResult(unlockStart(start({ paired: true, afterMs: 0 })), 'no-credential');
    expect(s.phase).toBe('unlocked');
    expect(s.noScreenLock).toBe(true);
    s = active(background(s, at(0), undefined), at(1), false);
    expect(s.phase).toBe('locked');
    s = unlockResult(unlockStart(s), 'confirmed');
    expect(s.noScreenLock).toBe(false);
  });

  it('auto-prompts once per cycle, only while active and not held; after a cancel only Unlock prompts', () => {
    let s = start({ paired: true, afterMs: AFTER });
    expect(shouldAutoPrompt(s, false, false)).toBe(false);
    expect(shouldAutoPrompt(s, true, false)).toBe(true);
    s = unlockStart(s);
    expect(shouldAutoPrompt(s, true, false)).toBe(false);
    s = unlockResult(s, 'cancelled');
    expect(shouldAutoPrompt(s, true, false)).toBe(false);
    expect(unlockStart(s).phase).toBe('unlocking');
  });

  it('an answer after a reset changes nothing', () => {
    const s = ring(unlockStart(start({ paired: true, afterMs: AFTER })), 'unpaired', AFTER);
    expect(unlockResult(s, 'cancelled')).toBe(s);
  });
});

describe('App lock: Forget', () => {
  it('unpaired resets the lock and the timeout; pairing again does not lock', () => {
    let s = settings(start({ paired: true, afterMs: AFTER }), 0);
    s = ring(s, 'unpaired', AFTER);
    expect(s).toEqual(start({ paired: false, afterMs: AFTER }));
    s = active(background(s, at(0), undefined), at(10), false);
    expect(s.phase).toBe('unlocked');
    s = ring(s, 'paired', AFTER);
    expect(s.phase).toBe('unlocked');
    expect(s.afterMs).toBe(AFTER);
  });

  it('lost keys keep a locked phone locked', () => {
    const s = start({ paired: true, afterMs: AFTER });
    expect(ring(s, 'keys-unavailable', AFTER)).toBe(s);
  });
});
