// POST /v2/access (ACCESS.md) on every target, with real Rings: the owner code, codes for a time and
// for life, the owner's list, and what a grant from the book does for phones on /v2/register and
// /v1/push. Each test has its own owner: the owner code moves to the Ring of the test that runs.
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { canonicalCode, codeHash, displayCode, MAX_END_S, MAX_LENGTH_S, randomCode } from "../../core/access.ts";
import { DAY, type Harness, newRing, newToken, type Reply, startHarness, T0, targetFromEnv } from "../harness.ts";
import { randomId } from "../fakes/keys.ts";
import { accessBody, registerBody, type Signer, TestKey, TestRing } from "../ring.ts";
import { grantRegister, renew, sec, verifyAt } from "./helpers.ts";

const MIN = 60_000;
const DAY_S = 86400;
const OWNER_CODE = randomCode();
/** A phone with a Hosted phone grant for 10 days. */
const SOLO = new TestKey();
/** Another one, for a Ring whose own grant is in the book. */
const LONGER = new TestKey();
const CONFIGURED = newRing();
const PUSH_ONLY = newRing();

let h: Harness;
beforeAll(async () => {
  h = await startHarness({
    env: {
      OWNER_CODE_HASH: codeHash(OWNER_CODE),
      GRANTS: JSON.stringify({
        rings: { [CONFIGURED.id]: { tier: "hosted", expiresAt: sec(T0 + 20 * DAY) }, [PUSH_ONLY.id]: { tier: "push", expiresAt: sec(T0 + 3000 * DAY) } },
        phones: Object.fromEntries([SOLO, LONGER].map((k) => [k.signKey, { tier: "hosted", expiresAt: sec(T0 + 10 * DAY) }])),
      }),
    },
  });
});
afterAll(async () => {
  await h?.stop();
});

const code = (r: Reply) => [r.status, r.json.error?.code];
const newId = () => Buffer.from(crypto.getRandomValues(new Uint8Array(16))).toString("base64url");
const redeem = (ring: TestRing, typed: string, now = T0, o: { by?: Signer; hold?: string; rosters?: string[] } = {}) => h.access(ring, { type: "redeem", code: typed }, now, o);
const pass = (ring: TestRing, now = T0, o: { by?: Signer; hold?: string; rosters?: string[]; at?: number } = {}) => h.access(ring, { type: "pass" }, now, o);

/** Each owner's request is a second younger than the last one's: ownership moves only forward. */
let owners = 0;
async function owner(): Promise<TestRing> {
  const ring = newRing();
  expect((await h.access(ring, { type: "redeem", code: OWNER_CODE }, T0, { at: sec(T0) - 200 + owners++ })).json.access).toEqual({ owner: true, endsAt: null });
  return ring;
}
async function grant(by: TestRing, length: number | null, now = T0, label = "Jonas") {
  const g = { id: newId(), code: displayCode(randomCode()) };
  const r = await h.access(by, { type: "create", ...g, label, length }, now);
  expect(r.status).toBe(200);
  return g;
}
const line = (r: Reply, id: string) => (r.json.grants as { id: string }[]).find((g) => g.id === id);
/** Sends `request`, and commits `change` while it waits right before its boundary. */
async function during(request: (hold: string) => Promise<Reply>, change: () => Promise<unknown>): Promise<Reply> {
  const id = randomId("hold");
  const barrier = h.holdAt(id);
  const pending = request(id);
  await barrier.reached;
  await change();
  barrier.release();
  return pending;
}

