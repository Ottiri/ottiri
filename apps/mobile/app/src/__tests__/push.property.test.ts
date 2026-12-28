// Notifications on this phone: what a sync may write, when it asks, and where a tap goes.
import fc from 'fast-check';
import { host, snap } from '../../test/fixtures';
import type { DeviceRegistration } from '../gateway/controller';
import { anyTrigger, EXPIRES_WITHIN_S, REFRESH_AFTER_MS, syncPush, tokenDigest, type SyncDeps } from '../push/manager';
import { tapTarget } from '../push/taps';
import { fakeSummary } from '../ring/fake';
import { RingError, type PushEnrollment, type PushEnrollmentCommit, type PushTap } from '../ring/types';
import type { PushToken } from '../../modules/ottiri-push/src';

const NOW = 1_800_000_000_000;
const S = NOW / 1000;
const token: PushToken = { platform: 'android', token: 'tok' };
const digest = tokenDigest(token);

const triggers = fc.record({ needsYou: fc.boolean(), finished: fc.boolean(), asksAccess: fc.constantFrom(true, false, undefined) });
const enrollment: fc.Arbitrary<PushEnrollment | undefined> = fc.option(
  fc.record({ registeredAtMs: fc.constantFrom(NOW, NOW - REFRESH_AFTER_MS + 1, NOW - REFRESH_AFTER_MS), expiresAtS: fc.constantFrom(S - 1, S + EXPIRES_WITHIN_S - 1, S + EXPIRES_WITHIN_S), tokenDigest: fc.constantFrom(digest, 'old') }),
  { nil: undefined },
);
const answer: fc.Arbitrary<DeviceRegistration> = fc.oneof(
  fc.record({ kind: fc.constant('ok' as const), ringId: fc.constantFrom('A', 'A', 'A', 'B'), signKey: fc.constantFrom('me', 'me', 'me', 'other'), blob: fc.constant('blob'), blobExpiresAtS: fc.constant(S + 30 * 86_400) }),
  fc.constantFrom<DeviceRegistration>({ kind: 'needs-access' }, { kind: 'unavailable' }, { kind: 'error' }, { kind: 'dropped' }),
);
/** After which step the phone moved on (another Ring, a newer sync), if at all. */
const moved = fc.constantFrom('never', 'never', 'permission', 'token', 'register');

const world = fc.record({
  triggers,
  enrollment,
  answer,
  moved,
  permission: fc.constantFrom('granted' as const, 'granted' as const, 'granted' as const, 'denied' as const, 'undetermined' as const),
  force: fc.boolean(),
});

// Bug: with "needs you" and "finished" off, access requests came without a notification.
// Bug: a registration that finished after the phone had left the Ring, or for another key, was
// written; and an outage switched working notifications off.
it('a sync writes only what was asked for this Ring, and asks only when it has to', async () => {
  await fc.assert(
    fc.asyncProperty(world, async (w) => {
      let current = true;
      const at = (step: string) => {
        if (w.moved === step) current = false;
      };
      let asked = 0;
      let cleared = 0;
      const commits: PushEnrollmentCommit[] = [];
      const deps: SyncDeps = {
        native: {
          permission: async () => (at('permission'), w.permission),
          getToken: async () => (at('token'), token),
        },
        client: {
          pushState: () => ({ ringId: 'A', identity: 'me', revision: 3, enrollment: w.enrollment, triggers: w.triggers }),
          setPushEnrollment: async (c) => {
            if (!current) throw new RingError({ kind: 'stale', reason: 'enrollment' });
            commits.push(c);
          },
          clearPushEnrollment: async () => {
            cleared += 1;
          },
        },
        register: async (d) => {
          expect(d).toEqual({ ringId: 'A', token: 'tok' });
          asked += 1;
          at('register');
          return w.answer;
        },
        texts: {} as SyncDeps['texts'],
        now: () => NOW,
        isCurrent: () => current,
        force: w.force,
      };
      const status = await syncPush(deps);
      const on = w.triggers.needsYou || w.triggers.finished || w.triggers.asksAccess !== false;
      expect(anyTrigger(w.triggers)).toBe(on);
      const e = w.enrollment;
      const good = !!e && e.tokenDigest === digest && NOW - e.registeredAtMs < REFRESH_AFTER_MS && e.expiresAtS - S >= EXPIRES_WITHIN_S;
      const gone = w.moved === 'permission' || (w.moved === 'token' && w.permission === 'granted' && on);
      expect(asked).toBe(w.permission === 'granted' && on && !gone && (w.force || !good) ? 1 : 0);
      const mine = w.answer.kind === 'ok' && w.answer.ringId === 'A' && w.answer.signKey === 'me';
      expect(commits).toHaveLength(asked === 1 && current && mine ? 1 : 0);
      commits.forEach((c) => expect(c).toMatchObject({ ringId: 'A', identity: 'me', revision: 3, blob: 'blob', tokenDigest: digest }));
      expect(cleared).toBe(w.permission === 'denied' && !gone && e ? 1 : 0);
      if (!current) expect(status).toBeNull();
      if (status && asked === 1 && w.answer.kind === 'error') expect(status.enrollment).toBe(e && e.expiresAtS > S ? 'active' : 'error');
    }),
    { numRuns: 500 },
  );
});

// Bug: a tap on "asks for access" opened the chat, and a tap for a computer that had left the
// Ring opened an empty screen.
it('a tap opens what it is about, or the Inbox when the computer is gone', () => {
  const id = fc.oneof(fc.uuid(), fc.constantFrom('', '../settings', 't1'));
  const tap = fc.record({ hostKey: fc.constantFrom('key-h', 'key-gone', 'key-phone'), terminalId: id, status: fc.constantFrom('needs-you', 'finished', 'asks-access', '') }) as fc.Arbitrary<PushTap>;
  fc.assert(
    fc.property(fc.option(tap, { nil: undefined }), fc.boolean(), (t, paired) => {
      const phone = host('phone', { kind: 'online' }, { kind: 'ready' });
      phone.member.role = 'mobile';
      const s = snap([host('h', { kind: 'online' }, { kind: 'offline' }), phone]);
      const to = tapTarget(t, paired ? { kind: 'paired', ring: fakeSummary, protection: 'tee' } : { kind: 'unpaired' }, s);
      if (!paired || !t || !/^[0-9a-f-]{36}$/.test(t.terminalId)) return expect(to).toBeNull();
      if (t.hostKey !== 'key-h') return expect(to).toEqual({ kind: 'inbox' });
      return expect(to).toEqual({ kind: t.status === 'asks-access' ? 'access' : 'chat', hostKey: 'key-h', terminalId: t.terminalId });
    }),
    { numRuns: 500 },
  );
});
