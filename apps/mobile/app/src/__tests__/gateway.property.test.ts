// The Push Gateway from this phone's side: random orders of snapshots, checks, push syncs,
// another Ring and every kind of answer, against what the phone may send and keep.
import fc from 'fast-check';
import { snap } from '../../test/fixtures';
import { GatewayController, GRANT_CHECK_EVERY_MS, REFRESH_EVERY_MS } from '../gateway/controller';
import { GatewayClient, MAX_RETRY_AFTER_S, REQUEST_TIMEOUT_MS, type FetchLike } from '../gateway/gateway';
import { RingError, type Entitlement, type OwnEntitlement, type Snapshot } from '../ring/types';

const T0 = 1_800_000_000_000;
const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY_S = 86_400;
/** A due request may first wait for one that gets no answer. */
const QUEUE_MS = 2 * REQUEST_TIMEOUT_MS;

type Answer =
  | { kind: 'pass' | 'push' | 'none' | 'stale' | 'broken' | 'network' }
  | { kind: 'membership'; code: string }
  | { kind: 'wait'; code: string; s: number };

interface Sent {
  ring: string;
  proof: 'grant' | 'hosted';
  device?: string;
  at: number;
}

class World {
  ringId = 'A';
  own: OwnEntitlement | undefined;
  open: { sent: Sent; answer(a: Answer): void } | null = null;
  sent: Sent[] = [];
  /** What was kept, and for which Ring. */
  kept: { ring: string; what: string }[] = [];
  onSend: (s: Sent) => void = () => {};
  /** A request that got no answer in time. */
  onSilence: (s: Sent) => void = () => {};
  /** The first thing that was wrong with a request (thrown there, it would read as an outage). */
  wrong: unknown;
  /** A request ended in this step. */
  ended = false;
  c: GatewayController;

  private note(check: () => void) {
    try {
      check();
    } catch (e) {
      this.wrong ??= e;
    }
  }

  constructor() {
    const fetchImpl: FetchLike = (_url, init) => {
      const r = JSON.parse((JSON.parse(init.body) as { request: string }).request) as Sent;
      const sent = { ...r, at: Date.now() };
      // Bug: the push sync and the check of this phone's access registered at the same time,
      // and the gateway refused the one that came second.
      this.note(() => expect(this.open).toBeNull());
      this.note(() => this.onSend(sent));
      this.sent.push(sent);
      return new Promise((resolve, reject) => {
        init.signal.addEventListener('abort', () => {
          this.open = null;
          this.ended = true;
          this.onSilence(sent);
          reject(new TypeError('aborted'));
        });
        const answer = (a: Answer) => {
          this.open = null;
          this.ended = true;
          const refuse = (status: number, code: string, wait?: number) =>
            resolve({ status, headers: { get: () => (wait === undefined ? null : String(wait)) }, text: async () => JSON.stringify({ error: { code, message: code } }) });
          const until = Date.now() / 1000 + 7 * DAY_S;
          const pass = { ringId: sent.ring, token: `pass-${this.sent.length}`, expiresAt: until };
          switch (a.kind) {
            case 'pass':
            case 'push': {
              const hosted = a.kind === 'pass' ? pass : null;
              const body = sent.proof === 'hosted' ? { hosted: pass } : { ref: 'grant', tier: hosted ? 'hosted' : 'push', entitledUntil: until, hosted, ...(sent.device ? { pushBlob: 'blob', pushBlobExpiresAt: until } : {}) };
              return resolve({ status: 200, text: async () => JSON.stringify(body) });
            }
            case 'none':
              return refuse(402, 'subscription_inactive');
            case 'stale':
              return refuse(409, 'roster_stale');
            case 'broken':
              return resolve({ status: 502, text: async () => '<html>' });
            case 'network':
              return reject(new TypeError('Network request failed'));
            case 'membership':
              return refuse(403, a.code);
            case 'wait':
              return refuse(429, a.code, a.s);
          }
        };
        this.open = { sent, answer };
      });
    };
    const mine = (ring: string) => {
      if (ring !== this.ringId) throw new RingError({ kind: 'stale', reason: 'ring-changed' });
    };
    this.c = new GatewayController({
      gateway: new GatewayClient(fetchImpl, 'https://gw.example'),
      platform: 'android',
      random: () => 0.5,
      ring: {
        gatewayRequest: async (r) => {
          mine(r.ringId);
          return { ringId: r.ringId, signKey: `me-${r.ringId}`, sig: 's', rosters: [], request: JSON.stringify({ ring: r.ringId, proof: r.proof.type, device: r.deviceToken }) };
        },
        noteOwnEntitlement: async (ring, _key, e) => {
          mine(ring);
          this.own = e ?? undefined;
          this.kept.push({ ring: this.ringId, what: e ? 'own' : 'no-own' });
        },
        putEntitlement: async (token) => {
          this.kept.push({ ring: this.ringId, what: token });
          return { kind: 'stored' };
        },
        refreshRoster: async () => 1,
        pushState: () => ({ ringId: this.ringId, identity: `me-${this.ringId}`, revision: 0, enrollment: undefined, triggers: { needsYou: true, finished: true } }),
      },
    });
  }