describe("a pass by access code", () => {
  it("a code for a time: the pass, its end, the owner's list; the Ring may repeat it, another Ring may not", async () => {
    const o = await owner();
    const g = await grant(o, 30 * DAY_S);
    const ring = newRing();
    expect(code(await pass(ring))).toEqual([402, "no_access"]);
    // As typed by a person.
    const r = await redeem(ring, ` ${g.code.toLowerCase().replaceAll("-", " ").replaceAll("0", "o").replaceAll("1", "l")}`);
    expect(r.json).toEqual({
      access: { owner: false, endsAt: sec(T0 + 30 * DAY) },
      pass: { ringId: ring.id, token: expect.stringMatching(/^oet1\./), expiresAt: sec(T0 + 7 * DAY) },
    });
    expect(await verifyAt(h, r.json.pass.token, ring, T0, "hosted")).toMatchObject({ ok: true, claims: { purchaseRef: `grant:ring:${ring.id}`, tier: "hosted" } });
    const listed = line(await h.access(o, { type: "list" }, T0 + MIN), g.id);
    expect(listed).toEqual({ id: g.id, label: "Jonas", state: "active", length: 30 * DAY_S, createdAt: sec(T0), ringId: ring.id, redeemedAt: sec(T0), endsAt: sec(T0 + 30 * DAY) });
    // Repeated later: nothing changes, and it is a fresh pass.
    const again = await redeem(ring, g.code, T0 + DAY);
    expect(again.json).toMatchObject({ access: { endsAt: sec(T0 + 30 * DAY) }, pass: { expiresAt: sec(T0 + 8 * DAY) } });
    const taken = await redeem(newRing(), g.code);
    expect(code(taken)).toEqual([409, "code_used"]);
    expect(JSON.stringify(taken.json)).not.toContain(canonicalCode(g.code)!.slice(3, 7));
    // The pass never outlives the grant, and with the grant it ends.
    expect((await pass(ring, T0 + 28 * DAY)).json.pass.expiresAt).toBe(sec(T0 + 30 * DAY));
    expect((await pass(ring, T0 + 30 * DAY - 1)).status).toBe(200);
    expect(code(await pass(ring, T0 + 30 * DAY))).toEqual([402, "no_access"]);
    expect(code(await redeem(ring, g.code, T0 + 30 * DAY))).toEqual([402, "no_access"]);
    expect(line(await h.access(o, { type: "list" }, T0 + 30 * DAY), g.id)).toMatchObject({ state: "ended" });
  });

  it("a code entered while there is time starts when that time ends; for life refuses more, and the code stays unused", async () => {
    const o = await owner();
    const [a, b, life, more] = [await grant(o, 30 * DAY_S), await grant(o, 10 * DAY_S), await grant(o, null), await grant(o, DAY_S)];
    const ring = newRing();
    await redeem(ring, a.code);
    expect((await redeem(ring, b.code, T0 + 5 * DAY)).json.access.endsAt).toBe(sec(T0 + 40 * DAY));
    // After all time ended, a code starts at once.
    expect((await redeem(ring, more.code, T0 + 50 * DAY)).json.access.endsAt).toBe(sec(T0 + 51 * DAY));
    expect((await redeem(ring, life.code, T0 + 50 * DAY)).json).toMatchObject({ access: { owner: false, endsAt: null }, pass: { expiresAt: sec(T0 + 57 * DAY) } });
    const spare = await grant(o, DAY_S);
    for (const r of [ring, o]) expect(code(await redeem(r, spare.code, T0 + 50 * DAY))).toEqual([409, "already_lifetime"]);
    expect(line(await h.access(o, { type: "list" }, T0 + 50 * DAY), spare.id)).toMatchObject({ state: "unused", code: spare.code });
  });

  it("a configured Hosted Ring grant gives a pass too, and a code entered under it starts after it; a Push one gives none", async () => {
    const o = await owner();
    expect((await pass(CONFIGURED)).json).toMatchObject({ access: { owner: false, endsAt: sec(T0 + 20 * DAY) } });
    const g = await grant(o, DAY_S);
    expect((await redeem(CONFIGURED, g.code)).json.access.endsAt).toBe(sec(T0 + 21 * DAY));
    expect(code(await pass(PUSH_ONLY))).toEqual([402, "no_access"]);
  });

  it("two Rings, and more, race for one code: exactly one has it", async () => {
    const o = await owner();
    for (let round = 0; round < 3; round++) {
      const g = await grant(o, 30 * DAY_S);
      const rings = Array.from({ length: 6 }, () => newRing());
      const res = await Promise.all(rings.map((r) => redeem(r, g.code)));
      expect(res.map((r) => r.status).sort()).toEqual([200, 409, 409, 409, 409, 409]);
      const winner = rings[res.findIndex((r) => r.status === 200)]!;
      expect(line(await h.access(o, { type: "list" }, T0), g.id)).toMatchObject({ ringId: winner.id });
      for (const r of rings) expect((await pass(r)).status).toBe(r === winner ? 200 : 402);
    }
  });

  it("one Ring enters several codes at once: no time is lost", async () => {
    const o = await owner();
    const codes = [];
    for (let i = 0; i < 4; i++) codes.push(await grant(o, 10 * DAY_S));
    const ring = newRing();
    expect((await Promise.all(codes.map((g) => redeem(ring, g.code)))).map((r) => r.status)).toEqual([200, 200, 200, 200]);
    expect((await pass(ring)).json.access.endsAt).toBe(sec(T0 + 40 * DAY));
  });

  it("codes nobody made, half codes, revoked and deleted ones are unknown", async () => {
    const o = await owner();
    const [revoked, deleted] = [await grant(o, null), await grant(o, null)];
    const r = await h.access(o, { type: "revoke", id: revoked.id }, T0);
    // The list no longer shows the code.
    expect(line(r, revoked.id)).toEqual({ id: revoked.id, label: "Jonas", state: "revoked", length: null, createdAt: sec(T0) });
    await h.access(o, { type: "delete", id: deleted.id }, T0);
    for (const typed of [displayCode(randomCode()), "OTT-1234", "hello", revoked.code, deleted.code]) expect(code(await redeem(newRing(), typed)), typed).toEqual([404, "code_unknown"]);
  });
});

