// The adapters' own acknowledgement schedulers: an owed Play acknowledgement is retried with no
// further traffic. Workers: the AckQueue Durable Object's alarm. Deno: a Deno KV queue message per
// record (main.ts adds a Deno.cron backstop). Memory: tickAcks, driven here on a timer. These run
// on the real clock (the schedulers' timers do), with a 300 ms first backoff.
import { describe, expect, it } from "vitest";
import { DAY, type Harness, newRing } from "../harness.ts";
import { playRegister, useHarness } from "./helpers.ts";

const H = useHarness({ TEST_ACK_SCHEDULER: "", ACK_RETRY_BASE_MS: "300" });
const PENDING = "ACKNOWLEDGEMENT_STATE_PENDING";
const ACKED = "ACKNOWLEDGEMENT_STATE_ACKNOWLEDGED";

const acks = (h: Harness, token: string) => h.fakes.of("/play/").filter((r) => r.method === "POST" && r.path.endsWith(`/tokens/${token}:acknowledge`));
const state = (h: Harness, token: string) => (h.fakes.play.get(token) as { acknowledgementState?: string }).acknowledgementState;

/** Waits until `done` holds, running the memory target's scheduler meanwhile (the others run their own). */
async function until(h: Harness, done: () => boolean, ms = 15_000): Promise<void> {
  const end = Date.now() + ms;
  while (!done()) {
    if (Date.now() > end) throw new Error("the scheduler did not get there in time");
    if (h.target === "memory") await h.tickAcks(Date.now());
    await new Promise((r) => setTimeout(r, 100));
  }
}

describe("acknowledgement scheduler", () => {
  it("a failed acknowledgement with no further traffic is retried by the scheduler and succeeds", async () => {
    const h = H();
    const now = Date.now();
    const token = h.playSub({ acknowledgementState: PENDING, expiresAt: now + 30 * DAY });
    h.fakes.playAck.set(token, { status: 503 });
    expect((await playRegister(h, newRing(), token, now)).status).toBe(200);
    expect(acks(h, token)).toHaveLength(1);
    // Still failing: the scheduler keeps trying with no request at all.
    await until(h, () => acks(h, token).length >= 2);
    h.fakes.playAck.delete(token);
    await until(h, () => state(h, token) === ACKED);
    // Done: the record is gone, nothing more is sent.
    const n = acks(h, token).length;
    await new Promise((r) => setTimeout(r, 1500));
    if (h.target === "memory") await h.tickAcks(Date.now() + DAY);
    expect(acks(h, token)).toHaveLength(n);
  });

  it("409 concurrentUpdate is retried later without a new store reconcile", async () => {
    const h = H();
    const now = Date.now();
    const token = h.playSub({ acknowledgementState: PENDING, expiresAt: now + 30 * DAY });
    h.fakes.playAck.set(token, { status: 409, body: { error: { code: 409, status: "ABORTED", message: "concurrentUpdate" } } });
    expect((await playRegister(h, newRing(), token, now)).status).toBe(200);
    const gets = () => h.fakes.of("/play/").filter((r) => r.method === "GET" && r.path.endsWith(`/tokens/${token}`)).length;
    const before = gets();
    h.fakes.playAck.delete(token);
    await until(h, () => state(h, token) === ACKED);
    expect(acks(h, token)).toHaveLength(2);
    expect(gets()).toBe(before);
  });

  it("a replacement token keeps the older token's obligation: both are acknowledged", async () => {
    const h = H();
    const now = Date.now();
    const ring = newRing();
    const old = h.playSub({ acknowledgementState: PENDING, expiresAt: now + 30 * DAY });
    h.fakes.playAck.set(old, { status: 503 });
    expect((await playRegister(h, ring, old, now)).status).toBe(200);
    // An upgrade: a new token whose linkedPurchaseToken is the old one, also unacknowledged.
    const fresh = h.playSub({ acknowledgementState: PENDING, linkedPurchaseToken: old, startTime: new Date(now + 1000).toISOString(), expiresAt: now + 30 * DAY });
    h.fakes.playAck.set(fresh, { status: 503 });
    expect((await playRegister(h, ring, fresh, now + 1000)).status).toBe(200);
    expect(acks(h, old).length).toBeGreaterThanOrEqual(1);
    expect(acks(h, fresh).length).toBeGreaterThanOrEqual(1);
    h.fakes.playAck.delete(old);
    h.fakes.playAck.delete(fresh);
    await until(h, () => state(h, old) === ACKED && state(h, fresh) === ACKED);
  });
});
