// Grants (GRANTS): Rings and phones the operator entitles without a store purchase. There is no
// claim secret: the phone's signature and the Ring's Roster are the proof.
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { DAY, type Harness, newRing, newToken, startHarness, T0, targetFromEnv } from "../harness.ts";
import { MemoryStore } from "../../core/store-memory.ts";
import { TestKey, TestRing } from "../ring.ts";
import { appleRegister, grantRegister, payload, renew, sec, verifyAt } from "./helpers.ts";

const MIN = 60_000;
const FAR = sec(T0 + 3650 * DAY);
const HOSTED = newRing();
const PUSH = newRing();
const ENDED = newRing();
const SHORT = newRing();
/** A phone with a Hosted phone grant, in no granted Ring. */
const SOLO = new TestKey();
/** A phone with a Push phone grant. */
const LOW = new TestKey();
/** A phone with a Hosted phone grant that ends before the Hosted Ring grant. */
const EARLY = new TestKey();
/** A phone whose grant has ended. */
const PAST = new TestKey();

let h: Harness;
beforeAll(async () => {
  h = await startHarness({
    env: {
      GRANTS: JSON.stringify({
        rings: {
          [HOSTED.id]: { tier: "hosted", expiresAt: FAR },
          [PUSH.id]: { tier: "push", expiresAt: FAR },
          [ENDED.id]: { tier: "hosted", expiresAt: sec(T0 - DAY) },
          [SHORT.id]: { tier: "hosted", expiresAt: sec(T0 + 2 * DAY) },
        },
        phones: {
          [SOLO.signKey]: { tier: "hosted", expiresAt: sec(T0 + 300 * DAY) },
          [LOW.signKey]: { tier: "push", expiresAt: FAR + 1000 },
          [EARLY.signKey]: { tier: "hosted", expiresAt: sec(T0 + 10 * DAY) },
          [PAST.signKey]: { tier: "hosted", expiresAt: sec(T0 - DAY) },
        },
      }),
    },
  });
});
afterAll(async () => {
  await h?.stop();
});

