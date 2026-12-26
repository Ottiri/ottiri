// Entitlement records: the pure decisions every store runs atomically.
import { describe, expect, it } from "vitest";
import { decideRegister, decideStatus, type EntitlementRecord, MAX_CREDITS, MAX_PHONES, playRelation, type RegisterReq, rfc3339Nanos } from "../../core/record.ts";
import type { EntitlementStatus, PlaySource } from "../../core/store.ts";

const DAY = 86400_000;
const NOW = 1_800_000_000_000;
const status = (o: Partial<EntitlementStatus> = {}): EntitlementStatus => ({ tier: "hosted", subExpiresAt: NOW + 30 * DAY, revoked: false, verifiedAt: NOW, periodEnd: NOW + 30 * DAY, ...o });
const store = (o: Partial<RegisterReq> & { st?: Partial<EntitlementStatus> } = {}): RegisterReq => {
  const { st, ...rest } = o;
  return { kind: "store", ringId: "ringA", signKey: "k1", store: { status: status(st), platform: "ios" }, credit: "first", ...rest };
};
const at = Math.floor(NOW / 1000);

/** Applies requests in order, as a store does, and counts writes. */
function run(reqs: [RegisterReq, number?][], start: EntitlementRecord | null = null) {
  let rec = start;
  let writes = 0;
  const results = reqs.map(([r, now]) => {
    const d = decideRegister(rec, r, now ?? NOW);
    if (d.next) {
      rec = d.next;
      writes++;
    }
    return d.result;
  });
  return { rec: rec!, writes, results, last: results[results.length - 1]! };
}

describe("phones: one destination per key, ordered by `at`", () => {
  it("a newer `at` replaces the destination; an older one, or the same second with another token, changes nothing", () => {
    const first = run([[store({ phone: { tokenHash: "X", at } })]]);
    expect(first.rec.phones).toEqual({ k1: { tokenHash: "X", at } });
    const rotated = run([[store({ phone: { tokenHash: "Y", at: at + 10 } })]], first.rec);
    expect(rotated.rec.phones.k1).toEqual({ tokenHash: "Y", at: at + 10 });
    // A replay of the first request, and a reordered older one.
    for (const phone of [{ tokenHash: "X", at }, { tokenHash: "Z", at: at + 5 }, { tokenHash: "Z", at: at + 10 }]) {
      const r = run([[store({ phone })]], rotated.rec);
      expect(r.last).toMatchObject({ ok: false, reason: "superseded" });
      expect(r.writes).toBe(0);
    }
    // The exact request again is accepted and writes nothing.
    const again = run([[store({ phone: { tokenHash: "Y", at: at + 10 } })]], rotated.rec);
    expect(again.last.ok).toBe(true);
    expect(again.writes).toBe(0);
  });

  it("a registration without a destination neither clears one nor adds a key", () => {
    const first = run([[store({ phone: { tokenHash: "X", at } })]]);
    const r = run([[store({ st: { verifiedAt: NOW + 1000 } })], [store({ signKey: "k2", st: { verifiedAt: NOW + 2000 } })]], first.rec);
    expect(r.rec.phones).toEqual({ k1: { tokenHash: "X", at } });
    // Only the status version was written.
    expect(r.rec.store!.verifiedAt).toBe(NOW + 2000);
  });

  it(`a store ref holds ${MAX_PHONES} keys: one more evicts the least recently registered, and a replay cannot bring it back`, () => {
    const reqs: [RegisterReq][] = [];
    for (let i = 0; i <= MAX_PHONES; i++) reqs.push([store({ signKey: `k${i}`, phone: { tokenHash: `t${i}`, at: at + i } })]);
    const full = run(reqs.slice(0, MAX_PHONES));
    expect(Object.keys(full.rec.phones)).toHaveLength(MAX_PHONES);
    const over = run(reqs.slice(MAX_PHONES), full.rec);
    expect(Object.keys(over.rec.phones)).toHaveLength(MAX_PHONES);
    expect(over.rec.phones.k0).toBeUndefined();
    expect(over.rec.floor).toBe(at);
    // The evicted phone's own old request, replayed.
    expect(run([reqs[0]!], over.rec).last).toMatchObject({ ok: false, reason: "superseded" });
    // A key that asks with an older `at` than everyone who holds a place gets none, and evicts nobody.
    const oldest = run([[store({ signKey: "late", phone: { tokenHash: "t", at } })]], { ...over.rec, floor: 0 });
    expect(oldest.last).toMatchObject({ ok: false, reason: "superseded" });
    expect(oldest.writes).toBe(0);
    // It registers again with a current `at`, and the next least recent one goes.
    const back = run([[store({ signKey: "k0", phone: { tokenHash: "t0", at: at + 100 } })]], over.rec);
    expect(back.rec.phones.k0).toBeDefined();
    expect(back.rec.phones.k1).toBeUndefined();
    expect(Object.keys(back.rec.phones)).toHaveLength(MAX_PHONES);
  });

  it("a Ring grant keeps only phones of the pinned Roster; a phone grant keeps its one key", () => {
    const ring = (signKey: string, mobiles: string[], n: number): RegisterReq => ({ kind: "ring", ringId: "ringA", signKey, grant: { tier: "push", expiresAt: NOW + DAY }, phone: { tokenHash: signKey, at: at + n }, mobiles, pin: { seq: 1, version: 2, hash: "h" }, credit: "first" });
    const r = run([[ring("a", ["a", "b"], 0)], [ring("b", ["a", "b"], 1)], [ring("c", ["b", "c"], 2)]]);
    expect(Object.keys(r.rec.phones).sort()).toEqual(["b", "c"]);
    const many = Array.from({ length: 15 }, (_, i) => `m${i}`);
    expect(Object.keys(run(many.map((k, i) => [ring(k, many, i)] as [RegisterReq])).rec.phones)).toHaveLength(15);
    // No destination and nothing to keep: no record at all.
    const none = run([[{ kind: "ring", ringId: "ringA", signKey: "a", grant: { tier: "hosted", expiresAt: NOW + DAY }, mobiles: ["a"], credit: "first" }]]);
    expect(none.writes).toBe(0);
    expect(none.last).toMatchObject({ ok: true, hosted: true });
  });
});

