import { FakeRingClient, fakeSummary } from '../ring/fake';
import { RingError, type Entitlement, type OwnEntitlement, type Snapshot } from '../ring/types';
import { GRANT_CHECK_EVERY_MS, REFRESH_EVERY_MS, GatewayController } from '../gateway/controller';
import { GatewayClient, type FetchLike } from '../gateway/gateway';
import { snap } from '../../test/fixtures';

const RING = fakeSummary.ringId;
const RING_B = 'an0therRingIdAbCdEfGhIjKlMnOpQrStUvWxYz01';
const T0 = 1_800_000_000_000;
const DAY = 86400;

type Reply = { status: number; body: unknown; retryAfter?: string };
/** A signed request as the fake core writes it (plain JSON), with what the body carried. */
type Sent = { ringId: string; platform: string; deviceToken?: string; apnsEnv?: string; at: number; proof: { type: string; token?: string } };

/** Every controller made here: disposed after each test (a hold's retry is a timer). */
const made: GatewayController[] = [];
afterEach(() => {
  made.splice(0).forEach((c) => c.dispose());
});

const err = (code: string, extra: object = {}) => ({ error: { code, message: code, ...extra } });
const pass = (token: string, expiresAt = T0 / 1000 + 7 * DAY, ringId = RING) => ({ ringId, token, expiresAt });
const granted = (token: string | null, over: Record<string, unknown> = {}) => ({
  status: 200,
  body: { ref: 'grant:phone:me-key', tier: token ? 'hosted' : 'push', entitledUntil: T0 / 1000 + 90 * DAY, hosted: token ? pass(token) : null, ...over },
});

function setup(o: { platform?: 'ios' | 'android'; active?: () => boolean } = {}) {
  const log: string[] = [];
  let now = T0;
  const replies: Reply[] = [];
  /** `hosted` registrations, as signed. */
  const requests: Sent[] = [];
  const grantRequests: Sent[] = [];
  /** Every body sent, in order. */
  const bodies: { request: string; signKey: string; sig: string; rosters: string[] }[] = [];
  const grantReplies: Reply[] = [];
  const grantGates: Promise<void>[] = [];
  /** Held answers: the next request waits for the first of these. */
  const gates: Promise<void>[] = [];
  const fetchImpl: FetchLike = async (url, init) => {
    expect(url).toBe('https://gw.example/v2/register');
    const body = JSON.parse(init.body) as (typeof bodies)[number];
    expect(Object.keys(body).sort()).toEqual(['request', 'rosters', 'sig', 'signKey']);
    bodies.push(body);
    const sent = JSON.parse(body.request) as Sent;
    if (sent.proof.type === 'grant') {
      // Not in `log`: the check of this phone's own proof runs beside the other flows.
      grantRequests.push(sent);
      const g = grantReplies.shift() ?? { status: 402, body: err('subscription_inactive') };
      const wait = grantGates.shift();
      if (wait) {
        await wait;
      }
      if (g.status === 0) {
        throw new TypeError('Network request failed');
      }
      return { status: g.status, headers: { get: (n: string) => (n === 'retry-after' ? g.retryAfter ?? null : null) }, text: async () => JSON.stringify(g.body) };
    }
    requests.push(sent);
    log.push(`register:${sent.proof.type}`);
    // The answer is taken when the request is made, then it may wait.
    const held = replies.shift();
    const gate = gates.shift();
    if (gate) {
      await gate;
    }
    const r = held ?? { status: 200, body: { hosted: pass('oet1.new', T0 / 1000 + 7 * DAY, sent.ringId) } };
    if (r.status === 0) {
      throw new TypeError('Network request failed');
    }
    return { status: r.status, headers: { get: (n: string) => (n === 'retry-after' ? r.retryAfter ?? null : null) }, text: async () => JSON.stringify(r.body) };
  };
  const ring = new FakeRingClient();
  ring.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  const origPut = ring.putEntitlement.bind(ring);
  ring.putEntitlement = async (t) => {
    log.push(`put:${t}`);
    return origPut(t);
  };
  const c = new GatewayController({
    gateway: new GatewayClient(fetchImpl, 'https://gw.example'),
    ring,
    platform: o.platform ?? 'android',
    now: () => now,
    random: () => 0.999,
    ...(o.active ? { active: o.active } : {}),
  });
  made.push(c);
  return {
    c,
    ring,
    log,
    requests,
    bodies,
    reply: (...r: Reply[]) => replies.push(...r),
    grantRequests,
    grantReply: (...r: Reply[]) => grantReplies.push(...r),
    /** The next grant request's answer waits until the returned function is called. */
    deferGrant: () => {
      let release!: () => void;
      grantGates.push(new Promise<void>((r) => (release = r)));
      return release;
    },
    /** The next request's answer waits until the returned function is called. */
    defer: () => {
      let release!: () => void;
      gates.push(new Promise<void>((r) => (release = r)));
      return release;
    },
    /** This phone is in Ring `ringId` now (a new pairing). */
    pairInto: (ringId: string) => {
      ring.deviceStatus = { kind: 'paired', ring: { ...fakeSummary, ringId }, protection: 'tee' };
    },
    /** What the core kept of this phone's own entitlement (`null`: dropped). */
    notes: () => ring.ownNotes,
    kept: () => ring.ownNotes.filter((n): n is OwnEntitlement => n !== null),
    types: () => requests.map((r) => r.proof.type),
    advance: (ms: number) => {
      now += ms;
    },
    nowS: () => Math.floor(now / 1000),
  };
}

/** The Ring's routing pass, as another device put it. */
const ent = (over: Partial<Entitlement> = {}): Entitlement => {
  const e: Entitlement = {
    token: 'oet1.old',
    tier: 'hosted',
    purchaseRef: 'grant:ring:other',
    issuedAt: T0 / 1000 - 3600,
    expiresAt: T0 / 1000 + 6 * DAY,
    verified: true,
    expired: false,
    ...over,
  };
  // As the Rust core reports it: a Hosted token is the Hosted coverage it knows.
  return 'hostedUntil' in over ? e : { ...e, hostedUntil: e.expiresAt };
};

const own = (over: Partial<OwnEntitlement> = {}): OwnEntitlement => ({
  ref: 'grant:phone:me-key',
  tier: 'push',
  entitledUntil: T0 / 1000 + 30 * DAY,
  ...over,
});

