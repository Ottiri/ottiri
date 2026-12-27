import type { Entitlement, OwnEntitlement, Snapshot } from '../ring/types';
import { strings } from '../strings';
import type { Notice } from '../gateway/controller';
import { holdChangesAt, hostedHold, notificationsNeedHosted, ringAccess } from '../ui/ringAccess';
import { host, snap } from '../../test/fixtures';

const NOW = 1_800_000_000_000;
const t = strings.ringAccess;

const ent = (over: Partial<Entitlement> = {}): Entitlement => ({
  token: 't',
  tier: 'hosted',
  purchaseRef: 'grant:ring:other',
  issuedAt: NOW / 1000 - 60,
  expiresAt: NOW / 1000 + 86400,
  hostedUntil: NOW / 1000 + 86400,
  verified: true,
  expired: false,
  ...over,
});

const own = (over: Partial<OwnEntitlement> = {}): OwnEntitlement => ({
  ref: 'grant:phone:me-key',
  tier: 'hosted',
  entitledUntil: NOW / 1000 + 30 * 86400,
  ...over,
});

const access = (s: Partial<Snapshot>, notice?: Notice) => ringAccess(snap([], s), NOW, notice, (d) => `D${d}`);
const limited = { link: { kind: 'connected', limited: true } } as const;

describe("the Ring's access in the Settings", () => {
  it('no access: says so, and that it is set up on the computer', () => {
    const m = access({ ...limited, relayHosted: true });
    expect(m).toEqual({ ok: false, status: t.none, detail: t.setUp, canCheck: true });
    // The same once the pass this phone knew has run out, before the Relay refuses.
    const ended = ent({ expired: true, expiresAt: NOW / 1000 - 1, hostedUntil: NOW / 1000 - 1 });
    expect(access({ relayHosted: true, entitlement: ended })).toEqual(m);
    expect(t.setUp).toMatch(/computer/);
    expect(t.setUp).toMatch(/Settings → Computers/);
  });

  it('access: until when, where the gateway told this phone; else only that there is one', () => {
    expect(access({ relayHosted: true, entitlement: ent(), ownEntitlement: own() })).toEqual({
      ok: true, status: t.until(`D${NOW / 1000 + 30 * 86400}`), canCheck: true,
    });
    // The pass itself is a short one that renews: its end is not the access's end.
    expect(access({ relayHosted: true, entitlement: ent() }).status).toBe(t.active);
    // For life: no date some decades ahead.
    expect(access({ relayHosted: true, entitlement: ent(), ownEntitlement: own({ lifetime: true }) }).status).toBe(t.active);
  });

  it('a Relay of its own needs no access, and there is nothing to check', () => {
    expect(access({ relayHosted: false })).toEqual({ ok: true, status: t.ownRelay, canCheck: false });
    expect(access({ relayHosted: false, link: { kind: 'idle' } }).status).toBe(t.notConnected);
  });

  it('claims nothing while not connected, or while no pass is known', () => {
    expect(access({ relayHosted: true, link: { kind: 'connecting', attempt: 1 } }).status).toBe(t.notConnected);
    expect(access({ relayHosted: true })).toMatchObject({ ok: true, status: t.unknown });
  });

  it('the Relay limits the Ring in spite of a pass: that is what is said', () => {
    expect(access({ ...limited, relayHosted: true, entitlement: ent(), ownEntitlement: own() })).toMatchObject({ ok: false, status: t.none });
  });

  it('what a check came to', () => {
    const say = (n: Notice) => access({ ...limited, relayHosted: true }, n).notice;
    expect(say({ kind: 'network' })).toBe(t.notice.network);
    expect(say({ kind: 'gateway' })).toBe(t.notice.gateway);
    expect(say({ kind: 'hold' })).toBe(t.notice.hold);
    expect(say({ kind: 'none' })).toBe(t.notice.none);
    expect(say({ kind: 'membership', final: false })).toBe(t.notice.membership);
    expect(say({ kind: 'membership', final: true })).toBe(t.notice.membershipFinal);
    expect(t.notice.membershipFinal).not.toMatch(/try again/i);
  });

  it('notifications cannot arrive while the Relay limits the Ring', () => {
    expect(notificationsNeedHosted(snap([], { ...limited, relayHosted: true, ownEntitlement: own({ tier: 'push' }) }), NOW)).toBe(true);
    expect(notificationsNeedHosted(snap([], { relayHosted: false }), NOW)).toBe(false);
    expect(notificationsNeedHosted(snap([], { relayHosted: true, entitlement: ent() }), NOW)).toBe(false);
  });

  // The stores' rules: access bought elsewhere may be used, but the app may not sell it, ask
  // for a code or send anybody to a place that does.
  it('no text of the app speaks of buying, prices, codes for access or a web page for it', () => {
    const texts: string[] = [];
    const walk = (v: unknown): void => {
      if (typeof v === 'string') texts.push(v);
      else if (typeof v === 'function') {
        for (const args of [['a', 'b', 'c', 'd', 'e'], [2, 3]]) {
          try { walk((v as (...a: unknown[]) => unknown)(...args)); } catch { /* takes something else */ }
        }
      } else if (v && typeof v === 'object') Object.values(v).forEach(walk);
    };
    walk(strings);
    expect(texts.length).toBeGreaterThan(400);
    for (const x of texts) {
      expect(x).not.toMatch(/subscri(be|ption)|purchase|\bbuy\b|price|\btrial\b|redeem|licen[cs]e code|access code|https?:/i);
    }
  });
});