  snapshot(limited: boolean, pass: boolean): Snapshot {
    const now = Math.floor(Date.now() / 1000);
    const entitlement: Entitlement = { token: 'old', tier: 'hosted', purchaseRef: 'grant:ring:other', issuedAt: now - DAY_S, expiresAt: now + 3600, hostedUntil: now + 3600, verified: true, expired: false };
    return snap([], { ringId: this.ringId, relayHosted: true, link: { kind: 'connected', limited }, ownEntitlement: this.own, ...(pass ? { entitlement } : {}) });
  }

  settle() {
    return jest.advanceTimersByTimeAsync(0);
  }

  async end() {
    this.c.dispose();
    while (this.open) {
      this.open.answer({ kind: 'network' });
      await this.settle();
    }
  }
}

beforeEach(() => jest.useFakeTimers({ now: T0 }));
afterEach(() => jest.useRealTimers());

const answer: fc.Arbitrary<Answer> = fc.oneof(
  fc.record({ kind: fc.constantFrom('pass' as const, 'push' as const, 'none' as const, 'none' as const, 'stale' as const, 'broken' as const, 'network' as const) }),
  fc.record({ kind: fc.constant('membership' as const), code: fc.constantFrom('roster_conflict', 'not_a_member', 'roster_invalid', 'platform_mismatch') }),
  fc.record({ kind: fc.constant('wait' as const), code: fc.constantFrom('rate_limited', 'storage_busy'), s: fc.constantFrom(30, 1200, 3600, 999_999) }),
);
const step = fc.oneof(
  { weight: 4, arbitrary: fc.record({ do: fc.constant('answer' as const), with: answer }) },
  { weight: 3, arbitrary: fc.record({ do: fc.constantFrom('update' as const, 'foreground' as const), limited: fc.boolean(), pass: fc.boolean() }) },
  { weight: 2, arbitrary: fc.record({ do: fc.constant('push' as const), token: fc.constantFrom('d1', 'd2') }) },
  { weight: 1, arbitrary: fc.record({ do: fc.constantFrom('check' as const, 'ring' as const) }) },
  { weight: 3, arbitrary: fc.record({ do: fc.constant('wait' as const), ms: fc.constantFrom(1000, 4 * MINUTE, 6 * MINUTE, 61 * MINUTE, 7 * HOUR) }) },
);
type Step = typeof step extends fc.Arbitrary<infer T> ? T : never;

async function play(steps: Step[], hooks: { sent?(w: World, s: Sent): void; answered?(w: World, s: Sent, a: Answer): void; step?(w: World, s: Step): void; after?(w: World): void }) {
  jest.setSystemTime(T0);
  const w = new World();
  let pushing = false;
  w.onSend = (s) => hooks.sent?.(w, s);
  w.onSilence = (s) => hooks.answered?.(w, s, { kind: 'network' });
  try {
    for (const s of steps) {
      hooks.step?.(w, s);
      w.ended = false;
      if (s.do === 'answer') {
        const o = w.open;
        if (o) {
          hooks.answered?.(w, o.sent, s.with);
          o.answer(s.with);
        }
      } else if (s.do === 'update' || s.do === 'foreground') {
        void w.c[s.do](w.snapshot(s.limited, s.pass));
      } else if (s.do === 'push') {
        if (!pushing) {
          pushing = true;
          void w.c.registerDevice({ ringId: w.ringId, token: s.token }).finally(() => (pushing = false));
        }
      } else if (s.do === 'check') {
        void w.c.check();
      } else if (s.do === 'ring') {
        w.ringId = w.ringId === 'A' ? 'B' : 'A';
        w.own = undefined;
        void w.c.update(w.snapshot(false, false));
      } else if (s.do === 'wait') {
        await jest.advanceTimersByTimeAsync(s.ms);
      }
      await w.settle();
      if (w.wrong) throw w.wrong;
      hooks.after?.(w);
    }
  } finally {
    w.onSend = () => {};
    w.onSilence = () => {};
    await w.end();
  }
}