describe("the owner", () => {
  it("only the owner Ring manages grants, with any of its Desktops; the owner code moves ownership", async () => {
    const first = await owner();
    const g = await grant(first, 30 * DAY_S);
    expect((await pass(first)).json).toMatchObject({ access: { owner: true, endsAt: null }, pass: { expiresAt: sec(T0 + 7 * DAY) } });
    const laptop = first.enrollComputer();
    expect((await h.access(first, { type: "list" }, T0, { by: laptop })).status).toBe(200);
    const stranger = newRing();
    const ops = [{ type: "list" }, { type: "create", id: newId(), label: "x", length: null, code: displayCode(randomCode()) }, { type: "set", id: g.id, label: "mine" }, { type: "revoke", id: g.id }, { type: "delete", id: g.id }];
    for (const op of ops) expect(code(await h.access(stranger, op, T0)), op.type).toEqual([403, "not_owner"]);
    // Another Ring enters the owner code: the recovery after a lost Ring. The grants are all there.
    const second = await owner();
    expect(line(await h.access(second, { type: "list" }, T0), g.id)).toMatchObject({ state: "unused", label: "Jonas", code: g.code });
    for (const op of ops) expect(code(await h.access(first, op, T0)), op.type).toEqual([403, "not_owner"]);
    expect(code(await pass(first))).toEqual([402, "no_access"]);
    // The owner code again in the owner Ring changes nothing.
    expect((await h.access(second, { type: "redeem", code: OWNER_CODE.toLowerCase() }, T0, { at: sec(T0) - 200 })).json.access.owner).toBe(true);
  });

  it("create, set, revoke, delete: states, repetition and conflicts", async () => {
    const o = await owner();
    const op = { type: "create", id: newId(), label: "Jonas", length: 30 * DAY_S, code: displayCode(randomCode()) };
    const made = await h.access(o, op, T0);
    expect(line(made, op.id)).toEqual({ id: op.id, label: "Jonas", state: "unused", length: 30 * DAY_S, createdAt: sec(T0), code: op.code });
    expect((await h.access(o, op, T0 + MIN)).json).toEqual(made.json);
    for (const other of [{ label: "J" }, { length: null }, { code: displayCode(randomCode()) }, { id: newId() }]) expect(code(await h.access(o, { ...op, ...other }, T0))).toEqual([409, "grant_conflict"]);
    // The owner code cannot become a grant's code.
    expect(code(await h.access(o, { ...op, id: newId(), code: OWNER_CODE }, T0))).toEqual([409, "grant_conflict"]);
    // Newest first.
    const later = await grant(o, null, T0);
    expect((await h.access(o, { type: "list" }, T0)).json.grants.slice(0, 2).map((g: { id: string }) => g.id)).toEqual([later.id, op.id]);
    // Unused: a length, no end. Used: an end, no length.
    const set = (fields: object, now = T0) => h.access(o, { type: "set", id: op.id, ...fields }, now);
    expect(code(await set({ endsAt: sec(T0 + DAY) }))).toEqual([409, "grant_conflict"]);
    expect(line(await set({ length: 10 * DAY_S, label: "Jonas B." }), op.id)).toMatchObject({ length: 10 * DAY_S, label: "Jonas B." });
    const ring = newRing();
    expect((await redeem(ring, op.code)).json.access.endsAt).toBe(sec(T0 + 10 * DAY));
    expect((await h.access(o, op, T0 + MIN)).status).toBe(200);
    expect(code(await set({ length: DAY_S }))).toEqual([409, "grant_conflict"]);
    expect(code(await h.access(o, { type: "delete", id: op.id }, T0))).toEqual([409, "grant_conflict"]);
    expect(line(await set({ endsAt: null }), op.id)).toMatchObject({ endsAt: null, state: "active" });
    expect((await pass(ring)).json.access.endsAt).toBeNull();
    expect(line(await set({ endsAt: sec(T0 + 2 * DAY) }), op.id)).toMatchObject({ endsAt: sec(T0 + 2 * DAY) });
    expect((await pass(ring)).json.pass.expiresAt).toBe(sec(T0 + 2 * DAY));
    // Ended, and given more time.
    expect(line(await set({ endsAt: sec(T0 - DAY) }), op.id)).toMatchObject({ state: "ended" });
    expect(code(await pass(ring))).toEqual([402, "no_access"]);
    expect(line(await set({ endsAt: sec(T0 + 90 * DAY) }), op.id)).toMatchObject({ state: "active" });
    const revoked = await h.access(o, { type: "revoke", id: op.id }, T0 + MIN);
    expect(line(revoked, op.id)).toMatchObject({ state: "revoked", endsAt: sec(T0 + MIN), ringId: ring.id });
    expect((await h.access(o, { type: "revoke", id: op.id }, T0 + 2 * MIN)).json).toEqual(revoked.json);
    for (const f of [{ endsAt: null }, { length: null }]) expect(code(await set(f))).toEqual([409, "grant_conflict"]);
    expect(line(await h.access(o, { type: "delete", id: op.id }, T0), op.id)).toBeUndefined();
    for (const type of ["set", "revoke", "delete"]) expect(code(await h.access(o, { type, id: op.id, ...(type === "set" ? { label: "x" } : {}) }, T0))).toEqual([404, "grant_unknown"]);
    // The create, sent again after the delete, does not bring the code back; nor does the used Ring get it.
    expect(code(await h.access(o, op, T0 + 2 * MIN))).toEqual([409, "grant_conflict"]);
    expect(code(await redeem(ring, op.code))).toEqual([404, "code_unknown"]);
  });

  it("without OWNER_CODE_HASH no Ring becomes the owner", async () => {
    const plain = await startHarness({ env: {} });
    try {
      const r = await plain.access(newRing(), { type: "redeem", code: displayCode(OWNER_CODE) }, T0);
      expect(code(r)).toEqual([404, "code_unknown"]);
    } finally {
      await plain.stop();
    }
  });
});

