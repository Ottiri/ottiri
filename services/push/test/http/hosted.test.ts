// Hosted time belongs to the Ring (ADR-0010): each paid period is credited once, to the Ring
// of the first phone that asks once the period exists, and the routing pass renews itself.
import { describe, expect, it } from "vitest";
import { importEntitlementSigner, signEntitlement } from "../../core/entitlement.ts";
import { ed25519Jwk } from "../fakes/keys.ts";
import { DAY, HOSTED_PRODUCT, newRing, newToken, PUSH_PRODUCT, T0 } from "../harness.ts";
import { appleRegister, notify, payload, playRegister, renew, sec, useHarness, verifyAt } from "./helpers.ts";

const H = useHarness();
const HOUR = 3600_000;
const E1 = T0 + 30 * DAY;
const E2 = T0 + 60 * DAY;
const hosted = (expiresDate: number, o: Record<string, unknown> = {}) => ({ expiresDate, productId: HOSTED_PRODUCT, ...o });

describe("Hosted credit", () => {
  it("two Rings, one purchase: the first that asks has the period; the other has push only, at once", async () => {
    const h = H();
    const [ringA, ringB] = [newRing(), newRing()];
    const a = await appleRegister(h, ringA, T0, { sub: hosted(E1) });
    expect(a.r.json.hosted).toMatchObject({ ringId: ringA.id });
    const b = await appleRegister(h, ringB, T0 + HOUR, { sub: hosted(E1), otid: a.otid });
    expect(b.r.status).toBe(200);
    expect(b.r.json).toMatchObject({ ref: a.r.json.ref, tier: "hosted", entitledUntil: sec(E1), hosted: null });
    expect((await h.push({ blob: b.r.json.pushBlob, sealedPayload: payload() }, T0 + HOUR)).status).toBe(200);
    // Asking again changes nothing, in either Ring.
    expect((await appleRegister(h, ringB, T0 + 2 * HOUR, { sub: hosted(E1), otid: a.otid })).r.json.hosted).toBeNull();
    expect((await appleRegister(h, ringA, T0 + 2 * HOUR, { sub: hosted(E1), otid: a.otid })).r.json.hosted).toMatchObject({ ringId: ringA.id });
  });

  it("renewal bounds: the next period goes to the Ring that asks first once the store reports it, and nothing is re-assigned", async () => {
    const h = H();
    const [ringA, ringB] = [newRing(), newRing()];
    const a = await appleRegister(h, ringA, T0, { sub: hosted(E1) });
    const passA = a.r.json.hosted.token as string;
    // The phone moves to Ring B before the renewal: B has to wait for the next period.
    const early = await appleRegister(h, ringB, E1 - 2 * DAY, { sub: hosted(E1), otid: a.otid });
    expect(early.r.json.hosted).toBeNull();
    // Ring A still renews its pass for the period it was credited, up to the period's end.
    const renewed = await renew(h, ringA, passA, E1 - 2 * DAY);
    expect(renewed.json.hosted).toMatchObject({ ringId: ringA.id, expiresAt: sec(E1) });
    // The store renews a little before the old period ends; the phone, now in B, is the first to ask.
    const next = await appleRegister(h, ringB, E1 - HOUR, { sub: hosted(E2), otid: a.otid });
    expect(next.r.json.hosted).toMatchObject({ ringId: ringB.id, expiresAt: sec(E1 - HOUR + 7 * DAY) });
    // Ring A gets nothing from the new period, by store proof or by its pass.
    expect((await appleRegister(h, ringA, E1 - HOUR + 1000, { sub: hosted(E2), otid: a.otid })).r.json.hosted).toBeNull();
    const late = await renew(h, ringA, renewed.json.hosted.token, E1 - HOUR + 2000);
    expect([late.status, late.json.error.code]).toEqual([403, "ring_not_credited"]);
    // What A already holds runs out by itself: its last pass ends with its period.
    expect(await verifyAt(h, renewed.json.hosted.token, ringA, E1 - 1000, "hosted")).toMatchObject({ ok: true });
    expect(await verifyAt(h, renewed.json.hosted.token, ringA, E1, "hosted")).toEqual({ ok: false, code: "expired" });
  });

  it("a Push purchase gives no Hosted time; an upgrade is credited when it is first seen", async () => {
    const h = H();
    const ring = newRing();
    const a = await appleRegister(h, ring, T0);
    expect(a.r.json).toMatchObject({ tier: "push", hosted: null });
    const up = await appleRegister(h, ring, T0 + HOUR, { sub: hosted(E1), otid: a.otid });
    expect(up.r.json).toMatchObject({ tier: "hosted", hosted: { ringId: ring.id } });
  });

  it("billing grace extends the credited Ring's access and credits nothing new", async () => {
    const h = H();
    const [ringA, ringB] = [newRing(), newRing()];
    const a = await appleRegister(h, ringA, T0, { sub: hosted(E1) });
    const grace = hosted(E1, { status: 4, gracePeriodExpiresDate: E1 + 5 * DAY });
    const inGrace = await appleRegister(h, ringA, E1 + DAY, { sub: grace, otid: a.otid });
    expect(inGrace.r.json).toMatchObject({ entitledUntil: sec(E1 + 5 * DAY), hosted: { ringId: ringA.id, expiresAt: sec(E1 + 5 * DAY) } });
    expect((await appleRegister(h, ringB, E1 + DAY, { sub: grace, otid: a.otid })).r.json).toMatchObject({ tier: "hosted", hosted: null });
    // The payment recovers: a new period, credited to whoever asks first.
    const recovered = await appleRegister(h, ringB, E1 + 2 * DAY, { sub: hosted(E2), otid: a.otid });
    expect(recovered.r.json.hosted).toMatchObject({ ringId: ringB.id });
    // First seen in grace: no period was ever credited, and grace credits none.
    expect((await appleRegister(h, newRing(), E1 + DAY, { sub: grace })).r.json).toMatchObject({ tier: "hosted", hosted: null });
    // Play reports the grace end as the expiry: the same rule.
    const token = h.playSub({ productId: HOSTED_PRODUCT, expiresAt: E1 });
    const [ringC, ringD] = [newRing(), newRing()];
    expect((await playRegister(h, ringC, token, T0)).json.hosted).toMatchObject({ ringId: ringC.id });
    h.playSub({ productId: HOSTED_PRODUCT, expiresAt: E1 + 3 * DAY, subscriptionState: "SUBSCRIPTION_STATE_IN_GRACE_PERIOD" }, token);
    expect((await playRegister(h, ringD, token, E1 + DAY)).json).toMatchObject({ tier: "hosted", hosted: null });
    expect((await playRegister(h, ringC, token, E1 + DAY)).json.hosted).toMatchObject({ ringId: ringC.id, expiresAt: sec(E1 + 3 * DAY) });
  });

  it("refund then rebuy: the refund stops issuance, the refunded period is never credited again, a new period is", async () => {
    const h = H();
    const [ringA, ringB] = [newRing(), newRing()];
    const a = await appleRegister(h, ringA, T0, { sub: hosted(E1) });
    expect((await notify(h, a.otid, "REFUND", T0 + HOUR, { expiresDate: E1 })).status).toBe(200);
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + HOUR + 1000)).status).toBe(402);
    h.fakes.appstore.set(a.otid, { status: 5, productId: HOSTED_PRODUCT, expiresDate: E1 });
    expect((await renew(h, ringA, a.r.json.hosted.token, T0 + 2 * HOUR)).status).toBe(402);
    expect((await appleRegister(h, ringB, T0 + 2 * HOUR, { sub: { status: 5, productId: HOSTED_PRODUCT, expiresDate: E1 }, otid: a.otid })).r.status).toBe(402);
    // The pass already issued verifies until its own expiry (at most 7 days): the Relay cannot be told.
    expect((await verifyAt(h, a.r.json.hosted.token, ringA, T0 + 6 * DAY, "hosted")).ok).toBe(true);
    // Bought again. If the store names the refunded period again, Ring B gets push but not that period.
    const same = await appleRegister(h, ringB, T0 + DAY, { sub: hosted(E1), otid: a.otid });
    expect(same.r.json).toMatchObject({ tier: "hosted", hosted: null });
    const rebought = await appleRegister(h, ringB, T0 + DAY + HOUR, { sub: hosted(E1 + DAY), otid: a.otid });
    expect(rebought.r.json.hosted).toMatchObject({ ringId: ringB.id });
  });

  it("Play replacement: the new token of the lineage carries the credits, the phones and the quota", async () => {
    const h = H();
    const [ringA, ringB] = [newRing(), newRing()];
    const t1 = h.playSub({ productId: HOSTED_PRODUCT, expiresAt: E1 });
    const first = await playRegister(h, ringA, t1, T0);
    expect(first.json.hosted).toMatchObject({ ringId: ringA.id });
    // An upgrade or resubscribe: a new token linked to the old one, reporting the same period.
    h.playSub({ subscriptionState: "SUBSCRIPTION_STATE_EXPIRED", productId: HOSTED_PRODUCT, expiresAt: T0 + HOUR }, t1);
    const t2 = h.playSub({ productId: HOSTED_PRODUCT, expiresAt: E1, linkedPurchaseToken: t1 });
    const other = await playRegister(h, ringB, t2, T0 + 2 * HOUR);
    expect(other.json).toMatchObject({ ref: first.json.ref, tier: "hosted", hosted: null });
    // The first phone's blob still works: same record, same phone entry.
    expect((await h.push({ blob: first.json.pushBlob, sealedPayload: payload() }, T0 + 2 * HOUR)).status).toBe(200);
    expect((await renew(h, ringA, first.json.hosted.token, T0 + 3 * HOUR, { platform: "android" })).json.hosted).toMatchObject({ ringId: ringA.id });
  });
});