const say = (a: Answer): Step => ({ do: 'answer', with: a });
const no: Answer = { kind: 'membership', code: 'not_a_member' };
/** Orders that are rare by chance: another Ring under a renewal, changing tokens, a list that stays old. */
const story = fc.constantFrom<Step[]>(
  [{ do: 'update', limited: true, pass: true }, say({ kind: 'none' }), { do: 'ring' }, say({ kind: 'pass' })],
  [{ do: 'push', token: 'd1' }, say(no), { do: 'push', token: 'd2' }, say(no), { do: 'push', token: 'd1' }],
  [{ do: 'push', token: 'd1' }, say({ kind: 'stale' }), say({ kind: 'stale' }), say({ kind: 'stale' })],
);
const steps = fc.array(fc.oneof({ weight: 6, arbitrary: step.map((s) => [s]) }, { weight: 1, arbitrary: story }), { size: 'max', maxLength: 25 }).map((l) => l.flat());
const oneRing = steps.map((list) => list.filter((s) => s.do !== 'ring'));

const waits = (list: Step[], open: boolean) => {
  let until = 0;
  return play(list, {
    sent: (w, s) => {
      // Not one that waited behind another request, which has just ended.
      if (open || !w.ended) expect(s.at).toBeGreaterThanOrEqual(until);
    },
    answered: (_w, _s, a) => {
      if (a.kind === 'wait') until = Math.max(until, Date.now() + Math.min(a.s, MAX_RETRY_AFTER_S) * 1000);
    },
  });
};

// Bug: a busy gateway ("ask again in 20 minutes") was asked again at once by the next push
// sync or check.
it('no request goes out while the gateway asked to wait', async () => {
  await fc.assert(fc.asyncProperty(oneRing, (list) => waits(list, false)));
});

// Bug: the pass is due while this phone's own check is out; the check was told to wait, and the
// renewal that waited behind it went out at once all the same. After a change of Ring the wait
// that an answer for the old one asked for was lost as well.
it('a request that waited behind another one waits as well', async () => {
  await fc.assert(fc.asyncProperty(steps, (list) => waits(list, true)));
});

// Bug: "too many requests" and a gateway that could not read its grants were taken for "no
// access": the phone dropped its own and told the owner to set it up again.
it('only the answer "no access" ends the access this phone had', async () => {
  await fc.assert(
    fc.asyncProperty(steps, async (list) => {
      let had: OwnEntitlement | undefined;
      let ended = false;
      await play(list, {
        step: (w, s) => {
          had = s.do === 'ring' ? undefined : w.own;
          ended = false;
        },
        answered: (_w, s, a) => {
          ended = a.kind === 'none' && s.proof === 'grant';
        },
        after: (w) => {
          if (had && !w.own) expect(ended).toBe(true);
        },
      });
    }),
  );
});

// Bug: an answer that came after the phone had joined another Ring was kept there.
it('an answer is kept only in the Ring it was asked for', async () => {
  await fc.assert(
    fc.asyncProperty(steps, async (list) => {
      let asked: Sent | null = null;
      let n = 0;
      await play(list, {
        answered: (_w, s) => (asked = s),
        after: (w) => {
          w.kept.slice(n).forEach((k) => expect(k.ring).toBe(asked?.ring));
          n = w.kept.length;
        },
      });
    }),
  );
});

// Bug: a phone the gateway did not take as a member asked again every few minutes for ever, and
// so did each push sync; a check by the owner has to go through all the same.
it('a refusal that waiting does not fix is not asked again for hours, unless the owner asks', async () => {
  await fc.assert(
    fc.asyncProperty(oneRing, async (list) => {
      let blocked = { grant: 0, hosted: 0 };
      let device: string | undefined;
      let extra = false;
      let last = 0;
      let stale = false;
      await play(list, {
        step: (_w, s) => (stale = s.do === 'answer' && s.with.kind === 'stale'),
        sent: (w, s) => {
          if (stale) {
            // The same registration once more, with the new list of devices.
          } else if (s.at < blocked[s.proof] && !w.c.getState().checking) {
            // A device token that really changed may be registered once meanwhile.
            expect(s.device).toBeDefined();
            expect(s.device).not.toBe(device);
            expect(extra).toBe(false);
            extra = true;
          } else if (s.device) {
            extra = false;
          }
          if (s.device) device = s.device;
          last = s.at;
        },
        answered: (_w, s, a) => {
          if (s.proof === 'hosted' || a.kind === 'pass' || a.kind === 'push') blocked[s.proof] = 0;
          if (a.kind === 'membership' && !(s.proof === 'hosted' && a.code === 'platform_mismatch')) blocked[s.proof] = last - QUEUE_MS + GRANT_CHECK_EVERY_MS;
        },
      });
    }),
  );
});