describe("a Ring's grant from the book counts for its phones", () => {
  it("register, push and renewal by pass; revoked, all of them stop at once and only the pass already issued lasts", async () => {
    const o = await owner();
    const g = await grant(o, 60 * DAY_S);
    const ring = newRing();
    expect((await grantRegister(h, ring, T0)).status).toBe(402);
    const fromDesktop = await redeem(ring, g.code);
    const r = await grantRegister(h, ring, T0, { deviceToken: newToken() });
    expect(r.json).toEqual({
      ref: `grant:ring:${ring.id}`,
      tier: "hosted",
      entitledUntil: sec(T0 + 60 * DAY),
      pushBlob: expect.stringMatching(/^opb1\./),
      pushBlobExpiresAt: sec(T0 + 30 * DAY),
      hosted: { ringId: ring.id, token: expect.stringMatching(/^oet1\./), expiresAt: sec(T0 + 7 * DAY) },
    });
    const push = (now: number) => h.push({ blob: r.json.pushBlob, sealedPayload: "abc" }, now);
    expect((await push(T0 + MIN)).status).toBe(200);
    // A phone renews the pass the Desktop got.
    expect((await renew(h, ring, fromDesktop.json.pass.token, T0 + 6 * DAY)).json.hosted.expiresAt).toBe(sec(T0 + 13 * DAY));
    await h.access(o, { type: "revoke", id: g.id }, T0 + 6 * DAY);
    const now = T0 + 6 * DAY + 1000;
    expect(code(await pass(ring, now))).toEqual([402, "no_access"]);
    expect(code(await redeem(ring, g.code, now))).toEqual([404, "code_unknown"]);
    for (const x of [await grantRegister(h, ring, now), await push(now), await renew(h, ring, fromDesktop.json.pass.token, now)]) expect(code(x)).toEqual([402, "subscription_inactive"]);
    expect((await verifyAt(h, fromDesktop.json.pass.token, ring, now, "hosted")).ok).toBe(true);
  });

  it("for life: a number for existing clients, and a mark for new ones; also for the owner Ring", async () => {
    const o = await owner();
    const g = await grant(o, null);
    const ring = newRing();
    await redeem(ring, g.code);
    for (const r of [ring, o]) {
      const now = T0 + 5 * MIN;
      const x = await grantRegister(h, r, now, { deviceToken: newToken() });
      expect(x.json).toMatchObject({ entitledUntil: sec(now + 3650 * DAY), lifetime: true, pushBlobExpiresAt: sec(now + 30 * DAY), hosted: { expiresAt: sec(now + 7 * DAY) } });
      expect((await h.push({ blob: x.json.pushBlob, sealedPayload: "abc" }, now)).status).toBe(200);
    }
  });

  it("the better of the configured and the book's grant counts, whichever way round, and against a phone grant", async () => {
    const o = await owner();
    // A configured Push grant that ends later than the book's Hosted one: hosted first.
    await redeem(PUSH_ONLY, (await grant(o, 5 * DAY_S)).code);
    expect((await grantRegister(h, PUSH_ONLY, T0)).json).toMatchObject({ tier: "hosted", entitledUntil: sec(T0 + 5 * DAY) });
    // When the book's has ended, the configured one is still there.
    expect((await grantRegister(h, PUSH_ONLY, T0 + 6 * DAY)).json).toMatchObject({ tier: "push", hosted: null });
    // A phone whose own Hosted grant ends later than the book's: the phone's counts, but it is not
    // spent on this Ring, and the phone brings it to another one.
    const [has, needs] = [new TestRing({ phoneKeys: [LONGER] }), new TestRing({ phoneKeys: [LONGER] })];
    await redeem(has, (await grant(o, 5 * DAY_S)).code);
    for (const r of [has, needs]) {
      expect((await grantRegister(h, r, T0, { by: LONGER })).json).toMatchObject({ ref: `grant:phone:${LONGER.signKey}`, entitledUntil: sec(T0 + 10 * DAY), hosted: { ringId: r.id } });
    }
    // A phone with its own grant in a Ring whose book grant ends later: the Ring's. Revoked: the phone's.
    const ring = new TestRing({ phoneKeys: [SOLO] });
    const g = await grant(o, 40 * DAY_S);
    await redeem(ring, g.code);
    expect((await grantRegister(h, ring, T0)).json).toMatchObject({ ref: `grant:ring:${ring.id}`, entitledUntil: sec(T0 + 40 * DAY) });
    await h.access(o, { type: "revoke", id: g.id }, T0);
    expect((await grantRegister(h, ring, T0 + 1000)).json).toMatchObject({ ref: `grant:phone:${SOLO.signKey}`, entitledUntil: sec(T0 + 10 * DAY) });
  });
});

describe("ownership moves only forward", () => {
  it("a late repetition of the owner code does not take ownership back; a new request does", async () => {
    const [lost, found] = [newRing(), newRing()];
    const enter = (ring: TestRing, at: number, now = T0) => h.access(ring, { type: "redeem", code: OWNER_CODE }, now, { at });
    const at = sec(T0) - 200 + owners;
    owners += 16;
    expect((await enter(lost, at)).json.access.owner).toBe(true);
    // The owner Ring repeats it: nothing changes.
    expect((await enter(lost, at)).json.access.owner).toBe(true);
    expect((await enter(found, at + 10)).json.access.owner).toBe(true);
    // Its own older request changes nothing either: the moment it took ownership stays.
    expect((await enter(found, at + 2)).json.access.owner).toBe(true);
    for (const late of [at, at + 5, at + 10]) expect(code(await enter(lost, late, T0 + MIN))).toEqual([409, "owner_changed"]);
    expect((await h.access(found, { type: "list" }, T0)).status).toBe(200);
    expect(code(await h.access(lost, { type: "list" }, T0))).toEqual([403, "not_owner"]);
    // The owner Ring enters it once more: that is the last word now, and what was signed before it is late.
    expect((await enter(found, at + 14)).json.access.owner).toBe(true);
    expect(code(await enter(lost, at + 12))).toEqual([409, "owner_changed"]);
    // Entered again by a person: a new request.
    expect((await enter(lost, at + 15)).json.access.owner).toBe(true);
    expect(code(await h.access(found, { type: "list" }, T0))).toEqual([403, "not_owner"]);
  });
});

