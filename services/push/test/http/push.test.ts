import { describe, expect, it } from "vitest";
import { DAY, type Harness, newRing, newToken, T0 } from "../harness.ts";
import { appleRegister, payload, playRegister, useHarness } from "./helpers.ts";
import type { TestRing } from "../ring.ts";

const H = useHarness(); // QUOTA_PER_REF_DAY=5, ATTEMPTS_PER_REF_DAY=40

const decodeJwt = (jwt: string) => jwt.split(".").slice(0, 2).map((p) => JSON.parse(Buffer.from(p, "base64url").toString()));

async function iosBlob(h: Harness, now = T0, o: { ring?: TestRing; deviceToken?: string; otid?: string } = {}) {
  const ring = o.ring ?? newRing();
  const deviceToken = o.deviceToken ?? newToken();
  const { r, otid } = await appleRegister(h, ring, now, { deviceToken, sub: { expiresDate: now + 60 * DAY }, ...(o.otid ? { otid: o.otid } : {}) });
  expect(r.status).toBe(200);
  return { blob: r.json.pushBlob as string, ring, deviceToken, otid };
}

async function androidBlob(h: Harness, now = T0) {
  const deviceToken = newToken();
  const r = await playRegister(h, newRing(), h.playSub({ expiresAt: now + 60 * DAY }), now, deviceToken);
  expect(r.status).toBe(200);
  return { blob: r.json.pushBlob as string, deviceToken };
}

async function pushN(h: Harness, blob: string, n: number, now: number) {
  const out: number[] = [];
  for (let i = 0; i < n; i++) out.push((await h.push({ blob, sealedPayload: payload() }, now)).status);
  return out;
}

