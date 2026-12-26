// A push re-reads the clock at the send boundary: a store reconcile that takes long enough for the blob
// or the subscription to expire meanwhile ends in a refusal, nothing is sent, and the delivery is
// refunded. The pushes use the real clock shifted by x-test-offset; the reconcile is held for 2.5 s.
import { describe, expect, it } from "vitest";
import { type Harness, newRing, newToken, PUSH_PRODUCT, type Reply } from "../harness.ts";
import { payload, useHarness } from "./helpers.ts";

const H = useHarness();
const HOUR = 3600 * 1000;

/** A push whose gateway clock reads `at` when it starts (and runs on from there). */
async function pushAt(h: Harness, blob: string, at: number): Promise<Reply> {
  const res = await fetch(`${h.url}/v1/push`, {
    method: "POST",
    headers: { "content-type": "application/json", "x-test-offset": String(at - Date.now()) },
    body: JSON.stringify({ blob, sealedPayload: payload() }),
  });
  const text = await res.text();
  return { status: res.status, json: JSON.parse(text) };
}

/** Registers an iOS device at `at` for an App Store subscription expiring at `expires`. */
async function register(h: Harness, at: number, expires: number) {
  const deviceToken = newToken();
  const { otid, signedTransaction } = await h.apple({ expiresDate: expires }, at);
  const r = await h.register({ ringId: newRing(), platform: "ios", deviceToken, proof: { type: "appstore", signedTransaction } }, at);
  expect(r.status).toBe(200);
  return { otid, deviceToken, blob: r.json.pushBlob as string };
}

/** Holds the App Store status read of `otid` (the push's reconcile) for `ms`. */
function delayReconcile(h: Harness, otid: string, ms: number) {
  const held = h.fakes.hold((r) => r.method === "GET" && r.path.includes(`/inApps/v1/subscriptions/${otid}`));
  void held.reached.then(() => setTimeout(held.release, ms));
}

describe("push: expiry at the send boundary", () => {
  it("the blob expires during a slow reconcile: 403 blob_expired, nothing sent", async () => {
    const h = H();
    const start = Math.ceil((Date.now() + 10 * 1000) / 1000) * 1000;
    const expires = start + 1000; // the subscription, and so the blob, end 1 s after the push starts
    // Registered 25 h earlier, so the push finds the status stale and reconciles.
    const { otid, deviceToken, blob } = await register(h, start - 25 * HOUR, expires);
    delayReconcile(h, otid, 2500);
    const r = await pushAt(h, blob, start);
    expect([r.status, r.json.error?.code]).toEqual([403, "blob_expired"]);
    expect(h.fakes.of(`/apns/3/device/${deviceToken}`)).toHaveLength(0);
  });

  it("the subscription expires during a slow reconcile: 402 subscription_inactive, nothing sent", async () => {
    const h = H();
    const start = Date.now() + 10 * 1000;
    const { otid, deviceToken, blob } = await register(h, start - 25 * HOUR, start + 10 * 24 * HOUR);
    // The store now reports the subscription ending 1 s after the push starts (cancelled, say).
    h.fakes.appstore.set(otid, { status: 1, productId: PUSH_PRODUCT, expiresDate: start + 1000 });
    delayReconcile(h, otid, 2500);
    const r = await pushAt(h, blob, start);
    expect([r.status, r.json.error?.code]).toEqual([402, "subscription_inactive"]);
    expect(h.fakes.of(`/apns/3/device/${deviceToken}`)).toHaveLength(0);
  });
});