describe("the issuance boundary", () => {
  it("a grant revoked or shortened while a request is answered: no pass, or a shorter one", async () => {
    const o = await owner();
    const [g, ring] = [await grant(o, 60 * DAY_S), newRing()];
    const p = await redeem(ring, g.code);
    const shorten = () => h.access(o, { type: "set", id: g.id, endsAt: sec(T0 + 2 * DAY) }, T0);
    expect((await during((hold) => pass(ring, T0, { hold }), shorten)).json).toMatchObject({ access: { endsAt: sec(T0 + 2 * DAY) }, pass: { expiresAt: sec(T0 + 2 * DAY) } });
    const extend = () => h.access(o, { type: "set", id: g.id, endsAt: sec(T0 + 60 * DAY) }, T0);
    const revoke = () => h.access(o, { type: "set", id: g.id, endsAt: sec(T0) }, T0);
    for (const [send, want] of [
      [(hold: string) => pass(ring, T0, { hold }), "no_access"],
      [(hold: string) => redeem(ring, g.code, T0, { hold }), "no_access"],
      [(hold: string) => grantRegister(h, ring, T0, { hold }), "subscription_inactive"],
      [(hold: string) => renew(h, ring, p.json.pass.token, T0, { hold }), "subscription_inactive"],
    ] as const) {
      await extend();
      expect(code(await during(send, revoke))).toEqual([402, want]);
    }
    await extend();
    const reg = await grantRegister(h, ring, T0, { deviceToken: newToken() });
    const id = randomId("hold");
    const barrier = h.holdAt(id);
    const pushing = h.push({ blob: reg.json.pushBlob, sealedPayload: "abc" }, T0, { hold: id });
    await barrier.reached;
    await revoke();
    barrier.release();
    expect(code(await pushing)).toEqual([402, "subscription_inactive"]);
  });

  it("a Desktop removed while its request is answered gets no pass and changes no grant", async () => {
    const o = await owner();
    const g = await grant(o, 60 * DAY_S);
    const removedDuring = async (send: (by: Signer, hold: string) => Promise<Reply>) => {
      const leaves = o.enrollComputer();
      return during(
        (hold) => send(leaves, hold),
        async () => {
          o.remove(leaves);
          expect((await pass(o)).status).toBe(200);
        },
      );
    };
    expect(code(await removedDuring((by, hold) => pass(o, T0, { by, hold })))).toEqual([403, "not_a_member"]);
    expect(code(await removedDuring((by, hold) => h.access(o, { type: "revoke", id: g.id }, T0, { by, hold })))).toEqual([403, "not_a_member"]);
    expect(line(await h.access(o, { type: "list" }, T0), g.id)).toMatchObject({ state: "unused" });
  });

  it("a Ring that loses ownership while its request is answered changes no grant", async () => {
    const o = await owner();
    const g = await grant(o, 60 * DAY_S);
    let next: TestRing | undefined;
    const r = await during(
      (hold) => h.access(o, { type: "revoke", id: g.id }, T0, { hold }),
      async () => void (next = await owner()),
    );
    expect(code(r)).toEqual([403, "not_owner"]);
    expect(line(await h.access(next!, { type: "list" }, T0), g.id)).toMatchObject({ state: "unused" });
  });
});

// The memory target alone can host a store hook; workerd and Deno run the same core code.
describe.runIf(targetFromEnv() === "memory")("the clock is read after the last stored read", () => {
  it("access that ends while the boundary's own read runs gives no pass", async () => {
    let slowIn = -1;
    const own = await startHarness({
      target: "memory",
      env: { OWNER_CODE_HASH: codeHash(OWNER_CODE) },
      wrapStore: (inner) =>
        new Proxy(inner, {
          get(t, prop) {
            const v = Reflect.get(t, prop, t) as unknown;
            if (prop !== "ringAccess") return typeof v === "function" ? v.bind(t) : v;
            return async (ringId: string) => {
              const r = await t.ringAccess(ringId);
              if (slowIn-- === 0) await new Promise((ok) => setTimeout(ok, 2500));
              return r;
            };
          },
        }),
    });
    try {
      const start = Date.now();
      const at = sec(start);
      const [o, ring] = [newRing(), newRing()];
      const g = { id: newId(), code: displayCode(randomCode()) };
      await own.access(o, { type: "redeem", code: displayCode(OWNER_CODE) }, 0, { at });
      await own.access(o, { type: "create", ...g, label: "x", length: DAY_S }, 0, { at });
      expect((await own.access(ring, { type: "redeem", code: g.code }, 0, { at })).status).toBe(200);
      expect((await own.access(o, { type: "set", id: g.id, endsAt: at + 2 }, 0, { at })).status).toBe(200);
      // The first read of a `pass` finds access; the second, at the boundary, returns after it ended.
      slowIn = 1;
      expect(code(await own.access(ring, { type: "pass" }, 0, { at }))).toEqual([402, "no_access"]);
      expect(slowIn).toBe(-1);
    } finally {
      await own.stop();
    }
  }, 20_000);
});

