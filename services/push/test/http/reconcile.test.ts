// Entitlement is the store's reconciled server status, never the proof alone.
import { describe, expect, it } from "vitest";
import { DAY, newRing, PUSH_PRODUCT, T0 } from "../harness.ts";
import { appleRegister, notify, payload, playRegister, sec, useHarness } from "./helpers.ts";
import type { Harness } from "../harness.ts";
import type { TestRing } from "../ring.ts";

/** The same proof again: the gateway asks the store again, and the fake's scripted status is left as it is. */
const again = (h: Harness, ring: TestRing, signedTransaction: string, now: number) =>
  h.register({ ringId: ring, platform: "ios", proof: { type: "appstore", signedTransaction } }, now);

const H = useHarness();
const HOUR = 3600_000;

describe("store status reconciliation", () => {
  it("refund after a successful registration: the next reconcile refuses push (402) and registration", async () => {
    const h = H();
    const ring = newRing();
    const a = await appleRegister(h, ring, T0, { sub: { expiresDate: T0 + 30 * DAY } });
    h.fakes.appstore.set(a.otid, { status: 5, productId: PUSH_PRODUCT, expiresDate: T0 + 30 * DAY, revocationDate: T0 + HOUR });
    // Within 24 h of the last reconcile the binding is not re-read (documented staleness bound) ...
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 2 * HOUR)).status).toBe(200);
    // ... after it, the push reconciles and is refused.
    const p = await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 25 * HOUR);
    expect(p.status).toBe(402);
    const r = await again(h, ring, a.signedTransaction, T0 + 26 * HOUR);
    expect(r.status).toBe(402);
    expect(r.json.error.code).toBe("subscription_inactive");
  });

  it("a registration always reconciles, and a refund it finds stops push at once", async () => {
    const h = H();
    const ring = newRing();
    const a = await appleRegister(h, ring, T0, { sub: { expiresDate: T0 + 30 * DAY } });
    h.fakes.appstore.set(a.otid, { status: 5, productId: PUSH_PRODUCT, expiresDate: T0 + 30 * DAY });
    expect((await again(h, ring, a.signedTransaction, T0 + HOUR)).status).toBe(402);
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 2 * HOUR)).status).toBe(402);
  });

  it("old-proof replay after a refund is still refused", async () => {
    const h = H();
    const ring = newRing();
    const a = await appleRegister(h, ring, T0, { sub: { expiresDate: T0 + 30 * DAY } });
    h.fakes.appstore.set(a.otid, { status: 5, productId: PUSH_PRODUCT, expiresDate: T0 + 30 * DAY });
    for (const r of [ring, newRing()]) {
      const replay = await h.register({ ringId: r, platform: "ios", deviceToken: "dev", proof: { type: "appstore", signedTransaction: a.signedTransaction } }, T0 + HOUR);
      expect(replay.status).toBe(402);
    }
  });

  it("App Store billing grace: entitled until gracePeriodExpiresDate", async () => {
    const h = H();
    const ring = newRing();
    const graceEnd = T0 + 3 * DAY;
    const a = await appleRegister(h, ring, T0, { sub: { status: 4, expiresDate: T0 - HOUR, gracePeriodExpiresDate: graceEnd } });
    expect(a.r.status).toBe(200);
    expect(a.r.json.entitledUntil).toBe(sec(graceEnd));
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 2 * DAY)).status).toBe(200);
    expect((await again(h, ring, a.signedTransaction, graceEnd)).status).toBe(402);
  });

  it("App Store billing retry without grace is not entitled past expiresDate", async () => {
    const h = H();
    const a = await appleRegister(h, newRing(), T0, { sub: { status: 3, expiresDate: T0 - HOUR } });
    expect(a.r.status).toBe(402);
  });

  it("ASSN REFUND notification → immediate refusal", async () => {
    const h = H();
    const a = await appleRegister(h, newRing(), T0, { sub: { expiresDate: T0 + 30 * DAY } });
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 1000)).status).toBe(200);
    expect((await notify(h, a.otid, "REFUND", T0 + 60_000, { expiresDate: T0 + 30 * DAY })).status).toBe(200);
    // The fake Server API still reports the purchase as active: only the notification refuses here.
    const p = await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 120_000);
    expect(p.status).toBe(402);
  });

  it("ASSN EXPIRED refuses; DID_RENEW reconciles and restores", async () => {
    const h = H();
    const a = await appleRegister(h, newRing(), T0, { sub: { expiresDate: T0 + 30 * DAY } });
    expect((await notify(h, a.otid, "EXPIRED", T0 + 60_000, { subtype: "VOLUNTARY", expiresDate: T0 + 30 * DAY })).status).toBe(200);
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 120_000)).status).toBe(402);
    expect((await notify(h, a.otid, "DID_RENEW", T0 + 180_000)).status).toBe(200);
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 240_000)).status).toBe(200);
  });

  it("ASSN with a forged or foreign signature → 401; unknown purchase → 200", async () => {
    const h = H();
    const bad = await h.call("POST", "/v1/notify/appstore", { signedPayload: "a.b.c" }, T0);
    expect(bad.status).toBe(401);
    expect((await notify(h, "1234567890", "REFUND", T0)).status).toBe(200);
  });

  it("Play: a revoked subscription is refused at the next reconcile (sealed token re-queried)", async () => {
    const h = H();
    const token = h.playSub({ expiresAt: T0 + 30 * DAY });
    const r = await playRegister(h, newRing(), token, T0);
    expect(r.status).toBe(200);
    h.playSub({ subscriptionState: "SUBSCRIPTION_STATE_EXPIRED", expiresAt: T0 + HOUR }, token);
    expect((await h.push({ blob: r.json.pushBlob, sealedPayload: payload() }, T0 + 2 * HOUR)).status).toBe(200);
    expect((await h.push({ blob: r.json.pushBlob, sealedPayload: payload() }, T0 + 25 * HOUR)).status).toBe(402);
    const playCalls = h.fakes.of("/play/").filter((c) => c.path.endsWith(`/tokens/${token}`));
    expect(playCalls).toHaveLength(2); // registration + one reconcile; the raw token is never stored
  });
});
