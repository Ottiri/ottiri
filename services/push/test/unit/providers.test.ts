// APNs, FCM, Google OAuth, Play and the App Store Server API clients against the in-process fakes.
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { webcrypto } from "node:crypto";
import { ApnsSender } from "../../core/apns.ts";
import { AppStoreApi, type AppleConfig } from "../../core/appstore.ts";
import { b64decode, fromB64u, utf8 } from "../../core/b64.ts";
import { FcmSender } from "../../core/fcm.ts";
import { GoogleAuth, parseServiceAccount } from "../../core/google-oauth.ts";
import { commitLineage, hashToken, mapPlayStatus, PlayApi, playAckProduct, resolveLineage } from "../../core/play.ts";
import { MemoryStore } from "../../core/store-memory.ts";
import { GatewayError } from "../../core/errors.ts";
import { es256P8, rsaServiceAccount } from "../fakes/keys.ts";
import { Fakes } from "../fakes/server.ts";
import { makeChain, makeRoot, rootB64 } from "../fakes/storekit.ts";

const NOW = Date.UTC(2026, 9, 5, 10);
const DAY = 86400_000;
let fakes: Fakes;
let apnsKey: Awaited<ReturnType<typeof es256P8>>;
let sa: Awaited<ReturnType<typeof rsaServiceAccount>>;
let rootDer: Uint8Array<ArrayBuffer>;

beforeAll(async () => {
  const root = await makeRoot();
  fakes = new Fakes(await makeChain(root), "com.ottiri.app");
  await fakes.start();
  rootDer = b64decode(rootB64(root.cert));
  apnsKey = await es256P8();
  sa = await rsaServiceAccount(`${fakes.url}/oauth/token`);
});
afterAll(() => fakes.stop());

const jwtParts = (jwt: string) => jwt.split(".").map((p, i) => (i < 2 ? JSON.parse(Buffer.from(p, "base64url").toString()) : p));

async function verifyEs256(jwt: string, key: CryptoKey) {
  const [h, p, s] = jwt.split(".");
  return webcrypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, key, fromB64u(s!), utf8(`${h}.${p}`));
}

describe("APNs", () => {
  const sender = () =>
    new ApnsSender(
      { teamId: "TEAM", keyId: "KID", privateKeyPem: apnsKey.pem, topic: "com.ottiri.app", baseProd: `${fakes.url}/apns`, baseDev: `${fakes.url}/apns-dev` },
      fetch,
    );

  it("sends with a signed provider JWT that is reused for 40 minutes", async () => {
    const s = sender();
    expect(await s.send({ deviceToken: "t1", sealedPayload: "AAAA", collapseId: "c" }, "production", NOW)).toEqual({ ok: true });
    expect(await s.send({ deviceToken: "t1", sealedPayload: "AAAA" }, "production", NOW + 39 * 60_000)).toEqual({ ok: true });
    expect(await s.send({ deviceToken: "t1", sealedPayload: "AAAA" }, "production", NOW + 41 * 60_000)).toEqual({ ok: true });
    const reqs = fakes.of("/apns/3/device/t1");
    const jwts = reqs.map((r) => r.headers.authorization!.replace("bearer ", ""));
    expect(jwts[0]).toBe(jwts[1]);
    expect(jwts[2]).not.toBe(jwts[0]);
    const [h, p] = jwtParts(jwts[0]!);
    expect(h).toEqual({ alg: "ES256", kid: "KID" });
    expect(p).toEqual({ iss: "TEAM", iat: NOW / 1000 });
    expect(await verifyEs256(jwts[0]!, apnsKey.publicKey)).toBe(true);
    expect(reqs[0]!.headers["apns-collapse-id"]).toBe("c");
    expect(reqs[0]!.headers["apns-expiration"]).toBe(String(NOW / 1000 + 3600));
  });

  it("maps 410 and BadDeviceToken to device_gone, everything else to provider_error", async () => {
    const s = sender();
    fakes.apns.set("g1", { status: 410, body: { reason: "Unregistered" } });
    fakes.apns.set("g2", { status: 400, body: { reason: "BadDeviceToken" } });
    fakes.apns.set("e1", { status: 500, body: { reason: "InternalServerError" } });
    expect(await s.send({ deviceToken: "g1", sealedPayload: "A" }, "production", NOW)).toMatchObject({ ok: false, kind: "device_gone" });
    expect(await s.send({ deviceToken: "g2", sealedPayload: "A" }, "development", NOW)).toMatchObject({ ok: false, kind: "device_gone" });
    expect(await s.send({ deviceToken: "e1", sealedPayload: "A" }, "production", NOW)).toMatchObject({ ok: false, kind: "provider_error" });
    expect(fakes.of("/apns-dev/3/device/g2")).toHaveLength(1);
  });
});

