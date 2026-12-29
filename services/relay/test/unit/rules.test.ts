// Relay URLs (section 5), Roster parsing and the chain rules (section 4), frames (sections 6 to
// 15), the entitlement slot (section 12), staging (section 7) and configuration.

import { describe, expect, it } from "vitest";
import { encode } from "../../src/b64.ts";
import { accept, extended, fromChain, removedBetween } from "../../src/chain.ts";
import { parseConfig, requestOrigin } from "../../src/config.ts";
import { checkPut, decidePut, entitled, welcomeToken } from "../../src/entitlement.ts";
import { importEntitlementSigner, signEntitlement } from "../../src/gateway/entitlement.ts";
import { MemoryKv } from "../../src/kv.ts";
import { parseCheckedPrefix, parseRoster, parseUnverified, type SignedRoster } from "../../src/roster.ts";
import { addFrame, chunkKey, chunkTokens, emptyManifest, storeChunks, takeStage } from "../../src/staging.ts";
import { normalizeOrigin } from "../../src/url.ts";
import * as w from "../../src/wire.ts";
import { Keys, signRoster, TestChain, tokenHash, vectors } from "../helpers.ts";

describe("Relay URLs (what urls.json leaves out)", () => {
  it("reads an IPv6 host as Rust does", () => {
    for (const [url, o] of [
      ["wss://[::1.2.3.4]", "wss://[::102:304]"],
      ["wss://[1:0:0:1:0:0:0:1]", "wss://[1:0:0:1::1]"], // the longest run of zeros, not the first
    ]) {
      expect(normalizeOrigin(url!), url).toBe(o);
    }
    for (const url of ["wss://[12345::1]", "wss://[1:2:3:4:5:6:7:8:9]"]) expect(() => normalizeOrigin(url), url).toThrow();
  });
  it("maps a request's origin (https to wss, http to ws)", () => {
    expect(requestOrigin("https://Relay.Example.com/v1/ring/x")).toBe("wss://relay.example.com");
    expect(requestOrigin("http://127.0.0.1:8080/v1/ring/x")).toBe("ws://127.0.0.1:8080");
    expect(requestOrigin("http://[::1]:80/v1/ring/x")).toBe("ws://[::1]");
    expect(requestOrigin("http://relay.example.com/v1/ring/x")).toBe("ws://relay.example.com");
  });
});

async function verified(tokens: string[]): Promise<SignedRoster[]> {
  const out: SignedRoster[] = [];
  for (const t of tokens) {
    const r = await parseRoster(t);
    if (!r.ok) throw new Error(`${r.code}`);
    out.push(r.value);
  }
  return out;
}

function stored(chain: SignedRoster[]) {
  return { history: chain };
}

