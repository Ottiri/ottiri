// The App lock: when it closes, what opens it, and what is held back under it.
import fc from 'fast-check';
import * as LocalAuthentication from 'expo-local-authentication';
import { AppState } from 'react-native';
import { FakeRingClient } from '../ring/fake';
import { RingError } from '../ring/types';
import * as lock from '../security/appLock';
import { AUTH_HOLD_MAX_MS, confirmFresh, type Confirmation, type Instant } from '../security/biometric';
import { lockGuardedClient } from '../security/lockedClient';

jest.mock('expo-local-authentication', () => ({
  SecurityLevel: { NONE: 0, SECRET: 1, BIOMETRIC_WEAK: 2, BIOMETRIC_STRONG: 3 },
  getEnrolledLevelAsync: jest.fn(async () => 1),
  authenticateAsync: jest.fn(),
}));

afterEach(() => jest.useRealTimers());

/** Time that passed, with what somebody did to the phone's clock meanwhile. */
const passed = fc.record({ ms: fc.constantFrom(0, 1000, 29_999, 30_000, 59_999, 60_000, 300_000), clock: fc.constantFrom(0, 0, 0, -1000, -120_000, 120_000), mono: fc.boolean() });
type Passed = { ms: number; clock: number; mono: boolean };

const later = (t: Instant, p: Passed): Instant => ({ wall: t.wall + p.ms + p.clock, mono: t.mono === undefined ? undefined : t.mono + (p.mono ? p.ms : 0) });
/** The time away as the larger clock has it; a clock set back counts as for ever. */
const away = (from: Instant, to: Instant) => (to.wall < from.wall ? Infinity : Math.max(to.wall - from.wall, (to.mono ?? 0) - (from.mono ?? 0)));
const T0: Instant = { wall: 1_800_000_000_000, mono: 5000 };
const unlocked = (afterMs: number): lock.LockState => ({ ...lock.start({ paired: true, afterMs }), phase: 'unlocked' });
const after = fc.constantFrom(0, 30_000, 60_000, 300_000);

// Bug: setting the phone's clock back kept the app open for as long as somebody liked.
it('closes exactly when the app was away for the time that was set', () => {
  fc.assert(
    fc.property(after, fc.constantFrom(T0, { wall: T0.wall }), fc.array(fc.tuple(passed, passed), { minLength: 1, maxLength: 4 }), (afterMs, start, trips) => {
      let s = unlocked(afterMs);
      let now: Instant = start;
      let closed = false;
      trips.forEach(([gone, back]) => {
        const left = now;
        s = lock.background(s, left, undefined);
        // A second report of the same leave changes nothing.
        s = lock.background(s, later(left, { ms: 10, clock: 0, mono: true }), undefined);
        now = later(left, gone);
        s = lock.active(s, now, false);
        closed ||= away(left, now) >= afterMs;
        expect(lock.isLocked(s)).toBe(closed);
        now = later(now, back);
      });
    }),
    { numRuns: 500 },
  );
});

// Bug: the phone's own PIN screen counted as leaving, so that the app closed under the person
// who had just confirmed; and an unanswered prompt kept it open without an end.
it('leaves a confirmation alone for a minute, and counts it from its start after that', () => {
  fc.assert(
    fc.property(after, fc.constantFrom(T0, { wall: T0.wall }), passed, passed, passed, fc.constantFrom('away' as const, 'back' as const), (afterMs, asked, before, gone, then, settles) => {
      const left = later(asked, before);
      const back = later(left, gone);
      const end = later(back, then);
      let s = lock.background(unlocked(afterMs), left, asked);
      expect(lock.isLocked(s)).toBe(false);
      if (settles === 'away') {
        s = lock.authSettled(s, back, false);
        s = lock.active(s, end, false);
        expect(lock.isLocked(s)).toBe(away(asked, end) >= afterMs);
        return;
      }
      s = lock.active(s, back, true);
      const lateBack = away(asked, back) >= AUTH_HOLD_MAX_MS;
      expect(lock.isLocked(s)).toBe(lateBack && away(asked, back) >= afterMs);
      if (lateBack) return;
      s = lock.authSettled(s, end, true);
      const lateEnd = away(asked, end) >= AUTH_HOLD_MAX_MS;
      expect(lock.isLocked(s)).toBe(lateEnd && away(asked, end) >= afterMs);
    }),
    { numRuns: 500 },
  );
});

const answers = fc.constantFrom<Confirmation>('confirmed', 'cancelled', 'no-credential', 'unavailable', 'failed', 'expired');

