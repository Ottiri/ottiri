// The issuance boundary, on every target: what a registration returns comes from the state stored
// when it returns, not from what the request saw earlier. The request is held right before the
// boundary (the test entries' hold hook, which waits on the fakes server), a newer status is committed
// through the gateway's own notification endpoint, and the request resumes.
// Only the clock test at the end needs a store hook, which the memory target alone can host.
import { describe, expect, it } from "vitest";
import { DAY, type Harness, HOSTED_PRODUCT, newRing, newToken, PUSH_PRODUCT, startHarness, T0, targetFromEnv } from "../harness.ts";
import { randomId } from "../fakes/keys.ts";
import type { AppStoreSub } from "../fakes/server.ts";
import { appleRegister, notify, payload, renew, sec, useHarness, verifyAt } from "./helpers.ts";

const H = useHarness();
const E1 = T0 + 30 * DAY;
const HOUR = 3600_000;
const hosted = { expiresDate: E1, productId: HOSTED_PRODUCT };

/** Runs `request` (sent with `hold: id`), and while it waits at its boundary commits `change`. */
async function during<T>(h: Harness, request: (id: string) => Promise<T>, change: () => Promise<void>): Promise<T> {
  const id = randomId("hold");
  const barrier = h.holdAt(id);
  const pending = request(id);
  await barrier.reached;
  await change();
  barrier.release();
  return pending;
}
/** The store now says `sub`; a notification makes the gateway read and store it. */
const storeSays = (h: Harness, otid: string, sub: AppStoreSub, now: number) => async () => {
  h.fakes.appstore.set(otid, sub);
  expect((await notify(h, otid, "DID_CHANGE_RENEWAL_STATUS", now, { expiresDate: sub.expiresDate })).status).toBe(200);
};
const refund = (h: Harness, otid: string, now: number) => async () => {
  expect((await notify(h, otid, "REFUND", now, { expiresDate: E1 })).status).toBe(200);
};
const PUSH: AppStoreSub = { status: 1, productId: PUSH_PRODUCT, expiresDate: E1 };
/** Billing grace: access until T0 + 2 days, no period of its own. */
const SHORT: AppStoreSub = { status: 4, productId: HOSTED_PRODUCT, expiresDate: T0 - HOUR, gracePeriodExpiresDate: T0 + 2 * DAY };