describe("Roster tokens and the chain", () => {
  const desktop = new Keys(1);
  const desktop2 = new Keys(2);
  const mobile = new Keys(4);

  it("checks in SignedRoster::parse order", () => {
    expect(parseUnverified("oro1." + "A".repeat(65536))).toEqual({ ok: false, code: "too_large" });
    expect(parseUnverified("oro9.a.b")).toEqual({ ok: false, code: "malformed" });
    const c = new TestChain(desktop);
    const [, payload, sig] = c.tokens[0]!.split(".");
    // A bad signature is reported only after every structural check passed.
    expect(parseUnverified(`oro1.${payload}.${sig}`).ok).toBe(true);
    const name = (n: string) => {
      const r = structuredClone(c.rosters[0]!);
      r.members[0]!.name = n;
      return `oro1.${encode(Buffer.from(JSON.stringify(r)))}.${sig}`;
    };
    expect(parseUnverified(name("")).ok).toBe(false);
    expect(parseUnverified(name("x".repeat(64))).ok).toBe(true);
    expect(parseUnverified(name("é".repeat(32))).ok).toBe(true);
    expect(parseUnverified(name("é".repeat(33)))).toEqual({ ok: false, code: "invalid" });
    for (const bad of ["a\u0000", "a\u007f", "a\u0085", "a​", "a‮", "a⁦", "a﻿"]) expect(parseUnverified(name(bad)), JSON.stringify(bad)).toEqual({ ok: false, code: "invalid" });
  });

  it("extends a chain by what is new, and by no version below the head or over the cap", async () => {
    const c = new TestChain(desktop, undefined, undefined, [[desktop2, new Keys(5)]]);
    c.enroll(mobile, "mobile", "mobile");
    const chain = await verified(c.tokens);
    expect(fromChain(chain).ok).toBe(true);
    // v3 by the second Desktop removes the Mobile.
    c.remove(mobile, desktop2);
    const [v3] = await verified([c.tokens[2]!]);
    const e = extended(stored(chain), [chain[0]!, chain[1]!, v3!]);
    expect(e.ok && e.value.added.map((r) => r.version)).toEqual([3]);
    expect(e.ok && e.value.removed).toEqual([mobile.signKey]);
    expect(removedBetween(chain[1]!, v3!)).toEqual([mobile.signKey]);
    // Nothing new: fine for extended, stale for accept.
    expect(extended(stored(chain), []).ok).toBe(true);
    expect(extended(stored(chain), [chain[1]!]).ok).toBe(true);
    expect(accept(stored(chain), [chain[1]!])).toEqual({ ok: false, code: "stale" });
    // A fork below the head.
    const fork = new TestChain(desktop, undefined, undefined, [[desktop2, new Keys(5)]]);
    fork.touch();
    const [, f2] = await verified(fork.tokens);
    const chain3 = [...chain, v3!];
    expect(extended(stored(chain3), [f2!])).toEqual({ ok: false, code: "stale" });
    c.touch();
    const [v4] = await verified([c.tokens[3]!]);
    expect(extended(stored(chain3), [v4!], 4).ok).toBe(true);
    expect(extended(stored(chain3), [v4!], 3)).toEqual({ ok: false, code: "too_large" });
    expect(fromChain([])).toEqual({ ok: false, code: "not_genesis" });
  });
});

describe("checked checkpoint (parseCheckedPrefix)", () => {
  const desktop = new Keys(1);
  const stranger = new Keys(9);
  function chain(n: number): TestChain {
    const c = new TestChain(desktop);
    for (let i = 1; i < n; i++) c.touch();
    return c;
  }
  const pinOf = (c: TestChain, version = c.tokens.length) => ({ version, hash: tokenHash(c.tokens[version - 1]!) });

  it("returns the exact tokens that hash-link from genesis to the pin, as the verified parse does", async () => {
    const c = chain(5);
    const r = parseCheckedPrefix(c.tokens, pinOf(c));
    expect(r.ok).toBe(true);
    if (!r.ok) return;
    expect(r.value.map((x) => x.token)).toEqual(c.tokens);
    expect(r.value.map((x) => x.roster)).toEqual((await verified(c.tokens)).map((x) => x.roster));
    // A shorter prefix against its own pin.
    expect(parseCheckedPrefix(c.tokens.slice(0, 3), pinOf(c, 3)).ok).toBe(true);
  });

  it("refuses a prefix that does not end in the pinned hash, or has another length", () => {
    const c = chain(4);
    expect(parseCheckedPrefix(c.tokens, { version: 4, hash: tokenHash(c.tokens[2]!) })).toEqual({ ok: false, code: "prev_mismatch" });
    expect(parseCheckedPrefix(c.tokens.slice(0, 3), pinOf(c))).toEqual({ ok: false, code: "gap" });
    expect(parseCheckedPrefix(c.tokens.slice(1), pinOf(c))).toEqual({ ok: false, code: "gap" });
    expect(parseCheckedPrefix([], { version: 0, hash: "" })).toEqual({ ok: false, code: "gap" });
  });

  it("refuses a substituted token below the pin, even one with a valid signature and the right version", () => {
    const c = chain(4);
    // Version 2 again, signed by the same Desktop, with other content: its hash is not version 3's prev.
    const fork = new TestChain(desktop);
    fork.enroll(stranger, "intruder", "mobile");
    const swapped = [c.tokens[0]!, fork.tokens[1]!, c.tokens[2]!, c.tokens[3]!];
    expect(parseCheckedPrefix(swapped, pinOf(c))).toEqual({ ok: false, code: "prev_mismatch" });
    // A substituted genesis, likewise.
    const other = new TestChain(stranger);
    expect(parseCheckedPrefix([other.tokens[0]!, ...c.tokens.slice(1)], pinOf(c))).toEqual({ ok: false, code: "prev_mismatch" });
  });

  it("still applies every structural check, and stops at the first break", () => {
    const c = chain(3);
    const bad = `${c.tokens[2]!}=`;
    expect(parseCheckedPrefix([c.tokens[0]!, c.tokens[1]!, bad], { version: 3, hash: tokenHash(bad) })).toEqual({ ok: false, code: "malformed" });
    // A version field that does not match the position (a genesis that claims a prev is caught by its hash link).
    const two = signRoster({ ...c.rosters[0]!, version: 2, prev: tokenHash(c.tokens[0]!) }, desktop);
    const three = signRoster({ ...c.rosters[0]!, version: 4, prev: tokenHash(two) }, desktop);
    expect(parseCheckedPrefix([c.tokens[0]!, two, three], { version: 3, hash: tokenHash(three) })).toEqual({ ok: false, code: "gap" });
  });
});

