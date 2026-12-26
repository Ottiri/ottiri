// Notification ordering and de-duplication, status freshness on bind, newest
// Play token, single-flight reconcile, per-day counters, sanitized errors and streamed body limits.
import http from "node:http";
import { describe, expect, it } from "vitest";
import { DAY, type Harness, HOSTED_PRODUCT, newRing, PUSH_PRODUCT, startHarness, T0, targetFromEnv } from "../harness.ts";
import { appleRegister, notify, payload, playRegister, useHarness } from "./helpers.ts";

const H = useHarness(); // QUOTA_PER_REF_DAY=5, ATTEMPTS_PER_REF_DAY=40
const HOUR = 3600_000;
const SUB = { expiresDate: T0 + 30 * DAY };

async function until(cond: () => boolean, ms = 10_000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error("condition not reached");
    await new Promise((r) => setTimeout(r, 10));
  }
}

describe("App Store notifications", () => {
  it("an old EXPIRED replayed after DID_RENEW leaves the purchase entitled", async () => {
    const h = H();
    const a = await appleRegister(h, newRing(), T0, { sub: SUB });
    expect((await notify(h, a.otid, "DID_RENEW", T0 + 120_000, { expiresDate: SUB.expiresDate })).status).toBe(200);
    // Signed before the renewal was processed, delivered after it.
    const old = await notify(h, a.otid, "EXPIRED", T0 + 180_000, { expiresDate: SUB.expiresDate, signedDate: T0 + 60_000, subtype: "VOLUNTARY" });
    expect(old.status).toBe(200);
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 240_000)).status).toBe(200);
  });

  it("a duplicate notification (same notificationUUID) is applied once", async () => {
    const h = H();
    const a = await appleRegister(h, newRing(), T0, { sub: SUB });
    const calls = () => h.fakes.of(`/appstore/inApps/v1/subscriptions/${a.otid}`).length;
    const before = calls();
    const uuid = crypto.randomUUID();
    expect((await notify(h, a.otid, "DID_RENEW", T0 + 60_000, { uuid, expiresDate: SUB.expiresDate })).status).toBe(200);
    const dup = await notify(h, a.otid, "DID_RENEW", T0 + 61_000, { uuid, expiresDate: SUB.expiresDate });
    expect(dup).toMatchObject({ status: 200, json: { duplicate: true } });
    expect(calls() - before).toBe(1);
  });

  it("a refund notification for an earlier period is reconciled, not applied blindly", async () => {
    const h = H();
    const a = await appleRegister(h, newRing(), T0, { sub: SUB });
    // The refunded transaction ended before the current period: Apple still reports the purchase active.
    expect((await notify(h, a.otid, "REFUND", T0 + 60_000, { expiresDate: T0 - DAY })).status).toBe(200);
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 120_000)).status).toBe(200);
  });

  it("registration vs ASSN REFUND (barrier): the refund wins and nothing is issued", async () => {
    const h = H();
    const ring = newRing();
    const a = await appleRegister(h, ring, T0, { sub: SUB });
    const barrier = h.fakes.hold((r) => r.path.endsWith(`/inApps/v1/subscriptions/${a.otid}`));
    const registering = h.register({ ringId: ring, platform: "ios", deviceToken: "dev", proof: { type: "appstore", signedTransaction: a.signedTransaction } }, T0 + 10_000);
    await barrier.reached; // the registration has read "active" from Apple's point of view, not yet stored
    expect((await notify(h, a.otid, "REFUND", T0 + 20_000, { expiresDate: SUB.expiresDate })).status).toBe(200);
    barrier.release();
    const r = await registering;
    expect(r.status).toBe(402);
    expect(r.json.pushBlob).toBeUndefined();
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 30_000)).status).toBe(402);
  });
});