describe("sanitized transport errors", () => {
  it("a URL-bearing fetch exception never reaches the result detail", async () => {
    const leaky: typeof fetch = async (input) => {
      throw new TypeError(`fetch failed: connect ECONNREFUSED ${String(input)}`);
    };
    const apns = new ApnsSender({ teamId: "T", keyId: "K", privateKeyPem: apnsKey.pem, topic: "t", baseProd: "https://x", baseDev: "https://x" }, leaky);
    const r = await apns.send({ deviceToken: "SECRET-DEVICE-TOKEN", sealedPayload: "A" }, "production", NOW);
    expect(r).toEqual({ ok: false, kind: "provider_error", detail: "APNs unreachable" });
    const auth = new GoogleAuth(parseServiceAccount(sa.json, "sa"), "s", fetch);
    await auth.token(NOW);
    const fcm = new FcmSender({ projectId: "p", apiBase: "https://x" }, auth, leaky);
    expect(await fcm.send({ deviceToken: "SECRET-DEVICE-TOKEN", sealedPayload: "A" }, NOW)).toEqual({ ok: false, kind: "provider_error", detail: "FCM unreachable" });
    const play = new PlayApi({ packageName: "x", apiBase: "https://x", productTiers: {} }, auth, leaky);
    await expect(play.get("SECRET-PURCHASE-TOKEN", NOW)).rejects.toThrow(/^Play Developer API unreachable$/);
  });
});