describe('the Hosted hold', () => {
  const EXP = NOW / 1000 + 600;
  /** A Hosted Relay, connected, with this phone's best token `e`. */
  const on = (e: Partial<Entitlement> | null, over: Partial<Snapshot> = {}) =>
    snap([], { relayHosted: true, ...(e ? { entitlement: ent({ expiresAt: EXP, hostedUntil: EXP, ...e }) } : {}), ...over });

  it('a limited link holds', () => {
    expect(hostedHold(snap([], { link: { kind: 'connected', limited: true }, relayHosted: true }), NOW)).toBe(true);
  });

  it("an unexpired Hosted token covers the Ring, this phone's or another device's", () => {
    expect(hostedHold(on({ purchaseRef: 'grant:phone:me-key' }, { ownEntitlement: own() }), NOW)).toBe(false);
    expect(hostedHold(on({}), NOW)).toBe(false);
    // Unverified still counts: the Relay is the judge, the notice only a forecast.
    expect(hostedHold(on({ verified: false }), NOW)).toBe(false);
  });

  it("holds from the Hosted token's expiry, without a Relay refusal", () => {
    const s = on({});
    expect(hostedHold(s, EXP * 1000 - 1)).toBe(false);
    expect(hostedHold(s, EXP * 1000)).toBe(true);
  });

  it('an expired Hosted token holds', () => {
    expect(hostedHold(on({ expired: true, expiresAt: NOW / 1000 - 1, hostedUntil: NOW / 1000 - 1 }), NOW)).toBe(true);
  });

  it('a Push token on the Hosted Relay holds', () => {
    expect(hostedHold(on({ tier: 'push', expiresAt: NOW / 1000 + 86400, hostedUntil: undefined }), NOW)).toBe(true);
    // The Hosted one this phone also knows has lapsed (the Push fallback).
    expect(hostedHold(on({ tier: 'push', expiresAt: NOW / 1000 + 86400, hostedUntil: NOW / 1000 - 5 }), NOW)).toBe(true);
  });

  it('a renewal known behind an expired verified token covers the Ring', () => {
    // The selected token is the expired verified refresh proof; the Relay holds an
    // unverified renewal.
    const s = on({ expired: true, expiresAt: NOW / 1000 - 100, hostedUntil: NOW / 1000 + 3600 });
    expect(hostedHold(s, NOW)).toBe(false);
    expect(holdChangesAt(s, NOW)).toBe((NOW / 1000 + 3600) * 1000);
  });

  it('a Hosted token on its own Relay never holds', () => {
    expect(hostedHold(on({ expired: true, hostedUntil: NOW / 1000 - 1 }, { relayHosted: false }), NOW)).toBe(false);
    expect(holdChangesAt(on({}, { relayHosted: false }), NOW)).toBeNull();
  });

  it('no guess with no token known, or while not connected', () => {
    expect(hostedHold(on(null), NOW)).toBe(false);
    expect(hostedHold(on({ hostedUntil: NOW / 1000 - 1 }, { link: { kind: 'connecting', attempt: 0 } }), NOW)).toBe(false);
    expect(hostedHold(on({ hostedUntil: NOW / 1000 - 1 }, { link: { kind: 'idle' } }), NOW)).toBe(false);
  });

  it('a Host synced after the expiry does not hide the hold (no skew guard)', () => {
    const synced = host('box', { kind: 'online', since: 1 }, { kind: 'ready' }, [], { syncedAtMs: EXP * 1000 + 60_000 });
    const s = { ...on({}), hosts: [synced] };
    expect(hostedHold(s, EXP * 1000 + 1)).toBe(true);
    expect(hostedHold(s, EXP * 1000 + 120_000)).toBe(true);
  });

  it("changes at the covering token's expiry, else never", () => {
    expect(holdChangesAt(on({}), NOW)).toBe(EXP * 1000);
    expect(holdChangesAt(on({}), EXP * 1000)).toBeNull();
    expect(holdChangesAt(on({ tier: 'push', hostedUntil: undefined }), NOW)).toBeNull();
    expect(holdChangesAt(on(null), NOW)).toBeNull();
  });
});