describe("frames", () => {
  const v = vectors("frames.json");

  it("encodes every Relay frame as the protocol does", () => {
    for (const f of v.frames.filter((x: { dir: string }) => x.dir === "relay")) {
      const o = JSON.parse(f.json);
      let ours: string;
      switch (o.t) {
        case "challenge":
          ours = w.challenge(o.nonce, o.rosterVersion, o.caps);
          break;
        case "welcome":
          ours = w.welcome(o.you, o.rosterVersion, o.presence, o.entitlement, !!o.limited, o.caps);
          break;
        case "presence":
          ours = w.presenceFrame(o);
          break;
        case "env":
          ours = w.envFrame(o.from, o.payload);
          break;
        case "ok":
          ours = w.ok(o.id);
          break;
        case "error":
          ours = w.error(o.code, { id: o.id, to: o.to, detail: o.detail });
          break;
        case "roster":
          ours = w.rosterFrame(o.roster);
          break;
        case "roster.chain":
          ours = w.rosterChain(o.id, o.rosters, o.more);
          break;
        case "entitlement":
          ours = w.entitlementFrame(o.token, !!o.limited);
          break;
        case "pong":
          ours = w.PONG;
          break;
        default:
          throw new Error(`no encoder for ${o.t}`);
      }
      expect(JSON.parse(ours), f.json).toEqual(o);
    }
  });

  it("caps each type in UTF-8 bytes", () => {
    const pad = (t: string, total: number, extra = "") => {
      const base = `{"t":"${t}"${extra},"pad":""}`;
      return `{"t":"${t}"${extra},"pad":"${"x".repeat(total - base.length)}"}`;
    };
    const cases: [string, number, string][] = [
      ["bye", w.MAX_CONTROL_FRAME, ',"reason":"quit"'],
      ["roster.get", w.MAX_CONTROL_FRAME, ',"id":1,"since":0'],
      ["future.type", w.MAX_CONTROL_FRAME, ""],
      ["roster.put", w.MAX_ROSTER_PUT_FRAME, ',"id":1,"roster":"x"'],
      ["env", w.MAX_ENV_FRAME, `,"to":"${new Keys(9).signKey}","payload":""`],
      ["auth.chain", w.MAX_FRAME, ',"rosters":["x"]'],
    ];
    for (const [t, cap, extra] of cases) {
      const at = pad(t, cap, extra);
      expect(at.length).toBe(cap);
      expect(w.decodeClient(at).ok, `${t} at its cap`).toBe(true);
      expect(w.decodeClient(pad(t, cap + 1, extra)), `${t} over its cap`).toEqual({ ok: false, error: "too_large" });
    }
    // Bytes, not characters.
    const euro = `{"t":"bye","reason":"quit","pad":"${"€".repeat(2800)}"}`;
    expect(euro.length).toBeLessThan(w.MAX_CONTROL_FRAME);
    expect(w.decodeClient(euro)).toEqual({ ok: false, error: "too_large" });
    expect(w.decodeClient("x".repeat(w.MAX_FRAME + 1))).toEqual({ ok: false, error: "too_large" });
  });

  it("refuses malformed frames and bad fields", () => {
    const k = new Keys(9).signKey;
    for (const m of ["", "null", "[]", '"t"', "{", '{"t":1}', '{"x":"env"}', '{"t":"env","t":"bye"}']) expect(w.decodeClient(m), m).toEqual({ ok: false, error: "malformed" });
    for (const i of [
      '{"t":"env"}',
      `{"t":"env","to":"${k}x","payload":""}`,
      '{"t":"env","to":"AAAA","payload":""}',
      '{"t":"bye","reason":"dropped"}',
      '{"t":"bye","reason":"Quit"}',
      '{"t":"bye","reason":"quit\\n"}',
      '{"t":"roster.get","id":-1,"since":0}',
      '{"t":"roster.get","id":1.5,"since":0}',
      `{"t":"auth","signKey":"${k}","sig":"AA"}`,
      `{"t":"auth","signKey":"${k}","sig":"${"A".repeat(86)}","caps":null}`,
      '{"t":"auth.chain","rosters":[1]}',
    ]) {
      expect(w.decodeClient(i), i).toEqual({ ok: false, error: "invalid" });
    }
    expect(w.decodeClient('{"t":"state","foreground":true}')).toEqual({ ok: true, frame: { t: "state", foreground: true } });
    expect(w.decodeClient('{"t":"future.thing","foreground":true}')).toEqual({ ok: true, frame: { t: "unknown", type: "future.thing" } });
  });

  it("checks payloads and bye reasons", () => {
    expect(w.checkPayload(encode(new Uint8Array(w.MAX_ENVELOPE_PAYLOAD)))).toBeNull();
    expect(w.checkPayload(encode(new Uint8Array(w.MAX_ENVELOPE_PAYLOAD + 1)))).toBe("too_large");
    for (const bad of ["A", "AB", "+/"]) expect(w.checkPayload(bad), bad).toBe("bad_request");
    for (const ok of ["quit", "idle", "upgrade", "a", "x.y-z_9"]) expect(w.isByeReason(ok), ok).toBe(true);
    for (const bad of ["", "dropped", "Quit", "9x", "a b", "a".repeat(33), "quit\n", "quit\r", "quit ", "quit\u2028", "\nquit", "qu\nit"]) expect(w.isByeReason(bad), JSON.stringify(bad)).toBe(false);
  });
});

