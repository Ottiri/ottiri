// The clock is read once the body has arrived, and again for the expired-pass window, the `at` window
// and the issuance time; a body that does not arrive within BODY_TIMEOUT_MS is refused (408). These
// requests use the real clock shifted by x-test-offset, so time passes while the body streams in.
import { describe, expect, it } from "vitest";
import { DAY, type Harness, HOSTED_PRODUCT, newRing, startHarness, T0, targetFromEnv } from "../harness.ts";
import { registerBody } from "../ring.ts";
import { appleRegister, sec, useHarness } from "./helpers.ts";

const H = useHarness({ BODY_TIMEOUT_MS: "3000" });
/** POSTs `body` in two halves `gapMs` apart, with the gateway's clock at real time + `offset`. */
async function slowPost(h: Harness, path: string, body: string, offset: number, gapMs: number) {
  const half = Math.floor(body.length / 2);
  const enc = new TextEncoder();
  const stream = new ReadableStream<Uint8Array>({
    async start(c) {
      c.enqueue(enc.encode(body.slice(0, half)));
      await new Promise((r) => setTimeout(r, gapMs));
      c.enqueue(enc.encode(body.slice(half)));
      c.close();
    },
  });
  const res = await fetch(h.url + path, {
    method: "POST",
    headers: { "content-type": "application/json", "x-test-offset": String(offset) },
    body: stream,
    duplex: "half",
  } as RequestInit);
  const text = await res.text();
  return { status: res.status, json: JSON.parse(text) };
}

describe("slow request bodies", () => {
  it("the expired-pass window is decided after the body arrived: a body that crosses the cutoff is refused", async () => {
    const h = H();
    const ring = newRing();
    const { r } = await appleRegister(h, ring, T0, { sub: { expiresDate: T0 + 365 * DAY, productId: HOSTED_PRODUCT } });
    const token = r.json.hosted.token as string;
    const cutoff = T0 + 7 * DAY + 30 * DAY; // the pass's expiresAt + 30 days
    const body = JSON.stringify(registerBody({ ringId: ring, platform: "ios", at: sec(cutoff), proof: { type: "hosted", token } }, ring.phone, ring.tokens));
    // The request starts 500 ms before the cutoff; its body takes 1.5 s.
    const late = await slowPost(h, "/v2/register", body, cutoff - 500 - Date.now(), 1500);
    expect(late.status).toBe(401);
    expect(late.json.error.code).toBe("proof_invalid");
    // The same, fast, is still inside the window.
    const fast = await slowPost(h, "/v2/register", body, cutoff - 2000 - Date.now(), 0);
    expect(fast.status).toBe(200);
    // Issued at the time of issuance, not at request entry.
    const claims = JSON.parse(Buffer.from(fast.json.hosted.token.split(".")[1], "base64url").toString());
    expect(claims.issuedAt).toBeGreaterThanOrEqual(Math.floor((cutoff - 2000) / 1000));
  });

  it("a body that stalls past BODY_TIMEOUT_MS is refused with 408 request_timeout", async () => {
    const h = H();
    const ring = newRing();
    const body = JSON.stringify(registerBody({ ringId: ring, platform: "ios", at: sec(Date.now()), proof: { type: "grant" } }, ring.phone, ring.tokens));
    const r = await slowPost(h, "/v2/register", body, 0, 4500);
    expect(r.status).toBe(408);
    expect(r.json.error.code).toBe("request_timeout");
  }, 20_000);

  it.runIf(targetFromEnv() === "memory")("`at` is checked again before anything is issued: a request that leaves the window while it is verified gets nothing", async () => {
    // The membership check is slowed down by 1.5 s (a store hook), and the request's `at` is 1 s from the edge.
    const h = await startHarness({
      target: "memory",
      wrapStore: (inner) =>
        new Proxy(inner, {
          get(t, prop, recv) {
            if (prop === "verifyMembership")
              return async (...a: Parameters<typeof inner.verifyMembership>) => {
                await new Promise((r) => setTimeout(r, 1500));
                return t.verifyMembership(...a);
              };
            const v = Reflect.get(t, prop, recv) as unknown;
            return typeof v === "function" ? v.bind(t) : v;
          },
        }),
    });
    try {
      const ring = newRing();
      const { signedTransaction } = await h.apple({ expiresDate: Date.now() + 30 * DAY }, Date.now());
      const post = async (at: number) => {
        const body = JSON.stringify(registerBody({ ringId: ring, platform: "ios", deviceToken: "t", at, proof: { type: "appstore", signedTransaction } }, ring.phone, ring.tokens));
        return slowPost(h, "/v2/register", body, 0, 0);
      };
      const edge = await post(sec(Date.now()) - 300 + 1);
      expect([edge.status, edge.json.error.code]).toEqual([401, "request_expired"]);
      expect(edge.json.pushBlob).toBeUndefined();
      expect((await post(sec(Date.now()) - 290)).status).toBe(200);
    } finally {
      await h.stop();
    }
  }, 20_000);
});