describe("Ring-grant pruning is ordered by the pin's identity", () => {
  const ring = (signKey: string, mobiles: string[], pin: [seq: number, version: number, hash: string], n: number): RegisterReq => ({
    kind: "ring",
    ringId: "ringA",
    signKey,
    grant: { tier: "push", expiresAt: NOW + DAY },
    phone: { tokenHash: signKey, at: at + n },
    mobiles,
    pin: { seq: pin[0], version: pin[1], hash: pin[2] },
    credit: "first",
  });

  it("a delayed registration verified against an older pin does not remove a phone enrolled since", () => {
    // A was verified at version 2 ([A]); the Ring adds B (version 3) and B registers; then A's update arrives.
    const r = run([[ring("B", ["A", "B"], [2, 3, "h3"], 1)], [ring("A", ["A"], [1, 2, "h2"], 0)]]);
    expect(Object.keys(r.rec.phones).sort()).toEqual(["A", "B"]);
    expect(r.rec.pin).toEqual({ seq: 2, version: 3, hash: "h3" });
    // The same pin, and a newer one, do prune.
    expect(Object.keys(run([[ring("A", ["A"], [2, 3, "h3"], 4)]], r.rec).rec.phones)).toEqual(["A"]);
    const removed = run([[ring("A", ["A"], [3, 4, "h4"], 5)]], r.rec);
    expect(Object.keys(removed.rec.phones)).toEqual(["A"]);
    expect(removed.rec.pin).toEqual({ seq: 3, version: 4, hash: "h4" });
    // An older snapshot cannot undo that, nor the stored identity.
    const late = run([[ring("B", ["A", "B"], [2, 3, "h3"], 6)]], removed.rec);
    expect(late.rec.pin).toEqual({ seq: 3, version: 4, hash: "h4" });
  });

  it("across a recovery at the same version: a request verified on the wrong branch never prunes the repaired branch's phones", () => {
    // The wrong branch was pinned at version 3 with [A]; the operator's anchor replaced it by the real
    // branch at version 3 with [B] (a later generation). B registers; then A's delayed request arrives.
    const wrong: [number, number, string] = [1, 3, "fork"];
    const real: [number, number, string] = [2, 3, "real"];
    const r = run([[ring("A", ["A"], wrong, 0)], [ring("B", ["B"], real, 1)], [ring("A", ["A"], wrong, 2)]]);
    expect(r.rec.phones.B).toEqual({ tokenHash: "B", at: at + 1 });
    expect(r.rec.pin).toEqual({ seq: 2, version: 3, hash: "real" });
    // In the other order of arrival too, and for a snapshot that claims the same generation with another head.
    const other = run([[ring("B", ["B"], real, 1)], [ring("A", ["A"], wrong, 2)], [ring("A", ["A"], [2, 3, "fork"], 3)]]);
    expect(other.rec.phones.B).toBeDefined();
    expect(other.rec.pin).toEqual({ seq: 2, version: 3, hash: "real" });
    // After the recovery a later version on the real branch prunes normally: B is removed, C enrolled.
    const bumped = run([[ring("C", ["C"], [3, 4, "real4"], 5)]], r.rec);
    expect(Object.keys(bumped.rec.phones)).toEqual(["C"]);
    expect(bumped.rec.pin).toEqual({ seq: 3, version: 4, hash: "real4" });
  });
});

