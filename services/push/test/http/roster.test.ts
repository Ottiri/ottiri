// Membership over HTTP, on every target: the Ring's real Roster chain, verified by the Relay's
// modules inside the Ring's atomic section, against the pin. The full matrix of chain cases is in
// test/unit/pin.test.ts; this file checks that each adapter runs the same rules and keeps the pin.
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { MemoryStore } from "../../core/store-memory.ts";
import { DAY, type Harness, newRing, newToken, startHarness, T0, targetFromEnv } from "../harness.ts";
import { TestKey, TestRing } from "../ring.ts";
import { appleRegister, grantRegister, payload, sec } from "./helpers.ts";

const MIN = 60_000;
const FAR = sec(T0 + 3650 * DAY);
/** A granted Ring whose removed Desktop forks it before the gateway sees the removal. */
const REAL = new TestRing();
const FORK = REAL.fork();
REAL.remove(REAL.desktop, REAL.phone);
const INTRUDER = FORK.enroll(new TestKey(), FORK.desktop);
/** The operator's repair: the real Ring's head. */
const ANCHOR = { version: REAL.version, hash: REAL.headHash };
const GRANTED = [new TestRing(), new TestRing({ phones: 3 })];

let h: Harness;
let fixed: Harness;
beforeAll(async () => {
  const grants = { rings: Object.fromEntries([REAL, ...GRANTED].map((r) => [r.id, { tier: "hosted", expiresAt: FAR }])) };
  h = await startHarness({ env: { GRANTS: JSON.stringify(grants) } });
  fixed = await startHarness({ env: { GRANTS: JSON.stringify(grants), ROSTER_ANCHORS: JSON.stringify({ [REAL.id]: ANCHOR }) } });
});
afterAll(async () => {
  await h?.stop();
  await fixed?.stop();
});

const code = (r: { status: number; json: any }) => [r.status, r.json?.error?.code];