describe("entitlement slot", () => {
  const ring = "0dLVh-VfxJOmQJ_wn-jl1p4hRO0aX9DRK6z1ei4P0-w";
  const v = vectors("entitlement.json");
  const sig64 = encode(new Uint8Array(64));

  it("stores well-formed tokens unverified when not Hosted", async () => {
    expect(w.entitlementWellFormed(`oet1.e30.${sig64}`)).toBe(true);
    for (const bad of ["oet1.nope", "oet1.e30", `oet1.W10.${sig64}`, `oet1.e30.AA`, `oet1.${encode(Buffer.from('{"a":1,"a":2}'))}.${sig64}`, `oet1.e30.${sig64}${"A".repeat(4100)}`]) {
      expect(w.entitlementWellFormed(bad), bad.slice(0, 40)).toBe(false);
    }
    expect(await checkPut(`oet1.e30.${sig64}`, ring, 0, null)).toEqual({ ok: true, stored: { token: `oet1.e30.${sig64}` } });
    expect(entitled(undefined, 0, null)).toBe(true);
    expect(welcomeToken({ token: "oet1.x" }, 0, null)).toBe("oet1.x");
  });

  it("verifies on a Hosted Relay, with the gateway's codes, and routes only before expiresAt", async () => {
    const seed = Buffer.from(v.gatewaySeedHex, "hex");
    const signer = await importEntitlementSigner({ kty: "OKP", crv: "Ed25519", d: encode(seed), x: v.publicKey });
    const keys = { [signer.kid]: (await crypto.subtle.importKey("raw", Buffer.from(v.publicKey, "base64url"), { name: "Ed25519" }, false, ["verify"])) as CryptoKey };
    const hosted = await signEntitlement(signer, { ringId: ring, tier: "hosted", purchaseRef: "p", issuedAt: 100, expiresAt: 200 });
    const push = await signEntitlement(signer, { ringId: ring, tier: "push", purchaseRef: "p", issuedAt: 100, expiresAt: 200 });
    const h = await checkPut(hosted, ring, 150_000, keys);
    expect(h.ok).toBe(true);
    if (!h.ok) return;
    expect(entitled(h.stored, 199_999, keys)).toBe(true);
    expect(entitled(h.stored, 200_000, keys)).toBe(false);
    expect(welcomeToken(h.stored, 199_999, keys)).toBe(hosted);
    expect(welcomeToken(h.stored, 200_000, keys)).toBeNull();
    expect(entitled(h.stored, 150_000, {})).toBe(false);
    const p = await checkPut(push, ring, 150_000, keys);
    expect(p.ok && entitled(p.stored, 150_000, keys)).toBe(false);
    expect(p.ok && welcomeToken(p.stored, 150_000, keys)).toBe(push);
    expect(await checkPut(hosted, ring, 200_000, keys)).toEqual({ ok: false, detail: "expired" });
    expect(await checkPut(hosted, "other-ring-aaaaaaaaaaa", 150_000, keys)).toEqual({ ok: false, detail: "ring_mismatch" });
    expect(await checkPut(`oet1.e30.${sig64}`, ring, 150_000, keys)).toEqual({ ok: false, detail: "malformed" });
    expect(await checkPut(hosted + "A".repeat(4096), ring, 150_000, keys)).toEqual({ ok: false, detail: "malformed" });
    expect(entitled(undefined, 0, keys)).toBe(false);
    // A stored token whose key the gateway withdrew holds the slot against no other.
    expect(p.ok && decidePut(h.stored, p.stored, 150_000, keys)).toBe("keep");
    expect(p.ok && decidePut(h.stored, p.stored, 150_000, {})).toBe("store");
  });
});