const connected = (over: Partial<Snapshot> = {}): Snapshot => snap([], { ringId: RING, relayHosted: true, ...over });
const limitedLink = { link: { kind: 'connected', limited: true } } as const;
const flush = async () => {
  for (let i = 0; i < 30; i++) {
    await Promise.resolve();
  }
};

describe('GatewayController', () => {
  it("Hosted from another device: the Ring's pass is renewed with the pass itself, only when limited, 12 h old or ending within 24 h; throttled; never while disconnected", async () => {
    const t = setup();
    // Fresh and connected: nothing.
    await t.c.update(connected({ entitlement: ent() }));
    expect(t.requests).toHaveLength(0);
    // Disconnected, even though limited would apply: nothing.
    await t.c.update(connected({ link: { kind: 'idle' }, entitlement: ent({ issuedAt: 0 }) }));
    expect(t.requests).toHaveLength(0);
    // Issued 12 h ago.
    await t.c.update(connected({ entitlement: ent({ issuedAt: t.nowS() - 12 * 3600 }) }));
    expect(t.requests).toHaveLength(1);
    expect(t.requests[0]).toMatchObject({ ringId: RING, proof: { type: 'hosted', token: 'oet1.old' } });
    expect(t.requests[0]).not.toHaveProperty('deviceToken');
    expect(t.log).toEqual(['register:hosted', 'put:oet1.new']);
    // Throttled for 5 minutes, whatever the reason.
    await t.c.update(connected({ ...limitedLink, entitlement: ent() }));
    expect(t.requests).toHaveLength(1);
    t.advance(REFRESH_EVERY_MS);
    await t.c.update(connected({ ...limitedLink, entitlement: ent() }));
    expect(t.requests).toHaveLength(2);
    t.advance(REFRESH_EVERY_MS);
    await t.c.update(connected({ entitlement: ent({ expiresAt: t.nowS() + 23 * 3600 }) }));
    expect(t.requests).toHaveLength(3);
    // The Ring's Hosted time never becomes this phone's entitlement.
    expect(t.kept()).toEqual([]);
    expect(t.types()).toEqual(['hosted', 'hosted', 'hosted']);
  });

  it('an expired pass on a limited link is renewed with the pass itself', async () => {
    const t = setup();
    await t.c.update(connected({ ...limitedLink, entitlement: ent({ expired: true, expiresAt: 1 }) }));
    expect(t.types()).toEqual(['hosted']);
  });

  it("on the Ring's own Relay no pass is renewed", async () => {
    const t = setup();
    await t.c.update(connected({ relayHosted: false, entitlement: ent({ issuedAt: 0, expiresAt: t.nowS() + 60 }) }));
    expect(t.requests).toHaveLength(0);
  });

  describe('check: the owner asks for the access now', () => {
    it("only the Ring's pass renewed: no notice", async () => {
      const t = setup();
      await t.c.update(connected({ entitlement: ent() }));
      await t.c.check();
      expect(t.types()).toEqual(['hosted']);
      expect(t.log).toContain('put:oet1.new');
      expect(t.c.getState().notice).toBeUndefined();
    });

    it("the gateway's reset time still holds: nothing is sent", async () => {
      const t = setup();
      t.reply({ status: 429, body: err('attempts_exceeded', { resetAt: t.nowS() + 3600 }) });
      await t.c.update(connected({ ...limitedLink, entitlement: ent() }));
      const sent = t.bodies.length;
      await t.c.check();
      expect(t.bodies).toHaveLength(sent);
      expect(t.c.getState().notice).toEqual({ kind: 'hold' });
    });

    it('a membership refusal met on the way stays shown', async () => {
      const t = setup();
      await t.c.update(connected());
      t.advance(REFRESH_EVERY_MS);
      t.grantReply({ status: 409, body: err('roster_conflict') });
      await t.c.check();
      expect(t.c.getState().notice).toEqual({ kind: 'membership', final: true });
    });

    it('does nothing while the app is locked, and one at a time', async () => {
      const t = setup();
      await t.c.update(connected());
      await t.c.check(() => true);
      expect(t.grantRequests).toHaveLength(1);
      t.advance(1000);
      const release = t.deferGrant();
      const first = t.c.check();
      expect(t.c.getState().checking).toBe(true);
      await t.c.check();
      release();
      await first;
      expect(t.c.getState().checking).toBe(false);
      expect(t.grantRequests).toHaveLength(2);
    });

    it('says why there is no answer: no connection, or the gateway', async () => {
      const t = setup();
      t.grantReply({ status: 0, body: null }, { status: 503, body: err('not_configured') });
      t.c.update(connected({ link: { kind: 'connecting', attempt: 1 } }));
      await t.c.check();
      expect(t.c.getState().notice).toEqual({ kind: 'network' });
      await t.c.check();
      expect(t.c.getState().notice).toEqual({ kind: 'gateway' });
    });
  });

  it('backs off while renewals do not move the expiry; a limited link and the gateway’s times', async () => {
    const t = setup();
    const near = () => ent({ expiresAt: t.nowS() + 3600 });
    // The gateway answers with the same expiry (the subscription ends in an hour).
    const same = (e: Entitlement) => ({ status: 200, body: { hosted: pass('oet1.same', e.expiresAt) } });
    let e = near();
    t.reply(same(e));
    await t.c.update(connected({ entitlement: e }));
    expect(t.requests).toHaveLength(1);
    // Not after 5 minutes (backed off to about 10), but after the back-off.
    t.advance(REFRESH_EVERY_MS);
    await t.c.update(connected({ entitlement: e }));
    expect(t.requests).toHaveLength(1);
    t.advance(REFRESH_EVERY_MS);
    e = ent({ expiresAt: e.expiresAt });
    t.reply(same(e));
    await t.c.update(connected({ entitlement: e }));
    expect(t.requests).toHaveLength(2);
    // A limited link does not wait for the back-off.
    t.advance(REFRESH_EVERY_MS);
    t.reply({ status: 429, body: { error: { code: 'attempts_exceeded', message: 'm', resetAt: Math.floor(t.nowS() + 3600) } } });
    await t.c.update(connected({ ...limitedLink, entitlement: e }));
    expect(t.requests).toHaveLength(3);
    // But the gateway's reset time holds, even for a limited link.
    t.advance(REFRESH_EVERY_MS);
    await t.c.update(connected({ ...limitedLink, entitlement: e }));
    expect(t.requests).toHaveLength(3);
    t.advance(3600_000);
    await t.c.update(connected({ ...limitedLink, entitlement: e }));
    expect(t.requests).toHaveLength(4);
  });

  it('a pass renewed on another device starts the back-off afresh', async () => {
    const t = setup();
    const e = ent({ expiresAt: t.nowS() + 1800 });
    for (let i = 0; i < 3; i += 1) {
      t.reply({ status: 200, body: { hosted: pass('oet1.same', e.expiresAt) } });
      await t.c.update(connected({ entitlement: e }));
      t.advance(REFRESH_EVERY_MS);
    }
    const n = t.requests.length;
    expect(n).toBeLessThan(3);
    await t.c.update(connected({ entitlement: ent({ token: 'oet1.renewed', issuedAt: t.nowS() - 13 * 3600, expiresAt: t.nowS() + 5 * DAY }) }));
    expect(t.requests.length).toBe(n + 1);
    expect(t.requests.at(-1)).toMatchObject({ proof: { type: 'hosted', token: 'oet1.renewed' } });
  });

  it('registrations run one at a time, in the order they were asked', async () => {
    const t = setup();
    t.log.length = 0;
    t.reply({ status: 200, body: { hosted: pass('oet1.pass') } });
    const release = t.defer();
    // The pass renewal is out when a check asks with this phone's own proof.
    const renewal = t.c.update(connected({ ...limitedLink, entitlement: ent() }));
    await flush();
    expect(t.log).toEqual(['register:hosted']);
    t.grantReply(granted('oet1.own'));
    const check = t.c.check();
    await flush();
    // Nothing of the second one was sent, or even signed, before the first got its answer.
    expect(t.log).toEqual(['register:hosted']);
    expect(t.ring.calls.filter((c) => c.startsWith('gatewayRequest:'))).toEqual(['gatewayRequest:grant', 'gatewayRequest:hosted']);
    release();
    await Promise.all([renewal, check]);
    expect(t.log).toEqual(['register:hosted', 'put:oet1.pass', 'put:oet1.own']);
  });

  describe('a predicted Hosted hold', () => {
    afterEach(() => {
      jest.useRealTimers();
    });

    it('renews like a limited link, ignoring the back-off', async () => {
      const t = setup();
      // The pass ran out on the Hosted Relay: the link is not limited yet.
      const e = ent({ expired: true, issuedAt: t.nowS() - DAY, expiresAt: t.nowS() - 1 });
      const same = { status: 200, body: { hosted: pass('oet1.same', e.expiresAt) } };
      t.reply(same);
      await t.c.update(connected({ entitlement: e }));
      expect(t.requests).toHaveLength(1);
      expect(t.requests[0]).toMatchObject({ proof: { type: 'hosted', token: 'oet1.old' } });
      // The expiry did not move (backed off), but the hold does not wait for that.
      t.advance(REFRESH_EVERY_MS);
      t.reply(same);
      await t.c.update(connected({ entitlement: e }));
      expect(t.requests).toHaveLength(2);
    });

    it('retries later on its own while the hold lasts, and stops when it ends', async () => {
      jest.useFakeTimers({ now: T0 });
      const t = setup();
      const tick = async (ms: number) => {
        t.advance(ms);
        await jest.advanceTimersByTimeAsync(ms);
      };
      const e = ent({ expiresAt: t.nowS() + 60 });
      const same = { status: 200, body: { hosted: pass('oet1.same', e.expiresAt) } };
      // Shortly before the expiry: a renewal that does not renew.
      t.reply(same);
      await t.c.update(connected({ entitlement: e }));
      expect(t.requests).toHaveLength(1);
      // The expiry: the hold begins (the provider updates the controller then), within the
      // 5-minute limit, so nothing is sent yet.
      await tick(61_000);
      await t.c.update(connected({ entitlement: { ...e, expired: true } }));
      expect(t.requests).toHaveLength(1);
      // Then silence: no snapshot. The retry comes once the limit allows, and again.
      t.reply(same, same, same);
      await tick(REFRESH_EVERY_MS - 61_000 - 1000);
      expect(t.requests).toHaveLength(1);
      await tick(2000);
      expect(t.requests).toHaveLength(2);
      await tick(REFRESH_EVERY_MS);
      expect(t.requests).toHaveLength(3);
      // Renewed elsewhere: the hold ends, and so do the retries.
      await t.c.update(connected({ entitlement: ent({ token: 'oet1.renewed', issuedAt: t.nowS(), expiresAt: t.nowS() + 30 * DAY }) }));
      const n = t.requests.length;
      await tick(3 * REFRESH_EVERY_MS);
      expect(t.requests).toHaveLength(n);
    });

    it('no retry in the background, nor after dispose', async () => {
      jest.useFakeTimers({ now: T0 });
      let active = false;
      const t = setup({ active: () => active });
      const tick = async (ms: number) => {
        t.advance(ms);
        await jest.advanceTimersByTimeAsync(ms);
      };
      const e = ent({ expired: true, issuedAt: t.nowS() - DAY, expiresAt: t.nowS() - 1 });
      t.reply({ status: 402, body: err('subscription_inactive') }, { status: 402, body: err('subscription_inactive') });
      await t.c.update(connected({ entitlement: e }));
      expect(t.requests).toHaveLength(1);
      await tick(2 * REFRESH_EVERY_MS);
      expect(t.requests).toHaveLength(1);
      active = true;
      await t.c.update(connected({ entitlement: e }));
      expect(t.requests).toHaveLength(2);
      t.c.dispose();
      await tick(2 * REFRESH_EVERY_MS);
      expect(t.requests).toHaveLength(2);
    });
  });
});