describe("membership on this target", () => {
  it("wrong role, a stranger, another Ring's chain, a broken chain", async () => {
    const ring = GRANTED[0]!;
    expect(code(await grantRegister(h, ring, T0, { by: ring.desktop }))).toEqual([403, "not_a_member"]);
    expect(code(await grantRegister(h, ring, T0, { by: ring.daemon }))).toEqual([403, "not_a_member"]);
    expect(code(await grantRegister(h, ring, T0, { by: new TestKey() }))).toEqual([403, "not_a_member"]);
    const other = new TestRing({ phoneKeys: [ring.phone] });
    expect(code(await grantRegister(h, ring, T0, { rosters: other.tokens }))).toEqual([403, "ring_mismatch"]);
    const t = ring.tokens[1]!;
    const unsigned = [ring.tokens[0]!, t.slice(0, t.lastIndexOf(".") + 1) + ring.tokens[0]!.slice(ring.tokens[0]!.lastIndexOf(".") + 1)];
    const bad = await grantRegister(h, ring, T0, { rosters: unsigned });
    expect(code(bad)).toEqual([400, "roster_invalid"]);
    expect(bad.json.error.message).toContain("bad_signature");
    expect(code(await grantRegister(h, ring, T0, { rosters: ring.tokens.slice(1) }))).toEqual([400, "roster_invalid"]);
    // None of these pinned anything: the Ring registers normally.
    expect((await grantRegister(h, ring, T0)).status).toBe(200);
  });

  it("the pin: rollback is stale, another branch is a conflict however long, a substituted prefix is refused", async () => {
    const ring = GRANTED[1]!;
    const old = [...ring.tokens];
    const fork = ring.fork();
    const added = ring.enroll();
    expect((await grantRegister(h, ring, T0, { by: added })).status).toBe(200);
    const pinned = { version: ring.version, hash: ring.headHash };
    const stale = await grantRegister(h, ring, T0, { rosters: old });
    expect(code(stale)).toEqual([409, "roster_stale"]);
    expect(stale.json.error.pinned).toEqual(pinned);
    const theirs = fork.enroll();
    for (let i = 0; i < 4; i++) fork.enroll();
    const conflict = await grantRegister(h, fork, T0, { by: theirs });
    expect(code(conflict)).toEqual([409, "roster_conflict"]);
    expect(conflict.json.error.pinned).toEqual(pinned);
    // Below the pin nothing is verified by signature, but a swapped version is still refused.
    const twin = Object.assign(ring.fork(), { tokens: ring.tokens.slice(0, 1), head: JSON.parse(Buffer.from(ring.tokens[0]!.split(".")[1]!, "base64url").toString()) });
    twin.enroll();
    const swapped = [ring.tokens[0]!, twin.tokens[1]!, ...ring.tokens.slice(2)];
    expect(code(await grantRegister(h, ring, T0, { rosters: swapped }))).toEqual([400, "roster_invalid"]);
    // The pin is where it was: the head still registers, and an extension moves it.
    expect((await grantRegister(h, ring, T0 + MIN)).status).toBe(200);
    const next = ring.enroll();
    expect((await grantRegister(h, ring, T0 + MIN, { by: next })).status).toBe(200);
    expect((await grantRegister(h, ring, T0 + MIN, { rosters: ring.tokens.slice(0, -1) })).json.error.pinned).toEqual({ version: ring.version, hash: ring.headHash });
  });

  it("a removed phone with a purchase of its own: refused for registration in that Ring, its push stays its own", async () => {
    const ring = newRing();
    const leaves = ring.enroll();
    const a = await appleRegister(h, ring, T0, { by: leaves });
    expect(a.r.status).toBe(200);
    ring.remove(leaves);
    expect((await appleRegister(h, ring, T0 + MIN)).r.status).toBe(200);
    expect(code((await appleRegister(h, ring, T0 + 2 * MIN, { by: leaves, otid: a.otid })).r)).toEqual([403, "not_a_member"]);
    // Push belongs to the purchase: the blob of its own Subscription still delivers to its own device.
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + 2 * MIN)).status).toBe(200);
  });
});

describe("the known limit and its repair", () => {
  it("a removed member pins a fork before the gateway sees the removal; the real Ring conflicts until the operator sets an anchor", async () => {
    // The removed Desktop's fork comes first: it is valid on its own, and the gateway follows it.
    const taken = await grantRegister(h, FORK, T0, { deviceToken: newToken(), by: INTRUDER });
    expect(taken.status).toBe(200);
    const real = await grantRegister(h, REAL, T0, { deviceToken: newToken() });
    expect(code(real)).toEqual([409, "roster_conflict"]);
    expect(real.json.error.pinned).toEqual({ version: FORK.version, hash: FORK.headHash });

    // The same sequence on a gateway whose operator anchored the real head.
    expect(code(await grantRegister(fixed, FORK, T0, { deviceToken: newToken(), by: INTRUDER }))).toEqual([409, "roster_conflict"]);
    const ok = await grantRegister(fixed, REAL, T0, { deviceToken: newToken() });
    expect(ok.status).toBe(200);
    expect((await fixed.push({ blob: ok.json.pushBlob, sealedPayload: payload() }, T0)).status).toBe(200);
    FORK.enroll(new TestKey(), FORK.desktop);
    expect(code(await grantRegister(fixed, FORK, T0 + MIN, { by: INTRUDER }))).toEqual([409, "roster_conflict"]);
  });
});