describe("staging", () => {
  it("chunks tokens at most 96 KiB each, at least one token per chunk", () => {
    const big = "x".repeat(60 * 1024);
    const chunks = chunkTokens([big, big, "a", "b"]);
    expect(chunks.length).toBe(2);
    for (const c of chunks) expect(c.length).toBeLessThanOrEqual(w.MAX_STAGE_CHUNK);
    expect(chunks.flatMap((c) => JSON.parse(c))).toEqual([big, big, "a", "b"]);
    expect(chunkTokens(["x".repeat(w.MAX_STAGE_CHUNK)]).length).toBe(1);
  });

  it("refuses a manifest beyond any cap", () => {
    const m = emptyManifest();
    expect(addFrame(m, ["a"], ['["a"]'])).toEqual({ frames: 1, chunks: 1, versions: 1, bytes: 1, stored: 5 });
    expect(addFrame({ ...m, versions: 4096 }, ["a"], ['["a"]'])).toBeNull();
    expect(addFrame({ ...m, bytes: w.MAX_CANDIDATE_BYTES }, ["a"], ['["a"]'])).toBeNull();
    expect(addFrame({ ...m, chunks: 4096 }, ["a"], ['["a"]'])).toBeNull();
    expect(addFrame({ ...m, stored: w.MAX_STAGE_BYTES - 4 }, ["a"], ['["a"]'])).toBeNull();
    expect(addFrame({ ...m, stored: w.MAX_STAGE_BYTES - 5 }, ["a"], ['["a"]'])).not.toBeNull();
  });

  function staged(tokens: string[][]) {
    const kv = new MemoryKv();
    let m = emptyManifest();
    for (const f of tokens) {
      const chunks = chunkTokens(f);
      storeChunks(kv, "cid", m.chunks, chunks, 1000);
      m = addFrame(m, f, chunks)!;
    }
    return { kv, m };
  }

  it("refuses a missing, extra, oversize, empty or altered chunk, deleting the keys every time", () => {
    const alter: [string, (kv: MemoryKv) => void][] = [
      ["missing", (kv) => kv.delete(chunkKey("cid", 0))],
      ["extra", (kv) => kv.put(chunkKey("cid", 2), { at: 1, data: '["d"]' })],
      ["gap", (kv) => (kv.delete(chunkKey("cid", 1)), kv.put(chunkKey("cid", 5), { at: 1, data: '["c"]' }))],
      ["oversize", (kv) => kv.put(chunkKey("cid", 1), { at: 1, data: JSON.stringify(["x".repeat(w.MAX_STAGE_CHUNK)]) })],
      ["empty", (kv) => kv.put(chunkKey("cid", 1), { at: 1, data: "[]" })],
      ["altered", (kv) => kv.put(chunkKey("cid", 1), { at: 1, data: '["C"]' })],
      ["longer", (kv) => kv.put(chunkKey("cid", 1), { at: 1, data: '["cc"]' })],
      ["not json", (kv) => kv.put(chunkKey("cid", 1), { at: 1, data: "[" })],
    ];
    for (const [name, f] of alter) {
      const { kv, m } = staged([["a", "b"], ["c"]]);
      f(kv);
      const got = takeStage(kv, "cid", m);
      if (name === "altered") expect(got, name).toEqual(["a", "b", "C"]); // same sizes: the token's own checks catch it
      else expect(got, name).toBeNull();
      expect([...kv.m.keys()].filter((k) => k.startsWith("stage")), name).toEqual([]);
    }
  });
});