describe("Play: newest lineage token", () => {
  it("an older lineage proof never replaces the stored successor; a reconcile keeps querying the successor", async () => {
    const h = H();
    const ring = newRing();
    const t1 = h.playSub({ expiresAt: T0 + 20 * DAY, startTime: new Date(T0 - 10 * DAY).toISOString() });
    const t2 = h.playSub({ expiresAt: T0 + 20 * DAY, linkedPurchaseToken: t1, startTime: new Date(T0 - DAY).toISOString() });
    expect((await playRegister(h, ring, t2, T0)).status).toBe(200);
    const pred = await playRegister(h, ring, t1, T0 + HOUR);
    expect(pred.status).toBe(200);
    h.playSub({ subscriptionState: "SUBSCRIPTION_STATE_EXPIRED", expiresAt: T0 + HOUR, startTime: new Date(T0 - 10 * DAY).toISOString() }, t1);
    const t2calls = () => h.fakes.of("/play/").filter((c) => c.path.endsWith(`/tokens/${t2}`)).length;
    const before = t2calls();
    const r = await h.push({ blob: pred.json.pushBlob, sealedPayload: payload() }, T0 + 26 * HOUR);
    expect(r.status).toBe(200);
    expect(t2calls() - before).toBe(1);
  });
});

describe("single-flight reconcile", () => {
  async function staleBlob(h: Harness) {
    const ring = newRing();
    const a = await appleRegister(h, ring, T0, { sub: { expiresDate: T0 + 60 * DAY } });
    return { ...a, ring, at: T0 + 25 * HOUR };
  }

  it("N concurrent stale pushes → one store call; the others get 503 reconcile_pending and send nothing", async () => {
    const h = H();
    const a = await staleBlob(h);
    const calls = () => h.fakes.of(`/appstore/inApps/v1/subscriptions/${a.otid}`).length;
    const before = calls();
    const barrier = h.fakes.hold((r) => r.path.endsWith(`/inApps/v1/subscriptions/${a.otid}`));
    const holder = h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, a.at);
    await barrier.reached;
    const others = await Promise.all(Array.from({ length: 4 }, () => h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, a.at)));
    expect(others.map((r) => [r.status, r.json.error.code])).toEqual(Array(4).fill([503, "reconcile_pending"]));
    expect(h.fakes.of(`/apns/3/device/${a.deviceToken}`)).toHaveLength(0);
    barrier.release();
    expect((await holder).status).toBe(200);
    // Their deliveries were refunded (attempts stay charged): the quota of 5 is still available.
    for (let i = 0; i < 4; i++) expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, a.at)).status).toBe(200);
    expect(calls() - before).toBe(1);
  });

  it("repeated store failures hit the attempt budget", async () => {
    const h = H();
    const a = await staleBlob(h);
    h.fakes.appstore.set(a.otid, { status: 500 });
    const codes: number[] = [];
    for (let i = 0; i < 41; i++) codes.push((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, a.at)).status);
    expect(codes.slice(0, 40).every((c) => c === 502)).toBe(true);
    expect(codes[40]).toBe(429);
  });
});