describe("Ring grants", () => {
  it("every phone that proves membership is entitled: tier, end, blob, routing pass, and no store dates", async () => {
    const second = HOSTED.enroll();
    const deviceToken = newToken();
    const r = await grantRegister(h, HOSTED, T0, { deviceToken });
    expect(r.status).toBe(200);
    expect(r.json).toEqual({
      ref: `grant:ring:${HOSTED.id}`,
      tier: "hosted",
      entitledUntil: FAR,
      pushBlob: expect.stringMatching(/^opb1\./),
      pushBlobExpiresAt: sec(T0 + 30 * DAY),
      hosted: { ringId: HOSTED.id, token: expect.stringMatching(/^oet1\./), expiresAt: sec(T0 + 7 * DAY) },
    });
    expect(await verifyAt(h, r.json.hosted.token, HOSTED, T0, "hosted")).toMatchObject({ ok: true, claims: { purchaseRef: `grant:ring:${HOSTED.id}` } });
    expect((await h.push({ blob: r.json.pushBlob, sealedPayload: "abc" }, T0 + 1000)).status).toBe(200);
    expect(h.fakes.requests.some((q) => q.path === `/apns/3/device/${deviceToken}`)).toBe(true);
    // The Ring's other phone, an Android one: its own blob under the same grant.
    const other = await grantRegister(h, HOSTED, T0, { deviceToken: newToken(), platform: "android", by: second });
    expect(other.json).toMatchObject({ ref: r.json.ref, tier: "hosted" });
    expect((await h.push({ blob: other.json.pushBlob, sealedPayload: "abc" }, T0 + 1000)).status).toBe(200);
    // A Push Ring grant: push, no Hosted time, and without a device token no blob.
    const p = await grantRegister(h, PUSH, T0);
    expect(p.json).toEqual({ ref: `grant:ring:${PUSH.id}`, tier: "push", entitledUntil: FAR, hosted: null });
  });

  it("knowing a granted Ring's id is not enough: a stranger's own Ring, key or chain gets nothing", async () => {
    const stranger = new TestKey();
    // Its own Ring with its own phone, claiming the granted Ring's id.
    const own = new TestRing({ phoneKeys: [stranger] });
    const lie = await h.register({ ringId: HOSTED, platform: "ios", deviceToken: newToken(), proof: { type: "grant" } }, T0, { by: stranger, rosters: own.tokens });
    expect([lie.status, lie.json.error.code]).toEqual([403, "ring_mismatch"]);
    // The real chain, which does not list it.
    const real = await grantRegister(h, HOSTED, T0, { deviceToken: newToken(), by: stranger });
    expect([real.status, real.json.error.code]).toEqual([403, "not_a_member"]);
    // The Ring's Desktop and Daemon are members, but not phones.
    for (const k of [HOSTED.desktop, HOSTED.daemon]) expect((await grantRegister(h, HOSTED, T0, { by: k })).json.error.code).toBe("not_a_member");
  });

  it("a Ring without a grant, and one whose grant has ended, are refused before the chain is verified", async () => {
    for (const ring of [newRing(), ENDED]) {
      const r = await grantRegister(h, ring, T0, { deviceToken: newToken(), rosters: [ring.tokens[0]!, "oro1.garbage.sig", ring.tokens.at(-1)!] });
      expect([r.status, r.json.error.code]).toEqual([402, "subscription_inactive"]);
      // A chain that does not even claim this phone is told nothing about the grant.
      const lie = await grantRegister(h, ring, T0, { deviceToken: newToken(), rosters: ["oro1.garbage.sig"] });
      expect([lie.status, lie.json.error.code]).toEqual([400, "roster_invalid"]);
    }
  });

  it("nothing outlives the grant: the pass and the blob end with it, and so does push", async () => {
    const r = await grantRegister(h, SHORT, T0, { deviceToken: newToken() });
    expect(r.json).toMatchObject({ entitledUntil: sec(T0 + 2 * DAY), pushBlobExpiresAt: sec(T0 + 2 * DAY), hosted: { expiresAt: sec(T0 + 2 * DAY) } });
    expect((await h.push({ blob: r.json.pushBlob, sealedPayload: "abc" }, T0 + DAY)).status).toBe(200);
    expect((await renew(h, SHORT, r.json.hosted.token, T0 + 3 * DAY)).status).toBe(402);
    expect((await h.push({ blob: r.json.pushBlob, sealedPayload: "abc" }, T0 + 3 * DAY)).status).toBe(403);
    expect((await grantRegister(h, SHORT, T0 + 3 * DAY)).status).toBe(402);
  });

  it("a phone removed from the Ring is refused for registration, and its old blob stops once a current phone registers", async () => {
    const ring = HOSTED;
    const leaves = ring.enroll();
    const a = await grantRegister(h, ring, T0 + MIN, { deviceToken: newToken(), by: leaves });
    expect(a.status).toBe(200);
    expect((await h.push({ blob: a.json.pushBlob, sealedPayload: "abc" }, T0 + MIN)).status).toBe(200);
    const old = [...ring.tokens];
    ring.remove(leaves);
    // Until a current phone registers, the gateway has not seen the removal (ADR-0010).
    expect((await h.push({ blob: a.json.pushBlob, sealedPayload: "abc" }, T0 + MIN)).status).toBe(200);
    // A current phone registers, here with a purchase of its own: the pin has the removal, and the
    // removed phone's blob stops although nobody touched the grant's record.
    expect((await appleRegister(h, ring, T0 + 2 * MIN)).r.status).toBe(200);
    const blob = await h.push({ blob: a.json.pushBlob, sealedPayload: "abc" }, T0 + 2 * MIN);
    expect([blob.status, blob.json.error.code]).toEqual([403, "not_a_member"]);
    // The next registration under the grant drops the removed key from the record as well.
    expect((await grantRegister(h, ring, T0 + 2 * MIN, { deviceToken: newToken() })).status).toBe(200);
    expect((await h.push({ blob: a.json.pushBlob, sealedPayload: "abc" }, T0 + 2 * MIN)).json.error.code).toBe("phone_not_registered");
    const stale = await grantRegister(h, ring, T0 + 3 * MIN, { deviceToken: newToken(), by: leaves, rosters: old });
    expect([stale.status, stale.json.error.code]).toEqual([409, "roster_stale"]);
    expect(stale.json.error.pinned).toEqual({ version: ring.version, hash: ring.headHash });
    const current = await grantRegister(h, ring, T0 + 3 * MIN, { deviceToken: newToken(), by: leaves });
    expect([current.status, current.json.error.code]).toEqual([403, "not_a_member"]);
  });
});