describe("the grant book cannot be read", () => {
  it.runIf(targetFromEnv() !== "deno")("configured grants still count; everything else is told to try again, never that there is no access", async () => {
    let down = false;
    const own = await startHarness({
      env: h.env,
      wrapStore: (inner) =>
        new Proxy(inner, {
          get(t, prop) {
            const v = Reflect.get(t, prop, t) as unknown;
            if (typeof v !== "function") return v;
            return ["ringAccess", "redeemCode", "setOwner", "ownerOp"].includes(prop as string) ? (...a: unknown[]) => (down ? Promise.reject(new Error("down")) : v.apply(t, a)) : v.bind(t);
          },
        }),
    });
    try {
      const [o, ring] = [newRing(), newRing()];
      const g = { id: newId(), code: displayCode(randomCode()) };
      await own.access(o, { type: "redeem", code: OWNER_CODE }, T0);
      await own.access(o, { type: "create", ...g, label: "x", length: DAY_S }, T0);
      expect((await own.access(ring, { type: "redeem", code: g.code }, T0)).status).toBe(200);
      const [mine, theirs] = [await grantRegister(own, CONFIGURED, T0, { deviceToken: newToken() }), await grantRegister(own, ring, T0, { deviceToken: newToken() })];
      expect([mine.status, theirs.status]).toEqual([200, 200]);

      down = true;
      if (own.target === "workers") await fetch(`${own.url}/__test/book?down=1`, { method: "POST" });
      const busy = [503, "storage_busy"];
      for (const [r, op] of [[ring, { type: "pass" }], [ring, { type: "redeem", code: g.code }], [newRing(), { type: "pass" }], [PUSH_ONLY, { type: "pass" }], [newRing(), { type: "redeem", code: OWNER_CODE }], [o, { type: "list" }], [o, { type: "revoke", id: g.id }]] as const) {
        expect(code(await own.access(r, op, T0)), op.type).toEqual(busy);
      }
      expect((await own.access(CONFIGURED, { type: "pass" }, T0)).json).toMatchObject({ access: { owner: false, endsAt: sec(T0 + 20 * DAY) }, pass: { ringId: CONFIGURED.id } });
      // Phones: the configured Ring, and a phone with its own grant in a Ring without one.
      expect(code(await grantRegister(own, ring, T0))).toEqual(busy);
      expect(code(await renew(own, ring, theirs.json.hosted.token, T0))).toEqual(busy);
      expect((await grantRegister(own, CONFIGURED, T0)).status).toBe(200);
      expect((await renew(own, CONFIGURED, mine.json.hosted.token, T0)).status).toBe(200);
      expect((await grantRegister(own, new TestRing({ phoneKeys: [SOLO] }), T0)).json).toMatchObject({ tier: "hosted" });
      const push = (r: Reply) => own.push({ blob: r.json.pushBlob, sealedPayload: "abc" }, T0);
      expect((await push(mine)).status).toBe(200);
      expect(code(await push(theirs))).toEqual(busy);

      down = false;
      if (own.target === "workers") await fetch(`${own.url}/__test/book?down=0`, { method: "POST" });
      expect((await own.access(ring, { type: "pass" }, T0)).status).toBe(200);
      expect((await push(theirs)).status).toBe(200);
      expect((await own.access(o, { type: "list" }, T0)).json.grants).toMatchObject([{ state: "active" }]);
    } finally {
      await own.stop();
    }
  });
});