describe("writes: nothing unchanged is written", () => {
  it("ordering is authoritative: an accepted `at` is stored even when the destination is unchanged, so a delayed older request cannot win", () => {
    // X at t=0, Y at t=10, Y again at t=30 (accepted), then a delayed, validly signed X request of t=20.
    const r = run([
      [store({ phone: { tokenHash: "X", at } })],
      [store({ st: { verifiedAt: NOW + 10_000 }, phone: { tokenHash: "Y", at: at + 10 } })],
      [store({ st: { verifiedAt: NOW + 30_000 }, phone: { tokenHash: "Y", at: at + 30 } })],
      [store({ st: { verifiedAt: NOW + 31_000 }, phone: { tokenHash: "X", at: at + 20 } })],
    ]);
    expect(r.results.map((x) => (x.ok ? "ok" : x.reason))).toEqual(["ok", "ok", "ok", "superseded"]);
    expect(r.rec.phones.k1).toEqual({ tokenHash: "Y", at: at + 30 });
    expect(r.writes).toBe(3);
  });

  it("a key that keeps registering the same destination stays recent for the fuse", () => {
    const reqs: [RegisterReq][] = [];
    for (let i = 0; i < MAX_PHONES; i++) reqs.push([store({ signKey: `k${i}`, phone: { tokenHash: `t${i}`, at: at + i } })]);
    // k0, the oldest, registers its same destination again; then an 11th key arrives.
    reqs.push([store({ signKey: "k0", phone: { tokenHash: "t0", at: at + 50 } })]);
    reqs.push([store({ signKey: "new", phone: { tokenHash: "tn", at: at + 60 } })]);
    const r = run(reqs);
    expect(r.rec.phones.k0).toEqual({ tokenHash: "t0", at: at + 50 });
    expect(r.rec.phones.k1).toBeUndefined();
    expect(r.rec.phones.new).toBeDefined();
  });

  it("an accepted status version is stored, so an older status that arrives later cannot replace it", () => {
    // Read active at t=0 and again at t=30 (nothing but the version differs); a refund observed at t=20 arrives last.
    const r = run([[store()], [store({ st: { verifiedAt: NOW + 30_000 } })]]);
    expect(r.writes).toBe(2);
    expect(r.rec.store!.verifiedAt).toBe(NOW + 30_000);
    const late = decideStatus(r.rec, status({ revoked: true, verifiedAt: NOW + 20_000 }));
    expect(late.next).toBeNull();
    expect(late.record!.store!.revoked).toBe(false);
    // The same through a registration that carries the older read.
    expect(run([[store({ st: { subExpiresAt: NOW + 5 * DAY, periodEnd: NOW + 5 * DAY, verifiedAt: NOW + 20_000 } })]], r.rec).rec.store!.subExpiresAt).toBe(NOW + 30 * DAY);
  });

  it("only the exact request again writes nothing", () => {
    const first = run([[store({ phone: { tokenHash: "X", at } })]]);
    expect(run([[store({ phone: { tokenHash: "X", at } })]], first.rec).writes).toBe(0);
    expect(run([[store({ st: { verifiedAt: NOW + 1 } })]], first.rec).writes).toBe(1);
    expect(run([[store({ phone: { tokenHash: "X", at: at + 1 } })]], first.rec).writes).toBe(1);
  });

  it("a winner that is not entitled writes nothing; an older request status never replaces a newer stored one", () => {
    expect(run([[store({ st: { subExpiresAt: NOW - 1 } })]]).writes).toBe(0);
    const revoked = run([[store()], [store({ st: { revoked: true, verifiedAt: NOW + 5000 } })]]);
    expect(revoked.last).toMatchObject({ ok: false, reason: "inactive" });
    const first = run([[store()]]);
    const refunded = decideStatus(first.rec, { ...status({ revoked: true, verifiedAt: NOW + 5000 }) }).next!;
    const late = run([[store({ st: { verifiedAt: NOW + 1000 }, phone: { tokenHash: "X", at } })]], refunded);
    expect(late.last).toMatchObject({ ok: false, reason: "inactive" });
    expect(late.writes).toBe(0);
  });
});

