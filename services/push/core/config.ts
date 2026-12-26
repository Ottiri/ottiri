// Environment (strings, as Workers vars/secrets and Deno env deliver them) to a validated Config.
// The core keys are required; each store and provider section is optional and switched on by one key,
// so a request that needs a missing section is refused with 503 not_configured.

import { ACK_RETRY_BASE_MS } from "./ack.ts";
import type { AppleConfig } from "./appstore.ts";
import type { ApnsConfig } from "./apns.ts";
import { b64decode } from "./b64.ts";
import { importSealKeys, type SealKeys } from "./blob.ts";
import { decodeArray } from "../../relay/src/b64.ts";
import { MAX_CHAIN_LEN } from "../../relay/src/chain.ts";
import { isSignKey } from "../../relay/src/ed25519.ts";
import { type EntitlementSigner, importEntitlementPublicKey, importEntitlementSigner, type Tier } from "./entitlement.ts";
import type { Checkpoint } from "./pin.ts";
import type { FcmConfig } from "./fcm.ts";
import { parseServiceAccount, type ServiceAccount } from "./google-oauth.ts";
import type { PlayConfig } from "./play.ts";
import type { AppStoreEnv } from "./store.ts";

export type Env = Record<string, string | undefined>;

/**
 * How long after its expiresAt a routing pass still renews itself (`proof.type: "hosted"`). Past it,
 * only a phone with its own entitlement brings the Ring Hosted time again. Not configurable.
 */
export const EXPIRED_REFRESH_WINDOW_MS = 30 * 24 * 3600 * 1000;

export type Config = {
  signer: EntitlementSigner;
  /** kid to public key: the signing key plus ENTITLEMENT_PREVIOUS_PUBLIC_KEYS (accepted for renewal during rotation). */
  verifyKeys: Record<string, CryptoKey>;
  publicKeys: { kid: string; x: string }[];
  sealKeys: SealKeys;
  productTiers: Record<string, Tier>;
  /** Rings and phones the operator entitles without a store purchase (GRANTS). Read on every registration and push. */
  grants: Grants;
  /** OWNER_CODE_HASH: b64u SHA-256 of the canonical owner code (access.ts). Null: no Ring can become the owner. */
  ownerCodeHash: string | null;
  /** The operator's Roster anchors (ROSTER_ANCHORS), by Ring id. */
  anchors: Map<string, Checkpoint>;
  quotaPerRefDay: number;
  attemptsPerRefDay: number;
  reconcileIntervalMs: number;
  /** First retry delay of an owed Play acknowledgement; doubles per failure up to 6 h. */
  ackRetryBaseMs: number;
  /** How long a request body may take to arrive. */
  bodyTimeoutMs: number;
  apple?: AppleConfig;
  apns?: ApnsConfig;
  play?: PlayConfig & { serviceAccount: ServiceAccount };
  fcm?: FcmConfig & { serviceAccount: ServiceAccount };
};

export class ConfigError extends Error {}

/** One grant: its tier and the Unix ms it ends at. `Infinity` is a grant for life, which only the grant book has. */
export type Grant = { tier: Tier; expiresAt: number };

/** GRANTS: Rings and phones the operator entitles without a store purchase. */
export type Grants = { rings: Map<string, Grant>; phones: Map<string, Grant> };