// Bug: on a limited link the pass was renewed again with every snapshot, and a gateway with a
// newer list of devices was asked in a loop.
it('the pass is renewed at most every five minutes, and an old list of devices is sent once more', async () => {
  await fc.assert(
    fc.asyncProperty(steps, async (list) => {
      let last: Sent | null = null;
      let lastPass = -Infinity;
      let stale = false;
      let again = false;
      await play(list, {
        sent: (w, s) => {
          const retry = stale && last?.proof === s.proof && last.device === s.device && last.ring === s.ring;
          if (retry) expect(again).toBe(false);
          again = retry;
          if (s.proof === 'hosted' && !retry && !w.c.getState().checking) expect(s.at - lastPass).toBeGreaterThanOrEqual(REFRESH_EVERY_MS - QUEUE_MS);
          if (s.proof === 'hosted') lastPass = s.at;
          stale = false;
          last = s;
        },
        answered: (_w, _s, a) => (stale = a.kind === 'stale'),
        after: (w) => {
          if (!w.open) stale = false;
        },
      });
    }),
  );
});

// Bug: an odd "ask again in 11 days" silenced the phone for as long.
it('a wait is over when it was said to be, and after an hour at the latest', async () => {
  await fc.assert(
    fc.asyncProperty(fc.constantFrom(1, 30, 3599, 3600, 3601, 999_999), async (s) => {
      jest.setSystemTime(T0);
      const w = new World();
      const push = (token: string) => w.c.registerDevice({ ringId: 'A', token });
      void push('d1');
      await w.settle();
      w.open!.answer({ kind: 'wait', code: 'rate_limited', s });
      await w.settle();
      const wait = Math.min(s, 3600) * 1000;
      await jest.advanceTimersByTimeAsync(wait - 1);
      await push('d2');
      expect(w.sent.length).toBe(1);
      await jest.advanceTimersByTimeAsync(1);
      void push('d2');
      await w.settle();
      expect(w.sent.length).toBe(2);
      await w.end();
    }),
  );
});

// Bug: access that was set up on the computer showed on the phone only hours later.
it('back in the app, a phone without access asks again once five minutes are over', async () => {
  await fc.assert(
    fc.asyncProperty(fc.integer({ min: 0, max: 20 }), fc.boolean(), async (minutes, limited) => {
      jest.setSystemTime(T0);
      const w = new World();
      void w.c.update(w.snapshot(limited, false));
      await w.settle();
      w.open!.answer({ kind: 'none' });
      await w.settle();
      await jest.advanceTimersByTimeAsync(minutes * MINUTE);
      const n = w.sent.length;
      void w.c.update(w.snapshot(limited, false));
      await w.settle();
      expect(w.sent.length).toBe(n);
      void w.c.foreground(w.snapshot(limited, false));
      await w.settle();
      expect(w.sent.length - n).toBe(minutes >= 5 ? 1 : 0);
      await w.end();
    }),
  );
});

// Bug: the notice of a check stayed after access was found on its own; Settings then showed
// "active" and "No access found yet." together until the next check.
it('"no access found" goes once access was found', async () => {
  await fc.assert(
    fc.asyncProperty(fc.integer({ min: 5, max: 600 }), fc.constantFrom('pass' as const, 'push' as const), async (minutes, found) => {
      jest.setSystemTime(T0);
      const w = new World();
      void w.c.update(w.snapshot(false, false));
      await w.settle();
      w.open!.answer({ kind: 'none' });
      await w.settle();
      void w.c.check();
      await w.settle();
      w.open!.answer({ kind: 'none' });
      await w.settle();
      expect(w.c.getState().notice).toEqual({ kind: 'none' });
      await jest.advanceTimersByTimeAsync(minutes * MINUTE);
      void w.c.foreground(w.snapshot(false, false));
      await w.settle();
      w.open!.answer({ kind: found });
      await w.settle();
      expect(w.own).toBeDefined();
      expect(w.c.getState().notice).toBeUndefined();
      await w.end();
    }),
  );
});