describe("this phone's own proof (a grant)", () => {
  it('a phone without an entitlement asks once, quietly, and again after 6 hours', async () => {
    const t = setup();
    await t.c.update(connected());
    await t.c.update(connected());
    expect(t.grantRequests).toEqual([{ v: 2, ringId: RING, platform: 'android', at: t.nowS(), proof: { type: 'grant' } }]);
    expect(t.log.filter((l) => l.startsWith('put:'))).toEqual([]);
    expect(t.c.getState().notice).toBeUndefined();
    t.advance(GRANT_CHECK_EVERY_MS - 1);
    await t.c.update(connected());
    expect(t.grantRequests).toHaveLength(1);
    t.advance(1);
    await t.c.update(connected());
    expect(t.grantRequests).toHaveLength(2);
  });

  it("the Ring's access: the pass goes on the Relay, and what this phone has is kept", async () => {
    const t = setup({ platform: 'ios' });
    t.grantReply(granted('oet1.grant'));
    await t.c.update(connected());
    expect(t.log).toContain('put:oet1.grant');
    expect(t.kept()).toEqual([{ ref: 'grant:phone:me-key', tier: 'hosted', entitledUntil: T0 / 1000 + 90 * DAY }]);
  });

  it("the Ring's Hosted time from another device does not stand in for it: the phone still asks for its own", async () => {
    const t = setup();
    await t.c.update(connected({ entitlement: ent() }));
    expect(t.grantRequests).toHaveLength(1);
    expect(t.requests).toHaveLength(0);
  });

  it('never asks while this phone has an entitlement far from its end, or while not connected', async () => {
    const t = setup();
    await t.c.update(connected({ ownEntitlement: own({ ref: 'grant:phone:me-key' }) }));
    await t.c.update(snap([], { ringId: RING, link: { kind: 'connecting', attempt: 1 } }));
    expect(t.grantRequests).toHaveLength(0);
  });

  it("a limited link with this phone's own Hosted entitlement asks with its own proof, not with the pass", async () => {
    const t = setup();
    const mine = { ...limitedLink, ownEntitlement: own({ tier: 'hosted' }), entitlement: ent({ expired: true, expiresAt: T0 / 1000 - 1 }) };
    t.grantReply(granted('oet1.new'), granted('oet1.newer'));
    await t.c.update(connected(mine));
    expect(t.log).toEqual(['put:oet1.new']);
    // Again after 5 minutes while the link stays limited, not sooner.
    await t.c.update(connected(mine));
    expect(t.grantRequests).toHaveLength(1);
    t.advance(REFRESH_EVERY_MS);
    await t.c.update(connected(mine));
    expect(t.grantRequests).toHaveLength(2);
    expect(t.requests).toHaveLength(0);
  });

  it("this phone's Hosted entitlement credits another Ring: the pass of this Ring is renewed with the pass itself", async () => {
    const t = setup();
    const mine = () => connected({ ...limitedLink, ownEntitlement: own({ tier: 'hosted' }), entitlement: ent() });
    t.grantReply(granted(null, { tier: 'hosted' }));
    await t.c.update(mine());
    expect(t.log).toEqual(['register:hosted', 'put:oet1.new']);
    // The own proof is not sent every 5 minutes for a pass it does not bring.
    t.advance(REFRESH_EVERY_MS);
    await t.c.update(mine());
    expect(t.grantRequests).toHaveLength(1);
    expect(t.types()).toEqual(['hosted', 'hosted']);
  });

  it('an entitlement that ends within 24 h is asked again, at most every 6 hours', async () => {
    const t = setup();
    const ending = () => connected({ ownEntitlement: own({ entitledUntil: t.nowS() + 3600 * 23 }) });
    t.grantReply(granted(null), granted(null));
    await t.c.update(ending());
    t.advance(REFRESH_EVERY_MS);
    await t.c.update(ending());
    expect(t.grantRequests).toHaveLength(1);
    t.advance(GRANT_CHECK_EVERY_MS);
    await t.c.update(ending());
    expect(t.grantRequests).toHaveLength(2);
  });

  it('platform_mismatch: waiting does not fix it, so it is not asked before the long spacing', async () => {
    const t = setup();
    t.grantReply({ status: 403, body: err('platform_mismatch') });
    await t.c.update(connected());
    for (const ms of [REFRESH_EVERY_MS, 3600_000]) {
      t.advance(ms);
      await t.c.update(connected());
    }
    expect(t.grantRequests).toHaveLength(1);
    t.advance(GRANT_CHECK_EVERY_MS);
    await t.c.update(connected());
    expect(t.grantRequests).toHaveLength(2);
  });

  it('registration_superseded: nothing is shown, and it is asked again after 5 minutes', async () => {
    const t = setup();
    t.grantReply({ status: 409, body: err('registration_superseded') }, granted(null, { pushBlob: 'opb1.s', pushBlobExpiresAt: 9 }));
    expect(await t.c.registerDevice({ ringId: RING, token: 'fcm-1' })).toEqual({ kind: 'error' });
    expect(t.c.getState().notice).toBeUndefined();
    expect(await t.c.registerDevice({ ringId: RING, token: 'fcm-1' })).toEqual({ kind: 'error' });
    expect(t.grantRequests).toHaveLength(1);
    t.advance(REFRESH_EVERY_MS);
    expect(await t.c.registerDevice({ ringId: RING, token: 'fcm-1' })).toMatchObject({ kind: 'ok', blob: 'opb1.s' });
  });

  it('asks again after 5 minutes when the request got no proper answer; another Ring asks at once', async () => {
    const t = setup();
    t.grantReply({ status: 0, body: null }, { status: 503, body: err('not_configured') });
    await t.c.update(connected());
    t.advance(REFRESH_EVERY_MS - 1);
    await t.c.update(connected());
    expect(t.grantRequests).toHaveLength(1);
    t.advance(1);
    await t.c.update(connected());
    expect(t.grantRequests).toHaveLength(2);
    t.pairInto(RING_B);
    await t.c.update(connected({ ringId: RING_B }));
    expect(t.grantRequests).toHaveLength(3);
    expect(t.grantRequests[2]!.ringId).toBe(RING_B);
  });

  it('check finds access given a moment ago, and says when there is none', async () => {
    const t = setup();
    await t.c.update(connected());
    t.grantReply(granted(null));
    await t.c.check();
    expect(t.c.getState().notice).toBeUndefined();
    expect(t.kept()).toHaveLength(1);
    await t.c.check();
    expect(t.c.getState().notice).toEqual({ kind: 'none' });
  });

  describe('back in the foreground after the gateway refused this phone (402)', () => {
    it('after 4 minutes nothing is sent; after 5 minutes one request', async () => {
      const t = setup();
      await t.c.update(connected(limitedLink));
      expect(t.grantRequests).toHaveLength(1);
      t.advance(4 * 60_000);
      await t.c.foreground(connected(limitedLink));
      expect(t.grantRequests).toHaveLength(1);
      t.advance(60_000);
      // A snapshot alone is not a return to the foreground: the long spacing holds.
      await t.c.update(connected(limitedLink));
      expect(t.grantRequests).toHaveLength(1);
      t.grantReply(granted('oet1.grant'));
      await t.c.foreground(connected(limitedLink));
      expect(t.grantRequests).toHaveLength(2);
      expect(t.log).toContain('put:oet1.grant');
      expect(t.kept()).toHaveLength(1);
      expect(t.c.getState().notice).toBeUndefined();
    });

    it('refused again: the next foreground asks 5 minutes after that one, one request each', async () => {
      const t = setup();
      await t.c.update(connected());
      t.advance(REFRESH_EVERY_MS);
      await Promise.all([t.c.foreground(connected()), t.c.foreground(connected())]);
      expect(t.grantRequests).toHaveLength(2);
      t.advance(REFRESH_EVERY_MS - 1);
      await t.c.foreground(connected());
      expect(t.grantRequests).toHaveLength(2);
      t.advance(1);
      await t.c.foreground(connected());
      expect(t.grantRequests).toHaveLength(3);
      expect(t.requests).toHaveLength(0);
    });

    it("during a reset time the gateway gave nothing is sent", async () => {
      const t = setup();
      t.grantReply({ status: 402, body: err('subscription_inactive', { resetAt: t.nowS() + 3600 }) });
      await t.c.update(connected());
      expect(t.grantRequests).toHaveLength(1);
      t.advance(REFRESH_EVERY_MS);
      await t.c.foreground(connected());
      t.advance(3600_000 - REFRESH_EVERY_MS - 1);
      await t.c.foreground(connected());
      expect(t.grantRequests).toHaveLength(1);
      t.advance(1);
      await t.c.foreground(connected());
      expect(t.grantRequests).toHaveLength(2);
    });

    it('a refusal that waiting does not fix keeps the long spacing; a phone with an entitlement is not asked', async () => {
      const t = setup();
      t.grantReply({ status: 403, body: err('not_a_member') });
      await t.c.update(connected());
      t.advance(REFRESH_EVERY_MS);
      await t.c.foreground(connected());
      expect(t.grantRequests).toHaveLength(1);
      const u = setup();
        await u.c.update(connected({ ownEntitlement: own({ ref: 'grant:phone:me-key' }) }));
      u.advance(REFRESH_EVERY_MS);
      await u.c.foreground(connected({ ownEntitlement: own({ ref: 'grant:phone:me-key' }) }));
      expect(u.grantRequests).toHaveLength(0);
    });
  });

  it('a new pairing while a check runs: the old answer is dropped and the new Ring is asked', async () => {
    const t = setup();
    t.grantReply(granted('oet1.for-a'), {
      status: 200,
      body: { ...granted(null).body, tier: 'hosted', hosted: pass('oet1.for-b', T0 / 1000 + 7 * DAY, RING_B) },
    });
    const release = t.deferGrant();
    const first = t.c.update(connected());
    await flush();
    t.pairInto(RING_B);
    await t.c.update(connected({ ringId: RING_B }));
    expect(t.grantRequests).toHaveLength(1);
    release();
    await first;
    await new Promise((r) => setTimeout(r, 0));
    expect(t.grantRequests.map((r) => r.ringId)).toEqual([RING, RING_B]);
    expect(t.log.filter((l) => l.startsWith('put:'))).toEqual(['put:oet1.for-b']);
    // Nothing of the first Ring's answer was kept.
    expect(t.kept()).toHaveLength(1);
  });

  it('check during a running one waits for it and takes its answer', async () => {
    const t = setup();
    t.grantReply(granted('oet1.grant'));
    const release = t.deferGrant();
    const auto = t.c.update(connected());
    await flush();
    const check = t.c.check();
    await flush();
    release();
    await Promise.all([auto, check]);
    expect(t.grantRequests).toHaveLength(1);
    expect(t.c.getState().notice).toBeUndefined();
  });
});