describe("Hosted credit: each period once, to one Ring", () => {
  const E1 = NOW + 30 * DAY;
  const E2 = NOW + 60 * DAY;
  const reg = (ringId: string, periodEnd: number | undefined, o: Partial<RegisterReq> = {}, n = 0) =>
    store({ ringId, st: { verifiedAt: NOW + n, subExpiresAt: periodEnd ?? E1 + 3 * DAY, ...(periodEnd === undefined ? { periodEnd: undefined } : { periodEnd }) }, ...o });

  it("the first Ring that asks gets the period; another Ring gets push only; the next period goes to whoever asks first", () => {
    const r = run([[reg("ringA", E1)], [reg("ringB", E1, {}, 1)], [reg("ringA", E1, {}, 2)], [reg("ringB", E2, {}, 3)], [reg("ringA", E2, {}, 4)]]);
    expect(r.results.map((x) => x.ok && x.hosted)).toEqual([true, false, true, true, false]);
    expect(r.rec.credits).toEqual([{ end: E1, ringId: "ringA" }, { end: E2, ringId: "ringB" }]);
    // The renewal shows a little before the old period ends: ringA keeps nothing new, and its old period is still its own.
    expect(run([[reg("ringA", E1, {}, 5)]], r.rec).last).toMatchObject({ ok: true, hosted: true });
  });

  it("a push purchase credits nothing; an upgrade to hosted is credited when it is seen", () => {
    const r = run([[store({ st: { tier: "push" } })], [store({ st: { tier: "hosted", verifiedAt: NOW + 1 } })]]);
    expect(r.results.map((x) => x.ok && x.hosted)).toEqual([false, true]);
  });

  it("billing grace extends the credited Ring's access and credits nothing new", () => {
    const r = run([[reg("ringA", E1)], [reg("ringA", undefined, {}, 1)], [reg("ringB", undefined, {}, 2)]]);
    expect(r.results.map((x) => x.ok && x.hosted)).toEqual([true, true, false]);
    expect(r.rec.credits).toHaveLength(1);
    // First seen in grace: nothing was ever credited, and grace credits nothing.
    expect(run([[reg("ringB", undefined)]]).last).toMatchObject({ ok: true, hosted: false });
  });

  it("a routing-pass renewal credits a new period only to the Ring that had the last one", () => {
    const base = run([[reg("ringA", E1)]]).rec;
    expect(run([[reg("ringA", E2, { credit: "same" }, 1)]], base).last).toMatchObject({ ok: true, hosted: true });
    const other = run([[reg("ringB", E2, { credit: "same" }, 1)]], base);
    expect(other.last).toMatchObject({ ok: true, hosted: false });
    expect(other.rec.credits).toHaveLength(1);
    expect(run([[reg("ringB", E2, { credit: "same" })]]).last).toMatchObject({ ok: true, hosted: false });
  });

  it("a refund keeps the history: the same period is never credited again, a new one is", () => {
    const a = run([[reg("ringA", E1)]]).rec;
    const refunded = decideStatus(a, status({ revoked: true, verifiedAt: NOW + 10 })).next!;
    expect(refunded.credits).toEqual(a.credits);
    expect(run([[reg("ringB", E1, {}, 5)]], refunded).last).toMatchObject({ ok: false, reason: "inactive" });
    // Rebought: the store reports the same period again (not credited to B), then a new one.
    expect(run([[reg("ringB", E1, {}, 20)]], refunded).last).toMatchObject({ ok: true, hosted: false });
    expect(run([[reg("ringB", E2, {}, 20)]], refunded).last).toMatchObject({ ok: true, hosted: true });
  });

  it(`keeps ${MAX_CREDITS} periods, forgets only ended ones, and never credits a period twice`, () => {
    let rec: EntitlementRecord | null = null;
    for (let i = 0; i < 12; i++) {
      const now = NOW + i * 30 * DAY;
      const end = now + 30 * DAY;
      const d = decideRegister(rec, store({ ringId: `ring${i}`, st: { verifiedAt: now, subExpiresAt: end, periodEnd: end } }), now);
      expect(d.result).toMatchObject({ ok: true, hosted: true });
      rec = d.next;
    }
    expect(rec!.credits).toHaveLength(MAX_CREDITS);
    expect(rec!.credits[MAX_CREDITS - 1]!.ringId).toBe("ring11");
    // Eight periods that all still run (plan changes): a ninth is not credited rather than forgetting one.
    let odd: EntitlementRecord | null = null;
    for (let i = 0; i < 9; i++) {
      const end = NOW + (i + 1) * DAY;
      const d = decideRegister(odd, store({ ringId: `ring${i}`, st: { verifiedAt: NOW + i, subExpiresAt: end, periodEnd: end } }), NOW);
      expect(d.result).toMatchObject({ ok: true, hosted: i < MAX_CREDITS });
      odd = d.next ?? odd;
    }
    expect(odd!.credits).toHaveLength(MAX_CREDITS);
  });

  it("a phone grant credits the Ring it is first used in, until it ends; a Ring grant is its Ring's", () => {
    const g = (ringId: string, credit: RegisterReq["credit"] = "first"): RegisterReq => ({ kind: "phone", ringId, signKey: "k1", grant: { tier: "hosted", expiresAt: NOW + 300 * DAY }, credit });
    const r = run([[g("ringA", "none")], [g("ringA")], [g("ringB")], [g("ringA")]]);
    expect(r.results.map((x) => x.ok && x.hosted)).toEqual([false, true, false, true]);
    expect(r.rec.credits).toEqual([{ end: NOW + 300 * DAY, ringId: "ringA" }]);
    // The operator extends the grant: it stays with its Ring.
    const longer: RegisterReq = { ...g("ringB"), grant: { tier: "hosted", expiresAt: NOW + 600 * DAY } };
    expect(run([[longer]], r.rec).last).toMatchObject({ ok: true, hosted: false });
    const push: RegisterReq = { ...g("ringC"), grant: { tier: "push", expiresAt: NOW + DAY } };
    expect(run([[push]]).last).toMatchObject({ ok: true, hosted: false });
  });
});