describe('proof.type "hosted": the routing pass renews itself', () => {
  it("any phone of the Ring renews it, without a purchase of its own; it entitles no phone", async () => {
    const h = H();
    const ring = newRing();
    const buyer = await appleRegister(h, ring, T0, { sub: hosted(T0 + 365 * DAY) });
    const friend = ring.enroll();
    // An Android phone of the Ring, with a device token: a pass, and nothing else.
    const r = await renew(h, ring, buyer.r.json.hosted.token, T0 + 5 * DAY, { by: friend, platform: "android", deviceToken: newToken() });
    expect(r.status).toBe(200);
    expect(r.json).toEqual({ hosted: { ringId: ring.id, token: expect.stringMatching(/^oet1\./), expiresAt: sec(T0 + 12 * DAY) } });
    expect(await verifyAt(h, r.json.hosted.token, ring, T0 + 11 * DAY, "hosted")).toMatchObject({ ok: true, claims: { purchaseRef: buyer.r.json.ref } });
    // A member that is not a phone, and a stranger who got hold of the pass, renew nothing.
    expect((await renew(h, ring, r.json.hosted.token, T0 + 5 * DAY, { by: ring.desktop })).json.error.code).toBe("not_a_member");
    const outsider = newRing();
    const stolen = await renew(h, outsider, r.json.hosted.token, T0 + 5 * DAY);
    expect([stolen.status, stolen.json.error.code]).toEqual([403, "ring_mismatch"]);
    // The friend's phone has no entitlement of its own: its pass buys it no push.
    const own = await h.register({ ringId: ring, platform: "android", deviceToken: newToken(), proof: { type: "grant" } }, T0 + 5 * DAY, { by: friend });
    expect(own.status).toBe(402);
  });

  it("a period that starts while only renewals arrive is credited to that same Ring", async () => {
    const h = H();
    const [ring, other] = [newRing(), newRing()];
    const a = await appleRegister(h, ring, T0, { sub: hosted(E1) });
    // The paying phone stays closed. The store renews; another phone of the Ring renews the pass.
    h.fakes.appstore.set(a.otid, { status: 1, productId: HOSTED_PRODUCT, expiresDate: E2 });
    let pass = a.r.json.hosted.token as string;
    for (let day = 6; day <= 54; day += 6) {
      const r = await renew(h, ring, pass, T0 + day * DAY, { by: ring.enroll() });
      expect(r.status, `day ${day}`).toBe(200);
      pass = r.json.hosted.token;
    }
    expect(await verifyAt(h, pass, ring, T0 + 59 * DAY, "hosted")).toMatchObject({ ok: true, claims: { expiresAt: sec(E2) } });
    // The new period is this Ring's: the buyer's phone in another Ring cannot take it afterwards.
    expect((await appleRegister(h, other, T0 + 55 * DAY, { sub: hosted(E2), otid: a.otid })).r.json.hosted).toBeNull();
  });

  it("an expired pass renews for 30 days, then only a phone with its own entitlement brings Hosted time back", async () => {
    const h = H();
    const ring = newRing();
    const a = await appleRegister(h, ring, T0, { sub: hosted(T0 + 365 * DAY) });
    const pass = a.r.json.hosted.token as string;
    const expired = T0 + 7 * DAY;
    expect(await verifyAt(h, pass, ring, expired)).toEqual({ ok: false, code: "expired" });
    expect((await renew(h, ring, pass, expired + 3 * DAY)).json.hosted).toMatchObject({ expiresAt: sec(expired + 10 * DAY) });
    expect((await renew(h, ring, pass, expired + 30 * DAY - 1000)).status).toBe(200);
    const beyond = await renew(h, ring, pass, expired + 30 * DAY);
    expect([beyond.status, beyond.json.error.code]).toEqual([401, "proof_invalid"]);
    const store = await appleRegister(h, ring, expired + 30 * DAY, { sub: hosted(T0 + 365 * DAY), otid: a.otid });
    expect(store.r.json.hosted).toMatchObject({ ringId: ring.id });
  });

  it("refused: a lapsed or downgraded purchase, a forged pass, a pass of another gateway, a Push token", async () => {
    const h = H();
    const ring = newRing();
    const a = await appleRegister(h, ring, T0, { sub: hosted(T0 + 10 * DAY) });
    const pass = a.r.json.hosted.token as string;
    const lapsed = await renew(h, ring, pass, T0 + 12 * DAY);
    expect([lapsed.status, lapsed.json.error.code]).toEqual([402, "subscription_inactive"]);
    h.fakes.appstore.set(a.otid, { status: 1, productId: PUSH_PRODUCT, expiresDate: T0 + 10 * DAY });
    expect((await renew(h, ring, pass, T0 + DAY)).status).toBe(402);
    const [, part, sig] = pass.split(".");
    const claims = JSON.parse(Buffer.from(part!, "base64url").toString());
    const forged = Buffer.from(JSON.stringify({ ...claims, expiresAt: claims.expiresAt + 3600 })).toString("base64url");
    const bad = await renew(h, ring, `oet1.${forged}.${sig}`, T0 + DAY);
    expect([bad.status, bad.json.error.code]).toEqual([401, "proof_invalid"]);
    expect(bad.json.error.message).toContain("bad_signature");
    const stranger = await importEntitlementSigner(await ed25519Jwk());
    const foreign = await signEntitlement(stranger, { ringId: ring.id, tier: "hosted", purchaseRef: claims.purchaseRef, issuedAt: claims.issuedAt, expiresAt: claims.expiresAt });
    expect((await renew(h, ring, foreign, T0 + DAY)).json.error.message).toContain("unknown_kid");
    expect((await renew(h, ring, "oet1.nope", T0 + DAY)).json.error.code).toBe("proof_invalid");
  });

  it("a Play test purchase found at a reconcile ends the entitlement: renewal and push are refused", async () => {
    const h = H();
    const ring = newRing();
    const token = h.playSub({ productId: HOSTED_PRODUCT, expiresAt: E1 });
    const a = await playRegister(h, ring, token, T0);
    expect(a.json.hosted).toMatchObject({ ringId: ring.id });
    // Play now says the purchase is a test purchase (it costs nothing): not entitled, on every path.
    h.playSub({ productId: HOSTED_PRODUCT, expiresAt: E1, testPurchase: {} }, token);
    const r = await renew(h, ring, a.json.hosted.token, T0 + HOUR, { platform: "android" });
    expect([r.status, r.json.error.code]).toEqual([402, "subscription_inactive"]);
    expect((await h.push({ blob: a.json.pushBlob, sealedPayload: payload() }, T0 + 2 * HOUR)).status).toBe(402);
    // And found by a push's own reconcile, for a purchase nobody renewed.
    const t2 = h.playSub({ expiresAt: E1 });
    const b = await playRegister(h, newRing(), t2, T0);
    h.playSub({ expiresAt: E1, testPurchase: {} }, t2);
    expect((await h.push({ blob: b.json.pushBlob, sealedPayload: payload() }, T0 + HOUR)).status).toBe(200);
    expect((await h.push({ blob: b.json.pushBlob, sealedPayload: payload() }, T0 + 25 * HOUR)).status).toBe(402);
  });
});
