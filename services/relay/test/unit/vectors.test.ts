// Protocol vectors in test/vectors/ring, synced from the local ottiri-protocol crate.
import { describe, expect, it } from "vitest";
import { decode, decodeArray } from "../../src/b64.ts";
import { fromChain } from "../../src/chain.ts";
import { signatureShapeOk, verifyStrict } from "../../src/ed25519.ts";
import { verifyEntitlement, importEntitlementPublicKey } from "../../src/gateway/entitlement.ts";
import { deriveRingId, isNoiseKey, isSignKey } from "../../src/keys.ts";
import { parseRoster, parseRosters } from "../../src/roster.ts";
import { accept } from "../../src/chain.ts";
import { origin, parseRelayUrl, ringEndpoint } from "../../src/url.ts";
import { authMessage, decodeClient } from "../../src/wire.ts";
import { vectors } from "../helpers.ts";

const enc = new TextEncoder();

describe("keys.json", () => {
  const v = vectors("keys.json");
  it("parses every device's keys and derives the Ring id", () => {
    for (const d of v.devices) {
      expect(isSignKey(d.signKey), d.name).toBe(true);
      expect(isNoiseKey(d.noiseKey), d.name).toBe(true);
    }
    expect(deriveRingId(v.devices[0].signKey)).toBe(v.ringId);
  });
  it("refuses every noiseKeyReject", () => {
    for (const k of v.noiseKeyRejects) expect(isNoiseKey(k), k).toBe(false);
  });
});

describe("ed25519.json", () => {
  const v = vectors("ed25519.json");
  it("decodes signKeys as curve25519-dalek does", () => {
    for (const k of v.signKeys) expect(isSignKey(k.key), `${k.key}: ${k.why}`).toBe(k.ok);
  });
  it("verifies signatures as verify_strict does", async () => {
    for (const s of v.signatures) {
      const sig = decodeArray(s.sig, 64)!;
      expect(await verifyStrict(s.key, enc.encode(s.message), sig), s.name).toBe(s.ok);
      // Refused by its shape, whatever the runtime's own verify thinks of it.
      if (["s_plus_l", "small_order_r"].includes(s.name)) expect(signatureShapeOk(sig), s.name).toBe(false);
    }
  });
});

describe("auth.json", () => {
  const v = vectors("auth.json");
  it("builds the signed message and verifies the answer", async () => {
    const msg = authMessage(v.origin, v.ringId, v.nonce, v.signKey);
    expect(new TextDecoder().decode(msg)).toBe(v.message);
    expect(await verifyStrict(v.signKey, msg, decodeArray(v.sig, 64)!)).toBe(true);
    for (const o of v.mustNotVerifyFor) {
      expect(await verifyStrict(v.signKey, authMessage(o.origin, v.ringId, v.nonce, v.signKey), decodeArray(v.sig, 64)!), o.why).toBe(false);
    }
  });
});

describe("urls.json", () => {
  const v = vectors("urls.json");
  it("accepts, normalizes and builds endpoints", () => {
    for (const c of v.accept) {
      const u = parseRelayUrl(c.url);
      expect(origin(u), c.url).toBe(c.origin);
      expect(ringEndpoint(u, v.ringId), c.url).toBe(c.endpoint);
    }
  });
  it("refuses", () => {
    for (const c of v.reject) expect(() => parseRelayUrl(c.url), `${c.url}: ${c.why}`).toThrow();
  });
});

describe("roster-chain.json", () => {
  const v = vectors("roster-chain.json");
  it("parses each version with its payload and hash, and the chain verifies", async () => {
    const tokens: string[] = v.versions.map((x: { token: string }) => x.token);
    const parsed = await parseRosters(tokens);
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    parsed.value.forEach((r, i) => {
      const x = v.versions[i];
      expect(r.version).toBe(x.version);
      expect(r.hash()).toBe(x.hash);
      expect(new TextDecoder().decode(decode(r.token.split(".")[1]!)!)).toBe(x.payload);
    });
    expect(fromChain(parsed.value).ok).toBe(true);
  });
});

describe("roster-reject.json", () => {
  const v = vectors("roster-reject.json");
  it("refuses every case with its detail", async () => {
    for (const c of v.cases) {
      let code: string | null;
      if (c.trusted.length === 0) {
        const r = await parseRoster(c.candidate);
        code = !r.ok ? r.code : (() => {
          const ch = fromChain([r.value]);
          return ch.ok ? null : ch.code;
        })();
      } else {
        const trusted = await parseRosters(c.trusted);
        expect(trusted.ok, c.name).toBe(true);
        if (!trusted.ok) continue;
        const chain = fromChain(trusted.value);
        expect(chain.ok, c.name).toBe(true);
        const r = await parseRoster(c.candidate);
        if (!r.ok) code = r.code;
        else {
          const a = accept({ history: trusted.value }, [r.value]);
          code = a.ok ? null : a.code;
        }
      }
      expect(code, c.name).toBe(c.error);
    }
  });
  it("accepts every unusual but valid genesis", async () => {
    for (const c of v.accepted) {
      const r = await parseRoster(c.candidate);
      expect(r.ok, c.name).toBe(true);
      if (r.ok) expect(fromChain([r.value]).ok, c.name).toBe(true);
    }
  });
});

describe("frames.json", () => {
  const v = vectors("frames.json");
  it("decodes every client frame", () => {
    for (const f of v.frames.filter((f: { dir: string }) => f.dir === "client")) {
      expect(decodeClient(f.json).ok, f.json.slice(0, 80)).toBe(true);
    }
  });
  it("reads integers at 2^53-1 and refuses one past it", () => {
    for (const b of v.intBounds.filter((f: { dir: string }) => f.dir === "client")) {
      expect(decodeClient(b.max).ok, b.max).toBe(true);
      expect(decodeClient(b.over), b.over).toEqual({ ok: false, error: "invalid" });
    }
  });
  it("reads every lexeme as the protocol does", () => {
    for (const l of v.lexemes) {
      const d = decodeClient(l.json);
      const got = d.ok ? "ok" : d.error;
      expect(got, l.json.slice(0, 120)).toBe(l.result);
    }
  });
});

describe("entitlement.json", () => {
  const v = vectors("entitlement.json");
  it("verifies through the gateway's verifyEntitlement (src/gateway)", async () => {
    const { kid, key } = await importEntitlementPublicKey(v.publicKey);
    expect(kid).toBe(v.kid);
    for (const c of v.cases) {
      const r = await verifyEntitlement(c.token, v.ringId, v.now * 1000, { [kid]: key }, c.hosted ? { tier: "hosted" } : {});
      expect(r.ok ? "ok" : r.code, c.name).toBe(c.result);
    }
  });
});
