// Cost on the free plan (ADR-0010): storage writes per registration and per push, and the time
// to verify a first chain of 300 real Roster versions. The numbers this prints are in the README.
// Writes are counted on the Workers adapter (every put, delete and setAlarm of every Durable Object,
// through the test entry) and on the memory store; the Deno adapter runs the same decisions.
import { writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { Ed25519Cache } from "../../../relay/src/ed25519.ts";
import { Keys } from "../../../relay/test/helpers.ts";
import { codeHash, randomCode } from "../../core/access.ts";
import { type Pin, samePin, verifyMembership } from "../../core/pin.ts";
import { parseRegisterBody } from "../../core/request.ts";
import { DAY, type Harness, HOSTED_PRODUCT, newRing, newToken, startHarness, T0 } from "../harness.ts";
import { registerBody, TestRing } from "../ring.ts";
import { appleRegister, grantRegister, payload, playRegister, renew, sec } from "./helpers.ts";

const MIN = 60_000;
const HOUR = 60 * MIN;

/** A Ring with 300 versions: a genesis, then phones enrolled (each with its consent) and removed, every key its own. */
function longRing(versions = 300): TestRing {
  let seed = 1;
  const ring = new TestRing({ desktop: new Keys(seed++), daemon: new Keys(seed++), phoneKeys: [new Keys(seed++)] });
  while (ring.version < versions) {
    if (ring.phones.length < 8 || ring.version === versions - 1) ring.enroll(new Keys(seed++));
    else ring.remove(ring.phones[1]!);
  }
  return ring;
}
const LONG = longRing();
const GRANTED = newRing();
const OWNER_CODE = randomCode();

let h: Harness;
beforeAll(async () => {
  h = await startHarness({ env: { OWNER_CODE_HASH: codeHash(OWNER_CODE), GRANTS: JSON.stringify({ rings: Object.fromEntries([LONG, GRANTED].map((r) => [r.id, { tier: "hosted", expiresAt: sec(T0 + 3650 * DAY) }])) }) } });
});
afterAll(async () => {
  await h?.stop();
});

type Writes = { put: number; delete: number; setAlarm: number; rows: number };
const counted = () => h.target !== "deno";
async function reset(): Promise<void> {
  if (h.target === "workers") await fetch(`${h.url}/__test/writes`, { method: "POST" });
  else if (h.store) h.store.writes = 0;
}
/** Storage writes since `reset`. The memory store has no alarms: it counts puts and deletes together. */
async function writes(): Promise<number> {
  if (h.target === "workers") {
    const w = (await (await fetch(`${h.url}/__test/writes`)).json()) as Writes;
    return w.put + w.delete + w.setAlarm + w.rows;
  }
  return h.store?.writes ?? 0;
}
const measured: string[] = [];
const note = (line: string) => measured.push(line);
/** The numbers go to a file in the temp directory (vitest swallows a passing file's console output). */
afterAll(() => {
  const target = process.env.TARGET ?? "memory";
  writeFileSync(path.join(tmpdir(), `push-gateway-measure-${target}.txt`), `${measured.join("\n")}\n`);
});

describe("storage writes", () => {
  it.runIf(process.env.TARGET !== "deno")("per registration: 2 for a first one, 1 for each later one with a destination, 0 for an exact retry, 0 refused", async () => {
    expect(counted()).toBe(true);
    const ring = GRANTED;
    const deviceToken = newToken();
    await reset();
    expect((await grantRegister(h, ring, T0, { deviceToken })).status).toBe(200);
    const first = await writes();
    // The pin and the record.
    expect(first).toBe(2);
    // The same destination again with a newer `at`: the `at` is stored, so nothing older can win later.
    await reset();
    expect((await grantRegister(h, ring, T0 + MIN, { deviceToken })).status).toBe(200);
    const again = await writes();
    expect(again).toBe(1);
    // Nothing to order: the exact request again, and a registration without a destination.
    await reset();
    expect((await grantRegister(h, ring, T0 + MIN, { deviceToken })).status).toBe(200);
    expect((await grantRegister(h, ring, T0 + HOUR, {})).status).toBe(200);
    const unchanged = await writes();
    expect(unchanged).toBe(0);
    await reset();
    expect((await grantRegister(h, ring, T0 + 2 * HOUR, { deviceToken: newToken() })).status).toBe(200);
    const rotated = await writes();
    expect(rotated).toBe(1);
    const old = [...ring.tokens];
    ring.enroll();
    expect((await grantRegister(h, ring, T0 + 2 * HOUR, {})).status).toBe(200);
    // Refused: no entitlement, a bad chain, not a member, a stale chain, a bad signature.
    await reset();
    const stranger = newRing();
    expect((await grantRegister(h, stranger, T0, { deviceToken: newToken() })).status).toBe(402);
    expect((await appleRegister(h, stranger, T0, { sub: { status: 2, expiresDate: T0 - DAY } })).r.status).toBe(402);
    expect((await appleRegister(h, stranger, T0, { rosters: ["oro1.a.b"] })).r.status).toBe(400);
    expect((await appleRegister(h, stranger, T0, { by: stranger.desktop })).r.status).toBe(403);
    expect((await grantRegister(h, ring, T0 + 3 * HOUR, { rosters: old })).status).toBe(409);
    expect((await appleRegister(h, stranger, T0, { at: sec(T0 - DAY) })).r.status).toBe(401);
    const refused = await writes();
    expect(refused).toBe(0);
    note(`registration, Ring grant: first ${first} writes (pin, record); same destination again ${again}; new destination ${rotated}; exact retry or no destination ${unchanged}; refused ${refused}`);
  });

  it.runIf(process.env.TARGET !== "deno")("per store registration and per renewal", async () => {
    const ring = newRing();
    await reset();
    const a = await appleRegister(h, ring, T0, { sub: { expiresDate: T0 + 30 * DAY, productId: HOSTED_PRODUCT } });
    expect(a.r.status).toBe(200);
    const apple = await writes();
    expect(apple).toBe(2);
    // Every accepted store status is stored with its version: one write per registration and per renewal.
    await reset();
    expect((await renew(h, ring, a.r.json.hosted.token, T0 + HOUR)).status).toBe(200);
    const renewal = await writes();
    expect(renewal).toBe(1);
    await reset();
    expect((await appleRegister(h, ring, T0 + 2 * HOUR, { otid: a.otid, deviceToken: a.deviceToken, sub: { expiresDate: T0 + 30 * DAY, productId: HOSTED_PRODUCT } })).r.status).toBe(200);
    const repeat = await writes();
    expect(repeat).toBe(1);
    await reset();
    expect((await playRegister(h, newRing(), h.playSub({ expiresAt: T0 + 30 * DAY }), T0)).status).toBe(200);
    const play = await writes();
    // The pin, the record, and the lineage alias of the token.
    expect(play).toBe(3);
    // A refused registration of a purchase the gateway holds stores the status it read (its version orders it).
    h.fakes.appstore.set(a.otid, { status: 5, productId: HOSTED_PRODUCT, expiresDate: T0 + 30 * DAY });
    await reset();
    for (let i = 0; i < 3; i++) expect((await h.register({ ringId: ring, platform: "ios", proof: { type: "appstore", signedTransaction: a.signedTransaction } }, T0 + 15 * HOUR + i)).status).toBe(402);
    const lapse = (await writes()) / 3;
    expect(lapse).toBe(1);
    // A purchase the gateway has never seen: nothing.
    await reset();
    expect((await appleRegister(h, newRing(), T0, { sub: { status: 5, expiresDate: T0 + DAY } })).r.status).toBe(402);
    expect(await writes()).toBe(0);
    note(`registration, store proof: first App Store ${apple} (pin, record), first Play ${play} (+1 per new lineage token); each later registration ${repeat}; each renewal by pass ${renewal}; a refused registration of a known purchase ${lapse} (the status it read), of an unknown one 0`);
  });

  it.runIf(process.env.TARGET !== "deno")("per push: 2 (3 for a ref's first push of a day), 0 when refused before the quota", async () => {
    const ring = newRing();
    const a = await appleRegister(h, ring, T0);
    await reset();
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0)).status).toBe(200);
    const firstOfDay = await writes();
    await reset();
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0)).status).toBe(200);
    const next = await writes();
    expect(next).toBe(2);
    // Workers: the day counter's first write also sets the alarm that deletes it after 48 h.
    expect(firstOfDay).toBe(h.target === "workers" ? 3 : 2);
    h.fakes.apns.set(a.deviceToken, { status: 500, body: { reason: "InternalServerError" } });
    await reset();
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0)).status).toBe(502);
    const failed = await writes();
    expect(failed).toBe(2);
    h.fakes.apns.delete(a.deviceToken);
    // Refused before the quota: a replaced destination, a blob that does not open.
    const b = await appleRegister(h, ring, T0 + MIN, { otid: a.otid });
    expect(b.r.status).toBe(200);
    await reset();
    expect((await h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, T0 + MIN)).status).toBe(403);
    expect((await h.push({ blob: "opb1.k1.AAAA", sealedPayload: payload() }, T0 + MIN)).status).toBe(400);
    const refused = await writes();
    expect(refused).toBe(0);
    note(`push: delivered ${next} writes (consume, settle), a ref's first push of a UTC day ${firstOfDay}; provider failure ${failed} (consume, refund); refused before the quota ${refused}`);
  });
});