// Memory only: the delayed request has to wait between its membership check and its record write,
// which needs a hook inside the store; and the gateway before and after the operator's anchor must
// share one store. The ordering itself is core/record.ts, which every adapter runs.
describe.runIf(targetFromEnv() === "memory")("a recovery at the same version and a request from before it", () => {
  it("a registration verified on the wrong branch that writes after the repair removes nobody, and pruning works on afterwards", async () => {
    const real = new TestRing();
    const fork = real.fork();
    real.remove(real.desktop, real.phone);
    const a = fork.enroll(new TestKey(), fork.desktop);
    const b = real.phone;
    expect(fork.version).toBe(real.version);
    const store = new MemoryStore();
    let held: Promise<void> | null = null;
    let waiting!: () => void;
    const reached = new Promise<void>((r) => (waiting = r));
    const shared = {
      wrapStore: () =>
        new Proxy(store, {
          get(t, prop) {
            if (prop === "register")
              return async (...args: Parameters<MemoryStore["register"]>) => {
                const wait = held;
                if (wait && args[1].signKey === a.signKey) {
                  held = null;
                  waiting();
                  await wait;
                }
                return t.register(...args);
              };
            const v = Reflect.get(t, prop, t) as unknown;
            return typeof v === "function" ? v.bind(t) : v;
          },
        }),
    };
    const grants = JSON.stringify({ rings: { [real.id]: { tier: "push", expiresAt: FAR } } });
    const before = await startHarness({ target: "memory", env: { GRANTS: grants }, ...shared });
    const keys = { ENTITLEMENT_SIGNING_JWK: before.env.ENTITLEMENT_SIGNING_JWK, PUSH_BLOB_KEYS: before.env.PUSH_BLOB_KEYS };
    const after = await startHarness({ target: "memory", env: { ...keys, GRANTS: grants, ROSTER_ANCHORS: JSON.stringify({ [real.id]: { version: real.version, hash: real.headHash } }) }, ...shared });
    try {
      // The wrong branch is pinned, and A is registered on it.
      expect((await grantRegister(before, fork, T0, { deviceToken: newToken(), by: a })).status).toBe(200);
      // A registers again: verified against the wrong pin, then delayed before its record write.
      let release!: () => void;
      held = new Promise<void>((r) => (release = r));
      const delayed = grantRegister(before, fork, T0 + MIN, { deviceToken: newToken(), by: a });
      await reached;
      // The operator's anchor repairs the pin at the same version, and B registers on the repaired branch.
      const repaired = await grantRegister(after, real, T0 + 2 * MIN, { deviceToken: newToken(), by: b });
      expect(repaired.status).toBe(200);
      expect((await store.getPin(real.id))!).toMatchObject({ version: real.version, hash: real.headHash, seq: 2 });
      release();
      // A's request wrote after the repair. It is refused, and it removed nobody.
      expect(code(await delayed)).toEqual([403, "not_a_member"]);
      expect((await after.push({ blob: repaired.json.pushBlob, sealedPayload: payload() }, T0 + 3 * MIN)).status).toBe(200);
      expect((await store.getRecord(`grant:ring:${real.id}`))!.pin).toEqual({ seq: 2, version: real.version, hash: real.headHash });
      // A later version on the real branch prunes normally: A's leftover entry goes, B stays, C comes.
      const c = real.enroll(new TestKey(), b);
      expect((await grantRegister(after, real, T0 + 4 * MIN, { deviceToken: newToken(), by: c })).status).toBe(200);
      const rec = (await store.getRecord(`grant:ring:${real.id}`))!;
      expect(Object.keys(rec.phones).sort()).toEqual([b.signKey, c.signKey].sort());
      expect(rec.pin).toMatchObject({ seq: 3, version: real.version });
      expect((await after.push({ blob: repaired.json.pushBlob, sealedPayload: payload() }, T0 + 4 * MIN)).status).toBe(200);
      // And a removal on the real branch prunes B.
      real.remove(b, c);
      expect((await grantRegister(after, real, T0 + 5 * MIN, { deviceToken: newToken(), by: c })).status).toBe(200);
      expect((await after.push({ blob: repaired.json.pushBlob, sealedPayload: payload() }, T0 + 5 * MIN)).json.error.code).toBe("phone_not_registered");
    } finally {
      await before.stop();
      await after.stop();
    }
  });
});