describe('the Roster at the gateway (ADR-0010)', () => {
  it('roster_stale: the core reads the Roster and the registration is sent once more, with the newer chain', async () => {
    const t = setup();
    t.grantReply({ status: 409, body: err('roster_stale', { pinned: { version: 3, hash: 'h' } }) }, granted('oet1.grant'));
    await t.c.update(connected());
    expect(t.ring.calls.filter((c) => c === 'refreshRoster')).toHaveLength(1);
    expect(t.grantRequests).toHaveLength(2);
    expect(t.bodies.map((b) => b.rosters.length)).toEqual([2, 3]);
    expect(t.log).toContain('put:oet1.grant');
    expect(t.c.getState().notice).toBeUndefined();
  });

  it('roster_stale twice: retried once, never in a loop', async () => {
    const t = setup();
    const stale = { status: 409, body: err('roster_stale') };
    t.grantReply(stale, stale, stale);
    await t.c.update(connected());
    await t.c.update(connected());
    expect(t.grantRequests).toHaveLength(2);
    expect(t.ring.calls.filter((c) => c === 'refreshRoster')).toHaveLength(1);
    // No proper answer: again after 5 minutes, with one retry again.
    t.advance(REFRESH_EVERY_MS);
    await t.c.update(connected());
    expect(t.grantRequests).toHaveLength(4);
    expect(t.ring.calls.filter((c) => c === 'refreshRoster')).toHaveLength(2);
  });

  it('roster_stale and the Roster cannot be read: not sent again', async () => {
    const t = setup();
    t.grantReply({ status: 409, body: err('roster_stale') });
    t.ring.failRefreshRoster = { kind: 'network', message: 'timeout' };
    await t.c.update(connected());
    expect(t.grantRequests).toHaveLength(1);
  });

  it.each(['roster_conflict', 'not_a_member'])('%s is shown as an error and not retried in a loop', async (code) => {
    const t = setup();
    t.grantReply({ status: code === 'not_a_member' ? 403 : 409, body: err(code) });
    await t.c.update(connected());
    expect(t.c.getState().notice).toEqual({ kind: 'membership', final: true });
    expect(t.ring.calls).not.toContain('refreshRoster');
    // Not after 5 minutes, as an outage would be: the usual 6 hours.
    t.advance(REFRESH_EVERY_MS);
    await t.c.update(connected());
    t.advance(GRANT_CHECK_EVERY_MS - REFRESH_EVERY_MS - 1);
    await t.c.update(connected());
    expect(t.grantRequests).toHaveLength(1);
    t.advance(1);
    await t.c.update(connected());
    expect(t.grantRequests).toHaveLength(2);
  });

  it('check that meets the same refusal keeps that message', async () => {
    const t = setup();
    await t.c.update(connected());
    t.grantReply({ status: 409, body: err('roster_conflict') });
    t.advance(GRANT_CHECK_EVERY_MS);
    await t.c.check();
    expect(t.c.getState().notice).toEqual({ kind: 'membership', final: true });
  });

  it('a refusal about the chain itself (roster_invalid) is the retryable wording, still without a loop', async () => {
    const t = setup();
    t.grantReply({ status: 400, body: err('roster_invalid') });
    await t.c.update(connected());
    expect(t.c.getState().notice).toEqual({ kind: 'membership', final: false });
    t.advance(REFRESH_EVERY_MS);
    await t.c.update(connected());
    expect(t.grantRequests).toHaveLength(1);
  });

  it.each([
    ['roster_conflict', 409],
    ['not_a_member', 403],
  ] as const)("a renewal of the Ring's pass refused with %s: the same message and spacing, also on a limited link", async (code, status) => {
    const t = setup();
    t.reply({ status, body: err(code) });
    // No entitlement of this phone (the quiet 402); the Ring's pass comes from another device.
    await t.c.update(connected({ ...limitedLink, entitlement: ent() }));
    expect(t.types()).toEqual(['hosted']);
    expect(t.c.getState().notice).toEqual({ kind: 'membership', final: true });
    // A limited link asks every 5 minutes otherwise: not here.
    for (let i = 0; i < 4; i += 1) {
      t.advance(REFRESH_EVERY_MS);
      await t.c.update(connected({ ...limitedLink, entitlement: ent() }));
    }
    expect(t.types()).toEqual(['hosted']);
    t.advance(GRANT_CHECK_EVERY_MS);
    await t.c.update(connected({ ...limitedLink, entitlement: ent() }));
    expect(t.types()).toEqual(['hosted', 'hosted']);
  });

  it("check retries a refused renewal of the Ring's pass: repaired, the refusal is cleared", async () => {
    const t = setup();
    t.reply({ status: 409, body: err('roster_conflict') });
    const s = () => connected({ ...limitedLink, entitlement: ent() });
    await t.c.update(s());
    expect(t.c.getState().notice).toEqual({ kind: 'membership', final: true });
    // The operator repaired it. Snapshots stay blocked for the long spacing…
    t.advance(REFRESH_EVERY_MS);
    await t.c.update(s());
    expect(t.types()).toEqual(['hosted']);
    // …but `check` asks now: this phone's own proof (the quiet 402), then the Ring's pass.
    t.log.length = 0;
    await t.c.check();
    expect(t.types()).toEqual(['hosted', 'hosted']);
    expect(t.log).toEqual(['register:hosted', 'put:oet1.new']);
    expect(t.c.getState().notice).toBeUndefined();
    expect(t.kept()).toEqual([]);
    // The block is lifted: the next due renewal goes out by itself.
    t.advance(REFRESH_EVERY_MS);
    await t.c.update(s());
    expect(t.types()).toEqual(['hosted', 'hosted', 'hosted']);
  });

  it("check retries a refused renewal: still refused, the membership message stays", async () => {
    const t = setup();
    const refusal = { status: 409, body: err('roster_conflict') };
    t.reply(refusal, refusal);
    await t.c.update(connected({ ...limitedLink, entitlement: ent() }));
    t.advance(REFRESH_EVERY_MS);
    await t.c.check();
    expect(t.types()).toEqual(['hosted', 'hosted']);
    expect(t.c.getState().notice).toEqual({ kind: 'membership', final: true });
    // Blocked again for the automatic path.
    t.advance(REFRESH_EVERY_MS);
    await t.c.update(connected({ ...limitedLink, entitlement: ent() }));
    expect(t.types()).toEqual(['hosted', 'hosted']);
    // An outage while the pass is renewed: no connection, not "no access".
    const u = setup();
    await u.c.update(connected({ entitlement: ent() }));
    u.reply({ status: 0, body: null });
    await u.c.check();
    expect(u.types()).toEqual(['hosted']);
    expect(u.c.getState().notice).toEqual({ kind: 'network' });
  });

  it("check never sends during a reset time the gateway gave", async () => {
    const t = setup();
    // A renewal is refused with the gateway's own reset time, an hour ahead.
    t.reply({ status: 429, body: err('attempts_exceeded', { resetAt: t.nowS() + 3600 }) });
    await t.c.update(connected({ ...limitedLink, entitlement: ent() }));
    const sent = t.bodies.length;
    for (let i = 0; i < 3; i += 1) {
      await t.c.check();
      expect(t.c.getState().notice).toEqual({ kind: 'hold' });
    }
    expect(t.bodies).toHaveLength(sent);
    // Once the hold is over, it asks.
    t.advance(3600_000);
    await t.c.check();
    expect(t.bodies.length).toBeGreaterThan(sent);
    expect(t.c.getState().notice).toBeUndefined();
  });

  it.each([
    ['rate_limited', 429, '60', 'hold'],
    ['storage_busy', 503, undefined, 'gateway'],
  ] as const)('%s is not lost access: what is known stays, and it is asked again', async (code, status, retryAfter, notice) => {
    const t = setup();
    await t.c.update(connected({ entitlement: ent() }));
    expect(t.grantRequests).toHaveLength(1);
    t.advance(REFRESH_EVERY_MS);
    t.log.length = 0;
    t.grantReply({ status, body: err(code), retryAfter });
    t.reply({ status, body: err(code), retryAfter });
    await t.c.check();
    // Not "no access found", and nothing on the phone or the Relay is changed.
    expect(t.c.getState().notice).toEqual({ kind: notice });
    expect(t.log.filter((l) => !l.startsWith('register:'))).toEqual([]);
    const sent = t.bodies.length + t.grantRequests.length;
    if (retryAfter) {
      await t.c.check();
      expect(t.bodies.length + t.grantRequests.length).toBe(sent);
    }
    t.advance(60_000);
    t.grantReply(granted(null));
    await t.c.check();
    expect(t.c.getState().notice).toBeUndefined();
  });

  it("the own-proof answer of a check sets a hold: no renewal of the pass follows it", async () => {
    const t = setup();
    await t.c.update(connected({ entitlement: ent() }));
    expect(t.grantRequests).toHaveLength(1);
    t.advance(REFRESH_EVERY_MS);
    t.grantReply({ status: 429, body: err('attempts_exceeded', { resetAt: t.nowS() + 3600 }) });
    await t.c.check();
    expect(t.grantRequests).toHaveLength(2);
    expect(t.types()).toEqual([]);
    expect(t.c.getState().notice).toEqual({ kind: 'hold' });
  });

  it("a renewal the core does not sign (this phone is not a Mobile of its Roster): shown, not looped", async () => {
    const t = setup();
    await t.c.update(connected());
    const sign = t.ring.gatewayRequest.bind(t.ring);
    t.ring.gatewayRequest = async (req) => {
      if (req.proof.type === 'hosted') {
        throw new RingError({ kind: 'stale', reason: 'not_a_member' });
      }
      return sign(req);
    };
    await t.c.update(connected({ ...limitedLink, entitlement: ent() }));
    expect(t.c.getState().notice).toEqual({ kind: 'membership', final: true });
    expect(t.requests).toHaveLength(0);
  });
});