describe("Play lineage and status ordering", () => {
  const src = (hash: string, prev: string | null, startNs?: string): PlaySource => ({ hash, sealed: `sealed-${hash}`, links: [[hash, prev]], ...(startNs ? { startNs } : {}) });

  it("an older token of the lineage is obsolete; the newest replaces; the same token keeps its sealed copy", () => {
    const one = run([[store({ store: { status: { ...status(), play: src("t1", null) }, platform: "android" } })]]);
    const two = run([[store({ store: { status: { ...status({ verifiedAt: NOW + 1 }), play: src("t2", "t1") }, platform: "android" } })]], one.rec);
    expect(two.rec.store!.play!.newest).toBe("t2");
    const old = run([[store({ store: { status: { ...status({ verifiedAt: NOW + 2 }), play: src("t1", null) }, platform: "android" } })]], two.rec);
    expect(old.last).toMatchObject({ ok: false, reason: "obsolete" });
    const same = run([[store({ store: { status: { ...status({ verifiedAt: NOW + 3 }), play: { ...src("t2", "t1"), sealed: "another-seal" } }, platform: "android" } })]], two.rec);
    expect(same.rec.store!.play!.sealed).toBe("sealed-t2");
    expect(playRelation(two.rec.store!.play, src("t9", null, "5"))).toBe("older");
    expect(decideStatus(two.rec, { ...status({ subExpiresAt: 0, verifiedAt: NOW + 9 }), play: src("t1", null) }).next).toBeNull();
  });

  it("a status update keeps phones and credits, drops an older status, and always records a notification", () => {
    const rec = run([[store({ phone: { tokenHash: "X", at } })]]).rec;
    const newer = decideStatus(rec, status({ subExpiresAt: 5, verifiedAt: NOW + 1, periodEnd: undefined }));
    expect(newer.next).toMatchObject({ phones: rec.phones, credits: rec.credits, store: { subExpiresAt: 5 } });
    expect(newer.next!.store!.periodEnd).toBeUndefined();
    expect(decideStatus(rec, status({ subExpiresAt: 5, verifiedAt: NOW - 1 })).next).toBeNull();
    const marked = decideStatus(rec, status({ subExpiresAt: 5, verifiedAt: NOW - 1 }), { uuid: "u", expiresAt: NOW + DAY, now: NOW });
    expect(marked.next!.store).toMatchObject({ subExpiresAt: rec.store!.subExpiresAt, notified: { u: NOW + DAY } });
    expect(decideStatus(null, status()).record).toBeNull();
    expect(decideStatus({ phones: {}, credits: [] }, status()).record).toBeNull();
  });

  it("rfc3339Nanos keeps every fractional digit", () => {
    expect(rfc3339Nanos("2026-09-01T00:00:00.000000001Z")).toBe((BigInt(Date.parse("2026-09-01T00:00:00Z")) * 1_000_000n + 1n).toString());
    expect(rfc3339Nanos("nonsense")).toBeUndefined();
  });
});