describe("configuration", () => {
  it("defaults, normalizes and fails closed", async () => {
    const defaults = { origin: null, keys: null, authTimeoutMs: 10_000, quota: null, pairOpensPerMinute: 10, pairMaxSlots: 1000, pairMaxSlotsPerPrefix: 20, pairTtlMs: 600_000, clientIpHeader: null, pushGatewayUrl: null, foregroundLeaseMs: 75_000 };
    expect(await parseConfig({})).toEqual(defaults);
    expect(await parseConfig({ RELAY_ORIGIN: null, GATEWAY_PUBLIC_KEYS: null, AUTH_TIMEOUT_MS: "", QUOTA_FRAMES_PER_DAY: null, PAIR_TTL_MS: " ", CLIENT_IP_HEADER: null })).toEqual(defaults);
    expect(await parseConfig({ PAIR_OPENS_PER_MINUTE: "20", PAIR_MAX_SLOTS: "3", PAIR_MAX_SLOTS_PER_PREFIX: "5", PAIR_TTL_MS: "2000", CLIENT_IP_HEADER: "X-Real-IP" })).toMatchObject({ pairOpensPerMinute: 20, pairMaxSlots: 3, pairMaxSlotsPerPrefix: 5, pairTtlMs: 2000, clientIpHeader: "x-real-ip" });
    expect((await parseConfig({ RELAY_ORIGIN: "WSS://Relay.Example.COM:443/x/" })).origin).toBe("wss://relay.example.com");
    expect((await parseConfig({ QUOTA_FRAMES_PER_DAY: "40", AUTH_TIMEOUT_MS: "3000" })).quota).toBe(40);
    const v = vectors("entitlement.json");
    const hosted = await parseConfig({ GATEWAY_PUBLIC_KEYS: ` ${v.publicKey} ,` });
    expect(Object.keys(hosted.keys!)).toEqual([v.kid]);
    expect(hosted.quota).toBe(w.HOSTED_QUOTA_FRAMES_PER_DAY);
    for (const bad of [{ RELAY_ORIGIN: "https://relay.example.com" }, { RELAY_ORIGIN: "ws://relay.example.com" }, { GATEWAY_PUBLIC_KEYS: "AA" }, { GATEWAY_PUBLIC_KEYS: "," }, { AUTH_TIMEOUT_MS: "0" }, { AUTH_TIMEOUT_MS: "1.5" }, { QUOTA_FRAMES_PER_DAY: "-1" }, { PAIR_OPENS_PER_MINUTE: "0" }, { PAIR_MAX_SLOTS: "x" }, { PAIR_MAX_SLOTS_PER_PREFIX: "0" }, { PAIR_TTL_MS: "600001" }, { CLIENT_IP_HEADER: "X Real IP" }, { CLIENT_IP_HEADER: "a:b" }, { FOREGROUND_LEASE_MS: "75001" }, { FOREGROUND_LEASE_MS: "0" }]) {
      await expect(parseConfig(bad), JSON.stringify(bad)).rejects.toThrow();
    }
  });

  it("takes PUSH_GATEWAY_URL as https, or http to loopback only", async () => {
    expect((await parseConfig({ PUSH_GATEWAY_URL: "https://push.example.com/" })).pushGatewayUrl).toBe("https://push.example.com");
    expect((await parseConfig({ PUSH_GATEWAY_URL: " https://Push.Example.com/base// " })).pushGatewayUrl).toBe("https://push.example.com/base");
    expect((await parseConfig({ PUSH_GATEWAY_URL: "http://127.0.0.1:9000" })).pushGatewayUrl).toBe("http://127.0.0.1:9000");
    expect((await parseConfig({ PUSH_GATEWAY_URL: "http://localhost:9000/" })).pushGatewayUrl).toBe("http://localhost:9000");
    expect((await parseConfig({ PUSH_GATEWAY_URL: "http://[::1]:9000" })).pushGatewayUrl).toBe("http://[::1]:9000");
    expect((await parseConfig({ PUSH_GATEWAY_URL: "" })).pushGatewayUrl).toBeNull();
    expect((await parseConfig({ FOREGROUND_LEASE_MS: "3000" })).foregroundLeaseMs).toBe(3000);
    for (const bad of ["http://push.example.com", "http://10.0.0.1", "ftp://push.example.com", "push.example.com", "https://u:p@push.example.com", "https://push.example.com/?x=1", "https://push.example.com/#x", "wss://push.example.com"]) {
      await expect(parseConfig({ PUSH_GATEWAY_URL: bad }), bad).rejects.toThrow(/PUSH_GATEWAY_URL/);
    }
  });
});

