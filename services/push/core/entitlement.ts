// Entitlement tokens: statements signed by the Push Gateway (Ed25519) that a Ring holds a Subscription.
//
// Wire format:  "oet1." + b64u(payloadJSON) + "." + b64u(signature)
// Signature:    Ed25519(sk, ASCII("ottiri-entitlement-v1\n") || ASCII(b64u(payloadJSON)))
//
// The signature covers the encoded payload string, so verifiers need no canonical JSON.
// This module depends only on WebCrypto and ./b64.ts; the Relay imports it through the
// package export "./entitlement".

import { b64u, concat, fromB64u, fromUtf8, sha256, utf8 } from "./b64.ts";

export type Tier = "push" | "hosted";

export type EntitlementClaims = {
  v: 1;
  kid: string;
  ringId: string;
  tier: Tier;
  purchaseRef: string;
  /** Unix seconds. */
  issuedAt: number;
  /** Unix seconds. The token is invalid from this instant on. */
  expiresAt: number;
};

export type VerifyFailure = "malformed" | "bad_signature" | "unknown_kid" | "ring_mismatch" | "expired" | "wrong_tier";

export type VerifyResult = { ok: true; claims: EntitlementClaims } | { ok: false; code: VerifyFailure };

export const TOKEN_PREFIX = "oet1.";
const SIG_CONTEXT = "ottiri-entitlement-v1\n";
export const RING_ID_RE = /^[A-Za-z0-9_-]{16,128}$/;

/** kid = b64u(SHA-256(raw 32-byte public key)[0..8]). */
export async function entitlementKid(rawPublicKey: Uint8Array<ArrayBuffer>): Promise<string> {
  return b64u((await sha256(rawPublicKey)).subarray(0, 8));
}

export type EntitlementSigner = { kid: string; privateKey: CryptoKey; publicKeyRaw: Uint8Array<ArrayBuffer> };

/** Imports the gateway signing key from an Ed25519 private JWK ({kty:"OKP",crv:"Ed25519",d,x}). */
export async function importEntitlementSigner(jwk: JsonWebKey): Promise<EntitlementSigner> {
  if (jwk.kty !== "OKP" || jwk.crv !== "Ed25519" || !jwk.d || !jwk.x) throw new Error("entitlement key must be an Ed25519 private JWK");
  const privateKey = await crypto.subtle.importKey("jwk", { kty: "OKP", crv: "Ed25519", d: jwk.d, x: jwk.x }, { name: "Ed25519" }, false, ["sign"]);
  const publicKeyRaw = fromB64u(jwk.x);
  return { kid: await entitlementKid(publicKeyRaw), privateKey, publicKeyRaw };
}

/** Imports a verification key from its raw public key in base64url (the `x` of a JWK, or of GET /v1/keys). */
export async function importEntitlementPublicKey(x: string): Promise<{ kid: string; key: CryptoKey }> {
  const raw = fromB64u(x);
  if (raw.length !== 32) throw new Error("Ed25519 public key must be 32 bytes");
  const key = await crypto.subtle.importKey("raw", raw, { name: "Ed25519" }, false, ["verify"]);
  return { kid: await entitlementKid(raw), key };
}

function signedBytes(payloadPart: string): Uint8Array<ArrayBuffer> {
  return concat(utf8(SIG_CONTEXT), utf8(payloadPart));
}

export async function signEntitlement(signer: EntitlementSigner, claims: Omit<EntitlementClaims, "v" | "kid">): Promise<string> {
  const full: EntitlementClaims = {
    v: 1,
    kid: signer.kid,
    ringId: claims.ringId,
    tier: claims.tier,
    purchaseRef: claims.purchaseRef,
    issuedAt: claims.issuedAt,
    expiresAt: claims.expiresAt,
  };
  const payloadPart = b64u(utf8(JSON.stringify(full)));
  const sig = new Uint8Array(await crypto.subtle.sign({ name: "Ed25519" }, signer.privateKey, signedBytes(payloadPart)));
  return `${TOKEN_PREFIX}${payloadPart}.${b64u(sig)}`;
}

function isInt(v: unknown): v is number {
  return typeof v === "number" && Number.isSafeInteger(v);
}

function parseClaims(json: unknown): EntitlementClaims | null {
  if (typeof json !== "object" || json === null) return null;
  const c = json as Record<string, unknown>;
  if (c.v !== 1) return null;
  if (typeof c.kid !== "string" || typeof c.ringId !== "string" || typeof c.purchaseRef !== "string") return null;
  if (c.tier !== "push" && c.tier !== "hosted") return null;
  if (!isInt(c.issuedAt) || !isInt(c.expiresAt)) return null;
  return c as EntitlementClaims;
}

/**
 * Verifies an entitlement token for `ringId` at `nowMs`.
 * `keys` maps kid to the gateway's public key (CryptoKey, or a public JWK).
 * `opts.tier = "hosted"` additionally requires a Hosted Subscription (Hosted includes Push; Push does not include Hosted).
 * There is no grace period: the token is expired from `expiresAt` on. `opts.ignoreExpiry` skips only that
 * check (signature, kid and Ring still apply): the gateway accepts an expired token as refresh proof.
 */
export async function verifyEntitlement(
  token: string,
  ringId: string,
  nowMs: number,
  keys: Record<string, CryptoKey | JsonWebKey>,
  opts: { tier?: Tier; ignoreExpiry?: boolean } = {},
): Promise<VerifyResult> {
  if (typeof token !== "string" || !token.startsWith(TOKEN_PREFIX)) return { ok: false, code: "malformed" };
  const parts = token.slice(TOKEN_PREFIX.length).split(".");
  if (parts.length !== 2) return { ok: false, code: "malformed" };
  const [payloadPart, sigPart] = parts as [string, string];
  let claims: EntitlementClaims | null;
  let sig: Uint8Array<ArrayBuffer>;
  try {
    claims = parseClaims(JSON.parse(fromUtf8(fromB64u(payloadPart))));
    sig = fromB64u(sigPart);
  } catch {
    return { ok: false, code: "malformed" };
  }
  if (!claims || sig.length !== 64) return { ok: false, code: "malformed" };
  const k = Object.prototype.hasOwnProperty.call(keys, claims.kid) ? keys[claims.kid] : undefined;
  if (!k) return { ok: false, code: "unknown_kid" };
  let key: CryptoKey;
  try {
    key = isCryptoKey(k) ? k : await crypto.subtle.importKey("jwk", k, { name: "Ed25519" }, false, ["verify"]);
  } catch {
    return { ok: false, code: "unknown_kid" };
  }
  const good = await crypto.subtle.verify({ name: "Ed25519" }, key, sig, signedBytes(payloadPart));
  if (!good) return { ok: false, code: "bad_signature" };
  if (claims.ringId !== ringId) return { ok: false, code: "ring_mismatch" };
  if (!opts.ignoreExpiry && nowMs >= claims.expiresAt * 1000) return { ok: false, code: "expired" };
  if (opts.tier === "hosted" && claims.tier !== "hosted") return { ok: false, code: "wrong_tier" };
  return { ok: true, claims };
}

function isCryptoKey(k: CryptoKey | JsonWebKey): k is CryptoKey {
  return typeof (k as CryptoKey).algorithm === "object" && typeof (k as CryptoKey).usages === "object";
}
