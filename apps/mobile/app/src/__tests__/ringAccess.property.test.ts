// The Ring's access to the hosted Relay, and when it is looked at again.
import fc from 'fast-check';
import { snap } from '../../test/fixtures';
import type { Entitlement, Link, Snapshot } from '../ring/types';
import { strings } from '../strings';
import { holdChangesAt, hostedHold, ringAccess } from '../ui/ringAccess';

const t = strings.ringAccess;
const maybe = <T>(x: fc.Arbitrary<T>) => fc.option(x, { nil: undefined });
const second = fc.integer({ min: 95, max: 105 });

const entitlement = fc.record({
  token: fc.constant('t'),
  tier: fc.constantFrom('hosted', 'push'),
  purchaseRef: fc.constant('grant:ring:other'),
  issuedAt: fc.constant(1),
  expiresAt: second,
  hostedUntil: maybe(second),
  verified: fc.boolean(),
  expired: fc.boolean(),
}) as unknown as fc.Arbitrary<Entitlement>;

const known: fc.Arbitrary<Snapshot> = fc
  .record({
    link: fc.constantFrom<Link>({ kind: 'connected', limited: false }, { kind: 'connected', limited: false }, { kind: 'connected', limited: true }, { kind: 'idle' }),
    relayHosted: fc.boolean(),
    entitlement: maybe(entitlement),
    ownEntitlement: maybe(fc.record({ ref: fc.constant('grant:phone:me-key'), tier: fc.constantFrom('hosted', 'push'), entitledUntil: second, lifetime: fc.boolean() })),
  })
  .map((s) => snap([], s as Partial<Snapshot>));

// Bug: the hold showed only after the next event, minutes after the pass had ended, because
// nothing looked again at that moment.
it('the hold begins at the time it was announced for, and at no other', () => {
  fc.assert(
    fc.property(known, fc.integer({ min: 94_000, max: 106_000 }), fc.nat(12_000), (s, now, later) => {
      const at = holdChangesAt(s, now);
      if (at === null) {
        expect(hostedHold(s, now + later)).toBe(hostedHold(s, now));
        return;
      }
      expect(at).toBeGreaterThan(now);
      expect(hostedHold(s, now)).toBe(false);
      expect(hostedHold(s, now + later)).toBe(now + later >= at);
    }),
    { numRuns: 1000 },
  );
});

// Bug: a Ring with its own Relay was told to set up access, and one the Relay limits was shown
// as active because this phone still had a pass.
// Bug: access for life showed an end date some decades ahead.
it('says active only when the Relay is not limiting, and a date only for access that ends', () => {
  fc.assert(
    fc.property(known, fc.integer({ min: 94_000, max: 106_000 }), (s, now) => {
      const m = ringAccess(s, now, undefined, (d) => `D${d}`);
      if (!s.relayHosted) {
        expect(m).toMatchObject({ ok: true, canCheck: false });
        expect(m.detail).toBeUndefined();
        return;
      }
      const limited = s.link.kind === 'connected' && s.link.limited;
      if (limited) expect(m).toMatchObject({ ok: false, status: t.none, detail: t.setUp });
      const own = s.ownEntitlement;
      if (/D\d/.test(m.status)) {
        expect(own).toMatchObject({ tier: 'hosted', lifetime: false });
        expect(own!.entitledUntil * 1000).toBeGreaterThan(now);
        expect(m.status).toContain(`D${own!.entitledUntil}`);
      }
      // Set-up advice only for a Ring that is on hold.
      expect(m.detail !== undefined).toBe(m.status === t.none);
      if (m.status === t.none) expect(hostedHold(s, now)).toBe(true);
    }),
    { numRuns: 1000 },
  );
});
