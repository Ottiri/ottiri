// The grant book's decisions, the access code's canonical form, the signed access request (shared
// vectors, which a Rust test of the Desktop's client reuses) and its strict parsing.
import { execFileSync } from "node:child_process";
import { createPrivateKey, sign } from "node:crypto";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  type BookChange,
  canonicalCode,
  claimOwner,
  codeHash,
  DAY_S,
  decideOwner,
  decideRedeem,
  displayCode,
  type GrantLine,
  MAX_END_S,
  MAX_GRANTS,
  MAX_LENGTH_S,
  type OwnerOp,
  randomCode,
  ringAccess,
} from "../../core/access.ts";
import { ACCESS_CONTEXT, parseAccessBody } from "../../core/access-request.ts";
import { ConfigError, loadConfig } from "../../core/config.ts";
import { GatewayError } from "../../core/errors.ts";
import { REGISTER_CONTEXT, signedMessage, verifySignature } from "../../core/request.ts";
import { accessBody, TestRing } from "../ring.ts";

const PUSH_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
type Case = { name: string; seed: string; signKey: string; requestJson: string; request: string; message: string; sig: string };
const vectors = JSON.parse(readFileSync(new URL("../vectors/ottiri-access-v1.json", import.meta.url), "utf8")) as {
  context: string;
  cases: Case[];
  codes: { typed: string; canonical: string | null; hash?: string; display?: string }[];
};
const b64u = (b: Uint8Array) => Buffer.from(b).toString("base64url");
const bytes = (v: unknown) => new TextEncoder().encode(typeof v === "string" ? v : JSON.stringify(v));

describe("shared vectors", () => {
  it("the context is the one constant, and not the registration's", () => {
    expect(ACCESS_CONTEXT).toBe("ottiri-access-v1\n");
    expect(vectors.context).toBe(ACCESS_CONTEXT);
    expect(vectors.cases.map((c) => JSON.parse(c.requestJson).op.type).sort()).toEqual(["create", "create", "delete", "list", "pass", "redeem", "revoke", "set"]);
  });

  for (const c of vectors.cases) {
    it(`request: ${c.name}`, async () => {
      expect(c.request).toBe(b64u(Buffer.from(c.requestJson, "utf8")));
      const message = signedMessage(ACCESS_CONTEXT, c.request);
      expect(b64u(message)).toBe(c.message);
      const priv = createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b657004220420", "hex"), Buffer.from(c.seed, "hex")]), format: "der", type: "pkcs8" });
      expect(b64u(sign(null, message, priv))).toBe(c.sig);
      const signed = { requestPart: c.request, signKey: c.signKey, sig: new Uint8Array(Buffer.from(c.sig, "base64url")) };
      expect(await verifySignature(ACCESS_CONTEXT, signed)).toBe(true);
      expect(await verifySignature(REGISTER_CONTEXT, signed)).toBe(false);
      expect(await verifySignature(ACCESS_CONTEXT, { ...signed, requestPart: `${c.request}A` })).toBe(false);
      const e = parseAccessBody(bytes({ request: c.request, signKey: c.signKey, sig: c.sig, rosters: ["oro1.a.b"] }));
      const json = JSON.parse(c.requestJson);
      expect(e.request).toEqual({ ringId: json.ringId, at: json.at, op: json.op.code ? { ...json.op, code: canonicalCode(json.op.code) } : json.op });
    });
  }

  for (const c of vectors.codes) {
    it(`code: ${JSON.stringify(c.typed)}`, () => {
      expect(canonicalCode(c.typed)).toBe(c.canonical);
      if (c.canonical === null) return;
      expect(codeHash(c.canonical)).toBe(c.hash);
      expect(displayCode(c.canonical)).toBe(c.display);
      expect(canonicalCode(c.display!)).toBe(c.canonical);
    });
  }
});

