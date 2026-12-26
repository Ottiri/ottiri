import { describe, expect, it } from "vitest";
import { ACK_GIVE_UP_MS, ACK_RETRY_CAP_MS, decideAddAck, decideSettleAck, nextAttempt } from "../../core/ack.ts";
import { MemoryStore } from "../../core/store-memory.ts";

const ack = { hash: "h1", ref: "play:r", sealed: "s1", productId: "ottiri.push" };

describe("Play acknowledgement obligations", () => {
  it("adds once per token, due at once; a second add keeps the record", () => {
    const a = decideAddAck(null, ack, 100);
    expect(a.next).toEqual({ ...ack, firstAt: 100, attempts: 0, nextAt: 100, v: 1 });
    const b = decideAddAck(a.next, { ...ack, productId: "other" }, 500);
    expect(b).toEqual({ next: null, result: a.next });
  });

  it("settles only the version attempted (compare and delete / set)", () => {
    const ob = decideAddAck(null, ack, 100).next!;
    expect(decideSettleAck(ob, 2, { done: true })).toEqual({ next: null, deleted: false });
    expect(decideSettleAck(null, 1, { done: true })).toEqual({ next: null, deleted: false });
    expect(decideSettleAck(ob, 1, { done: true })).toEqual({ next: null, deleted: true });
    expect(decideSettleAck(ob, 1, { done: false, nextAt: 900 }).next).toMatchObject({ attempts: 1, nextAt: 900, v: 2 });
  });

  it("backs off exponentially from the base, capped at 6 h, and gives up after 70 h", () => {
    const ob = { firstAt: 0 };
    expect(nextAttempt(ob, 1, 1000, 60_000)).toBe(61_000);
    expect(nextAttempt(ob, 2, 1000, 60_000)).toBe(121_000);
    expect(nextAttempt(ob, 5, 1000, 60_000)).toBe(1000 + 16 * 60_000);
    expect(nextAttempt(ob, 20, 1000, 60_000)).toBe(1000 + ACK_RETRY_CAP_MS);
    expect(nextAttempt(ob, 20, ACK_GIVE_UP_MS - 1000, 60_000)).toBe(ACK_GIVE_UP_MS);
    expect(nextAttempt(ob, 20, ACK_GIVE_UP_MS, 60_000)).toBeNull();
    // With the default base, the first ~70 h hold about 16 attempts.
    let now = 0;
    let n = 0;
    for (let at: number | null = 0; at !== null; n++) {
      now = at;
      at = nextAttempt(ob, n + 1, now, 60_000);
    }
    expect(n).toBeGreaterThan(10);
    expect(n).toBeLessThan(25);
  });

  it("the memory store lists due records earliest first and keeps one per token", async () => {
    const s = new MemoryStore();
    await s.addAck(ack, 100);
    await s.addAck({ ...ack, hash: "h2" }, 50);
    const [a2, a1] = await s.dueAcks(100, 10);
    expect([a2!.hash, a1!.hash]).toEqual(["h2", "h1"]);
    await s.settleAck("h1", 1, { done: false, nextAt: 1000 });
    expect((await s.dueAcks(999, 10)).map((a) => a.hash)).toEqual(["h2"]);
    await s.settleAck("h1", 1, { done: true }); // a stale version: no effect
    expect((await s.dueAcks(1000, 10)).map((a) => a.hash)).toEqual(["h2", "h1"]);
  });
});