describe("Google OAuth, FCM and Play", () => {
  it("OAuth: JWT-bearer assertion signed RS256 with the right claims; token cached until exp − 60 s", async () => {
    const auth = new GoogleAuth(parseServiceAccount(sa.json, "sa"), "https://www.googleapis.com/auth/firebase.messaging", fetch);
    const before = fakes.of("/oauth/token").length;
    const t1 = await auth.token(NOW);
    expect(await auth.token(NOW + 3539_000)).toBe(t1);
    expect(await auth.token(NOW + 3541_000)).not.toBe(t1);
    const reqs = fakes.of("/oauth/token").slice(before);
    expect(reqs).toHaveLength(2);
    const form = new URLSearchParams(reqs[0]!.body);
    expect(form.get("grant_type")).toBe("urn:ietf:params:oauth:grant-type:jwt-bearer");
    const assertion = form.get("assertion")!;
    const [h, p, s] = assertion.split(".");
    expect(JSON.parse(Buffer.from(h!, "base64url").toString())).toEqual({ alg: "RS256", typ: "JWT" });
    expect(JSON.parse(Buffer.from(p!, "base64url").toString())).toEqual({
      iss: "gateway@test.iam.gserviceaccount.com",
      scope: "https://www.googleapis.com/auth/firebase.messaging",
      aud: `${fakes.url}/oauth/token`,
      iat: NOW / 1000,
      exp: NOW / 1000 + 3600,
    });
    expect(await webcrypto.subtle.verify({ name: "RSASSA-PKCS1-v1_5" }, sa.publicKey, fromB64u(s!), utf8(`${h}.${p}`))).toBe(true);
  });

  it("OAuth failure surfaces as provider_error", async () => {
    fakes.oauthResponse = { status: 400, body: { error: "invalid_grant" } };
    try {
      const auth = new GoogleAuth(parseServiceAccount(sa.json, "sa"), "s", fetch);
      await expect(auth.token(NOW)).rejects.toThrow(GatewayError);
    } finally {
      fakes.oauthResponse = null;
    }
  });

  it("FCM: message shape and UNREGISTERED → device_gone", async () => {
    const auth = new GoogleAuth(parseServiceAccount(sa.json, "sa"), "s", fetch);
    const fcm = new FcmSender({ projectId: "p1", apiBase: `${fakes.url}/fcm` }, auth, fetch);
    expect(await fcm.send({ deviceToken: "f1", sealedPayload: "QQ" }, NOW)).toEqual({ ok: true });
    const req = fakes.of("/fcm/v1/projects/p1/messages:send").at(-1)!;
    expect(req.json).toEqual({ message: { token: "f1", data: { p: "QQ" }, android: { priority: "HIGH" } } });
    expect(req.headers.authorization).toMatch(/^Bearer ya29\./);
    fakes.fcm.set("f2", { status: 400, body: { error: { status: "INVALID_ARGUMENT", details: [{ errorCode: "UNREGISTERED" }] } } });
    expect(await fcm.send({ deviceToken: "f2", sealedPayload: "QQ" }, NOW)).toMatchObject({ ok: false, kind: "device_gone" });
    fakes.fcm.set("f3", { status: 503, body: { error: { status: "UNAVAILABLE" } } });
    expect(await fcm.send({ deviceToken: "f3", sealedPayload: "QQ" }, NOW)).toMatchObject({ ok: false, kind: "provider_error" });
  });

  it("Play: subscriptionsv2 request shape, 404 → null, 5xx → provider_error", async () => {
    const auth = new GoogleAuth(parseServiceAccount(sa.json, "sa"), "https://www.googleapis.com/auth/androidpublisher", fetch);
    const play = new PlayApi({ packageName: "com.ottiri.app", apiBase: `${fakes.url}/play`, productTiers: {} }, auth, fetch);
    fakes.play.set("p1", { subscriptionState: "SUBSCRIPTION_STATE_ACTIVE", lineItems: [] });
    expect(await play.get("p1", NOW)).toMatchObject({ subscriptionState: "SUBSCRIPTION_STATE_ACTIVE" });
    expect(fakes.of("/play/").at(-1)!.path).toBe("/play/androidpublisher/v3/applications/com.ottiri.app/purchases/subscriptionsv2/tokens/p1");
    expect(await play.get("unknown", NOW)).toBeNull();
    fakes.play.set("p5", { status: 503 });
    await expect(play.get("p5", NOW)).rejects.toThrow(/answered 503/);
  });

  it("mapPlayStatus: highest live tier, its own expiry", () => {
    const tiers = { push: "push", hosted: "hosted" } as const;
    const iso = (ms: number) => new Date(ms).toISOString();
    const s = (state: string, items: [string, number][]) => ({ subscriptionState: state, lineItems: items.map(([productId, t]) => ({ productId, expiryTime: iso(t) })) });
    for (const items of [[["hosted", NOW + DAY], ["push", NOW + 5 * DAY]], [["push", NOW + 5 * DAY], ["hosted", NOW + DAY]]] as [string, number][][]) {
      expect(mapPlayStatus(s("SUBSCRIPTION_STATE_ACTIVE", items), tiers, NOW)).toMatchObject({ tier: "hosted", subExpiresAt: NOW + DAY });
    }
    expect(mapPlayStatus(s("SUBSCRIPTION_STATE_ACTIVE", [["hosted", NOW - 1], ["push", NOW + 5 * DAY]]), tiers, NOW)).toMatchObject({ tier: "push", subExpiresAt: NOW + 5 * DAY });
    expect(mapPlayStatus(s("SUBSCRIPTION_STATE_ON_HOLD", [["push", NOW + 5 * DAY]]), tiers, NOW).subExpiresAt).toBe(0);
    expect(mapPlayStatus(s("SUBSCRIPTION_STATE_ACTIVE", [["other", NOW + 5 * DAY]]), tiers, NOW).subExpiresAt).toBe(0);
    // The paid period is the item's expiry; in billing grace Play reports the grace end, which is no period.
    expect(mapPlayStatus(s("SUBSCRIPTION_STATE_ACTIVE", [["hosted", NOW + DAY]]), tiers, NOW).periodEnd).toBe(NOW + DAY);
    const grace = mapPlayStatus(s("SUBSCRIPTION_STATE_IN_GRACE_PERIOD", [["hosted", NOW + DAY]]), tiers, NOW);
    expect([grace.subExpiresAt, grace.periodEnd]).toEqual([NOW + DAY, undefined]);
    // A test purchase (licence tester) is never entitled, whatever else Play says about it.
    for (const testPurchase of [{}, { any: 1 }]) {
      const t = { ...s("SUBSCRIPTION_STATE_ACTIVE", [["hosted", NOW + DAY]]), testPurchase, acknowledgementState: "ACKNOWLEDGEMENT_STATE_PENDING" };
      expect(mapPlayStatus(t, tiers, NOW)).toEqual({ tier: "push", subExpiresAt: 0, revoked: false, verifiedAt: NOW });
      expect(playAckProduct(t, tiers, NOW)).toBeNull();
    }
  });

  it("resolveLineage: walks predecessors, stops at a known alias, adopts concurrent roots", async () => {
    const auth = new GoogleAuth(parseServiceAccount(sa.json, "sa"), "s", fetch);
    const play = new PlayApi({ packageName: "x", apiBase: `${fakes.url}/play`, productTiers: {} }, auth, fetch);
    const store = new MemoryStore();
    fakes.play.set("L1", { subscriptionState: "SUBSCRIPTION_STATE_EXPIRED" });
    fakes.play.set("L2", { linkedPurchaseToken: "L1" });
    const l3 = { linkedPurchaseToken: "L2" };
    const walked = await resolveLineage("L3", l3, play, store, NOW);
    // The walk only reads: nothing is stored until the registration is accepted.
    expect(await store.getAlias(await hashToken("L2"))).toBeNull();
    const { links } = walked;
    const root = await commitLineage(walked, store);
    expect(links).toEqual([
      [await hashToken("L3"), await hashToken("L2")],
      [await hashToken("L2"), await hashToken("L1")],
      [await hashToken("L1"), null],
    ]);
    expect(root).toBe(await hashToken("L1"));
    expect(await store.getAlias(await hashToken("L2"))).toBe(root);
    // A concurrent writer stored a different root for L5's predecessor first: it wins.
    await store.setAlias(await hashToken("L4"), "other-root");
    expect((await resolveLineage("L5", { linkedPurchaseToken: "L4" }, play, store, NOW)).root).toBe("other-root");
    // A root another writer stores between the walk and the commit is adopted.
    fakes.play.set("M1", {});
    const late = await resolveLineage("M2", { linkedPurchaseToken: "M1" }, play, store, NOW);
    await store.setAlias(await hashToken("M1"), "first-root");
    expect(await commitLineage(late, store)).toBe("first-root");
    expect(await store.getAlias(await hashToken("M2"))).toBe("first-root");
  });
});