describe('the Ring a registration is for', () => {
  it('a Forget during signing: nothing is sent, kept or put', async () => {
    const t = setup();
    t.ring.onGatewayRequest = () => {
      t.ring.deviceStatus = { kind: 'unpaired' };
    };
    await t.c.update(connected({ ...limitedLink, entitlement: ent() }));
    expect(t.bodies).toHaveLength(0);
    expect(t.notes()).toEqual([]);
    expect(t.log.filter((l) => l.startsWith('put:'))).toEqual([]);
    expect(t.c.getState().notice).toBeUndefined();
  });

  it('a new pairing during signing: nothing is sent for either Ring', async () => {
    const t = setup();
    await t.c.update(connected({ link: { kind: 'idle' } }));
    t.ring.onGatewayRequest = () => t.pairInto(RING_B);
    await t.c.check();
    expect(t.bodies).toHaveLength(0);
    expect(t.c.getState().notice).toBeUndefined();
  });

  it.each(['forget', 'pair again'])('%s after the HTTP answer: the answer is dropped', async (how) => {
    const t = setup();
    t.grantReply(granted('oet1.late'));
    const release = t.deferGrant();
    const asking = t.c.update(connected());
    await flush();
    expect(t.grantRequests).toHaveLength(1);
    if (how === 'forget') {
      t.ring.deviceStatus = { kind: 'unpaired' };
    } else {
      t.pairInto(RING_B);
    }
    release();
    await asking;
    expect(t.kept()).toEqual([]);
    expect(t.log.filter((l) => l.startsWith('put:'))).toEqual([]);
  });

  it('the gateway refuses after a Forget: nothing is dropped from, or written to, the next Ring', async () => {
    const t = setup();
    const release = t.deferGrant();
    const first = t.c.update(connected());
    await flush();
    t.pairInto(RING_B);
    release();
    await first;
    expect(t.notes()).toEqual([]);
  });

  it('never runs for another Ring than the one this phone is in', async () => {
    const t = setup();
    // A snapshot of a Ring the core has left (or not joined yet): the core refuses to sign.
    await t.c.update(connected({ ringId: RING_B, ...limitedLink, entitlement: ent() }));
    expect(t.bodies).toHaveLength(0);
    expect(t.ring.calls.filter((c) => c.startsWith('gatewayRequest:')).length).toBeGreaterThan(0);
    expect(t.ring.gatewayRequests).toEqual([]);
    // A pass the gateway answers for another Ring is never put.
    t.advance(REFRESH_EVERY_MS);
    t.reply({ status: 200, body: { hosted: pass('oet1.other', T0 / 1000 + 7 * DAY, RING_B) } });
    await t.c.update(connected({ ...limitedLink, entitlement: ent() }));
    expect(t.requests.map((r) => r.ringId)).toEqual([RING]);
    expect(t.log.filter((l) => l.startsWith('put:'))).toEqual([]);
  });

  it('the keys cannot be used: nothing is sent, and it is asked again later', async () => {
    const t = setup();
    t.ring.failGatewayRequest = { kind: 'keys-unavailable' };
    await t.c.update(connected());
    expect(t.bodies).toHaveLength(0);
    t.advance(REFRESH_EVERY_MS);
    await t.c.update(connected());
    expect(t.grantRequests).toHaveLength(1);
  });
});