describe("POST /v1/push", () => {
  it("ios push reaches fake APNs with topic, push-type, bearer JWT and payload p", async () => {
    const h = H();
    const { blob, deviceToken } = await iosBlob(h);
    const r = await h.push({ blob, sealedPayload: payload(100) }, T0 + 1000);
    expect(r).toEqual({ status: 200, json: { delivered: true } });
    const [req] = h.fakes.of(`/apns/3/device/${deviceToken}`);
    expect(req).toBeDefined();
    expect(req!.headers["apns-topic"]).toBe("com.ottiri.app");
    expect(req!.headers["apns-push-type"]).toBe("alert");
    expect(req!.headers["apns-priority"]).toBe("10");
    expect(req!.headers["apns-collapse-id"]).toBeUndefined();
    const [hdr, claims] = decodeJwt(req!.headers.authorization!.replace(/^bearer /, ""));
    expect(hdr).toEqual({ alg: "ES256", kid: "APNSKEY123" });
    expect(claims.iss).toBe("TEAM123456");
    // iOS wakes the app's extension, which opens `p`, only for a push that shows an alert by itself.
    expect(req!.json).toEqual({ p: payload(100), aps: { "mutable-content": 1, alert: { title: expect.stringMatching(/\S/), body: expect.stringMatching(/\S/) } } });
  });

  it("ios development tokens go to the APNs development base", async () => {
    const h = H();
    const deviceToken = newToken();
    const { signedTransaction } = await h.apple({ expiresDate: T0 + 30 * DAY }, T0);
    const r = await h.register({ ringId: newRing(), platform: "ios", deviceToken, apnsEnv: "development", proof: { type: "appstore", signedTransaction } }, T0);
    expect((await h.push({ blob: r.json.pushBlob, sealedPayload: payload() }, T0)).status).toBe(200);
    expect(h.fakes.of(`/apns-dev/3/device/${deviceToken}`)).toHaveLength(1);
  });

  it("android push reaches fake FCM with data.p and priority HIGH", async () => {
    const h = H();
    const { blob, deviceToken } = await androidBlob(h);
    expect((await h.push({ blob, sealedPayload: payload(10) }, T0)).status).toBe(200);
    const sent = h.fakes.of("/fcm/v1/projects/ottiri-test/messages:send").filter((r) => (r.json as any).message.token === deviceToken);
    expect(sent).toHaveLength(1);
    expect(sent[0]!.json).toEqual({ message: { token: deviceToken, data: { p: payload(10) }, android: { priority: "HIGH" } } });
    // The access token it carries was asked for sending messages: Google refuses every other one.
    const [, n] = sent[0]!.headers.authorization!.match(/^Bearer ya29\.fake-(\d+)$/)!;
    const asked = h.fakes.requests[Number(n) - 1]!;
    expect(asked.path).toBe("/oauth/token");
    expect(decodeJwt(new URLSearchParams(asked.body).get("assertion")!)[1].scope).toBe("https://www.googleapis.com/auth/firebase.messaging");
  });

  it("collapseId passed through as apns-collapse-id / android.collapse_key; absent when omitted", async () => {
    const h = H();
    const ios = await iosBlob(h);
    const android = await androidBlob(h);
    const id = "x".repeat(64);
    expect((await h.push({ blob: ios.blob, sealedPayload: payload(), collapseId: id }, T0)).status).toBe(200);
    expect((await h.push({ blob: android.blob, sealedPayload: payload(), collapseId: id }, T0)).status).toBe(200);
    expect(h.fakes.of(`/apns/3/device/${ios.deviceToken}`)[0]!.headers["apns-collapse-id"]).toBe(id);
    const fcm = h.fakes.of("/fcm/").find((r) => (r.json as any).message.token === android.deviceToken)!;
    expect((fcm.json as any).message.android).toEqual({ priority: "HIGH", collapse_key: id });
  });

  it("collapseId > 64 bytes → 400; sealedPayload > 3072 → 413", async () => {
    const h = H();
    const { blob } = await iosBlob(h);
    const long = await h.push({ blob, sealedPayload: payload(), collapseId: "é".repeat(33) }, T0);
    expect(long.status).toBe(400);
    expect(long.json.error.code).toBe("bad_request");
    const big = await h.push({ blob, sealedPayload: payload(3073) }, T0);
    expect(big.status).toBe(413);
    expect(big.json.error.code).toBe("payload_too_large");
    expect((await h.push({ blob, sealedPayload: payload(3072) }, T0)).status).toBe(200);
  });

  it("quota per ref: limit delivered then 429 quota_exceeded with resetAt; phones of one purchase share it, in whichever Ring; another purchase in the same Ring is unaffected; next UTC day resets", async () => {
    const h = H();
    const one = await iosBlob(h);
    const two = await iosBlob(h, T0, { otid: one.otid });
    expect(await pushN(h, one.blob, 3, T0)).toEqual([200, 200, 200]);
    expect(await pushN(h, two.blob, 2, T0)).toEqual([200, 200]);
    const over = await h.push({ blob: two.blob, sealedPayload: payload() }, T0);
    expect(over.status).toBe(429);
    expect(over.json.error).toMatchObject({ code: "quota_exceeded", resetAt: Date.UTC(2026, 9, 6) / 1000 });
    one.ring.enroll();
    const other = await appleRegister(h, one.ring, T0, { by: one.ring.phones[1]!, sub: { expiresDate: T0 + 60 * DAY } });
    expect(await pushN(h, other.r.json.pushBlob, 1, T0)).toEqual([200]);
    expect(await pushN(h, one.blob, 1, Date.UTC(2026, 9, 6))).toEqual([200]);
  });

  it("quota race: 20 concurrent pushes at limit 5 → exactly 5 delivered", async () => {
    const h = H();
    const { blob, deviceToken } = await iosBlob(h);
    const res = await Promise.all(Array.from({ length: 20 }, () => h.push({ blob, sealedPayload: payload() }, T0)));
    const codes = res.map((r) => r.status);
    expect(codes.filter((c) => c === 200)).toHaveLength(5);
    expect(codes.filter((c) => c === 429)).toHaveLength(15);
    expect(h.fakes.of(`/apns/3/device/${deviceToken}`)).toHaveLength(5);
  });

  it("device_gone (APNs 410 or BadDeviceToken, FCM UNREGISTERED) → 410 and quota refunded", async () => {
    const h = H();
    const ios = await iosBlob(h);
    h.fakes.apns.set(ios.deviceToken, { status: 410, body: { reason: "Unregistered", timestamp: T0 } });
    const gone = await h.push({ blob: ios.blob, sealedPayload: payload() }, T0);
    expect(gone.status).toBe(410);
    expect(gone.json.error.code).toBe("device_gone");
    h.fakes.apns.set(ios.deviceToken, { status: 400, body: { reason: "BadDeviceToken" } });
    expect((await h.push({ blob: ios.blob, sealedPayload: payload() }, T0)).status).toBe(410);
    h.fakes.apns.delete(ios.deviceToken);
    expect(await pushN(h, ios.blob, 6, T0)).toEqual([200, 200, 200, 200, 200, 429]);

    const android = await androidBlob(h);
    h.fakes.fcm.set(android.deviceToken, {
      status: 404,
      body: { error: { code: 404, status: "NOT_FOUND", details: [{ "@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError", errorCode: "UNREGISTERED" }] } },
    });
    expect((await h.push({ blob: android.blob, sealedPayload: payload() }, T0)).status).toBe(410);
    h.fakes.fcm.delete(android.deviceToken);
    expect(await pushN(h, android.blob, 6, T0)).toEqual([200, 200, 200, 200, 200, 429]);
  });

  it("non-delivery (provider 400/403/429, network error) → 502 and refunded", async () => {
    const h = H();
    const ios = await iosBlob(h);
    const failures = [
      { status: 400, body: { reason: "BadTopic" } },
      { status: 403, body: { reason: "InvalidProviderToken" } },
      { status: 429, body: { reason: "TooManyRequests" } },
      { status: 0, destroy: true },
    ];
    for (const f of failures) {
      h.fakes.apns.set(ios.deviceToken, f);
      const r = await h.push({ blob: ios.blob, sealedPayload: payload() }, T0);
      expect(r.status, JSON.stringify(f)).toBe(502);
      expect(r.json.error.code).toBe("provider_error");
    }
    h.fakes.apns.delete(ios.deviceToken);
    expect(await pushN(h, ios.blob, 6, T0)).toEqual([200, 200, 200, 200, 200, 429]);
  });

  it("tampered blob → 400 blob_invalid; expired blob → 403 blob_expired; subscription lapsed → 402", async () => {
    const h = H();
    const ios = await iosBlob(h);
    const flipped = ios.blob.slice(0, -3) + (ios.blob.endsWith("AAA") ? "BBB" : "AAA");
    for (const blob of [flipped, "opb1.nokid.AAAA", "garbage"]) {
      const r = await h.push({ blob, sealedPayload: payload() }, T0);
      expect(r.status).toBe(400);
      expect(r.json.error.code).toBe("blob_invalid");
    }
    const late = await h.push({ blob: ios.blob, sealedPayload: payload() }, T0 + 30 * DAY);
    expect(late.status).toBe(403);
    expect(late.json.error.code).toBe("blob_expired");
    // The store reports the subscription expired; the next reconcile (> 24 h) refuses.
    h.fakes.appstore.set(ios.otid, { status: 2, productId: "ottiri.push.monthly", expiresDate: T0 + DAY });
    const lapsed = await h.push({ blob: ios.blob, sealedPayload: payload() }, T0 + 2 * DAY);
    expect(lapsed.status).toBe(402);
    expect(lapsed.json.error.code).toBe("subscription_inactive");
  });
});
