// deno test --unstable-kv adapters/deno/ : the Deno KV store under contention.
import { codeHash, DAY_S, MAX_GRANTS, randomCode } from "../../core/access.ts";
import type { RegisterReq } from "../../core/record.ts";
import { TestRing } from "../../test/ring.ts";
import { KvStore } from "./kv-store.ts";

function assertEquals(a: unknown, b: unknown, msg = "") {
  if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`${msg} expected ${JSON.stringify(b)}, got ${JSON.stringify(a)}`);
}

const NOW = 1_800_000_000_000;
const DAY = 86400_000;
const at = Math.floor(NOW / 1000);
const status = (tier: "push" | "hosted" = "hosted") => ({ tier, subExpiresAt: NOW + 30 * DAY, revoked: false, verifiedAt: NOW, periodEnd: NOW + 30 * DAY });
const req = (ringId: string, signKey: string, n = 0): RegisterReq => ({
  kind: "store",
  ringId,
  signKey,
  store: { status: status(), platform: "ios" },
  phone: { tokenHash: `t-${signKey}`, at: at + n },
  credit: "first"
});

Deno.test("concurrent quota consumption admits exactly the limit", async () => {
  const kv = await Deno.openKv(":memory:");
  const s = new KvStore(kv);
  const res = await Promise.all(Array.from({ length: 30 }, (_, i) => s.consumeQuota("ring", "2026-10-05", { deliveries: 7, attempts: 100 }, `a${i}`)));
  assertEquals(res.filter((r) => r.ok).length, 7, "delivered");
  const q = (await kv.get<{ attempts: number; delivered: number }>(["q", "ring", "2026-10-05"])).value!;
  assertEquals([q.delivered, q.attempts], [7, 30]);
  kv.close();
});

Deno.test("two Rings ask for one period at once: exactly one is credited", async () => {
  const kv = await Deno.openKv(":memory:");
  const s = new KvStore(kv);
  const res = await Promise.all(Array.from({ length: 10 }, (_, i) => s.register("ios:1", req(`ring${i}`, `k${i}`, i), NOW)));
  assertEquals(res.filter((r) => r.ok).length, 10, "registered");
  const credited = res.map((r, i) => (r.ok && r.hosted ? i : -1)).filter((i) => i >= 0);
  assertEquals(credited.length, 1, "credited");
  const rec = (await s.getRecord("ios:1"))!;
  assertEquals(rec.credits, [{ end: NOW + 30 * DAY, ringId: `ring${credited[0]}` }]);
  assertEquals(Object.keys(rec.phones).length, 10);
  kv.close();
});

Deno.test("more than 10 keys at once: the 10 most recently registered keep a destination, in any order of arrival", async () => {
  const kv = await Deno.openKv(":memory:");
  const s = new KvStore(kv);
  const res = await Promise.all(Array.from({ length: 25 }, (_, i) => s.register("ios:2", req("ring", `k${String(i).padStart(2, "0")}`, i), NOW)));
  const rec = (await s.getRecord("ios:2"))!;
  assertEquals(Object.keys(rec.phones).sort(), Array.from({ length: 10 }, (_, i) => `k${15 + i}`));
  // The floor is the newest `at` that was evicted; a key that arrived when it was already the oldest
  // was never stored, so which one that is depends on the order of arrival. It is never a kept key's.
  // When the ten newest arrive first, nothing is ever evicted and there is no floor at all.
  assertEquals(rec.floor === undefined || rec.floor <= at + 14, true, "floor");
  // The ten newest were all accepted; an older one either held a place for a while or was told it has none.
  assertEquals(res.slice(15).every((r) => r.ok), true);
  assertEquals(res.slice(0, 15).every((r) => r.ok || r.reason === "superseded"), true);
  kv.close();
});