describe('registerDevice: the push sync on the same path', () => {
  const device = { ringId: RING, token: 'fcm-1' };

  it("registers the destination with this phone's grant and returns the blob with its own expiry", async () => {
    const t = setup({ platform: 'ios' });
    t.grantReply(granted(null, { pushBlob: 'opb1.blob', pushBlobExpiresAt: T0 / 1000 + 30 * DAY }));
    const r = await t.c.registerDevice({ ringId: RING, token: 'a'.repeat(64), apnsEnv: 'development' });
    expect(r).toEqual({ kind: 'ok', ringId: RING, signKey: 'me-key', blob: 'opb1.blob', blobExpiresAtS: T0 / 1000 + 30 * DAY });
    expect(t.grantRequests).toEqual([
      { v: 2, ringId: RING, platform: 'ios', deviceToken: 'a'.repeat(64), apnsEnv: 'development', at: t.nowS(), proof: { type: 'grant' } },
    ]);
    // One registration did both jobs: the controller does not ask again.
    await t.c.update(connected());
    expect(t.grantRequests).toHaveLength(1);
  });

  it("Hosted from another device gives this phone no push: its pass is never the proof", async () => {
    const t = setup();
    await t.c.update(connected({ entitlement: ent() }));
    const r = await t.c.registerDevice(device);
    expect(r).toEqual({ kind: 'needs-access' });
    expect(t.requests.filter((q) => q.deviceToken !== undefined)).toEqual([]);
  });

  it('no entitlement: the gateway is not asked on every sync, but at once when one is known', async () => {
    const t = setup();
    expect(await t.c.registerDevice(device)).toEqual({ kind: 'needs-access' });
    expect(await t.c.registerDevice(device)).toEqual({ kind: 'needs-access' });
    expect(t.grantRequests).toHaveLength(1);
    // The core knows an entitlement now (a check found it): the next sync registers.
    t.grantReply(granted(null, { pushBlob: 'opb1.b', pushBlobExpiresAt: 9 }));
    await t.c.update(connected({ ownEntitlement: own({ ref: 'grant:phone:me-key' }) }));
    expect(await t.c.registerDevice(device)).toMatchObject({ kind: 'ok', blob: 'opb1.b' });
    expect(t.grantRequests).toHaveLength(2);
  });

  it('an outage is an error, a gateway without the provider is unavailable, a Forget drops it', async () => {
    const t = setup();
    t.grantReply({ status: 0, body: null }, { status: 503, body: err('not_configured') }, granted(null, { pushBlob: 'opb1.x', pushBlobExpiresAt: 9 }));
    expect(await t.c.registerDevice(device)).toEqual({ kind: 'error' });
    t.advance(REFRESH_EVERY_MS);
    expect(await t.c.registerDevice(device)).toEqual({ kind: 'unavailable' });
    t.advance(REFRESH_EVERY_MS);
    const release = t.deferGrant();
    const asked = t.c.registerDevice(device);
    await flush();
    t.ring.deviceStatus = { kind: 'unpaired' };
    release();
    expect(await asked).toEqual({ kind: 'dropped' });
    expect(t.kept()).toEqual([]);
  });

  it("a push sync keeps the retry spacing and the gateway's reset time; a new destination may ask once, never during the gateway's hold", async () => {
    const t = setup();
    // An outage: the same destination is not sent again on every foreground.
    t.grantReply({ status: 0, body: null });
    expect(await t.c.registerDevice(device)).toEqual({ kind: 'error' });
    expect(await t.c.registerDevice(device)).toEqual({ kind: 'error' });
    expect(await t.c.registerDevice(device)).toEqual({ kind: 'error' });
    expect(t.grantRequests).toHaveLength(1);
    // A destination that really changed registers once despite the spacing…
    t.grantReply({ status: 0, body: null });
    expect(await t.c.registerDevice({ ...device, token: 'fcm-2' })).toEqual({ kind: 'error' });
    expect(t.grantRequests).toHaveLength(2);
    // …and only once.
    expect(await t.c.registerDevice({ ...device, token: 'fcm-2' })).toEqual({ kind: 'error' });
    expect(t.grantRequests).toHaveLength(2);
    // After the spacing: a refusal with the gateway's own reset time, an hour ahead.
    t.advance(REFRESH_EVERY_MS);
    t.grantReply({ status: 503, body: err('storage_busy', { resetAt: t.nowS() + 3600 }) });
    expect(await t.c.registerDevice({ ...device, token: 'fcm-2' })).toEqual({ kind: 'error' });
    expect(t.grantRequests).toHaveLength(3);
    // During that hold nothing is sent: not after the 5 minutes, not for a new destination.
    t.advance(REFRESH_EVERY_MS);
    expect(await t.c.registerDevice({ ...device, token: 'fcm-2' })).toEqual({ kind: 'error' });
    expect(await t.c.registerDevice({ ...device, token: 'fcm-3' })).toEqual({ kind: 'error' });
    expect(t.grantRequests).toHaveLength(3);
    // The hold is over.
    t.advance(3600_000);
    t.grantReply(granted(null, { pushBlob: 'opb1.late', pushBlobExpiresAt: 9 }));
    expect(await t.c.registerDevice({ ...device, token: 'fcm-3' })).toMatchObject({ kind: 'ok', blob: 'opb1.late' });
    expect(t.grantRequests).toHaveLength(4);
  });

  it('alternating destinations do not earn the exception again: one changed destination per wait', async () => {
    const t = setup();
    const down = { status: 0, body: null };
    t.grantReply(down, down, down, down, down, down);
    const a = { ...device, token: 'tok-A' };
    const b = { ...device, token: 'tok-B' };
    for (const d of [a, b, a, b, a, b]) {
      expect(await t.c.registerDevice(d)).toEqual({ kind: 'error' });
    }
    // The original and the one exception, at an unchanged clock.
    expect(t.grantRequests.map((q) => q.deviceToken)).toEqual(['tok-A', 'tok-B']);
    // The next wait has its own: again two at most.
    t.advance(REFRESH_EVERY_MS);
    for (const d of [a, b, a, b, a, b]) {
      expect(await t.c.registerDevice(d)).toEqual({ kind: 'error' });
    }
    expect(t.grantRequests).toHaveLength(4);
    // The same after a refusal for the Roster (the long spacing).
    const u = setup();
    u.grantReply({ status: 409, body: err('roster_conflict') }, { status: 409, body: err('roster_conflict') });
    for (const d of [a, b, a, b, a, b]) {
      expect(await u.c.registerDevice(d)).toEqual({ kind: 'error' });
    }
    expect(u.grantRequests).toHaveLength(2);
  });

  it('a refusal for the Roster holds a push sync back for the long spacing', async () => {
    const t = setup();
    t.grantReply({ status: 409, body: err('roster_conflict') });
    expect(await t.c.registerDevice(device)).toEqual({ kind: 'error' });
    t.advance(REFRESH_EVERY_MS);
    expect(await t.c.registerDevice(device)).toEqual({ kind: 'error' });
    expect(t.grantRequests).toHaveLength(1);
    expect(t.c.getState().notice).toEqual({ kind: 'membership', final: true });
  });

  it("the push sync starts while the controller's own check is out: serialized, and an entitled phone registers once more with the destination", async () => {
    const t = setup();
    t.grantReply(granted(null), granted(null, { pushBlob: 'opb1.second', pushBlobExpiresAt: 9 }));
    const release = t.deferGrant();
    const check = t.c.update(connected());
    await flush();
    expect(t.grantRequests).toHaveLength(1);
    // The hold comes too late for a request that is already out.
    const done = t.c.holdOwnCheck();
    const sync = t.c.registerDevice(device);
    await flush();
    // Nothing of the second is sent, or signed, before the first has its answer.
    expect(t.grantRequests).toHaveLength(1);
    expect(t.ring.calls.filter((c) => c === 'gatewayRequest:grant')).toHaveLength(1);
    release();
    await check;
    expect(await sync).toMatchObject({ kind: 'ok', blob: 'opb1.second' });
    done();
    await flush();
    // Exactly two: without the destination, then with it. Never a third.
    expect(t.grantRequests.map((q) => q.deviceToken)).toEqual([undefined, 'fcm-1']);
    await t.c.update(connected());
    expect(t.grantRequests).toHaveLength(2);
  });

  it("the same overlap for a phone without an entitlement: asked once", async () => {
    const t = setup();
    const release = t.deferGrant();
    const check = t.c.update(connected());
    await flush();
    const sync = t.c.registerDevice(device);
    await flush();
    release();
    await check;
    expect(await sync).toEqual({ kind: 'needs-access' });
    expect(t.grantRequests).toHaveLength(1);
  });

  it('no gateway configured: unavailable', async () => {
    const c = new GatewayController({ gateway: null, ring: new FakeRingClient(), platform: 'android' });
    made.push(c);
    expect(await c.registerDevice(device)).toEqual({ kind: 'unavailable' });
  });
});