describe("App Store Server API", () => {
  let api: AppStoreApi;
  let asKey: Awaited<ReturnType<typeof es256P8>>;
  beforeAll(async () => {
    asKey = await es256P8();
    const cfg: AppleConfig = {
      rootCerts: [rootDer],
      bundleId: "com.ottiri.app",
      environments: ["Production", "Sandbox"],
      issuerId: "ISSUER",
      keyId: "ASKEY",
      privateKeyPem: asKey.pem,
      apiBaseProd: `${fakes.url}/appstore`,
      apiBaseSandbox: `${fakes.url}/appstore-sandbox`,
      productTiers: { push: "push", hosted: "hosted" },
    };
    api = new AppStoreApi(cfg, fetch);
  });

  it("authenticates with an ES256 JWT (iss, aud, bid) and maps statuses 1–5", async () => {
    fakes.appstore.set("o1", { status: 1, productId: "hosted", expiresDate: NOW + DAY });
    expect(await api.status("o1", "Production", NOW)).toEqual({ tier: "hosted", subExpiresAt: NOW + DAY, revoked: false, verifiedAt: NOW, autoRenew: true, periodEnd: NOW + DAY });
    const jwt = fakes.of("/appstore/inApps/v1/subscriptions/o1").at(-1)!.headers.authorization!.replace("Bearer ", "");
    const [h, p] = jwtParts(jwt);
    expect(h).toEqual({ alg: "ES256", kid: "ASKEY", typ: "JWT" });
    expect(p).toMatchObject({ iss: "ISSUER", aud: "appstoreconnect-v1", bid: "com.ottiri.app", iat: NOW / 1000 });
    expect(await verifyEs256(jwt, asKey.publicKey)).toBe(true);

    fakes.appstore.set("o2", { status: 2, productId: "push", expiresDate: NOW - DAY });
    expect((await api.status("o2", "Production", NOW)).subExpiresAt).toBe(NOW - DAY);
    fakes.appstore.set("o4", { status: 4, productId: "push", expiresDate: NOW - DAY, gracePeriodExpiresDate: NOW + 2 * DAY });
    // Billing grace: access until the grace end, and no period of its own.
    expect(await api.status("o4", "Sandbox", NOW)).toMatchObject({ subExpiresAt: NOW + 2 * DAY });
    expect((await api.status("o4", "Sandbox", NOW)).periodEnd).toBeUndefined();
    expect(fakes.of("/appstore-sandbox/inApps/v1/subscriptions/o4")).toHaveLength(2);
    fakes.appstore.set("o5", { status: 5, productId: "push", expiresDate: NOW + DAY });
    expect((await api.status("o5", "Production", NOW)).revoked).toBe(true);
    fakes.appstore.set("o6", { status: 1, productId: "push", expiresDate: NOW + DAY, revocationDate: NOW - 1 });
    expect((await api.status("o6", "Production", NOW)).revoked).toBe(true);
    fakes.appstore.set("o7", { status: 1, productId: "unknown", expiresDate: NOW + DAY });
    expect((await api.status("o7", "Production", NOW)).subExpiresAt).toBe(0);
    expect((await api.status("missing", "Production", NOW)).subExpiresAt).toBe(0);
    fakes.appstore.set("o8", { status: 500 });
    await expect(api.status("o8", "Production", NOW)).rejects.toThrow(/answered 500/);
  });
});
