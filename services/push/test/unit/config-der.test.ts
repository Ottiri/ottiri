import { describe, expect, it } from "vitest";
import { ConfigError, loadConfig } from "../../core/config.ts";
import { decodeOid, DerError, ecdsaDerToRaw, readTlv } from "../../core/der.ts";
import { aesKeyB64, ed25519Jwk } from "../fakes/keys.ts";
import { TestRing } from "../ring.ts";

describe("config", () => {
  it("loads the core keys with defaults and leaves unconfigured sections off", async () => {
    const jwk = await ed25519Jwk();
    const old = await ed25519Jwk();
    const env = {
      ENTITLEMENT_SIGNING_JWK: JSON.stringify(jwk),
      ENTITLEMENT_PREVIOUS_PUBLIC_KEYS: JSON.stringify([old.x]),
      PUSH_BLOB_KEYS: JSON.stringify({ a: aesKeyB64() }),
      PUSH_BLOB_ACTIVE_KID: "a",
      PRODUCT_TIERS: '{"p":"push"}',
    };
    const cfg = await loadConfig(env);
    expect(cfg.quotaPerRefDay).toBe(1000);
    expect(cfg.attemptsPerRefDay).toBe(3000);
    expect(cfg.reconcileIntervalMs).toBe(86400_000);
    expect(cfg.ackRetryBaseMs).toBe(60_000);
    // An empty setting is an absent one.
    const empty = await loadConfig({ ...env, QUOTA_PER_REF_DAY: "", ATTEMPTS_PER_REF_DAY: "" });
    expect([empty.quotaPerRefDay, empty.attemptsPerRefDay]).toEqual([1000, 3000]);
    expect(cfg.publicKeys.map((k) => k.x)).toEqual([jwk.x, old.x]);
    expect(Object.keys(cfg.verifyKeys)).toHaveLength(2);
    expect(cfg.apple ?? cfg.apns ?? cfg.play ?? cfg.fcm).toBeUndefined();
  });

  it("refuses missing or malformed keys", async () => {
    await expect(loadConfig({})).rejects.toThrow(ConfigError);
    const jwk = JSON.stringify(await ed25519Jwk());
    await expect(
      loadConfig({ ENTITLEMENT_SIGNING_JWK: jwk, PUSH_BLOB_KEYS: JSON.stringify({ a: aesKeyB64() }), PUSH_BLOB_ACTIVE_KID: "a", PRODUCT_TIERS: '{"p":"gold"}' }),
    ).rejects.toThrow(/unknown tier/);
    await expect(
      loadConfig({ ENTITLEMENT_SIGNING_JWK: jwk, PUSH_BLOB_KEYS: "{", PUSH_BLOB_ACTIVE_KID: "a", PRODUCT_TIERS: "{}" }),
    ).rejects.toThrow(/PUSH_BLOB_KEYS/);
  });
});