describe("push fields (section 18)", () => {
  it("checks blob, sealedPayload and collapseId as ottiri-protocol's push.rs does", () => {
    expect(w.blobWellFormed("opb1.k1.AAAA")).toBe(true);
    expect(w.blobWellFormed("opb1.ab")).toBe(false); // 7 bytes
    expect(w.blobWellFormed("opb1.abc")).toBe(true);
    expect(w.blobWellFormed(`opb1.${"a".repeat(4091)}`)).toBe(true);
    expect(w.blobWellFormed(`opb1.${"a".repeat(4092)}`)).toBe(false);
    for (const bad of ["opb2.nope.AAAA", "opb1.a b", "opb1.a+b/c", "XPB1.abcd", "opb1.é"]) expect(w.blobWellFormed(bad), bad).toBe(false);
    expect(w.sealedWellFormed("AAAA")).toBe(true);
    expect(w.sealedWellFormed("A".repeat(3072))).toBe(true);
    for (const bad of ["", "AA==", "A".repeat(3073), "AB", "a+b/"]) expect(w.sealedWellFormed(bad), bad).toBe(false);
    expect(w.collapseIdWellFormed("c")).toBe(true);
    expect(w.collapseIdWellFormed("c".repeat(64))).toBe(true);
    expect(w.collapseIdWellFormed("é".repeat(32))).toBe(true);
    for (const bad of ["", "c".repeat(65), "é".repeat(33)]) expect(w.collapseIdWellFormed(bad), bad).toBe(false);
  });
});
