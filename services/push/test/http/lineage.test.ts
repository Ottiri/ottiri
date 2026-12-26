// Play purchase-token lineage (fails closed) and line items.
import { describe, expect, it } from "vitest";
import { DAY, HOSTED_PRODUCT, newRing, PUSH_PRODUCT, T0 } from "../harness.ts";
import { playRegister, useHarness } from "./helpers.ts";
import { randomId } from "../fakes/keys.ts";

const H = useHarness();
const ref = (r: { json: any }) => r.json.ref as string;
const iso = (ms: number) => new Date(ms).toISOString();

/** Scripts a chain t0 <- t1 <- ... <- t(n-1) (each links to its predecessor); returns the tokens oldest first. */
function chain(h: ReturnType<typeof H>, n: number, o: { expiresAt?: number } = {}): string[] {
  const tokens: string[] = [];
  for (let i = 0; i < n; i++) {
    tokens.push(h.playSub({ expiresAt: o.expiresAt ?? T0 + 20 * DAY, ...(i > 0 ? { linkedPurchaseToken: tokens[i - 1]! } : {}) }));
  }
  return tokens;
}

describe("Play lineage", () => {
  it("a lineage first seen at its third token, then its first token presented → same purchaseRef", async () => {
    const h = H();
    const ring = newRing();
    const [t1, , t3] = chain(h, 3);
    const third = await playRegister(h, ring, t3!, T0);
    expect(third.status).toBe(200);
    const first = await playRegister(h, ring, t1!, T0 + 1000);
    expect(first.status).toBe(200);
    expect(ref(first)).toBe(ref(third));
    expect(ref(third)).toMatch(/^play:[A-Za-z0-9_-]{43}$/);
    // A phone in another Ring with a token of the same lineage: the same purchase, no second budget.
    const elsewhere = await playRegister(h, newRing(), t1!, T0 + DAY);
    expect([elsewhere.status, ref(elsewhere)]).toEqual([200, ref(third)]);
  });

  it("20 unknown predecessors resolve; a chain longer than the cap → 409 lineage_unresolved", async () => {
    const h = H();
    const ok = chain(h, 21);
    expect((await playRegister(h, newRing(), ok[20]!, T0)).status).toBe(200);
    const long = chain(h, 22);
    const r = await playRegister(h, newRing(), long[21]!, T0);
    expect(r.status).toBe(409);
    expect(r.json.error.code).toBe("lineage_unresolved");
  });

  it("an unavailable ancestor (Play 404) becomes the root at that hop", async () => {
    const h = H();
    const gone = randomId("gone"); // never scripted: the fake answers 404
    const t2 = h.playSub({ expiresAt: T0 + 20 * DAY, linkedPurchaseToken: gone });
    const r = await playRegister(h, newRing(), t2, T0);
    expect(r.status).toBe(200);
    const sibling = h.playSub({ expiresAt: T0 + 20 * DAY, linkedPurchaseToken: gone });
    const other = await playRegister(h, newRing(), sibling, T0 + DAY);
    expect([other.status, ref(other)]).toEqual([200, ref(r)]);
  });

  it("concurrent first-seen registrations of one lineage end on one root", async () => {
    const h = H();
    const ring = newRing();
    const tokens = chain(h, 4);
    // Three phones of the Ring, each with another token of the lineage.
    ring.enroll();
    ring.enroll();
    const res = await Promise.all(tokens.slice(1).map((t, i) => playRegister(h, ring, t, T0 + i, undefined, { by: ring.phones[i]! })));
    expect(res.map((r) => r.status)).toEqual([200, 200, 200]);
    expect(new Set(res.map(ref)).size).toBe(1);
    expect(ref(await playRegister(h, ring, tokens[0]!, T0 + 1000))).toBe(ref(res[0]!));
  });
});

describe("Play line items and states", () => {
  it("expired Hosted next to live Push → push tier with Push's own expiry", async () => {
    const h = H();
    const t = h.playSub({
      lineItems: [
        { productId: HOSTED_PRODUCT, expiryTime: iso(T0 - DAY) },
        { productId: PUSH_PRODUCT, expiryTime: iso(T0 + 3 * DAY) },
      ],
    });
    const r = await playRegister(h, newRing(), t, T0);
    expect(r.status).toBe(200);
    expect(r.json).toMatchObject({ tier: "push", entitledUntil: Math.floor((T0 + 3 * DAY) / 1000) });
  });

  it("an unknown product next to a live item is ignored; an unknown product alone → 402", async () => {
    const h = H();
    const t = h.playSub({
      lineItems: [
        { productId: "com.other.forever", expiryTime: iso(T0 + 300 * DAY) },
        { productId: PUSH_PRODUCT, expiryTime: iso(T0 + 2 * DAY) },
      ],
    });
    const r = await playRegister(h, newRing(), t, T0);
    expect(r.json).toMatchObject({ tier: "push", entitledUntil: Math.floor((T0 + 2 * DAY) / 1000) });
    const only = h.playSub({ lineItems: [{ productId: "com.other.forever", expiryTime: iso(T0 + 300 * DAY) }] });
    expect((await playRegister(h, newRing(), only, T0)).status).toBe(402);
  });

  it("subscription states: ACTIVE, IN_GRACE_PERIOD, CANCELED (before expiry) entitle; others do not", async () => {
    const h = H();
    const cases: [string, number][] = [
      ["SUBSCRIPTION_STATE_ACTIVE", 200],
      ["SUBSCRIPTION_STATE_IN_GRACE_PERIOD", 200],
      ["SUBSCRIPTION_STATE_CANCELED", 200],
      ["SUBSCRIPTION_STATE_ON_HOLD", 402],
      ["SUBSCRIPTION_STATE_PAUSED", 402],
      ["SUBSCRIPTION_STATE_EXPIRED", 402],
      ["SUBSCRIPTION_STATE_PENDING", 402],
      ["SUBSCRIPTION_STATE_PENDING_PURCHASE_CANCELED", 402],
      ["SUBSCRIPTION_STATE_UNSPECIFIED", 402],
    ];
    for (const [state, code] of cases) {
      const t = h.playSub({ subscriptionState: state, expiresAt: T0 + 5 * DAY });
      expect((await playRegister(h, newRing(), t, T0)).status, state).toBe(code);
    }
    const canceledPast = h.playSub({ subscriptionState: "SUBSCRIPTION_STATE_CANCELED", expiresAt: T0 - 1 });
    expect((await playRegister(h, newRing(), canceledPast, T0)).status).toBe(402);
  });
});