describe("strict parsing", () => {
  const ring = new TestRing();
  const id = b64u(new Uint8Array(16).fill(7));
  const code = "OTT-0123-4567-89AB-CDEF";
  const refused = (op: unknown, over: Record<string, unknown> = {}) => {
    try {
      parseAccessBody(bytes(accessBody({ ringId: ring, at: 1796000000, op, ...over }, ring.desktop, ring.tokens)));
    } catch (e) {
      expect(e).toBeInstanceOf(GatewayError);
      return (e as GatewayError).code;
    }
    return "accepted";
  };

  it("the operations at their limits are accepted", () => {
    const ops = [
      { type: "pass" },
      { type: "list" },
      { type: "redeem", code },
      { type: "redeem", code: "not a code" },
      { type: "create", id, label: "J", length: null, code },
      { type: "create", id, label: "😀".repeat(60), length: DAY_S, code },
      { type: "create", id, label: "Jonas", length: MAX_LENGTH_S, code: code.toLowerCase() },
      { type: "set", id, label: "x" },
      { type: "set", id, length: null },
      { type: "set", id, endsAt: null },
      { type: "set", id, label: "x", endsAt: MAX_END_S },
      { type: "revoke", id },
      { type: "delete", id },
    ];
    expect(ops.filter((op) => refused(op) !== "accepted")).toEqual([]);
  });

  it("anything else is bad_request", () => {
    const create = { type: "create", id, label: "J", length: null, code };
    const ops: unknown[] = [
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
      { ...create, id: b64u(new Uint8Array(15)) },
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
      { type: "set", id, code },
      { type: "set", id, endsAt: 0 },
      { type: "set", id, endsAt: -1 },
      { type: "set", id, endsAt: MAX_END_S + 1 },
      { type: "set", id, endsAt: 1e300 },
      { type: "revoke" },
      { type: "revoke", id, label: "x" },
      { type: "delete", id: 7 },
    ];
    for (const op of ops) expect(refused(op), JSON.stringify(op)).toBe("bad_request");
    for (const over of [{ v: 2 }, { v: "1" }, { at: "1" }, { at: 1.5 }, { ringId: "short" }, { platform: "ios" }]) expect(refused({ type: "pass" }, over), JSON.stringify(over)).toBe("bad_request");
    // A duplicate field, which JSON.parse would accept.
    const dup = b64u(Buffer.from(`{"v":1,"ringId":"${ring.id}","at":1,"op":{"type":"pass","type":"list"}}`));
    expect(() => parseAccessBody(bytes({ ...accessBody({ ringId: ring, at: 1, op: { type: "pass" } }, ring.desktop, ring.tokens), request: dup }))).toThrow(GatewayError);
  });
});

/** A book in memory, driven by the decisions alone. */
class Book {
  lines: GrantLine[] = [];
  gone = new Set<string>();
  owner: string | null = "owner";
  #n = 0;
  #apply(c: BookChange) {
    for (const g of c.put) this.lines = [...this.lines.filter((x) => x.id !== g.id), g];
    for (const id of c.remove) this.gone.add(id);
    this.lines = this.lines.filter((x) => !c.remove.includes(x.id));
  }
  op(op: OwnerOp, now: number, ring = "owner") {
    const { change, result } = decideOwner(this.owner, ring, this.lines, op.type === "create" && this.gone.has(op.id), op, now);
    this.#apply(change);
    return result;
  }
  add(length: number | null, now: number, label = "x"): { id: string; code: string } {
    const g = { id: `g${this.#n++}`, code: randomCode() };
    expect(this.op({ type: "create", ...g, label, length }, now).ok).toBe(true);
    return g;
  }
  redeem(code: string, ring: string, now: number, notBefore: number | null = null) {
    const { change, result } = decideRedeem(this.owner, this.lines.find((g) => g.codeHash === codeHash(code)) ?? null, this.of(ring), ring, notBefore, now);
    this.#apply(change);
    return result.ok ? "ok" : result.code;
  }
  of(ring: string) {
    return this.lines.filter((g) => g.ringId === ring);
  }
  end(ring: string) {
    return ringAccess(this.owner, ring, this.of(ring))?.endsAt;
  }
  ends(ring: string) {
    return this.of(ring).filter((g) => g.revokedAt === undefined).sort((a, b) => a.seq - b.seq).map((g) => (g.endsAt! - 1000) / DAY_S);
  }
}

