// The shipped defaults: 1000 delivered pushes per Ring per UTC day.
import { describe, expect, it } from "vitest";
import { DAY, type Harness, newRing, type Reply, T0 } from "../harness.ts";
import { appleRegister, payload, useHarness } from "./helpers.ts";

const H = useHarness({ QUOTA_PER_REF_DAY: "", ATTEMPTS_PER_REF_DAY: "" });

/**
 * A request the local dev server lost before the gateway answered: under load with 50 requests in
 * flight, wrangler's proxy answers some with a plain-text 5xx ("Error: Network connection lost", say).
 * Every answer of the gateway itself is a JSON object, so this never matches a real response, which is
 * never retried.
 */
const lostInTransport = (r: Reply) => r.status >= 500 && typeof r.json === "string";

/** One push; a request lost in transport is sent again (it may or may not have reached the gateway). */
async function pushOnce(h: Harness, blob: string, lost: { n: number; reasons: Set<string> }): Promise<Reply> {
  for (let i = 0; i < 5; i++) {
    const r = await h.push({ blob, sealedPayload: payload(16) }, T0);
    if (!lostInTransport(r)) return r;
    lost.n++;
    lost.reasons.add(`${r.status} ${String(r.json).split("\n")[0]!.slice(0, 100)}`);
  }
  throw new Error("five transport losses in a row");
}

describe("default per-Ring quota", () => {
  it("1000 delivered, then 429 quota_exceeded", async () => {
    const h = H();
    const { r, deviceToken } = await appleRegister(h, newRing(), T0, { sub: { expiresDate: T0 + 30 * DAY } });
    const blob = r.json.pushBlob as string;
    const lost = { n: 0, reasons: new Set<string>() };
    const answers: Reply[] = [];
    for (let batch = 0; batch < 20; batch++) {
      answers.push(...(await Promise.all(Array.from({ length: 50 }, () => pushOnce(h, blob, lost)))));
    }
    const delivered = answers.filter((x) => x.status === 200).length;
    const refused = answers.filter((x) => x.status === 429 && x.json.error.code === "quota_exceeded").length;
    // Every gateway answer is a delivery or the quota refusal, nothing else.
    const other = answers.filter((x) => x.status !== 200 && !(x.status === 429 && x.json.error.code === "quota_exceeded"));
    expect(other.map((x) => `${x.status} ${JSON.stringify(x.json).slice(0, 120)}`)).toEqual([]);
    expect(delivered + refused).toBe(answers.length);
    // What APNs received is the quota exactly. A request lost in transport after the gateway delivered
    // it counts there but not among the 200s; its resend then meets the full quota (429).
    const sent = h.fakes.of(`/apns/3/device/${deviceToken}`).length;
    expect(sent).toBe(1000);
    expect(delivered).toBeLessThanOrEqual(1000);
    expect(delivered + lost.n).toBeGreaterThanOrEqual(1000);
    if (lost.n === 0) expect(delivered).toBe(1000);
    if (lost.n > 0) console.log(`resent ${lost.n} requests lost in transport: ${[...lost.reasons].join(" | ")}`);
    const over = await pushOnce(h, blob, lost);
    expect(over.status).toBe(429);
    expect(over.json.error.code).toBe("quota_exceeded");
    expect(h.fakes.of(`/apns/3/device/${deviceToken}`)).toHaveLength(1000);
  }, 300_000); // local workerd adds ~12 ms per Durable Object call
});
