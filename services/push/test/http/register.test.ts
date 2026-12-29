// POST /v2/register: the signed request, the store proofs, and what a registration returns.
import { describe, expect, it } from "vitest";
import { DAY, HOSTED_PRODUCT, newRing, newToken, PUSH_PRODUCT, T0 } from "../harness.ts";
import { makeChain, makeRoot, signJws, transactionPayload } from "../fakes/storekit.ts";
import { registerBody, TestKey } from "../ring.ts";
import { appleRegister, grantRegister, notify, payload, playRegister, sec, useHarness, verifyAt } from "./helpers.ts";

const H = useHarness();
const MIN = 60_000;

describe("POST /v2/register: store proofs", () => {
  it("appstore: a valid proof returns the phone's entitlement, a blob, and a routing pass only for a Hosted purchase", async () => {
    const h = H();
    const ring = newRing();
    const { r, otid } = await appleRegister(h, ring, T0);
    expect(r.status).toBe(200);
    expect(r.json).toEqual({
      ref: `ios:${otid}`,
      tier: "push",
      entitledUntil: sec(T0 + 30 * DAY),
      pushBlob: expect.stringMatching(/^opb1\./),
      pushBlobExpiresAt: sec(T0 + 30 * DAY),
      hosted: null,
      subscription: { expiresAt: sec(T0 + 30 * DAY), autoRenew: true },
    });

    const ring2 = newRing();
    const hosted = await appleRegister(h, ring2, T0, { sub: { expiresDate: T0 + 365 * DAY, productId: HOSTED_PRODUCT } });
    expect(hosted.r.status).toBe(200);
    // Three different dates: the entitlement (a year), the blob (30 days), the routing pass (7 days).
    expect(hosted.r.json).toMatchObject({
      tier: "hosted",
      entitledUntil: sec(T0 + 365 * DAY),
      pushBlobExpiresAt: sec(T0 + 30 * DAY),
      hosted: { ringId: ring2.id, expiresAt: sec(T0 + 7 * DAY) },
    });
    const v = await verifyAt(h, hosted.r.json.hosted.token, ring2, T0, "hosted");
    expect(v).toMatchObject({ ok: true, claims: { ringId: ring2.id, tier: "hosted", purchaseRef: `ios:${hosted.otid}`, expiresAt: sec(T0 + 7 * DAY) } });
    expect(await verifyAt(h, hosted.r.json.hosted.token, ring2, T0 + 7 * DAY)).toEqual({ ok: false, code: "expired" });
    // A pass never outlives the purchase.
    const short = await appleRegister(h, newRing(), T0, { sub: { expiresDate: T0 + 2 * DAY, productId: HOSTED_PRODUCT } });
    expect(short.r.json).toMatchObject({ entitledUntil: sec(T0 + 2 * DAY), pushBlobExpiresAt: sec(T0 + 2 * DAY), hosted: { expiresAt: sec(T0 + 2 * DAY) } });
  });

  it("appstore: forged signature / foreign root / wrong bundle → 401 proof_invalid", async () => {
    const h = H();
    const ring = newRing();
    const { signedTransaction } = await h.apple({ expiresDate: T0 + 30 * DAY }, T0);
    const [hd, , sig] = signedTransaction.split(".");
    const other = (await h.apple({ expiresDate: T0 + 30 * DAY }, T0)).signedTransaction.split(".")[1];
    const foreign = await signJws(
      await makeChain(await makeRoot()),
      transactionPayload({ originalTransactionId: "1", productId: "x", bundleId: "com.ottiri.app", expiresDate: T0 + DAY, signedDate: T0 }),
    );
    const wrongBundle = await signJws(
      h.chain,
      transactionPayload({ originalTransactionId: "2", productId: "x", bundleId: "com.example.other", expiresDate: T0 + DAY, signedDate: T0 }),
    );
    for (const jws of [`${hd}.${other}.${sig}`, foreign, wrongBundle, "not-a-jws"]) {
      const r = await h.register({ ringId: ring, platform: "ios", deviceToken: newToken(), proof: { type: "appstore", signedTransaction: jws } }, T0);
      expect(r.status, jws.slice(0, 20)).toBe(401);
      expect(r.json.error.code).toBe("proof_invalid");
    }
  });

  it("the store must be the phone's own: an App Store proof registers iOS only, a Play proof Android only", async () => {
    const h = H();
    const apple = await appleRegister(h, newRing(), T0, { platform: "android" });
    expect([apple.r.status, apple.r.json.error.code]).toEqual([403, "platform_mismatch"]);
    // Refused before the store is asked.
    expect(h.fakes.of(`/appstore/inApps/v1/subscriptions/${apple.otid}`)).toHaveLength(0);
    const token = h.playSub({});
    const play = await h.register({ ringId: newRing(), platform: "ios", deviceToken: newToken(), proof: { type: "play", purchaseToken: token } }, T0);
    expect([play.status, play.json.error.code]).toEqual([403, "platform_mismatch"]);
    expect(h.fakes.of("/play/").filter((c) => c.path.endsWith(`/tokens/${token}`))).toHaveLength(0);
    // The matching platforms register.
    expect((await appleRegister(h, newRing(), T0, { platform: "ios" })).r.status).toBe(200);
    expect((await playRegister(h, newRing(), token, T0)).status).toBe(200);
  });

  it("free trial, cancelled before expiry: both count until the store's expiry", async () => {
    const h = H();
    // A trial is an active subscription like any other to both stores' status APIs.
    const trial = await appleRegister(h, newRing(), T0, { sub: { expiresDate: T0 + 7 * DAY, productId: HOSTED_PRODUCT } });
    expect(trial.r.json).toMatchObject({ tier: "hosted", entitledUntil: sec(T0 + 7 * DAY), hosted: { expiresAt: sec(T0 + 7 * DAY) } });
    const cancelled = await appleRegister(h, newRing(), T0, { sub: { expiresDate: T0 + 20 * DAY, autoRenewStatus: 0 } });
    expect(cancelled.r.json.subscription).toEqual({ expiresAt: sec(T0 + 20 * DAY), autoRenew: false });
    const exp = T0 + 30 * DAY;
    const line = (autoRenewEnabled: boolean) => [{ productId: PUSH_PRODUCT, expiryTime: new Date(exp).toISOString(), autoRenewingPlan: { autoRenewEnabled } }];
    const playOn = await playRegister(h, newRing(), h.playSub({ lineItems: line(true) }), T0);
    expect(playOn.json.subscription).toEqual({ expiresAt: sec(exp), autoRenew: true });
    const playOff = await playRegister(h, newRing(), h.playSub({ subscriptionState: "SUBSCRIPTION_STATE_CANCELED", lineItems: line(false) }), T0);
    expect(playOff.status).toBe(200);
    expect(playOff.json.subscription).toEqual({ expiresAt: sec(exp), autoRenew: false });
  });

  it("without deviceToken: the entitlement and the routing pass, no pushBlob, and no phone entry", async () => {
    const h = H();
    const ring = newRing();
    const ios = await appleRegister(h, ring, T0, { deviceToken: null, sub: { expiresDate: T0 + 30 * DAY, productId: HOSTED_PRODUCT } });
    expect(ios.r.status).toBe(200);
    expect(ios.r.json).not.toHaveProperty("pushBlob");
    expect(ios.r.json).not.toHaveProperty("pushBlobExpiresAt");
    expect(ios.r.json).toMatchObject({ tier: "hosted", hosted: { expiresAt: sec(T0 + 7 * DAY) } });
    const play = await playRegister(h, newRing(), h.playSub({}), T0, null);
    expect(play.status).toBe(200);
    expect(play.json).not.toHaveProperty("pushBlob");
    // With a deviceToken the blob is there, and a later registration without one does not clear it.
    const withBlob = await appleRegister(h, ring, T0 + MIN, { otid: ios.otid, sub: { expiresDate: T0 + 30 * DAY, productId: HOSTED_PRODUCT } });
    expect(withBlob.r.json.pushBlob).toMatch(/^opb1\./);
    expect((await appleRegister(h, ring, T0 + 2 * MIN, { otid: ios.otid, deviceToken: null, sub: { expiresDate: T0 + 30 * DAY, productId: HOSTED_PRODUCT } })).r.status).toBe(200);
    expect((await h.push({ blob: withBlob.r.json.pushBlob, sealedPayload: payload() }, T0 + 3 * MIN)).status).toBe(200);
  });

  it("a registration whose store read is older than the stored status reports the stored expiry and auto-renewal together", async () => {
    const h = H();
    const ring = newRing();
    const otid = String(3_000_000_000_000 + Math.floor(Math.random() * 1e9));
    const renewing = { status: 1, productId: PUSH_PRODUCT, expiresDate: T0 + 30 * DAY, autoRenewStatus: 1 as const };
    const cancelled = { status: 1, productId: PUSH_PRODUCT, expiresDate: T0 + 20 * DAY, autoRenewStatus: 0 as const };
    // A: its status read (at T0) is held while B reads a newer status (at T0 + 1 s) and stores it.
    const a = await h.apple(renewing, T0, otid);
    const held = h.fakes.hold((r) => r.method === "GET" && r.path.includes(`/inApps/v1/subscriptions/${otid}`));
    const pa = h.register({ ringId: ring, platform: "ios", proof: { type: "appstore", signedTransaction: a.signedTransaction } }, T0);
    await held.reached;
    h.fakes.appstore.set(otid, cancelled);
    const b = await h.register({ ringId: ring, platform: "ios", proof: { type: "appstore", signedTransaction: a.signedTransaction } }, T0 + 1000);
    expect(b.json.subscription).toEqual({ expiresAt: sec(T0 + 20 * DAY), autoRenew: false });
    // A's read happens after release but carries its older version (T0) and the renewing answer.
    h.fakes.appstore.set(otid, renewing);
    held.release();
    const ra = await pa;
    expect(ra.status).toBe(200);
    expect(ra.json.subscription).toEqual({ expiresAt: sec(T0 + 20 * DAY), autoRenew: false });
    expect(ra.json.entitledUntil).toBe(sec(T0 + 20 * DAY));
  });
});

