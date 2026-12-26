// The entitlement slot (RELAY.md section 12). A Relay is Hosted if and only if it is configured
// with the Push Gateway's public keys; it then verifies every entitlement.put with the gateway's
// own verifyEntitlement (src/gateway/, a verbatim copy of push/core/entitlement.ts) and caches
// the verified claims, so the per-envelope check needs no signature verification. A Hosted
// Relay keeps a still-valid stored token unless the put one is better (decidePut). A Relay that
// is not Hosted stores the latest well-formed token unverified.

import { importEntitlementPublicKey, verifyEntitlement, type Tier } from "./gateway/entitlement.ts";
import { overCap } from "./json.ts";
import { entitlementWellFormed, MAX_ENTITLEMENT_TOKEN } from "./wire.ts";

/** The gateway's public keys by kid. Present only on a Hosted Relay. */
export type GatewayKeys = Record<string, CryptoKey>;

export type StoredEntitlement = {
  token: string;
  /** On a Hosted Relay: the verified claims that matter. */
  kid?: string;
  tier?: Tier;
  expiresAt?: number;
};

/** Imports GATEWAY_PUBLIC_KEYS: comma-separated raw Ed25519 public keys in b64u (the `x` of the gateway's /v1/keys). */
export async function importGatewayKeys(list: string): Promise<GatewayKeys> {
  const out: GatewayKeys = Object.create(null) as GatewayKeys;
  for (const x of list.split(",").map((s) => s.trim())) {
    if (x === "") continue;
    const { kid, key } = await importEntitlementPublicKey(x);
    out[kid] = key;
  }
  if (Object.keys(out).length === 0) throw new Error("GATEWAY_PUBLIC_KEYS holds no key");
  return out;
}

export type PutResult = { ok: true; stored: StoredEntitlement } | { ok: false; detail?: string };

/** What an entitlement.put stores, or why it is refused (the gateway's code as detail when Hosted). */
export async function checkPut(token: string, ringId: string, nowMs: number, keys: GatewayKeys | null): Promise<PutResult> {
  if (!keys) return entitlementWellFormed(token) ? { ok: true, stored: { token } } : { ok: false };
  if (overCap(token, MAX_ENTITLEMENT_TOKEN)) return { ok: false, detail: "malformed" };
  const r = await verifyEntitlement(token, ringId, nowMs, keys);
  if (!r.ok) return { ok: false, detail: r.code };
  return { ok: true, stored: { token, kid: r.claims.kid, tier: r.claims.tier, expiresAt: r.claims.expiresAt } };
}

/** Tier order: Hosted includes Push. */
const TIER_RANK: Record<Tier, number> = { push: 1, hosted: 2 };

/**
 * Whether `a` is better than `b` (RELAY.md section 12, `ring::entitlement::better_entitlement`):
 * a higher tier, or the same tier and a later expiresAt. Equal tier and expiry is not better.
 */
export function betterEntitlement(a: { tier: Tier; expiresAt: number }, b: { tier: Tier; expiresAt: number }): boolean {
  if (TIER_RANK[a.tier] !== TIER_RANK[b.tier]) return TIER_RANK[a.tier] > TIER_RANK[b.tier];
  return a.expiresAt > b.expiresAt;
}

/** The verified claims the comparison needs, or null for a token stored unverified. */
function ranked(e: StoredEntitlement): { tier: Tier; expiresAt: number } | null {
  return e.tier !== undefined && e.expiresAt !== undefined ? { tier: e.tier, expiresAt: e.expiresAt } : null;
}

export type PutDecision = "store" | "keep" | "expired";

/**
 * The slot's compare-and-replace for a put that passed checkPut (section 12), at one decision
 * time `atMs` for both tokens. A Relay that is not Hosted always stores (the latest put wins).
 * A Hosted Relay refuses a put token that has expired by `atMs` (even though it verified
 * before), keeps a stored token that still verifies at `atMs` unless the put one is better, and
 * otherwise stores. The caller runs it and the write in one synchronous step, without an await
 * in between, so the Durable Object's single thread makes the step atomic.
 */
export function decidePut(stored: StoredEntitlement | undefined, put: StoredEntitlement, atMs: number, keys: GatewayKeys | null): PutDecision {
  if (!keys) return "store";
  const next = ranked(put);
  if (!next || atMs >= next.expiresAt * 1000) return "expired";
  const cur = stored && stillVerifies(stored, atMs, keys) ? ranked(stored) : null;
  return cur && !betterEntitlement(next, cur) ? "keep" : "store";
}

function stillVerifies(e: StoredEntitlement, nowMs: number, keys: GatewayKeys): boolean {
  return e.kid !== undefined && e.expiresAt !== undefined && Object.prototype.hasOwnProperty.call(keys, e.kid) && nowMs < e.expiresAt * 1000;
}

/** Whether the Ring may route envelopes: always, unless Hosted without a valid Hosted token (no grace). */
export function entitled(e: StoredEntitlement | undefined, nowMs: number, keys: GatewayKeys | null): boolean {
  if (!keys) return true;
  return !!e && e.tier === "hosted" && stillVerifies(e, nowMs, keys);
}

/** welcome.entitlement: as stored, or on a Hosted Relay only while it still verifies (any tier). */
export function welcomeToken(e: StoredEntitlement | undefined, nowMs: number, keys: GatewayKeys | null): string | null {
  if (!e) return null;
  if (!keys) return e.token;
  return stillVerifies(e, nowMs, keys) ? e.token : null;
}
