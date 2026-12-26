import { describe, expect, it } from "vitest";
import { decideClaim } from "../../core/claim.ts";
import { decideConsume, nextUtcMidnight, utcDay } from "../../core/quota.ts";
import { MemoryStore } from "../../core/store-memory.ts";

const limits = { deliveries: 2, attempts: 4 };

describe("quota", () => {
  it("utcDay and nextUtcMidnight roll at UTC midnight", () => {
    const lastMs = Date.UTC(2026, 9, 5, 23, 59, 59, 999);
    expect(utcDay(lastMs)).toBe("2026-10-05");
    expect(utcDay(lastMs + 1)).toBe("2026-10-06");
    expect(nextUtcMidnight(lastMs)).toBe(lastMs + 1);
    expect(nextUtcMidnight(lastMs + 1)).toBe(Date.UTC(2026, 9, 7));
  });

  it("counts deliveries and attempts; attempts are never refunded", async () => {
    const s = new MemoryStore();
    expect(await s.consumeQuota("r", "d", limits, "a1")).toEqual({ ok: true });
    expect(await s.consumeQuota("r", "d", limits, "a2")).toEqual({ ok: true });
    expect(await s.consumeQuota("r", "d", limits, "a3")).toEqual({ ok: false, reason: "quota" });
    expect(await s.refundQuota("r", "d", "a2")).toBe(true);
    expect(await s.consumeQuota("r", "d", limits, "a4")).toEqual({ ok: true });
    expect(await s.consumeQuota("r", "d", limits, "a5")).toEqual({ ok: false, reason: "attempts" });
    expect(s.quotas.get("r|d")).toMatchObject({ delivered: 2, attempts: 4 });
  });

  it("a refund applies at most once per attempt id, and never after settling", async () => {
    const s = new MemoryStore();
    await s.consumeQuota("r", "d", limits, "a1");
    await s.consumeQuota("r", "d", limits, "a2");
    expect(await s.refundQuota("r", "d", "a1")).toBe(true);
    expect(await s.refundQuota("r", "d", "a1")).toBe(false);
    await s.settleQuota("r", "d", "a2");
    expect(await s.refundQuota("r", "d", "a2")).toBe(false);
    expect(await s.refundQuota("r", "d", "never")).toBe(false);
    expect(s.quotas.get("r|d")).toMatchObject({ delivered: 1, pending: [] });
  });

  it("counters are per Ring and day: a delayed request for yesterday never touches today", async () => {
    const s = new MemoryStore();
    await s.consumeQuota("r", "d1", limits, "a1");
    await s.consumeQuota("r", "d1", limits, "a2");
    expect(await s.consumeQuota("r", "d2", limits, "b1")).toEqual({ ok: true });
    expect(await s.consumeQuota("r", "d1", limits, "a3")).toEqual({ ok: false, reason: "quota" });
    expect(await s.refundQuota("r", "d1", "a1")).toBe(true);
    expect(await s.refundQuota("r", "d2", "a2")).toBe(false);
    expect(s.quotas.get("r|d2")).toMatchObject({ delivered: 1, attempts: 1 });
    expect(decideConsume(null, "d", { deliveries: 0, attempts: 1 }, "x").result).toEqual({ ok: false, reason: "quota" });
  });
});

describe("claims", () => {
  it("one owner until expiry; release only by the owner", async () => {
    expect(decideClaim(null, "a", 0, 10)).toEqual({ next: { owner: "a", until: 10 }, won: true });
    expect(decideClaim({ owner: "a", until: 10 }, "b", 9, 10)).toEqual({ next: null, won: false });
    expect(decideClaim({ owner: "a", until: 10 }, "b", 10, 10).won).toBe(true);
    const s = new MemoryStore();
    expect(await s.claim("k", "a", 0, 100)).toBe(true);
    expect(await s.claim("k", "b", 1, 100)).toBe(false);
    await s.release("k", "b"); // not the owner: no effect
    expect(await s.claim("k", "b", 2, 100)).toBe(false);
    await s.release("k", "a");
    expect(await s.claim("k", "b", 3, 100)).toBe(true);
  });

  it("an expired holder's release does not delete its successor's lease", async () => {
    const s = new MemoryStore();
    expect(await s.claim("lease", "old", 0, 30)).toBe(true);
    expect(await s.claim("lease", "new", 31, 30)).toBe(true); // old holder expired
    await s.release("lease", "old");
    expect(await s.claim("lease", "third", 40, 30)).toBe(false);
  });
});