describe("the issuance boundary rereads the issuing ref", () => {
  it("renewal by pass: a refund committed while the request is being answered returns no pass", async () => {
    const h = H();
    const ring = newRing();
    const a = await appleRegister(h, ring, T0, { sub: hosted });
    const r = await during(h, (hold) => renew(h, ring, a.r.json.hosted.token, T0 + HOUR, { hold }), refund(h, a.otid, T0 + HOUR + 1000));
    expect([r.status, r.json.error?.code]).toEqual([402, "subscription_inactive"]);
    expect(r.json.hosted).toBeUndefined();
  });

  it("renewal by pass: a shorter entitlement shortens the pass; a downgrade to Push returns no pass", async () => {
    const h = H();
    const ring = newRing();
    const a = await appleRegister(h, ring, T0, { sub: hosted });
    const short = await during(h, (hold) => renew(h, ring, a.r.json.hosted.token, T0 + HOUR, { hold }), storeSays(h, a.otid, SHORT, T0 + HOUR + 1000));
    expect(short.status).toBe(200);
    expect(short.json.hosted.expiresAt).toBe(sec(T0 + 2 * DAY));
    expect(await verifyAt(h, short.json.hosted.token, ring, T0 + 2 * DAY)).toEqual({ ok: false, code: "expired" });
    h.fakes.appstore.set(a.otid, { status: 1, ...hosted });
    const down = await during(h, (hold) => renew(h, ring, a.r.json.hosted.token, T0 + 2 * HOUR, { hold }), storeSays(h, a.otid, PUSH, T0 + 2 * HOUR + 1000));
    expect([down.status, down.json.error?.code]).toEqual([403, "ring_not_credited"]);
  });

  it("store proof: a downgrade committed meanwhile returns Push and no pass; a refund returns nothing", async () => {
    const h = H();
    const one = await h.apple(hosted, T0);
    const a = await during(h, (hold) => appleRegister(h, newRing(), T0, { sub: hosted, otid: one.otid, hold }), storeSays(h, one.otid, PUSH, T0 + 1000));
    expect(a.r.status).toBe(200);
    expect(a.r.json).toMatchObject({ tier: "push", hosted: null, pushBlob: expect.any(String) });
    const two = await h.apple(hosted, T0);
    const b = await during(h, (hold) => appleRegister(h, newRing(), T0, { sub: hosted, otid: two.otid, hold }), refund(h, two.otid, T0 + 1000));
    expect([b.r.status, b.r.json.error?.code]).toEqual([402, "subscription_inactive"]);
    expect(b.r.json.hosted).toBeUndefined();
    expect(b.r.json.pushBlob).toBeUndefined();
  });

  it("store proof: a shorter entitlement committed meanwhile is what every date in the answer says", async () => {
    const h = H();
    const one = await h.apple(hosted, T0);
    const a = await during(h, (hold) => appleRegister(h, newRing(), T0, { sub: hosted, otid: one.otid, hold }), storeSays(h, one.otid, { ...SHORT, autoRenewStatus: 0 }, T0 + 1000));
    expect(a.r.json).toMatchObject({
      tier: "hosted",
      entitledUntil: sec(T0 + 2 * DAY),
      pushBlobExpiresAt: sec(T0 + 2 * DAY),
      hosted: { expiresAt: sec(T0 + 2 * DAY) },
      subscription: { expiresAt: sec(T0 + 2 * DAY), autoRenew: false },
    });
    // A new period that is not this Ring's (nobody was credited with it): Hosted tier, no pass.
    const two = await h.apple(hosted, T0);
    const next: AppStoreSub = { status: 1, productId: HOSTED_PRODUCT, expiresDate: E1 + 30 * DAY };
    const b = await during(h, (hold) => appleRegister(h, newRing(), T0, { sub: hosted, otid: two.otid, hold }), storeSays(h, two.otid, next, T0 + 1000));
    expect(b.r.json).toMatchObject({ tier: "hosted", entitledUntil: sec(E1 + 30 * DAY), hosted: null });
  });
});

// Memory only: the clock has to move while the gateway reads its store, which needs a hook inside
// the store. workerd and Deno run the same core code (core/gateway.ts) behind their own stores.
describe.runIf(targetFromEnv() === "memory")("the send boundary reads the clock after its last reads", () => {
  it("a blob and an entitlement that end while the final record read runs are refused, refunded, and nothing is sent", async () => {
    let slow: string | null = null;
    const h = await startHarness({
      target: "memory",
      wrapStore: (inner) =>
        new Proxy(inner, {
          get(t, prop) {
            if (prop === "getRecord")
              return async (ref: string) => {
                // The second read of the armed ref is the final one: it takes 2.5 s.
                if (slow === `${ref}#1`) {
                  slow = null;
                  await new Promise((r) => setTimeout(r, 2500));
                } else if (slow === ref) slow = `${ref}#1`;
                return t.getRecord(ref);
              };
            const v = Reflect.get(t, prop, t) as unknown;
            return typeof v === "function" ? v.bind(t) : v;
          },
        }),
    });
    try {
      // The real clock (x-test-now 0): a subscription, and so its blob, that ends in about 2 seconds.
      const ring = newRing();
      const start = Date.now();
      const deviceToken = newToken();
      const { signedTransaction } = await h.apple({ expiresDate: start + 2500 }, start);
      const r = await h.register({ ringId: ring, platform: "ios", deviceToken, proof: { type: "appstore", signedTransaction } }, 0, { at: sec(start) });
      expect(r.json.error).toBeUndefined();
      expect(r.json.pushBlobExpiresAt).toBe(sec(start + 2500));
      slow = r.json.ref;
      const p = await h.push({ blob: r.json.pushBlob, sealedPayload: payload() }, 0);
      expect([402, 403]).toContain(p.status);
      expect(["blob_expired", "subscription_inactive"]).toContain(p.json.error.code);
      expect(h.fakes.of(`/apns/3/device/${deviceToken}`)).toHaveLength(0);
      // Refunded, with the attempt still charged.
      const q = [...h.store!.quotas.values()].at(-1)!;
      expect([q.delivered, q.attempts, q.pending]).toEqual([0, 1, []]);
    } finally {
      await h.stop();
    }
  }, 20_000);
});