describe("notification processing claims", () => {
  it("a retry during processing is not acknowledged as done; a stuck claim is recoverable once it expires", async () => {
    const h = H();
    const a = await appleRegister(h, newRing(), T0, { sub: SUB });
    h.fakes.appstore.set(a.otid, { status: 5, productId: PUSH_PRODUCT, expiresDate: SUB.expiresDate });
    const uuid = crypto.randomUUID();
    const barrier = h.fakes.hold((r) => r.path.endsWith(`/inApps/v1/subscriptions/${a.otid}`));
    const first = notify(h, a.otid, "DID_CHANGE_RENEWAL_STATUS", T0 + 1000, { uuid, expiresDate: SUB.expiresDate });
    await barrier.reached; // the first delivery is stuck mid-processing (as if it crashed)
    const retry = await notify(h, a.otid, "DID_CHANGE_RENEWAL_STATUS", T0 + 2000, { uuid, expiresDate: SUB.expiresDate });
    expect(retry.status).toBe(409);
    expect(retry.json.error.code).toBe("notification_in_progress");
    // After the 60 s processing claim expires, Apple's retry takes over and applies it.
    const late = await notify(h, a.otid, "DID_CHANGE_RENEWAL_STATUS", T0 + 62_000, { uuid, expiresDate: SUB.expiresDate });
    expect(late).toMatchObject({ status: 200, json: { ok: true } });
    expect(late.json.duplicate).toBeUndefined();
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 63_000)).status).toBe(402);
    barrier.release();
    expect((await first).status).toBe(200);
    // Now it is completed: further retries are acknowledged as duplicates.
    expect((await notify(h, a.otid, "DID_CHANGE_RENEWAL_STATUS", T0 + 64_000, { uuid, expiresDate: SUB.expiresDate })).json.duplicate).toBe(true);
  });

  it("a failed apply (store write never happens) leaves the notification retryable", async () => {
    const h = H();
    const a = await appleRegister(h, newRing(), T0, { sub: SUB });
    const uuid = crypto.randomUUID();
    h.fakes.appstore.set(a.otid, { status: 500 });
    expect((await notify(h, a.otid, "DID_RENEW", T0 + 1000, { uuid, expiresDate: SUB.expiresDate })).status).toBe(502);
    h.fakes.appstore.set(a.otid, { status: 5, productId: PUSH_PRODUCT, expiresDate: SUB.expiresDate });
    const retry = await notify(h, a.otid, "DID_RENEW", T0 + 2000, { uuid, expiresDate: SUB.expiresDate });
    expect(retry.status).toBe(200);
    expect(retry.json.duplicate).toBeUndefined();
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 3000)).status).toBe(402);
  });
});

describe("Play: obsolete source race", () => {
  it("an older-token request that reads before the successor commits and writes after leaves the successor's status", async () => {
    const h = H();
    const ring = newRing();
    const second = ring.enroll();
    const t1 = h.playSub({ expiresAt: T0 + 5 * DAY, startTime: "2026-09-01T00:00:00.000000001Z" });
    expect((await playRegister(h, ring, t1, T0)).status).toBe(200);
    const t2 = h.playSub({ productId: HOSTED_PRODUCT, expiresAt: T0 + 20 * DAY, linkedPurchaseToken: t1, startTime: "2026-09-01T00:00:00.000000002Z" });
    // Request A presents the old token; Play's answer for it is held until the successor has committed.
    const barrier = h.fakes.hold((r) => r.path.endsWith(`/tokens/${t1}`));
    // Another phone of the buyer still holds the older token.
    const older = playRegister(h, ring, t1, T0 + 1000, undefined, { by: second });
    await barrier.reached;
    const succ = await playRegister(h, ring, t2, T0 + 2000);
    expect(succ.json.tier).toBe("hosted");
    h.playSub({ subscriptionState: "SUBSCRIPTION_STATE_EXPIRED", expiresAt: T0 + 1000, startTime: "2026-09-01T00:00:00.000000001Z" }, t1);
    barrier.release();
    const a = await older;
    expect(a.status).toBe(200); // served from the reconciled newest token, not the obsolete one
    expect(a.json.tier).toBe("hosted");
    const r = await playRegister(h, ring, t2, T0 + 3000);
    expect(r.json).toMatchObject({ tier: "hosted" });
    expect((await h.push({ blob: r.json.pushBlob, sealedPayload: payload() }, T0 + 4000)).status).toBe(200);
  });
});