describe("storage writes of /v2/access", () => {
  it.runIf(process.env.TARGET !== "deno")("a pass costs nothing once the pin is there; a change writes the grant and its indexes", async () => {
    const [owner, ring] = [newRing(), newRing()];
    const count = async (send: () => Promise<{ status: number }>, status = 200) => {
      await reset();
      expect((await send()).status).toBe(status);
      return writes();
    };
    const id = "A".repeat(22);
    const code = randomCode();
    const w = {
      refused: await count(() => h.access(ring, { type: "pass" }, T0), 402),
      unknown: await count(() => h.access(ring, { type: "redeem", code }, T0), 404),
      owner: await count(() => h.access(owner, { type: "redeem", code: OWNER_CODE }, T0)),
      create: await count(() => h.access(owner, { type: "create", id, label: "x", length: 86400, code }, T0)),
      redeem: await count(() => h.access(ring, { type: "redeem", code }, T0)),
      again: await count(() => h.access(ring, { type: "redeem", code }, T0)),
      pass: await count(() => h.access(ring, { type: "pass" }, T0)),
      list: await count(() => h.access(owner, { type: "list" }, T0)),
      set: await count(() => h.access(owner, { type: "set", id, label: "y" }, T0)),
      revoke: await count(() => h.access(owner, { type: "revoke", id }, T0)),
      delete: await count(() => h.access(owner, { type: "delete", id }, T0)),
    };
    expect([w.refused, w.unknown, w.again, w.pass, w.list]).toEqual([0, 0, 0, 0, 0]);
    // The first request of a Ring also writes its pin. workerd reports the rows, index rows included.
    if (h.target === "workers") expect(w).toMatchObject({ owner: 2, create: 2, redeem: 3, set: 2, revoke: 2, delete: 2 });
    note(`access: ${JSON.stringify(w)}`);
  });
});