Deno.test("status updates and registrations of one record interleave without losing phones or credits", async () => {
  const kv = await Deno.openKv(":memory:");
  const s = new KvStore(kv);
  await s.register("ios:3", req("ringA", "k0"), NOW);
  await Promise.all([
    ...Array.from({ length: 6 }, (_, i) => s.register("ios:3", req("ringA", `k${i + 1}`, i + 1), NOW)),
    ...Array.from({ length: 6 }, (_, i) => s.updateStatus("ios:3", { ...status(), verifiedAt: NOW + 1 + i, subExpiresAt: NOW + 31 * DAY })),
  ]);
  const rec = (await s.getRecord("ios:3"))!;
  assertEquals(Object.keys(rec.phones).length, 7);
  assertEquals(rec.credits.length, 1);
  assertEquals(rec.store!.subExpiresAt, NOW + 31 * DAY);
  // A refund wins over a registration that read "active" earlier.
  await s.updateStatus("ios:3", { ...status(), revoked: true, verifiedAt: NOW + 100 });
  const late = await s.register("ios:3", { ...req("ringA", "k9", 50), store: { status: { ...status(), verifiedAt: NOW + 50 }, platform: "ios" } }, NOW);
  assertEquals(late.ok, false);
  assertEquals((await s.getRecord("ios:3"))!.phones.k9, undefined);
  kv.close();
});

Deno.test("the pin: two first registrations pin once; two branches at once: one is followed; a rollback is stale", async () => {
  const kv = await Deno.openKv(":memory:");
  const s = new KvStore(kv);
  const ring = new TestRing({ phones: 2 });
  const both = await Promise.all(ring.phones.map((p) => s.verifyMembership(ring.id, p.signKey, "mobile", ring.tokens, null)));
  assertEquals(both.map((r) => r.ok), [true, true]);
  const first = await kv.get(["pin", ring.id]);
  assertEquals((first.value as { version: number }).version, 3);
  // The same chain again does not write: the versionstamp stays.
  await s.verifyMembership(ring.id, ring.phone.signKey, "mobile", ring.tokens, null);
  assertEquals((await kv.get(["pin", ring.id])).versionstamp, first.versionstamp);
  const fork = ring.fork();
  const old = [...ring.tokens];
  const [a, b] = [ring.enroll(), fork.enroll()];
  const race = await Promise.all([s.verifyMembership(ring.id, a.signKey, "mobile", ring.tokens, null), s.verifyMembership(ring.id, b.signKey, "mobile", fork.tokens, null)]);
  assertEquals(race.filter((r) => r.ok).length, 1, "winners");
  assertEquals(race.find((r) => !r.ok)!.ok === false && (race.find((r) => !r.ok) as { code: string }).code, "roster_conflict");
  const stale = await s.verifyMembership(ring.id, ring.phone.signKey, "mobile", old, null);
  assertEquals(stale.ok === false && stale.code, "roster_stale");
  assertEquals((await s.getPin(ring.id))!.version, 4);
  kv.close();
});

Deno.test("concurrent setAlias: the first root is kept", async () => {
  const kv = await Deno.openKv(":memory:");
  const s = new KvStore(kv);
  const roots = await Promise.all(Array.from({ length: 10 }, (_, i) => s.setAlias("h", `root${i}`)));
  assertEquals(new Set(roots).size, 1);
  assertEquals(await s.getAlias("h"), roots[0]);
  kv.close();
});

Deno.test("refund applies once; settle removes the pending attempt", async () => {
  const kv = await Deno.openKv(":memory:");
  const s = new KvStore(kv);
  const limits = { deliveries: 5, attempts: 10 };
  await s.consumeQuota("r", "d", limits, "a1");
  await s.consumeQuota("r", "d", limits, "a2");
  const twice = await Promise.all([s.refundQuota("r", "d", "a1"), s.refundQuota("r", "d", "a1")]);
  assertEquals(twice.filter(Boolean).length, 1);
  await s.settleQuota("r", "d", "a2");
  assertEquals(await s.refundQuota("r", "d", "a2"), false);
  const q = (await kv.get<{ delivered: number; attempts: number; pending: string[] }>(["q", "r", "d"])).value!;
  assertEquals([q.delivered, q.attempts, q.pending], [1, 2, []]);
  kv.close();
});

Deno.test("claims: an expired holder's release does not delete its successor's", async () => {
  const kv = await Deno.openKv(":memory:");
  const s = new KvStore(kv);
  assertEquals(await s.claim("lease", "old", 0, 30), true);
  assertEquals(await s.claim("lease", "other", 10, 30), false);
  assertEquals(await s.claim("lease", "new", 31, 30), true);
  await s.release("lease", "old");
  assertEquals(await s.claim("lease", "third", 40, 30), false);
  await s.release("lease", "new");
  assertEquals(await s.claim("lease", "third", 41, 30), true);
  kv.close();
});