describe("reconcile lease, delayed contender (memory target: needs a store hook)", () => {
  it.runIf(targetFromEnv() === "memory")("a contender that saw the stale status but acquires after a successful reconcile does not repeat it", async () => {
    let claims = 0;
    let firstRelease!: () => void;
    const released = new Promise<void>((r) => (firstRelease = r));
    const h = await startHarness({
      target: "memory",
      wrapStore: (inner) =>
        new Proxy(inner, {
          get(t, prop, recv) {
            if (prop === "claim")
              return async (key: string, owner: string, now: number, ttl: number) => {
                if (key.startsWith("reconcile:") && ++claims === 2) await released; // the delayed contender
                return t.claim(key, owner, now, ttl);
              };
            if (prop === "release")
              return async (key: string, owner: string) => {
                await t.release(key, owner);
                if (key.startsWith("reconcile:")) firstRelease();
              };
            return Reflect.get(t, prop, recv);
          },
        }),
    });
    try {
      const a = await appleRegister(h, newRing(), T0, { sub: SUB });
      const at = T0 + 25 * HOUR;
      const calls = () => h.fakes.of(`/appstore/inApps/v1/subscriptions/${a.otid}`).length;
      const before = calls();
      const barrier = h.fakes.hold((r) => r.path.endsWith(`/inApps/v1/subscriptions/${a.otid}`));
      const holder = h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, at);
      await barrier.reached;
      const contender = h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, at);
      await until(() => claims >= 2);
      barrier.release();
      expect([(await holder).status, (await contender).status]).toEqual([200, 200]);
      expect(calls() - before).toBe(1);
    } finally {
      await h.stop();
    }
  });
});

describe("per-day counters", () => {
  it("a delayed request for yesterday never resets today's counter", async () => {
    const h = H();
    const { r } = await appleRegister(h, newRing(), T0, { sub: SUB });
    const blob = r.json.pushBlob as string;
    const lastSecond = Date.UTC(2026, 9, 5, 23, 59, 59);
    const today = Date.UTC(2026, 9, 6, 0, 0, 1);
    const p = async (now: number) => (await h.push({ blob, sealedPayload: payload() }, now)).status;
    expect(await p(lastSecond)).toBe(200);
    for (let i = 0; i < 3; i++) expect(await p(today)).toBe(200);
    expect(await p(lastSecond)).toBe(200); // delayed, still counts for yesterday
    expect([await p(today), await p(today), await p(today)]).toEqual([200, 200, 429]);
  });
});

describe("sanitized errors and body limits", () => {
  it("a transport failure never returns the device token", async () => {
    const h = H();
    const a = await appleRegister(h, newRing(), T0, { sub: SUB });
    h.fakes.apns.set(a.deviceToken, { status: 0, destroy: true });
    const r = await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0);
    expect(r.status).toBe(502);
    expect(JSON.stringify(r.json)).not.toContain(a.deviceToken);
  });

  it("counts bytes, not UTF-16 units", async () => {
    const h = H();
    const big = JSON.stringify({ pad: "é".repeat(40_000) }); // 40k units, 80k bytes
    expect((await h.call("POST", "/v1/push", big, T0)).status).toBe(413);
    const ok = JSON.stringify({ pad: "é".repeat(30_000) }); // 60k bytes
    expect((await h.call("POST", "/v1/push", ok, T0)).status).toBe(400);
  });

  it("an oversized chunked body without Content-Length is refused", async () => {
    const h = H();
    const url = new URL(`${h.url}/v1/push`);
    const res = await new Promise<{ status: number; sent: number }>((resolve, reject) => {
      let sent = 0;
      let stopped = false;
      const req = http.request({ host: url.hostname, port: url.port, path: url.pathname, method: "POST", headers: { "content-type": "application/json", "x-test-now": String(T0) } });
      req.on("response", (res) => {
        stopped = true;
        res.resume();
        resolve({ status: res.statusCode ?? 0, sent });
        req.destroy();
      });
      req.on("error", (e) => (stopped ? undefined : reject(e)));
      const chunk = Buffer.alloc(16 * 1024, 0x20);
      // Paced writes of up to 8 MiB; the gateway answers after 64 KiB and we stop writing once it has.
      const pump = () => {
        if (stopped) return;
        if (sent >= 8 * 1024 * 1024) return void req.end();
        sent += chunk.length;
        req.write(chunk, () => setTimeout(pump, 2));
      };
      pump();
    });
    expect(res.status).toBe(413);
    expect(res.sent).toBeLessThan(2 * 1024 * 1024);
  });
});

void PUSH_PRODUCT;