describe("POST /v2/register: the signed request", () => {
  it("only a signed request on this route registers", async () => {
    const h = H();
    const ring = newRing();
    const v1 = await h.call("POST", "/v1/register", { ringId: ring.id, platform: "ios", proof: { type: "grant", claim: "A".repeat(43) } }, T0);
    expect([v1.status, v1.json.error.code]).toEqual([404, "not_found"]);
    // An unsigned body, and an unknown proof type in a signed request.
    expect((await h.call("POST", "/v2/register", { ringId: ring.id, platform: "ios", proof: { type: "grant" } }, T0)).status).toBe(400);
    const { r } = await appleRegister(h, ring, T0, { sub: { productId: HOSTED_PRODUCT, expiresDate: T0 + 30 * DAY } });
    const old = await h.register({ ringId: ring, platform: "ios", deviceToken: newToken(), proof: { type: "entitlement", token: r.json.hosted.token } }, T0);
    expect([old.status, old.json.error.code]).toEqual([400, "bad_request"]);
    expect((await h.call("GET", "/v2/register", undefined, T0)).status).toBe(404);
  });

  it("a body that is not exactly the envelope is a bad request", async () => {
    const h = H();
    const ring = newRing();
    const g = registerBody({ ringId: ring, platform: "ios", at: sec(T0), proof: { type: "grant" } }, ring.phone, ring.tokens);
    const bodies: unknown[] = [
      "{not json",
      "[]",
      `{"request":"${g.request}","request":"${g.request}","signKey":"${g.signKey}","sig":"${g.sig}","rosters":["x"]}`,
      { ...g, extra: 1 },
      { request: g.request, signKey: g.signKey, sig: g.sig },
      { ...g, signKey: "short" },
      { ...g, signKey: "A".repeat(43) /* a small-order point */ },
      { ...g, sig: g.sig.slice(2) },
      { ...g, sig: `${g.sig}=` },
      { ...g, rosters: [] },
      { ...g, rosters: "oro1.a.b" },
      { ...g, rosters: [1] },
      { ...g, rosters: Array(4097).fill("x") },
      { ...g, request: "" },
      { ...g, request: `${g.request}=` },
      { ...g, request: `${g.request.slice(0, -1)}+` },
      { ...g, request: "A".repeat(32 * 1024 + 4) },
      // Non-canonical base64url: unused trailing bits set.
      { ...g, request: "e30B" + "B" },
      // Bytes that are not UTF-8.
      { ...g, request: Buffer.from([0x7b, 0xff, 0x7d]).toString("base64url") },
    ];
    for (const body of bodies) {
      const r = await h.call("POST", "/v2/register", body, T0);
      expect([r.status, r.json.error.code], JSON.stringify(body).slice(0, 80)).toEqual([400, "bad_request"]);
    }
  });

  it("a request with a wrong, unknown, missing or repeated field is a bad request, also when it is signed correctly", async () => {
    const h = H();
    const ring = newRing();
    const answer = async (json: string) => {
      const request = Buffer.from(json).toString("base64url");
      const sig = Buffer.from(ring.phone.sign(`ottiri-gateway-register-v2\n${request}`)).toString("base64url");
      const r = await h.call("POST", "/v2/register", { request, signKey: ring.phone.signKey, sig, rosters: ring.tokens }, T0);
      return [r.status, r.json.error.code];
    };
    const base = { v: 2, ringId: ring.id, platform: "ios", at: sec(T0), proof: { type: "grant" } };
    // Well formed, it is read to its end: this phone just has no grant.
    expect(await answer(JSON.stringify(base))).toEqual([402, "subscription_inactive"]);
    const text = (at: string | number, rest = "", proof = '{"type":"grant"}') => `{"v":2,"ringId":"${ring.id}","platform":"ios"${rest},"at":${at},"proof":${proof}}`;
    const fields: Record<string, unknown>[] = [
      { v: 1 },
      { v: "2" },
      { extra: true },
      { ringId: "short" },
      { ringId: `${ring.id}A` },
      { platform: "windows" },
      { at: String(sec(T0)) },
      { deviceToken: "" },
      { deviceToken: "has space" },
      { deviceToken: 42 },
      { deviceToken: null },
      { deviceToken: "x".repeat(4097) },
      { apnsEnv: "production" },
      { deviceToken: "t", apnsEnv: "staging" },
      { platform: "android", deviceToken: "t", apnsEnv: "development" },
      { proof: undefined },
      { proof: { type: "paypal" } },
      { proof: { type: "entitlement", token: "oet1.a.b" } },
      { proof: { type: "grant", claim: "A".repeat(43) } },
      { proof: { type: "appstore" } },
      { proof: { type: "appstore", signedTransaction: "x".repeat(16 * 1024 + 1) } },
      { platform: "android", proof: { type: "play", purchaseToken: "has space" } },
      { proof: { type: "hosted" } },
      { proof: { type: "hosted", token: 7 } },
    ];
    const requests = [
      ...fields.map((f) => JSON.stringify({ ...base, ...f })),
      text(sec(T0), ',"platform":"android"'),
      text(sec(T0), "", '{"type":"grant","type":"hosted"}'),
      text(`${sec(T0)}.5`),
      text("1e9"),
      text(-1),
      text("9007199254740993"),
      "[]",
      "\uFEFF" + JSON.stringify(base),
    ];
    for (const json of requests) expect(await answer(json), json.slice(0, 160)).toEqual([400, "bad_request"]);
  });

  it("the signature must be the signKey's over the exact request string", async () => {
    const h = H();
    const ring = newRing();
    const other = new TestKey();
    const { signedTransaction, otid } = await h.apple({ expiresDate: T0 + 30 * DAY }, T0);
    const fields = { ringId: ring, platform: "ios", deviceToken: newToken(), at: sec(T0), proof: { type: "appstore", signedTransaction } };
    const good = registerBody(fields, ring.phone, ring.tokens);
    const post = (body: unknown) => h.call("POST", "/v2/register", body, T0);
    // Signed by another key but claiming the phone's; the phone's signature under another key.
    const cases = [
      { ...good, sig: registerBody(fields, other, ring.tokens).sig },
      { ...good, signKey: other.signKey },
      // The request changed after signing: platform, proof, device token, Ring, time.
      { ...good, request: registerBody({ ...fields, platform: "android" }, other, []).request },
      { ...good, request: registerBody({ ...fields, proof: { type: "grant" } }, other, []).request },
      { ...good, request: registerBody({ ...fields, deviceToken: newToken() }, other, []).request },
      { ...good, request: registerBody({ ...fields, ringId: newRing() }, other, []).request },
      { ...good, request: registerBody({ ...fields, at: sec(T0) + 1 }, other, []).request },
      // The same JSON re-encoded with a space: other bytes.
      { ...good, request: Buffer.from(` ${Buffer.from(good.request, "base64url").toString()}`).toString("base64url") },
    ];
    for (const c of cases) {
      const r = await post(c);
      expect([r.status, r.json.error.code]).toEqual([401, "signature_invalid"]);
    }
    expect(h.fakes.requests.filter((q) => q.path.endsWith(`/inApps/v1/subscriptions/${otid}`))).toHaveLength(0);
    expect((await post(good)).status).toBe(200);
  });

  it("`at` must be within 5 minutes of the gateway's clock, either way", async () => {
    const h = H();
    for (const [skew, status] of [[-5 * MIN, 200], [5 * MIN, 200], [-5 * MIN - 1000, 401], [5 * MIN + 1000, 401], [-DAY, 401]] as const) {
      const ring = newRing();
      const r = await appleRegister(h, ring, T0, { at: sec(T0 + skew) });
      expect(r.r.status, String(skew)).toBe(status);
      if (status === 401) expect(r.r.json.error.code).toBe("request_expired");
    }
    // To the millisecond of the gateway's clock.
    const late = await appleRegister(h, newRing(), T0 + 1, { at: sec(T0 - 5 * MIN) });
    expect([late.r.status, late.r.json.error?.code]).toEqual([401, "request_expired"]);
  });

  it("replay and reordering per key: only a newer `at` changes the phone's destination", async () => {
    const h = H();
    const ring = newRing();
    const sub = { expiresDate: T0 + 30 * DAY };
    const first = await appleRegister(h, ring, T0, { sub });
    const second = await appleRegister(h, ring, T0 + 2 * MIN, { sub, otid: first.otid });
    expect([first.r.status, second.r.status]).toEqual([200, 200]);
    // The old destination's blob stopped with the rotation; the new one works.
    const oldBlob = await h.push({ blob: first.r.json.pushBlob, sealedPayload: payload() }, T0 + 2 * MIN);
    expect([oldBlob.status, oldBlob.json.error.code]).toEqual([403, "phone_not_registered"]);
    expect((await h.push({ blob: second.r.json.pushBlob, sealedPayload: payload() }, T0 + 2 * MIN)).status).toBe(200);
    // The first request replayed inside its window (same `at`, old token), and a reordered one in between.
    const replay = await appleRegister(h, ring, T0 + 3 * MIN, { sub, otid: first.otid, deviceToken: first.deviceToken, at: sec(T0) });
    expect([replay.r.status, replay.r.json.error.code]).toEqual([409, "registration_superseded"]);
    const reordered = await appleRegister(h, ring, T0 + 3 * MIN, { sub, otid: first.otid, at: sec(T0 + MIN) });
    expect([reordered.r.status, reordered.r.json.error.code]).toEqual([409, "registration_superseded"]);
    const sameSecond = await appleRegister(h, ring, T0 + 3 * MIN, { sub, otid: first.otid, at: sec(T0 + 2 * MIN) });
    expect([sameSecond.r.status, sameSecond.r.json.error?.code]).toEqual([409, "registration_superseded"]);
    expect((await h.push({ blob: second.r.json.pushBlob, sealedPayload: payload() }, T0 + 3 * MIN)).status).toBe(200);
    // The exact newest request again is answered again, with a blob that works.
    const again = await appleRegister(h, ring, T0 + 3 * MIN, { sub, otid: first.otid, deviceToken: second.deviceToken, at: sec(T0 + 2 * MIN) });
    expect(again.r.status).toBe(200);
    expect((await h.push({ blob: again.r.json.pushBlob, sealedPayload: payload() }, T0 + 3 * MIN)).status).toBe(200);
    // Another phone of the Ring is another key: its own order.
    const other = ring.enroll();
    expect((await appleRegister(h, ring, T0 + 3 * MIN, { sub, otid: first.otid, by: other, at: sec(T0) })).r.status).toBe(200);
  });

  it("ordering is authoritative: after the same destination is registered again, a delayed older request for another one cannot win", async () => {
    const h = H();
    const ring = newRing();
    const sub = { expiresDate: T0 + 30 * DAY };
    // X at t=0, Y at t=10, Y again at t=30; then the delayed, validly signed X request of t=20.
    const x = await appleRegister(h, ring, T0, { sub });
    const y = await appleRegister(h, ring, T0 + 10_000, { sub, otid: x.otid });
    const again = await appleRegister(h, ring, T0 + 30_000, { sub, otid: x.otid, deviceToken: y.deviceToken });
    expect([x.r.status, y.r.status, again.r.status]).toEqual([200, 200, 200]);
    const delayed = await appleRegister(h, ring, T0 + 31_000, { sub, otid: x.otid, deviceToken: x.deviceToken, at: sec(T0 + 20_000) });
    expect([delayed.r.status, delayed.r.json.error.code]).toEqual([409, "registration_superseded"]);
    expect((await h.push({ blob: again.r.json.pushBlob, sealedPayload: payload() }, T0 + 32_000)).status).toBe(200);
    expect((await h.push({ blob: x.r.json.pushBlob, sealedPayload: payload() }, T0 + 32_000)).json.error.code).toBe("phone_not_registered");
    expect(h.fakes.of(`/apns/3/device/${x.deviceToken}`)).toHaveLength(0);
  });

  it("an older store status never replaces a newer one the gateway accepted, even when the newer one changed nothing", async () => {
    const h = H();
    const ring = newRing();
    const sub = { expiresDate: T0 + 30 * DAY };
    const a = await appleRegister(h, ring, T0, { sub });
    // Read "active" again at t=30 s: nothing but the status version differs.
    expect((await appleRegister(h, ring, T0 + 30_000, { sub, otid: a.otid, deviceToken: a.deviceToken })).r.status).toBe(200);
    // An EXPIRED event signed at t=20 s arrives afterwards: it is older than what the gateway read at t=30 s.
    expect((await notify(h, a.otid, "EXPIRED", T0 + 40_000, { expiresDate: sub.expiresDate, signedDate: T0 + 20_000, subtype: "VOLUNTARY" })).status).toBe(200);
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 41_000)).status).toBe(200);
  });

  it("a newer refund is kept even when the stored status had already ended: a slower, older \"active\" read cannot win after it", async () => {
    const h = H();
    const ring = newRing();
    const HOUR = 3600_000;
    // The record holds a period that has since run out (nobody told the gateway).
    const a = await appleRegister(h, ring, T0, { sub: { expiresDate: T0 + HOUR } });
    const later = T0 + 2 * HOUR;
    // A request reads the store at later + 30 s: the renewed purchase was refunded. It is refused.
    h.fakes.appstore.set(a.otid, { status: 5, productId: PUSH_PRODUCT, expiresDate: later + 30 * DAY });
    const refunded = await h.register({ ringId: ring, platform: "ios", proof: { type: "appstore", signedTransaction: a.signedTransaction } }, later + 30_000);
    expect(refunded.status).toBe(402);
    // A slower request that read "active" 10 s earlier arrives at the record afterwards.
    h.fakes.appstore.set(a.otid, { status: 1, productId: PUSH_PRODUCT, expiresDate: later + 30 * DAY });
    const slow = await h.register({ ringId: ring, platform: "ios", deviceToken: newToken(), proof: { type: "appstore", signedTransaction: a.signedTransaction } }, later + 20_000);
    expect([slow.status, slow.json.error?.code]).toEqual([402, "subscription_inactive"]);
    expect(slow.json.pushBlob).toBeUndefined();
    // A purchase the gateway has never seen still creates nothing.
    if (h.store) {
      const before = h.store.writes;
      expect((await appleRegister(h, newRing(), T0, { sub: { status: 5, expiresDate: T0 + DAY } })).r.status).toBe(402);
      expect(h.store.writes).toBe(before);
    }
  });

  it("a request without entitlement fails before any chain work and writes nothing", async () => {
    const h = H();
    const ring = newRing();
    const before = h.store?.writes;
    // No grant, and a chain that would be refused: the answer is 402, not a Roster error.
    const garbage = [ring.tokens[0]!, "oro1.AAAA.BBBB", ring.tokens.at(-1)!];
    const grant = await grantRegister(h, ring, T0, { deviceToken: newToken(), rosters: garbage });
    expect([grant.status, grant.json.error.code]).toEqual([402, "subscription_inactive"]);
    const lapsed = await appleRegister(h, ring, T0, { sub: { status: 2, expiresDate: T0 - DAY }, rosters: garbage });
    expect([lapsed.r.status, lapsed.r.json.error.code]).toEqual([402, "subscription_inactive"]);
    const play = await playRegister(h, ring, h.playSub({ subscriptionState: "SUBSCRIPTION_STATE_EXPIRED", expiresAt: T0 - DAY }), T0, newToken(), { rosters: garbage });
    expect(play.status).toBe(402);
    // An entitled request with that chain gets the Roster error, and still writes nothing.
    const entitled = await appleRegister(h, ring, T0, { rosters: garbage });
    expect([entitled.r.status, entitled.r.json.error.code]).toEqual([400, "roster_invalid"]);
    const token = h.playSub({ expiresAt: T0 + 20 * DAY });
    expect((await playRegister(h, ring, token, T0, newToken(), { by: ring.desktop })).json.error.code).toBe("not_a_member");
    if (h.store) expect(h.store.writes).toBe(before);
    // Nothing was kept: the same phone and purchase register normally afterwards.
    expect((await playRegister(h, ring, token, T0)).status).toBe(200);
  });

  it("GET /v1/keys lists the key that signs routing passes; GET /healthz", async () => {
    const h = H();
    const keys = await h.call("GET", "/v1/keys", undefined, T0);
    expect(keys.json.keys).toEqual([{ kid: expect.any(String), alg: "Ed25519", x: JSON.parse(h.env.ENTITLEMENT_SIGNING_JWK!).x }]);
    expect((await h.call("GET", "/healthz", undefined, T0)).status).toBe(200);
  });
});
