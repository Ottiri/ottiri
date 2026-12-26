// Push blobs: sealed by the Push Gateway to itself (AES-256-GCM), presented by the Relay to request a push.
//
// Wire format: "opb1." + kid + "." + b64u(iv[12] || ciphertext || tag)
// AAD:         "ottiri-push-blob-v2|" + kid
//
// The same keys also seal the latest Play purchase token stored in a binding record
// (context "ottiri-play-token-v1"), so raw purchase tokens are never stored in plaintext.

import { b64decode, b64u, concat, fromB64u, fromUtf8, sha256, utf8 } from "./b64.ts";

export type Platform = "ios" | "android";
export type ApnsEnv = "production" | "development";

/** What a push blob holds: which entitlement pays, which phone it is for, and where the push goes. */
export type BlobClaims = {
  v: 2;
  /** The entitlement record: `ios:…`, `play:…`, `grant:ring:…` or `grant:phone:…`. */
  ref: string;
  /** The phone's member key. */
  signKey: string;
  /** destinationHash(platform, apnsEnv, deviceToken): must still be the phone's current destination. */
  tokenHash: string;
  deviceToken: string;
  platform: Platform;
  apnsEnv?: ApnsEnv;
  /** Unix seconds. */
  expiresAt: number;
};

export type SealKeys = { activeKid: string; keys: Map<string, CryptoKey> };

export const BLOB_PREFIX = "opb1.";
const BLOB_CONTEXT = "ottiri-push-blob-v2";
const PLAY_TOKEN_CONTEXT = "ottiri-play-token-v1";
const KID_RE = /^[A-Za-z0-9_-]{1,32}$/;

/** keys: JSON {kid: base64(32 bytes)}; activeKid must be one of them. */
export async function importSealKeys(keysJson: Record<string, string>, activeKid: string): Promise<SealKeys> {
  const keys = new Map<string, CryptoKey>();
  for (const [kid, b64] of Object.entries(keysJson)) {
    if (!KID_RE.test(kid)) throw new Error(`PUSH_BLOB_KEYS: bad kid ${JSON.stringify(kid)}`);
    const raw = b64decode(b64);
    if (raw.length !== 32) throw new Error(`PUSH_BLOB_KEYS: key ${kid} must be 32 bytes`);
    keys.set(kid, await crypto.subtle.importKey("raw", raw, { name: "AES-GCM" }, false, ["encrypt", "decrypt"]));
  }
  if (!keys.has(activeKid)) throw new Error("PUSH_BLOB_ACTIVE_KID is not in PUSH_BLOB_KEYS");
  return { activeKid, keys };
}

async function seal(keys: SealKeys, context: string, plaintext: Uint8Array<ArrayBuffer>): Promise<string> {
  const kid = keys.activeKid;
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const ct = new Uint8Array(
    await crypto.subtle.encrypt({ name: "AES-GCM", iv, additionalData: utf8(`${context}|${kid}`) }, keys.keys.get(kid)!, plaintext),
  );
  return `${BLOB_PREFIX}${kid}.${b64u(concat(iv, ct))}`;
}

async function open(keys: SealKeys, context: string, sealed: string): Promise<Uint8Array | null> {
  if (typeof sealed !== "string" || !sealed.startsWith(BLOB_PREFIX)) return null;
  const parts = sealed.slice(BLOB_PREFIX.length).split(".");
  if (parts.length !== 2) return null;
  const [kid, body] = parts as [string, string];
  const key = keys.keys.get(kid);
  if (!key) return null;
  try {
    const raw = fromB64u(body);
    if (raw.length < 12 + 16) return null;
    return new Uint8Array(
      await crypto.subtle.decrypt({ name: "AES-GCM", iv: raw.subarray(0, 12), additionalData: utf8(`${context}|${kid}`) }, key, raw.subarray(12)),
    );
  } catch {
    return null;
  }
}

export async function sealBlob(keys: SealKeys, claims: Omit<BlobClaims, "v">): Promise<string> {
  return seal(keys, BLOB_CONTEXT, utf8(JSON.stringify({ v: 2, ...claims })));
}

/** Returns null for anything that does not open: unknown kid, tampering, bad shape. */
export async function openBlob(keys: SealKeys, blob: string): Promise<BlobClaims | null> {
  const pt = await open(keys, BLOB_CONTEXT, blob);
  if (!pt) return null;
  try {
    const c = JSON.parse(fromUtf8(pt)) as BlobClaims;
    if (c.v !== 2 || typeof c.ref !== "string" || typeof c.signKey !== "string" || typeof c.tokenHash !== "string" || typeof c.deviceToken !== "string") return null;
    if (c.platform !== "ios" && c.platform !== "android") return null;
    if (!Number.isSafeInteger(c.expiresAt)) return null;
    return c;
  } catch {
    return null;
  }
}

export async function sealPlayToken(keys: SealKeys, token: string): Promise<string> {
  return seal(keys, PLAY_TOKEN_CONTEXT, utf8(token));
}

export async function openPlayToken(keys: SealKeys, sealed: string): Promise<string | null> {
  const pt = await open(keys, PLAY_TOKEN_CONTEXT, sealed);
  return pt ? fromUtf8(pt) : null;
}

/**
 * One phone's current push destination, as the entitlement record keeps it: SHA-256 over the platform,
 * the APNs environment and the device token. The record never holds the token itself.
 */
export async function destinationHash(platform: Platform, apnsEnv: ApnsEnv | undefined, deviceToken: string): Promise<string> {
  return b64u(await sha256(utf8(`ottiri-push-destination-v1\n${platform}\n${apnsEnv ?? ""}\n${deviceToken}`)));
}