describe("who may ask", () => {
  it("a phone on /v2/access and a Desktop on /v2/register are refused, and so are a Daemon and a stranger", async () => {
    const o = await owner();
    const g = await grant(o, DAY_S);
    for (const by of [o.phone, o.daemon, new TestKey()]) {
      for (const op of [{ type: "pass" }, { type: "list" }, { type: "revoke", id: g.id }]) expect(code(await h.access(o, op, T0, { by }))).toEqual([403, "not_a_member"]);
    }
    const ring = newRing();
    // Refused before the code is used.
    expect(code(await redeem(ring, g.code, T0, { by: ring.phone }))).toEqual([403, "not_a_member"]);
    expect(code(await redeem(ring, OWNER_CODE, T0, { by: ring.phone }))).toEqual([403, "not_a_member"]);
    expect(line(await h.access(o, { type: "list" }, T0), g.id)).toMatchObject({ state: "unused" });
    expect(code(await grantRegister(h, o, T0, { by: o.desktop }))).toEqual([403, "not_a_member"]);
  });

  it("a removed Desktop: refused with the new chain and with its old one; the pin it moved keeps the phones", async () => {
    const o = await owner();
    const leaves = o.enrollComputer();
    const reg = await grantRegister(h, o, T0, { deviceToken: newToken() });
    expect((await pass(o, T0, { by: leaves })).status).toBe(200);
    const old = [...o.tokens];
    o.remove(leaves);
    // The remaining Desktop's request moves the pin; the phone's blob still pushes.
    expect((await pass(o)).status).toBe(200);
    expect((await h.push({ blob: reg.json.pushBlob, sealedPayload: "abc" }, T0)).status).toBe(200);
    expect(code(await pass(o, T0, { by: leaves }))).toEqual([403, "not_a_member"]);
    const stale = await pass(o, T0, { by: leaves, rosters: old });
    expect(code(stale)).toEqual([409, "roster_stale"]);
    expect(stale.json.error.pinned).toEqual({ version: o.version, hash: o.headHash });
    // A phone removed by a Roster that only a Desktop has shown stops as well.
    o.remove(o.phone);
    expect((await pass(o)).status).toBe(200);
    expect(code(await h.push({ blob: reg.json.pushBlob, sealedPayload: "abc" }, T0))).toEqual([403, "not_a_member"]);
  });

  it("another Ring's chain, a broken chain and a fork", async () => {
    const o = await owner();
    const thief = newRing();
    expect(code(await h.access(o, { type: "list" }, T0, { by: thief.desktop, rosters: thief.tokens }))).toEqual([403, "ring_mismatch"]);
    expect(code(await h.access(o, { type: "list" }, T0, { rosters: ["oro1.a.b"] }))).toEqual([400, "roster_invalid"]);
    const fork = o.fork();
    o.enroll();
    expect((await pass(o)).status).toBe(200);
    fork.enroll();
    expect(code(await pass(fork))).toEqual([409, "roster_conflict"]);
  });

  it("the window, the signature and its context; a request for one endpoint is none for the other", async () => {
    const o = await owner();
    for (const at of [sec(T0 - 5 * MIN) - 1, sec(T0 + 5 * MIN) + 1]) expect(code(await pass(o, T0, { at }))).toEqual([401, "request_expired"]);
    for (const at of [sec(T0 - 5 * MIN), sec(T0 + 5 * MIN)]) expect((await pass(o, T0, { at })).status).toBe(200);
    // Replayed within the window it is the same request again; past it, nothing.
    const body = accessBody({ ringId: o, at: sec(T0), op: { type: "pass" } }, o.desktop, o.tokens);
    const post = (b: unknown, now = T0) => h.call("POST", "/v2/access", b, now);
    expect((await post(body, T0 + MIN)).status).toBe(200);
    expect(code(await post(body, T0 + 5 * MIN + 1000))).toEqual([401, "request_expired"]);
    // Another op under the same signature, another signer, and the registration's context.
    const list = accessBody({ ringId: o, at: sec(T0), op: { type: "list" } }, o.desktop, o.tokens);
    expect(code(await post({ ...body, request: list.request }))).toEqual([401, "signature_invalid"]);
    expect(code(await post({ ...body, signKey: o.phone.signKey }))).toEqual([401, "signature_invalid"]);
    const wrong = registerBody({ ringId: o, v: 1, at: sec(T0), op: { type: "pass" } } as never, o.desktop, o.tokens);
    expect(code(await post(wrong))).toEqual([401, "signature_invalid"]);
    expect(code(await h.call("POST", "/v2/register", body, T0))).toEqual([400, "bad_request"]);
  });

  it("malformed and oversized input", async () => {
    const o = await owner();
    const good = accessBody({ ringId: o, at: sec(T0), op: { type: "pass" } }, o.desktop, o.tokens);
    const post = (b: unknown) => h.call("POST", "/v2/access", b, T0);
    for (const b of ["{", "[]", { ...good, extra: 1 }, { ...good, rosters: [] }, { ...good, request: "e30" }, { ...good, request: "A".repeat(32 * 1024 + 4) }]) expect(code(await post(b))).toEqual([400, "bad_request"]);
    expect(code(await post({ ...good, rosters: ["x".repeat(4 * 1024 * 1024)] }))).toEqual([413, "payload_too_large"]);
    expect((await h.call("GET", "/v2/access", undefined, T0)).status).toBe(404);
  });

  it("an operation at its limits is read; anything else in it, or around it, is a bad request", async () => {
    const o = await owner();
    const [id, typed] = [newId(), displayCode(randomCode())];
    const create = { type: "create", id, label: "J", length: null, code: typed };
    const read = [
      { type: "redeem", code: "not a code" },
      create,
      { ...create, label: "\u{1F600}".repeat(60), length: DAY_S },
      { ...create, length: MAX_LENGTH_S, code: typed.toLowerCase() },
      { type: "set", id, label: "x" },
      { type: "set", id, length: null },
      { type: "set", id, endsAt: null },
      { type: "set", id, label: "x", endsAt: MAX_END_S },
    ];
    for (const op of read) expect((await h.access(o, op, T0)).status, JSON.stringify(op)).not.toBe(400);
    const refused: unknown[] = [
      undefined,
      null,
      [],
      "pass",
      {},
      { type: "grant" },
      { type: "pass", extra: 1 },
      { type: "redeem" },
      { type: "redeem", code: 5 },
      { type: "redeem", code: "" },
      { type: "redeem", code: "A".repeat(65) },
      { ...create, extra: 1 },
      { ...create, id: Buffer.alloc(15).toString("base64url") },
      { ...create, id: `${id}==` },
      { ...create, id: `${id.slice(0, -1)}x` },
      { ...create, label: "" },
      { ...create, label: "x".repeat(61) },
      { ...create, label: "a\nb" },
      { ...create, label: "a\u0085b" },
      { ...create, label: null },
      { ...create, length: undefined },
      { ...create, length: 0 },
      { ...create, length: DAY_S - 1 },
      { ...create, length: MAX_LENGTH_S + 1 },
      { ...create, length: -DAY_S },
      { ...create, length: DAY_S + 0.5 },
      { ...create, length: String(DAY_S) },
      { ...create, code: "OTT-0123" },
      { type: "set", id },
      { type: "set", label: "x" },
      { type: "set", id, code: typed },
      { type: "set", id, endsAt: 0 },
      { type: "set", id, endsAt: -1 },
      { type: "set", id, endsAt: MAX_END_S + 1 },
      { type: "set", id, endsAt: 1e300 },
      { type: "revoke" },
      { type: "revoke", id, label: "x" },
      { type: "delete", id: 7 },
    ];
    for (const op of refused) expect(code(await h.access(o, op, T0)), JSON.stringify(op)).toEqual([400, "bad_request"]);
    const post = (request: Record<string, unknown>) => h.call("POST", "/v2/access", accessBody({ ringId: o, at: sec(T0), op: { type: "pass" }, ...request }, o.desktop, o.tokens), T0);
    for (const f of [{ v: 2 }, { v: "1" }, { at: String(sec(T0)) }, { at: sec(T0) + 0.5 }, { ringId: "short" }, { platform: "ios" }]) expect(code(await post(f)), JSON.stringify(f)).toEqual([400, "bad_request"]);
    // A repeated field, which JSON.parse would accept.
    const request = Buffer.from(`{"v":1,"ringId":"${o.id}","at":${sec(T0)},"op":{"type":"pass","type":"list"}}`).toString("base64url");
    expect(code(await h.call("POST", "/v2/access", { ...accessBody({ ringId: o, at: sec(T0), op: { type: "pass" } }, o.desktop, o.tokens), request }, T0))).toEqual([400, "bad_request"]);
  });

  it("who only knows a Ring's id learns nothing about it, on either endpoint", async () => {
    const o = await owner();
    const [rich, poor, unknown, eve] = [newRing(), newRing(), newRing(), newRing()];
    const g = await grant(o, 30 * DAY_S);
    expect((await redeem(rich, g.code)).status).toBe(200);
    expect(code(await pass(poor))).toEqual([402, "no_access"]);
    const forged = (victim: TestRing) => {
      const [format, part, sig] = eve.tokens[0]!.split(".");
      return [format, Buffer.from(JSON.stringify({ ...JSON.parse(Buffer.from(part!, "base64url").toString()), ringId: victim.id })).toString("base64url"), sig].join(".");
    };
    const ops = [{ type: "pass" }, { type: "list" }, { type: "redeem", code: g.code }, { type: "redeem", code: OWNER_CODE }, { type: "redeem", code: displayCode(randomCode()) }];
    for (const chain of [(_: TestRing) => eve.tokens, (v: TestRing) => [forged(v)], () => ["oro1.a.b"]]) {
      const answers = new Set<string>();
      for (const victim of [o, rich, poor, unknown]) {
        for (const op of ops) answers.add(JSON.stringify(await h.access(victim, op, T0, { by: eve.desktop, rosters: chain(victim) })));
      }
      expect([...answers]).toHaveLength(1);
      expect([...answers][0]).not.toMatch(/pinned/);
      const phones = new Set<string>();
      for (const victim of [o, rich, poor, unknown]) phones.add(JSON.stringify(await grantRegister(h, victim, T0, { by: eve.phone, rosters: chain(victim) })));
      expect([...phones]).toHaveLength(1);
    }
  });

  it.runIf(targetFromEnv() !== "deno")("more than 60 requests a minute from one address: 429 with Retry-After, before the body is read; other addresses go on", async () => {
    const o = await owner();
    const from = (ip: string, p = "/v2/access", body: unknown = "{") => fetch(h.url + p, { method: "POST", headers: { "cf-connecting-ip": ip, "x-test-now": String(T0) }, body: body as string });
    // The count begins again with each minute of the real clock, so at most 121 requests are needed.
    const flood = async (ip: (i: number) => string, p: (i: number) => string = () => "/v2/access") => {
      for (let i = 0; i < 121; i++) {
        const r = await from(ip(i), p(i));
        if (r.status === 429) return { after: i, r };
        expect(r.status).toBe(400);
        await r.body?.cancel();
      }
      throw new Error("no limit");
    };
    // Both endpoints count together: after 60, or on the second try, if a minute began in the middle.
    const both = (ip: string) => flood(() => ip, (i) => (i % 2 ? "/v2/access" : "/v2/register"));
    let { after, r } = await both("192.0.2.7");
    if (after !== 60) ({ after, r } = await both("192.0.2.9"));
    expect(after).toBe(60);
    expect(r.headers.get("retry-after")).toBe("60");
    expect((await r.json()) as unknown).toEqual({ error: { code: "rate_limited", message: expect.any(String) } });
    // A body far over the limit is not read first: the same answer.
    expect([429, 400, 413]).toContain((await from("192.0.2.7", "/v2/access", "x".repeat(5 * 1024 * 1024))).status);
    expect((await from("192.0.2.8")).status).toBe(400);
    // One IPv6 network is one client.
    const v6 = await flood((i) => `2001:db8:1:2::${(i + 1).toString(16)}`);
    expect(v6.after).toBeGreaterThanOrEqual(60);
    expect((await from("2001:db8:1:3::1")).status).toBe(400);
    // The Relay sends every Ring's pushes from one address: they are not counted.
    for (let i = 0; i < 125; i++) expect((await from("192.0.2.7", "/v1/push", JSON.stringify({ blob: "x", sealedPayload: "abc" }))).status).toBe(400);
    expect((await pass(o)).status).toBe(200);
  }, 60_000);
});