describe("the grant book", () => {
  const NOW = 1000;
  const day = (n: number) => NOW + n * DAY_S;

  it("random codes are canonical and differ", () => {
    const codes = Array.from({ length: 200 }, randomCode);
    for (const c of codes) expect(canonicalCode(c)).toBe(c);
    expect(new Set(codes).size).toBe(200);
  });

  it("codes entered while there is time follow each other, and move when an earlier one gets another end", () => {
    const b = new Book();
    const [x, y, z] = [b.add(30 * DAY_S, NOW), b.add(10 * DAY_S, NOW), b.add(5 * DAY_S, NOW)];
    for (const g of [x, y, z]) expect(b.redeem(g.code, "r", NOW)).toBe("ok");
    expect(b.ends("r")).toEqual([30, 40, 45]);
    // The first one gets longer, then shorter; the others follow without a gap.
    b.op({ type: "set", id: x.id, endsAt: day(60) }, day(1));
    expect(b.ends("r")).toEqual([60, 70, 75]);
    b.op({ type: "set", id: x.id, endsAt: day(2) }, day(1));
    expect(b.ends("r")).toEqual([2, 12, 17]);
    // Revoked now: the next one begins now, with all its time.
    b.op({ type: "revoke", id: x.id }, day(1));
    expect(b.ends("r")).toEqual([11, 16]);
    // A waiting one revoked: the one behind it moves up.
    b.op({ type: "revoke", id: y.id }, day(1));
    expect(b.ends("r")).toEqual([6]);
    expect(b.end("r")).toBe(day(6));
  });

  it("a date the owner sets on a waiting grant stays when an earlier one is revoked", () => {
    const b = new Book();
    const [x, y] = [b.add(30 * DAY_S, NOW), b.add(10 * DAY_S, NOW)];
    b.redeem(x.code, "r", NOW);
    b.redeem(y.code, "r", NOW);
    b.op({ type: "set", id: y.id, endsAt: day(50) }, NOW);
    b.op({ type: "revoke", id: x.id }, NOW);
    expect(b.end("r")).toBe(day(50));
  });

  it("time behind a configured grant is not lost, also after another one is revoked", () => {
    const b = new Book();
    const [x, y] = [b.add(DAY_S, NOW), b.add(DAY_S, NOW)];
    b.redeem(x.code, "r", NOW, day(100));
    b.redeem(y.code, "r", NOW, day(100));
    expect(b.ends("r")).toEqual([101, 102]);
    b.op({ type: "revoke", id: x.id }, NOW);
    expect(b.ends("r")).toEqual([101]);
  });

  it("for life: no further code, whatever the Ring had; revoked, the waiting time begins", () => {
    const b = new Book();
    const [a, w, life, more] = [b.add(DAY_S, NOW), b.add(DAY_S, NOW), b.add(null, NOW), b.add(null, NOW)];
    b.redeem(a.code, "r", NOW);
    b.redeem(w.code, "r", NOW);
    expect(b.redeem(life.code, "r", NOW)).toBe("ok");
    expect(b.end("r")).toBeNull();
    expect(b.redeem(more.code, "r", NOW)).toBe("already_lifetime");
    expect(b.redeem(life.code, "r", NOW)).toBe("ok");
    b.op({ type: "revoke", id: life.id }, NOW + 10);
    expect(b.end("r")).toBe(day(2));
    expect(b.redeem(more.code, "owner", NOW)).toBe("already_lifetime");
  });

  it("while a Ring has access for life its waiting time is kept, however long that lasts", () => {
    const b = new Book();
    const [x, y, z] = [b.add(30 * DAY_S, NOW), b.add(30 * DAY_S, NOW), b.add(5 * DAY_S, NOW)];
    for (const g of [x, y, z]) b.redeem(g.code, "r", NOW);
    // The one that runs becomes a grant for life, until long after the others would have ended.
    b.op({ type: "set", id: x.id, endsAt: null }, day(1));
    expect(b.end("r")).toBeNull();
    const list = (now: number) => {
      const r = b.op({ type: "list" }, now);
      return r.ok ? Object.fromEntries(r.grants.filter((g) => g.ringId === "r").map((g) => [g.id, [g.state, g.endsAt]])) : null;
    };
    // The list shows a kept grant as in use, with the end it would have if it began now.
    expect(list(day(90))).toEqual({ [x.id]: ["active", null], [y.id]: ["active", day(120)], [z.id]: ["active", day(95)] });
    // A new label does not move it, and it cannot be deleted as if it had ended.
    b.op({ type: "set", id: y.id, label: "kept" }, day(90));
    expect(b.op({ type: "delete", id: y.id }, day(90))).toEqual({ ok: false, code: "grant_conflict" });
    b.op({ type: "revoke", id: x.id }, day(101));
    expect(b.ends("r")).toEqual([131, 136]);
    expect(b.lines.some((g) => g.kept !== undefined)).toBe(false);
    expect(list(day(101))).toMatchObject({ [y.id]: ["active", day(131)], [z.id]: ["active", day(136)] });
  });

  it("kept time restarts behind the date that ends the access for life, and not before the last grant for life ends", () => {
    const b = new Book();
    const [x, y, life] = [b.add(10 * DAY_S, NOW), b.add(10 * DAY_S, NOW), b.add(null, NOW)];
    b.redeem(x.code, "r", NOW);
    b.redeem(y.code, "r", NOW);
    // A code for life entered while others run and wait: the waiting one is kept, the running one runs on.
    b.redeem(life.code, "r", day(1));
    b.op({ type: "set", id: x.id, endsAt: null }, day(50));
    b.op({ type: "revoke", id: life.id }, day(60));
    expect(b.end("r")).toBeNull();
    b.op({ type: "set", id: x.id, endsAt: day(80) }, day(70));
    expect(b.end("r")).toBe(day(90));
    // Kept twice, the time is still whole.
    b.op({ type: "set", id: x.id, endsAt: null }, day(75));
    b.op({ type: "revoke", id: x.id }, day(300));
    expect(b.end("r")).toBe(day(310));
  });

  it("the owner may give a kept grant its own date, or revoke it", () => {
    const b = new Book();
    const [x, y, z] = [b.add(10 * DAY_S, NOW), b.add(10 * DAY_S, NOW), b.add(10 * DAY_S, NOW)];
    for (const g of [x, y, z]) b.redeem(g.code, "r", NOW);
    b.op({ type: "set", id: x.id, endsAt: null }, NOW);
    // Also exactly the date that was stored before it was kept.
    b.op({ type: "set", id: y.id, endsAt: day(20) }, day(1));
    b.op({ type: "revoke", id: z.id }, day(1));
    b.op({ type: "revoke", id: x.id }, day(5));
    expect(b.ends("r")).toEqual([20]);
    expect(b.lines.find((g) => g.id === z.id)).toMatchObject({ revokedAt: day(1), endsAt: day(1) });
  });

  it("the owner code: a request signed before the last change does not take ownership back", () => {
    const first = claimOwner(null, "a", 100);
    expect(first).toEqual({ ok: true, next: { ringId: "a", at: 100 } });
    const a = { ringId: "a", at: 100 };
    // The owner Ring may repeat it; a newer one counts as its last word, an older one changes nothing.
    expect(claimOwner(a, "a", 100)).toEqual({ ok: true, next: null });
    expect(claimOwner(a, "a", 90)).toEqual({ ok: true, next: null });
    expect(claimOwner(a, "a", 120)).toEqual({ ok: true, next: { ringId: "a", at: 120 } });
    expect(claimOwner(a, "b", 101)).toEqual({ ok: true, next: { ringId: "b", at: 101 } });
    for (const at of [100, 99]) expect(claimOwner(a, "b", at)).toEqual({ ok: false });
  });

  it("no end is later than the year 9999, however much a Ring stacks", () => {
    const b = new Book();
    const g = b.add(MAX_LENGTH_S, NOW);
    b.redeem(g.code, "r", NOW);
    b.op({ type: "set", id: g.id, endsAt: MAX_END_S }, NOW);
    expect(b.redeem(b.add(MAX_LENGTH_S, NOW).code, "r", NOW)).toBe("ok");
    expect(b.end("r")).toBe(MAX_END_S);
  });

  it("create: repeated it changes nothing, also after the grant was renamed or used; other content or a deleted id conflicts", () => {
    const b = new Book();
    const op = { type: "create" as const, id: "a", label: "Jonas", length: DAY_S, code: randomCode() };
    expect(b.op(op, NOW).ok).toBe(true);
    b.op({ type: "set", id: "a", label: "J.", length: 2 * DAY_S }, NOW);
    b.redeem(op.code, "r", NOW);
    const before = structuredClone(b.lines);
    expect(b.op(op, NOW + 5)).toMatchObject({ ok: true, grants: [{ label: "J.", length: 2 * DAY_S, state: "active" }] });
    expect(b.lines).toEqual(before);
    for (const other of [{ label: "J." }, { length: null }, { code: randomCode() }, { id: "b" }]) expect(b.op({ ...op, ...other }, NOW)).toEqual({ ok: false, code: "grant_conflict" });
    b.op({ type: "revoke", id: "a" }, NOW);
    expect(b.op({ type: "delete", id: "a" }, NOW)).toEqual({ ok: true, grants: [] });
    expect(b.op(op, NOW)).toEqual({ ok: false, code: "grant_conflict" });
  });

  it("at most 1000 grants", () => {
    const b = new Book();
    b.lines = Array.from({ length: MAX_GRANTS }, (_, i) => ({ id: `n${i}`, seq: i + 1, label: "x", length: null, createdAt: NOW, codeHash: `h${i}`, code: "c" }));
    const op = { type: "create" as const, id: "a", label: "x", length: null, code: randomCode() };
    expect(b.op(op, NOW)).toEqual({ ok: false, code: "too_many_grants" });
    b.op({ type: "delete", id: "n5" }, NOW);
    const r = b.op(op, NOW);
    expect(r.ok && [r.grants.length, r.grants[0]!.id]).toEqual([MAX_GRANTS, "a"]);
  });

  it("no owner: nobody manages the book", () => {
    const b = new Book();
    b.owner = null;
    expect(b.op({ type: "list" }, NOW)).toEqual({ ok: false, code: "not_owner" });
  });
});

