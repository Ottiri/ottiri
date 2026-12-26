// Device keys as RELAY.md section 2 reads them, and the Ring id (section 3).

import { decodeArray, encode } from "./b64.ts";
import { isSignKey } from "./ed25519.ts";
import { sha256 } from "./sha256.ts";

export { isSignKey };

const enc = new TextEncoder();

/** p = 2^255 − 19, little-endian. */
const P = Uint8Array.from([
  0xed, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
  0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f,
]);

/** Canonical u-coordinates of X25519's small-order points: 0, 1, the two of order 8, p − 1. */
const SMALL_ORDER = new Set([
  "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
  "AQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
  "4Ot6fDtBuK4WVuP68Z_EatoJjeucMrH9hmIFFl9JuAA",
  "X5yVvKNQjCSx0LFVnIPvWwREXMRYHI6G2CJO3dCfEVc",
  "7P_______________________________________38",
]);

function isCanonicalU(b: Uint8Array): boolean {
  if (b[31]! & 0x80) return false;
  for (let i = 31; i >= 0; i--) {
    if (b[i] !== P[i]) return b[i]! < P[i]!;
  }
  return false; // equal to p
}

/** Whether `s` is a usable noiseKey: canonical X25519 u (< p, high bit clear), not small order. */
export function isNoiseKey(s: string): boolean {
  const b = decodeArray(s, 32);
  return !!b && isCanonicalU(b) && !SMALL_ORDER.has(s);
}

export const RING_ID_RE = /^[A-Za-z0-9_-]{16,128}$/;

export function isRingId(s: string): boolean {
  return RING_ID_RE.test(s);
}

/** ringId = b64u(SHA-256("ottiri-ring-v1\n" || creatorSignKey32)). */
export function deriveRingId(signKey: string): string | null {
  const key = decodeArray(signKey, 32);
  if (!key) return null;
  const ctx = enc.encode("ottiri-ring-v1\n");
  const msg = new Uint8Array(ctx.length + 32);
  msg.set(ctx);
  msg.set(key, ctx.length);
  return encode(sha256(msg));
}