describe("phone grants", () => {
  it("one phone, by its key, in whichever Ring it is; its Hosted time goes to the Ring it is first used in", async () => {
    const first = new TestRing({ phoneKeys: [SOLO] });
    const friend = first.enroll();
    const deviceToken = newToken();
    const r = await grantRegister(h, first, T0, { deviceToken, by: SOLO });
    expect(r.json).toEqual({
      ref: `grant:phone:${SOLO.signKey}`,
      tier: "hosted",
      entitledUntil: sec(T0 + 300 * DAY),
      pushBlob: expect.stringMatching(/^opb1\./),
      pushBlobExpiresAt: sec(T0 + 30 * DAY),
      hosted: { ringId: first.id, token: expect.any(String), expiresAt: sec(T0 + 7 * DAY) },
    });
    expect((await h.push({ blob: r.json.pushBlob, sealedPayload: "abc" }, T0)).status).toBe(200);
    // The grant names the phone, not the Ring: another phone of that Ring has nothing of its own.
    const other = await grantRegister(h, first, T0, { deviceToken: newToken(), by: friend });
    expect([other.status, other.json.error.code]).toEqual([402, "subscription_inactive"]);
    // But any phone of the Ring renews the Ring's pass with the pass, and gets no blob for it.
    const renewed = await renew(h, first, r.json.hosted.token, T0 + 6 * DAY, { by: friend, deviceToken: newToken() });
    expect(renewed.json).toEqual({ hosted: { ringId: first.id, token: expect.any(String), expiresAt: sec(T0 + 13 * DAY) } });
    // The phone joins another Ring: push at once, no Hosted time there. Another Ring needs another grant.
    const second = new TestRing({ phoneKeys: [SOLO] });
    const moved = await grantRegister(h, second, T0 + DAY, { deviceToken: newToken(), by: SOLO });
    expect(moved.json).toMatchObject({ tier: "hosted", pushBlob: expect.any(String), hosted: null });
    expect((await h.push({ blob: moved.json.pushBlob, sealedPayload: "abc" }, T0 + DAY)).status).toBe(200);
    const stolen = await renew(h, second, r.json.hosted.token, T0 + DAY, { by: SOLO });
    expect([stolen.status, stolen.json.error.code]).toEqual([403, "ring_mismatch"]);
    // Back in the first Ring it is still that Ring's.
    expect((await grantRegister(h, first, T0 + 2 * DAY, { by: SOLO })).json.hosted).toMatchObject({ ringId: first.id });
  });

  it("phone grant plus Ring grant: the better active one counts (hosted over push, then the later end)", async () => {
    // A Push phone grant in a Hosted Ring: the Ring grant is the phone's entitlement.
    HOSTED.enroll(LOW);
    const a = await grantRegister(h, HOSTED, T0 + 10 * MIN, { deviceToken: newToken(), by: LOW });
    expect(a.json).toMatchObject({ ref: `grant:ring:${HOSTED.id}`, tier: "hosted", entitledUntil: FAR, hosted: { ringId: HOSTED.id } });
    // The same phone in a Push Ring: both push, the phone grant ends later.
    PUSH.enroll(LOW);
    const b = await grantRegister(h, PUSH, T0 + 10 * MIN, { deviceToken: newToken(), by: LOW });
    expect(b.json).toMatchObject({ ref: `grant:phone:${LOW.signKey}`, tier: "push", entitledUntil: FAR + 1000, hosted: null });
    // A Hosted phone grant in a Push Ring: the phone grant, and it brings the Ring Hosted time.
    PUSH.enroll(SOLO);
    const c = await grantRegister(h, PUSH, T0 + 10 * MIN, { by: SOLO });
    expect(c.json).toMatchObject({ ref: `grant:phone:${SOLO.signKey}`, tier: "hosted" });
    // Two Hosted grants: the later end is the phone's; the earlier phone grant is not spent on a Ring
    // that has its own Hosted grant.
    HOSTED.enroll(EARLY);
    const d = await grantRegister(h, HOSTED, T0 + 10 * MIN, { deviceToken: newToken(), by: EARLY });
    expect(d.json).toMatchObject({ ref: `grant:ring:${HOSTED.id}`, entitledUntil: FAR });
    const fresh = new TestRing({ phoneKeys: [EARLY] });
    expect((await grantRegister(h, fresh, T0 + 11 * MIN, { by: EARLY })).json).toMatchObject({ ref: `grant:phone:${EARLY.signKey}`, hosted: { ringId: fresh.id, expiresAt: sec(T0 + 11 * MIN + 7 * DAY) } });
  });

  it("an expired phone grant does not mask an active Ring grant, and alone it is refused", async () => {
    HOSTED.enroll(PAST);
    const r = await grantRegister(h, HOSTED, T0 + 20 * MIN, { deviceToken: newToken(), by: PAST });
    expect(r.json).toMatchObject({ ref: `grant:ring:${HOSTED.id}`, tier: "hosted" });
    const alone = new TestRing({ phoneKeys: [PAST] });
    expect((await grantRegister(h, alone, T0 + 20 * MIN, { by: PAST })).status).toBe(402);
    // A grant that ends later: after its end the phone falls back to what is still active.
    expect((await grantRegister(h, new TestRing({ phoneKeys: [EARLY] }), T0 + 11 * DAY, { by: EARLY })).status).toBe(402);
  });

  it("a store proof and a grant are separate entitlements of one phone", async () => {
    const ring = new TestRing({ phoneKeys: [LOW] });
    const bought = await appleRegister(h, ring, T0 + 30 * MIN, { by: LOW });
    expect(bought.r.json).toMatchObject({ ref: `ios:${bought.otid}`, tier: "push" });
    const granted = await grantRegister(h, ring, T0 + 30 * MIN, { deviceToken: bought.deviceToken, by: LOW });
    expect(granted.json.ref).toBe(`grant:phone:${LOW.signKey}`);
    for (const blob of [bought.r.json.pushBlob, granted.json.pushBlob]) expect((await h.push({ blob, sealedPayload: payload() }, T0 + 30 * MIN)).status).toBe(200);
  });
});