describe("GRANTS and ROSTER_ANCHORS", () => {
  const base = async () => ({
    ENTITLEMENT_SIGNING_JWK: JSON.stringify(await ed25519Jwk()),
    PUSH_BLOB_KEYS: JSON.stringify({ a: aesKeyB64() }),
    PUSH_BLOB_ACTIVE_KID: "a",
    PRODUCT_TIERS: "{}",
  });
  const ring = new TestRing();
  const key = ring.phone.signKey;
  const g = { tier: "hosted", expiresAt: 2000000000 };

  it("is empty by default and reads Rings and phones with tier and end", async () => {
    const none = await loadConfig(await base());
    expect([none.grants.rings.size, none.grants.phones.size, none.anchors.size]).toEqual([0, 0, 0]);
    expect((await loadConfig({ ...(await base()), GRANTS: " " })).grants.rings.size).toBe(0);
    const cfg = await loadConfig({ ...(await base()), GRANTS: JSON.stringify({ rings: { [ring.id]: g }, phones: { [key]: { tier: "push", expiresAt: 1900000000 } } }) });
    expect(cfg.grants.rings.get(ring.id)).toEqual({ tier: "hosted", expiresAt: 2000000000_000 });
    expect(cfg.grants.phones.get(key)).toEqual({ tier: "push", expiresAt: 1900000000_000 });
    expect((await loadConfig({ ...(await base()), GRANTS: JSON.stringify({ phones: {} }) })).grants.phones.size).toBe(0);
  });

  it("refuses another shape, a bad key, tier or end, and never repeats a value", async () => {
    for (const bad of [
      "[]",
      "{",
      // Ring ids at the top; an unknown field.
      JSON.stringify({ [ring.id]: g }),
      JSON.stringify({ rings: { [ring.id]: { ...g, claim: 2 } } }),
      JSON.stringify({ rings: [] }),
      JSON.stringify({ rings: { short: g } }),
      JSON.stringify({ rings: { [`${ring.id}A`]: g } }),
      JSON.stringify({ phones: { [ring.id.slice(0, 42)]: g } }),
      JSON.stringify({ phones: { ["A".repeat(43)]: g } }),
      JSON.stringify({ rings: { [ring.id]: { tier: "gold", expiresAt: 2000000000 } } }),
      JSON.stringify({ rings: { [ring.id]: { tier: "push" } } }),
      JSON.stringify({ phones: { [key]: { tier: "push", expiresAt: 2000000000000 } } }),
      JSON.stringify({ phones: { [key]: null } }),
    ]) {
      const e = await loadConfig({ ...(await base()), GRANTS: bad }).then(
        () => null,
        (x: unknown) => x,
      );
      expect(e, bad).toBeInstanceOf(ConfigError);
      expect((e as Error).message).not.toContain(ring.id);
      expect((e as Error).message).not.toContain(key);
      expect((e as Error).message).not.toContain("gold");
    }
  });

  it("reads Roster anchors and refuses malformed ones without repeating them", async () => {
    const cfg = await loadConfig({ ...(await base()), ROSTER_ANCHORS: JSON.stringify({ [ring.id]: { version: 7, hash: ring.headHash } }) });
    expect(cfg.anchors.get(ring.id)).toEqual({ version: 7, hash: ring.headHash });
    for (const bad of ["[]", JSON.stringify({ nope: { version: 1, hash: ring.headHash } }), JSON.stringify({ [ring.id]: { version: 0, hash: ring.headHash } }), JSON.stringify({ [ring.id]: { version: 2, hash: "x" } })]) {
      const e = await loadConfig({ ...(await base()), ROSTER_ANCHORS: bad }).then(
        () => null,
        (x: unknown) => x,
      );
      expect(e, bad).toBeInstanceOf(ConfigError);
      expect((e as Error).message).not.toContain(ring.id);
    }
  });
});

describe("DER", () => {
  it("decodes OIDs", () => {
    expect(decodeOid(new Uint8Array([0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]))).toBe("1.2.840.10045.2.1");
    expect(decodeOid(new Uint8Array([0x2a, 0x86, 0x48, 0x86, 0xf7, 0x63, 0x64, 0x06, 0x0b, 0x01]))).toBe("1.2.840.113635.100.6.11.1");
    expect(() => decodeOid(new Uint8Array([0x2a, 0x86]))).toThrow(DerError);
  });

  it("converts ECDSA-Sig-Value to fixed-size r||s", () => {
    // SEQUENCE { INTEGER 0x00ff (leading zero), INTEGER 0x01 }
    const sig = new Uint8Array([0x30, 0x07, 0x02, 0x02, 0x00, 0xff, 0x02, 0x01, 0x01]);
    const raw = ecdsaDerToRaw(sig, 32);
    expect(raw.length).toBe(64);
    expect(raw[31]).toBe(0xff);
    expect(raw[63]).toBe(0x01);
    expect(() => ecdsaDerToRaw(new Uint8Array([0x30, 0x03, 0x02, 0x01]), 32)).toThrow(DerError);
  });

  it("rejects truncated and non-minimal lengths", () => {
    expect(() => readTlv(new Uint8Array([0x30, 0x05, 0x00]), 0)).toThrow(/truncated/);
    expect(() => readTlv(new Uint8Array([0x30, 0x81, 0x05, 0, 0, 0, 0, 0]), 0)).toThrow(/non-minimal/);
  });
});