Deno.test("owed acknowledgements: one record per token, versioned settles, the due index follows", async () => {
  const kv = await Deno.openKv(":memory:");
  const s = new KvStore(kv);
  const ack = { hash: "h1", ref: "play:r", sealed: "s", productId: "p" };
  const added = await Promise.all(Array.from({ length: 10 }, (_, i) => s.addAck({ ...ack, productId: `p${i}` }, 100)));
  assertEquals(new Set(added.map((a) => a.productId)).size, 1, "one winner");
  await s.addAck({ ...ack, hash: "h2" }, 50);
  assertEquals((await s.dueAcks(100, 10)).map((a) => a.hash), ["h2", "h1"]);
  await s.settleAck("h1", 1, { done: false, nextAt: 1000 });
  assertEquals((await s.dueAcks(999, 10)).map((a) => a.hash), ["h2"]);
  await s.settleAck("h1", 1, { done: true }); // stale version: ignored
  assertEquals((await s.dueAcks(1000, 10)).map((a) => [a.hash, a.v]), [["h2", 1], ["h1", 2]]);
  await s.settleAck("h1", 2, { done: true });
  await s.settleAck("h2", 1, { done: true });
  assertEquals(await s.dueAcks(10_000, 10), []);
  let left = 0;
  for await (const _ of kv.list({ prefix: ["ackdue"] })) left++;
  assertEquals(left, 0, "index entries");
  kv.close();
});

Deno.test("the grant book under contention: one Ring per code, no lost change, the whole list at 1000 grants", async () => {
  const kv = await Deno.openKv(":memory:");
  const s = new KvStore(kv);
  assertEquals(await s.setOwner("o", 100, false), true);
  assertEquals(await s.ringAccess("o"), null);
  assertEquals(await s.setOwner("o", 100, true), true);
  assertEquals(await s.setOwner("p", 100, true), false);
  const make = (i: number) => ({ type: "create" as const, id: `g${i}`, label: "x", length: DAY_S, code: randomCode() });
  const grants = Array.from({ length: 12 }, (_, i) => make(i));
  const made = await Promise.all(grants.map((g) => s.ownerOp("o", g, 100)));
  assertEquals(made.every((r) => r.ok), true, "created");
  const race = await Promise.all(Array.from({ length: 10 }, (_, i) => s.redeemCode({ ringId: `r${i}`, codeHash: codeHash(grants[0]!.code), notBefore: null }, 100, true)));
  assertEquals(race.filter((r) => r.ok).length, 1, "winners");
  // One Ring enters the rest at once, while the owner moves ownership back and forth.
  await Promise.all([...grants.slice(1).map((g) => s.redeemCode({ ringId: "all", codeHash: codeHash(g.code), notBefore: null }, 100, true)), s.setOwner("p", 101, true), s.setOwner("o", 102, true)]);
  assertEquals(await s.ringAccess("all"), { owner: false, endsAt: 100 + 11 * DAY_S });
  assertEquals(await s.ringAccess("o"), { owner: true, endsAt: null });
  for (let i = 12; i < MAX_GRANTS; i++) if (!(await s.ownerOp("o", make(i), 100)).ok) throw new Error(`grant ${i}`);
  const list = await s.ownerOp("o", { type: "list" }, 100);
  // The newest first. The first 12 were made at once, so any of them may be the oldest.
  const ids = list.ok ? list.grants.map((g) => g.id) : [];
  assertEquals(ids.slice(0, MAX_GRANTS - 12), Array.from({ length: MAX_GRANTS - 12 }, (_, i) => `g${MAX_GRANTS - 1 - i}`));
  assertEquals(ids.slice(MAX_GRANTS - 12).sort(), grants.map((g) => g.id).sort());
  assertEquals(await s.ownerOp("o", make(MAX_GRANTS), 100), { ok: false, code: "too_many_grants" });
  await s.ownerOp("o", { type: "delete", id: "g500" }, 100);
  let left = 0;
  for await (const _ of kv.list({ prefix: ["book"] }, { batchSize: 1000 })) left++;
  // The grants by id and by code, the used ones by Ring, the owner, the revision and the deleted id.
  assertEquals(left, 2 * (MAX_GRANTS - 1) + 12 + 3, "entries");
  kv.close();
});
