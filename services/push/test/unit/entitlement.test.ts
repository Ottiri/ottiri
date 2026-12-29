import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { b64u, fromB64u, utf8 } from "../../core/b64.ts";
import {
  entitlementKid,
  importEntitlementPublicKey,
  importEntitlementSigner,
  signEntitlement,
  verifyEntitlement,
} from "../../core/entitlement.ts";

const vectors = JSON.parse(readFileSync(new URL("../vectors/entitlement-v1.json", import.meta.url), "utf8"));
const V = vectors.vectors[0];

async function keys() {
  const { kid, key } = await importEntitlementPublicKey(vectors.publicKeyB64u);
  return { [kid]: key };
}

describe("entitlement tokens", () => {
  it("matches the v1 test vectors (Ed25519 is deterministic)", async () => {
    const signer = await importEntitlementSigner(vectors.privateKeyJwk);
    expect(signer.kid).toBe(vectors.kid);
    expect(await entitlementKid(fromB64u(vectors.publicKeyB64u))).toBe(vectors.kid);
    const { v: _v, kid: _k, ...claims } = V.claims;
    expect(await signEntitlement(signer, claims)).toBe(V.token);
    expect(V.payloadPart).toBe(b64u(utf8(V.payloadJson)));
    for (const c of V.verify) {
      const r = await verifyEntitlement(V.token, c.ringId, c.nowMs, await keys(), c.tier ? { tier: c.tier } : {});
      expect(r.ok, JSON.stringify(c)).toBe(c.ok);
      if (!c.ok) expect(r).toEqual({ ok: false, code: c.code });
    }
  });

  it("round-trips and refuses tampering, wrong prefix, unknown kid, ring mismatch, expiry, wrong tier", async () => {
    const signer = await importEntitlementSigner(vectors.privateKeyJwk);
    const ks = await keys();
    const token = await signEntitlement(signer, { ringId: "ring_aaaaaaaaaaaaaaaa", tier: "push", purchaseRef: "play:x", issuedAt: 100, expiresAt: 200 });
    expect(await verifyEntitlement(token, "ring_aaaaaaaaaaaaaaaa", 150_000, ks)).toMatchObject({ ok: true, claims: { tier: "push" } });
    const [, p, s] = token.split(".");
    const forged = b64u(utf8(JSON.stringify({ ...JSON.parse(Buffer.from(p!, "base64url").toString()), tier: "hosted" })));
    expect(await verifyEntitlement(`oet1.${forged}.${s}`, "ring_aaaaaaaaaaaaaaaa", 150_000, ks)).toEqual({ ok: false, code: "bad_signature" });
    expect(await verifyEntitlement(token.replace("oet1.", "oet2."), "ring_aaaaaaaaaaaaaaaa", 150_000, ks)).toEqual({ ok: false, code: "malformed" });
    expect(await verifyEntitlement("oet1.!!.!!", "ring_aaaaaaaaaaaaaaaa", 150_000, ks)).toEqual({ ok: false, code: "malformed" });
    expect(await verifyEntitlement(token, "ring_aaaaaaaaaaaaaaaa", 150_000, {})).toEqual({ ok: false, code: "unknown_kid" });
    expect(await verifyEntitlement(token, "ring_bbbbbbbbbbbbbbbb", 150_000, ks)).toEqual({ ok: false, code: "ring_mismatch" });
    expect(await verifyEntitlement(token, "ring_aaaaaaaaaaaaaaaa", 199_999, ks)).toMatchObject({ ok: true });
    expect(await verifyEntitlement(token, "ring_aaaaaaaaaaaaaaaa", 200_000, ks)).toEqual({ ok: false, code: "expired" });
    expect(await verifyEntitlement(token, "ring_aaaaaaaaaaaaaaaa", 150_000, ks, { tier: "hosted" })).toEqual({ ok: false, code: "wrong_tier" });
  });

  it("accepts a public JWK as key", async () => {
    const token = V.token;
    const jwk = { kty: "OKP", crv: "Ed25519", x: vectors.publicKeyB64u };
    expect((await verifyEntitlement(token, V.claims.ringId, V.claims.issuedAt * 1000, { [vectors.kid]: jwk })).ok).toBe(true);
  });
});