function object(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

/**
 * GRANTS: JSON `{ "rings": { "<ringId>": { "tier", "expiresAt" } }, "phones": { "<signKey>": { "tier", "expiresAt" } } }`
 * (`expiresAt` in Unix seconds). There is no secret in it: a phone proves itself with its signature
 * and the Ring's Roster. An error never repeats a value: Ring ids and keys stay out of logs.
 */
function parseGrants(env: Env): Grants {
  const out: Grants = { rings: new Map(), phones: new Map() };
  if (env.GRANTS === undefined || env.GRANTS.trim() === "") return out;
  const raw = json<unknown>(env, "GRANTS");
  if (!object(raw)) throw new ConfigError("GRANTS must be a JSON object");
  for (const k of Object.keys(raw)) if (k !== "rings" && k !== "phones") throw new ConfigError('GRANTS: only "rings" and "phones" are allowed at the top');
  const section = (name: "rings" | "phones", isKey: (s: string) => boolean, what: string) => {
    const v = raw[name];
    if (v === undefined) return;
    if (!object(v)) throw new ConfigError(`GRANTS.${name} must be a JSON object`);
    for (const [key, g] of Object.entries(v)) {
      if (!isKey(key)) throw new ConfigError(`GRANTS.${name}: a key is not ${what}`);
      if (!object(g) || (g.tier !== "push" && g.tier !== "hosted")) throw new ConfigError(`GRANTS.${name}: tier must be "push" or "hosted"`);
      if (typeof g.expiresAt !== "number" || !Number.isSafeInteger(g.expiresAt) || g.expiresAt <= 0 || g.expiresAt > 1e11) {
        throw new ConfigError(`GRANTS.${name}: expiresAt must be Unix seconds`);
      }
      for (const f of Object.keys(g)) if (f !== "tier" && f !== "expiresAt") throw new ConfigError(`GRANTS.${name}: only "tier" and "expiresAt" are allowed in a grant`);
      out[name].set(key, { tier: g.tier, expiresAt: g.expiresAt * 1000 });
    }
  };
  section("rings", isRingId, "a Ring id");
  section("phones", isSignKey, "a phone's key");
  return out;
}

/** The error never repeats the value: someone may have put the code itself there. */
function parseOwnerCodeHash(env: Env): string | null {
  const v = env.OWNER_CODE_HASH?.trim();
  if (!v) return null;
  if (!decodeArray(v, 32)) throw new ConfigError("OWNER_CODE_HASH must be the base64url SHA-256 of the owner code (npm run owner-code)");
  return v;
}

const isRingId = (s: string) => decodeArray(s, 32) !== null;

/**
 * ROSTER_ANCHORS: JSON `{ "<ringId>": { "version": n, "hash": "<b64u SHA-256 of that version's token>" } }`.
 * The operator's repair of a wrong pin: a version of the real branch at or above the pin's version.
 * Every chain must then contain it, and a pin on another branch is replaced. An anchor below the
 * pin's version does nothing (pin.ts).
 */
function parseAnchors(env: Env): Map<string, Checkpoint> {
  const out = new Map<string, Checkpoint>();
  if (env.ROSTER_ANCHORS === undefined || env.ROSTER_ANCHORS.trim() === "") return out;
  const raw = json<unknown>(env, "ROSTER_ANCHORS");
  if (!object(raw)) throw new ConfigError("ROSTER_ANCHORS must be a JSON object");
  for (const [ringId, a] of Object.entries(raw)) {
    if (!isRingId(ringId)) throw new ConfigError("ROSTER_ANCHORS: a key is not a Ring id");
    if (!object(a) || typeof a.version !== "number" || !Number.isSafeInteger(a.version) || a.version < 1 || a.version > MAX_CHAIN_LEN) {
      throw new ConfigError("ROSTER_ANCHORS: version must be a Roster version");
    }
    if (typeof a.hash !== "string" || !decodeArray(a.hash, 32)) throw new ConfigError("ROSTER_ANCHORS: hash must be a base64url SHA-256");
    out.set(ringId, { version: a.version, hash: a.hash });
  }
  return out;
}

function req(env: Env, name: string): string {
  const v = env[name];
  if (v === undefined || v === "") throw new ConfigError(`missing ${name}`);
  return v;
}

function json<T>(env: Env, name: string, raw = req(env, name)): T {
  try {
    return JSON.parse(raw) as T;
  } catch {
    throw new ConfigError(`${name} is not valid JSON`);
  }
}

function int(env: Env, name: string, dflt: number): number {
  const v = env[name];
  if (v === undefined || v === "") return dflt;
  const n = Number(v);
  if (!Number.isSafeInteger(n) || n < 0) throw new ConfigError(`${name} must be a non-negative integer`);
  return n;
}

/** Secrets pasted into one-line env values often carry literal "\n". */
function pem(v: string): string {
  return v.includes("\\n") ? v.replace(/\\n/g, "\n") : v;
}

function stripSlash(u: string): string {
  return u.replace(/\/+$/, "");
}

export async function loadConfig(env: Env): Promise<Config> {
  const signer = await importEntitlementSigner(json<JsonWebKey>(env, "ENTITLEMENT_SIGNING_JWK")).catch((e) => {
    throw new ConfigError(`ENTITLEMENT_SIGNING_JWK: ${(e as Error).message}`);
  });
  const verifyKeys: Record<string, CryptoKey> = {};
  const publicKeys: { kid: string; x: string }[] = [];
  const signingX = json<JsonWebKey>(env, "ENTITLEMENT_SIGNING_JWK").x!;
  const previous = env.ENTITLEMENT_PREVIOUS_PUBLIC_KEYS ? json<string[]>(env, "ENTITLEMENT_PREVIOUS_PUBLIC_KEYS") : [];
  for (const x of [signingX, ...previous]) {
    const { kid, key } = await importEntitlementPublicKey(x).catch(() => {
      throw new ConfigError("ENTITLEMENT_PREVIOUS_PUBLIC_KEYS: bad key");
    });
    verifyKeys[kid] = key;
    publicKeys.push({ kid, x });
  }
  const sealKeys = await importSealKeys(json<Record<string, string>>(env, "PUSH_BLOB_KEYS"), req(env, "PUSH_BLOB_ACTIVE_KID")).catch((e) => {
    throw new ConfigError((e as Error).message);
  });
  const productTiers = json<Record<string, Tier>>(env, "PRODUCT_TIERS");
  for (const [p, t] of Object.entries(productTiers)) {
    if (t !== "push" && t !== "hosted") throw new ConfigError(`PRODUCT_TIERS: ${p} has unknown tier ${String(t)}`);
  }
  const cfg: Config = {
    signer,
    verifyKeys,
    publicKeys,
    sealKeys,
    productTiers,
    grants: parseGrants(env),
    ownerCodeHash: parseOwnerCodeHash(env),
    anchors: parseAnchors(env),
    quotaPerRefDay: int(env, "QUOTA_PER_REF_DAY", 1000),
    attemptsPerRefDay: int(env, "ATTEMPTS_PER_REF_DAY", 3000),
    reconcileIntervalMs: int(env, "RECONCILE_INTERVAL_S", 86400) * 1000,
    ackRetryBaseMs: Math.max(1, int(env, "ACK_RETRY_BASE_MS", ACK_RETRY_BASE_MS)),
    bodyTimeoutMs: Math.max(1, int(env, "BODY_TIMEOUT_MS", 10_000)),
  };

  if (env.APPSTORE_BUNDLE_ID) {
    const environments = (env.APPSTORE_ENVIRONMENTS ?? "Production").split(",").map((s) => s.trim()) as AppStoreEnv[];
    for (const e of environments) if (e !== "Production" && e !== "Sandbox") throw new ConfigError(`APPSTORE_ENVIRONMENTS: unknown ${e}`);
    cfg.apple = {
      rootCerts: req(env, "APPLE_ROOT_CERTS_B64")
        .split(",")
        .map((s) => b64decode(s.trim())),
      bundleId: env.APPSTORE_BUNDLE_ID,
      environments,
      issuerId: req(env, "APPSTORE_ISSUER_ID"),
      keyId: req(env, "APPSTORE_KEY_ID"),
      privateKeyPem: pem(req(env, "APPSTORE_PRIVATE_KEY")),
      apiBaseProd: stripSlash(env.APPSTORE_API_BASE_PROD || "https://api.storekit.itunes.apple.com"),
      apiBaseSandbox: stripSlash(env.APPSTORE_API_BASE_SANDBOX || "https://api.storekit-sandbox.itunes.apple.com"),
      productTiers,
    };
  }
  if (env.APNS_KEY_ID) {
    const topic = env.APNS_TOPIC || env.APPSTORE_BUNDLE_ID;
    if (!topic) throw new ConfigError("missing APNS_TOPIC (or APPSTORE_BUNDLE_ID)");
    cfg.apns = {
      teamId: req(env, "APNS_TEAM_ID"),
      keyId: env.APNS_KEY_ID,
      privateKeyPem: pem(req(env, "APNS_PRIVATE_KEY")),
      topic,
      baseProd: stripSlash(env.APNS_BASE_PROD || "https://api.push.apple.com"),
      baseDev: stripSlash(env.APNS_BASE_DEV || "https://api.sandbox.push.apple.com"),
    };
  }
  if (env.PLAY_PACKAGE_NAME) {
    cfg.play = {
      packageName: env.PLAY_PACKAGE_NAME,
      apiBase: stripSlash(env.PLAY_API_BASE || "https://androidpublisher.googleapis.com"),
      productTiers,
      serviceAccount: parseServiceAccount(req(env, "GOOGLE_SERVICE_ACCOUNT_JSON"), "GOOGLE_SERVICE_ACCOUNT_JSON"),
    };
  }
  if (env.FCM_PROJECT_ID) {
    const name = env.FCM_SERVICE_ACCOUNT_JSON ? "FCM_SERVICE_ACCOUNT_JSON" : "GOOGLE_SERVICE_ACCOUNT_JSON";
    cfg.fcm = {
      projectId: env.FCM_PROJECT_ID,
      apiBase: stripSlash(env.FCM_API_BASE || "https://fcm.googleapis.com"),
      serviceAccount: parseServiceAccount(req(env, name), name),
    };
  }
  return cfg;
}