describe("a first chain of 300 real Roster versions", () => {
  it("is verified in full, pinned, and then accepted by hash links alone", async () => {
    expect(LONG.version).toBe(300);
    const bytes = LONG.tokens.reduce((n, t) => n + t.length, 0);
    // In this process (Node): the same function the RingPin object runs.
    let pin: Pin | null = null;
    let signatures = 0;
    const cache = new Ed25519Cache();
    const inner = cache.verify;
    cache.verify = async (k, m, s) => {
      signatures++;
      return inner(k, m, s);
    };
    const cell = {
      read: async () => pin,
      swap: async (e: Pin | null, n: Pin) => {
        if (!samePin(pin, e)) return false;
        pin = n;
        return true;
      },
    };
    const time = async (tokens: string[], c = cache) => {
      const t = performance.now();
      const r = await verifyMembership(cell, LONG.id, LONG.phone.signKey, "mobile", tokens, null, c);
      expect(r.ok).toBe(true);
      return performance.now() - t;
    };
    const first = await time(LONG.tokens);
    const firstSigs = signatures;
    const again = await time(LONG.tokens);
    expect(signatures).toBe(firstSigs);
    const coldAgain = await time(LONG.tokens, new Ed25519Cache());
    note(`300 versions: ${(bytes / 1024).toFixed(0)} KiB of tokens, ${firstSigs} signatures`);
    note(`in process (Node): first chain ${first.toFixed(0)} ms; pinned, same chain ${again.toFixed(0)} ms (no signature; ${coldAgain.toFixed(0)} ms with a cold key cache)`);

    // Over HTTP on this target: the body is parsed by the strict reader, the chain verified in the Ring's object.
    const body = JSON.stringify(registerBody({ ringId: LONG, platform: "ios", deviceToken: newToken(), at: sec(T0), proof: { type: "grant" } }, LONG.phone, LONG.tokens));
    const raw = new TextEncoder().encode(body);
    const tp = performance.now();
    parseRegisterBody(raw);
    const parse = performance.now() - tp;
    const post = async (now: number, deviceToken = newToken()) => {
      const t = performance.now();
      const r = await grantRegister(h, LONG, now, { deviceToken });
      expect(r.status).toBe(200);
      return performance.now() - t;
    };
    const http1 = await post(T0);
    const http2 = await post(T0 + MIN);
    const small = performance.now();
    expect((await grantRegister(h, GRANTED, T0 + 5 * HOUR, { deviceToken: newToken() })).status).toBe(200);
    const base = performance.now() - small;
    note(`request body ${(raw.length / 1024).toFixed(0)} KiB; strict parse of the body ${parse.toFixed(1)} ms (Node)`);
    note(`over HTTP on ${h.target}: first registration ${http1.toFixed(0)} ms, the same chain once pinned ${http2.toFixed(0)} ms, a 2-version Ring ${base.toFixed(0)} ms (wall time, local)`);
    // A bound loose enough for a loaded machine, tight enough to catch a quadratic blow-up.
    expect(first).toBeLessThan(20_000);
    expect(http1).toBeLessThan(30_000);
  });
});