describe("GRANTS is read on every registration and every push", () => {
  // The same gateway before and after a deployment that removes its grants: the same keys and the same
  // storage. On memory both run at once on one store; on workerd and Deno the second starts on the
  // first one's storage directory after the first stopped.
  it("removing a grant stops registration, push and renewal at once, without waiting for any reconcile", async () => {
    const ring = newRing();
    const phone = new TestKey();
    const solo = new TestRing({ phoneKeys: [phone] });
    const grants = (on: boolean) => ({
      GRANTS: on ? JSON.stringify({ rings: { [ring.id]: { tier: "hosted", expiresAt: FAR } }, phones: { [phone.signKey]: { tier: "push", expiresAt: FAR } } }) : "",
    });
    const memory = targetFromEnv() === "memory";
    const store = new MemoryStore();
    const dir = memory ? undefined : mkdtempSync(path.join(tmpdir(), "push-gateway-grants-"));
    const shared = memory ? { wrapStore: () => store } : { persistTo: dir! };
    const one = await startHarness({ env: grants(true), ...shared });
    const keys = { ENTITLEMENT_SIGNING_JWK: one.env.ENTITLEMENT_SIGNING_JWK, PUSH_BLOB_KEYS: one.env.PUSH_BLOB_KEYS };
    let two: Harness | undefined;
    try {
      const r = await grantRegister(one, ring, T0, { deviceToken: newToken() });
      const p = await grantRegister(one, solo, T0, { deviceToken: newToken(), by: phone });
      expect([r.status, p.status]).toEqual([200, 200]);
      for (const blob of [r.json.pushBlob, p.json.pushBlob]) expect((await one.push({ blob, sealedPayload: "abc" }, T0 + 1000)).status).toBe(200);
      if (!memory) await one.stop();
      two = await startHarness({ env: { ...keys, ...grants(false) }, ...shared });
      for (const blob of [r.json.pushBlob, p.json.pushBlob]) {
        // No reconcile interval: the grant is gone from the configuration, the very next push is refused.
        const stopped = await two.push({ blob, sealedPayload: "abc" }, T0 + 2000);
        expect([stopped.status, stopped.json.error.code]).toEqual([402, "subscription_inactive"]);
      }
      expect((await grantRegister(two, ring, T0 + MIN, { deviceToken: newToken() })).status).toBe(402);
      expect((await renew(two, ring, r.json.hosted.token, T0 + MIN)).status).toBe(402);
      // The pass already on a Relay verifies until its own expiry: at most 7 days (ADR-0010).
      expect((await verifyAt(two, r.json.hosted.token, ring, T0 + 6 * DAY, "hosted")).ok).toBe(true);
      // Memory: the gateway that still has the grant keeps pushing on the same store.
      if (memory) expect((await one.push({ blob: r.json.pushBlob, sealedPayload: "abc" }, T0 + 3000)).status).toBe(200);
    } finally {
      if (memory) await one.stop();
      await two?.stop();
      if (dir) rmSync(dir, { recursive: true, force: true });
    }
  });
});