// Bug: a cancelled prompt came back at once, again and again; and "not available" opened the app.
it('asks by itself once per lock, and opens only for the owner', () => {
  const step = fc.oneof(fc.record({ answer: answers }), fc.record({ trip: passed }), fc.constant({ auto: true }), fc.constant({ button: true }));
  fc.assert(
    fc.property(fc.array(step, { size: 'max', maxLength: 20 }), (steps) => {
      let s = lock.start({ paired: true, afterMs: 30_000 });
      let now = T0;
      let asked = false;
      let prompting = false;
      steps.forEach((x) => {
        const was = lock.isLocked(s);
        if ('answer' in x) {
          s = lock.unlockResult(s, x.answer);
          expect(lock.isLocked(s)).toBe(was && !(prompting && (x.answer === 'confirmed' || x.answer === 'no-credential')));
          expect(s.noScreenLock && !lock.isLocked(s) && was).toBe(was && prompting && x.answer === 'no-credential');
          prompting = false;
        } else if ('trip' in x) {
          const left = now;
          s = lock.background(s, left, undefined);
          now = later(left, x.trip);
          s = lock.active(s, now, false);
          expect(lock.isLocked(s)).toBe(was || away(left, now) >= 30_000);
          if (lock.isLocked(s) && !prompting) asked = false;
        } else if ('auto' in x) {
          const may = lock.shouldAutoPrompt(s, true, false);
          expect(may).toBe(was && !prompting && !asked);
          expect(lock.shouldAutoPrompt(s, false, false) || lock.shouldAutoPrompt(s, true, true)).toBe(false);
          if (may) {
            s = lock.unlockStart(s);
            asked = prompting = true;
          }
        } else {
          s = lock.unlockStart(s);
          if (was) asked = prompting = true;
        }
      });
    }),
    { numRuns: 500 },
  );
});

// Bug: a prompt answered long after it was asked still confirmed the change, because a timer
// does not run while the app is away.
it('a confirmation counts only within a minute of being asked', async () => {
  const la = LocalAuthentication as jest.Mocked<typeof LocalAuthentication>;
  (AppState as { currentState: unknown }).currentState = 'active';
  await fc.assert(
    fc.asyncProperty(fc.constantFrom(0, 1000, 59_999, 60_000, 61_000, 3_600_000), fc.boolean(), fc.boolean(), async (ms, asleep, success) => {
      jest.useFakeTimers({ now: T0.wall });
      let reply!: (r: LocalAuthentication.LocalAuthenticationResult) => void;
      la.authenticateAsync.mockImplementation(() => new Promise((r) => (reply = r)) as never);
      const result = confirmFresh('Turn it on');
      await jest.advanceTimersByTimeAsync(0);
      if (asleep) jest.setSystemTime(T0.wall + ms);
      else await jest.advanceTimersByTimeAsync(ms);
      reply(success ? { success: true } : { success: false, error: 'user_cancel' });
      expect(await result).toBe(ms >= AUTH_HOLD_MAX_MS ? 'expired' : success ? 'confirmed' : 'cancelled');
      jest.useRealTimers();
    }),
  );
});

/** What still goes through under the lock: reading what the phone has, its connection, taking back. */
const FREE = [
  'status', 'snapshot', 'parseOffer', 'cancelPairing', 'connect', 'disconnect', 'openChat', 'listProjects', 'lastChatHost', 'listPastSessions', 'favourites',
  'appLockAfterS', 'openLive', 'beginStartupParameters', 'cancelStartupParameters', 'checkStartupParameter', 'checkTerminalName', 'beginRightsChange',
  'cancelRightsChange', 'newReplyId', 'putEntitlement', 'gatewayRequest', 'noteOwnEntitlement', 'refreshRoster', 'setGatewayKeys', 'setHostedRelayUrl',
  'setForeground', 'pushState', 'checkDeviceCode', 'cancelApproval', 'checkPending', 'dismissOutcome', 'takePushTap', 'subscribe', 'dispose',
  'artifactProgress', 'stopArtifact', 'projectsAt', 'checkProjectName',
];

// Bug: what a screen had started before the lock closed was still sent under its cover.
it('nothing a person would have done goes out while it is closed', async () => {
  const names = Object.keys(lockGuardedClient(new FakeRingClient(), () => true)).sort();
  await fc.assert(
    fc.asyncProperty(fc.array(fc.tuple(fc.constantFrom(...names), fc.boolean()), { size: 'max', maxLength: 30 }), async (calls) => {
      const reached: string[] = [];
      let closed = false;
      const live = { input: () => (reached.push('input'), true), resize: () => reached.push('resize'), close: () => reached.push('close') };
      const all = new Proxy({}, { get: (_t, name: string) => () => (reached.push(name), name === 'openLive' ? live : Promise.resolve()) });
      const c = lockGuardedClient(all as FakeRingClient, () => closed) as unknown as Record<string, (...a: unknown[]) => unknown>;
      const page = c.openLive() as typeof live;
      for (const [name, on] of calls) {
        closed = on;
        reached.length = 0;
        const free = !closed || FREE.includes(name);
        const result = Promise.resolve(c[name]());
        if (free || name === 'markRead' || name === 'noticeSeen') await result;
        else await expect(result).rejects.toEqual(new RingError({ kind: 'stale', reason: 'locked' }));
        expect(reached).toEqual(free ? [name] : []);
        reached.length = 0;
        expect(page.input()).toBe(!closed);
        page.resize();
        page.close();
        expect(reached).toEqual(closed ? ['resize', 'close'] : ['input', 'resize', 'close']);
      }
    }),
  );
});