describe("the owner code", () => {
  it("npm run owner-code prints a code and the hash the gateway compares", () => {
    const out = execFileSync(process.execPath, ["--experimental-strip-types", "--no-warnings=ExperimentalWarning", "scripts/generate-owner-code.ts"], { cwd: PUSH_DIR, encoding: "utf8" });
    const code = out.match(/^OWNER_CODE=(OTT(?:-[0-9A-Z]{4}){4})$/m)![1]!;
    expect(out.match(/^OWNER_CODE_HASH=(.*)$/m)![1]).toBe(codeHash(canonicalCode(code)!));
  });

  it("OWNER_CODE_HASH: optional; a wrong value is refused without repeating it", async () => {
    const { ed25519Jwk, aesKeyB64 } = await import("../fakes/keys.ts");
    const env = { ENTITLEMENT_SIGNING_JWK: JSON.stringify(await ed25519Jwk()), PUSH_BLOB_KEYS: JSON.stringify({ k1: aesKeyB64() }), PUSH_BLOB_ACTIVE_KID: "k1", PRODUCT_TIERS: "{}" };
    expect((await loadConfig(env)).ownerCodeHash).toBeNull();
    const hash = codeHash("OTT0123456789ABCDEF");
    expect((await loadConfig({ ...env, OWNER_CODE_HASH: hash })).ownerCodeHash).toBe(hash);
    const wrong = "OTT-0123-4567-89AB-CDEF";
    const e = await loadConfig({ ...env, OWNER_CODE_HASH: wrong }).catch((x: Error) => x);
    expect(e).toBeInstanceOf(ConfigError);
    expect((e as Error).message).not.toContain(wrong);
  });
});
