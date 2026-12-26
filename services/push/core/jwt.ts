// Compact JWS signing for provider credentials (APNs and App Store Server API: ES256; Google: RS256),
// plus a small time-based cache so each isolate reuses a provider token as the providers ask.

import { b64u, pemToDer, utf8 } from "./b64.ts";

export async function importEs256Pkcs8(pem: string): Promise<CryptoKey> {
  return crypto.subtle.importKey("pkcs8", pemToDer(pem), { name: "ECDSA", namedCurve: "P-256" }, false, ["sign"]);
}

export async function importRs256Pkcs8(pem: string): Promise<CryptoKey> {
  return crypto.subtle.importKey("pkcs8", pemToDer(pem), { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" }, false, ["sign"]);
}

export async function signJwt(header: Record<string, unknown>, payload: Record<string, unknown>, key: CryptoKey): Promise<string> {
  const input = `${b64u(utf8(JSON.stringify(header)))}.${b64u(utf8(JSON.stringify(payload)))}`;
  const alg = key.algorithm.name === "ECDSA" ? { name: "ECDSA", hash: "SHA-256" } : { name: "RSASSA-PKCS1-v1_5" };
  const sig = new Uint8Array(await crypto.subtle.sign(alg, key, utf8(input)));
  return `${input}.${b64u(sig)}`;
}

/** Caches one value until `ttlMs` after it was made, measured on the injected clock. */
export class TimedCache<T> {
  private value: T | null = null;
  private until = 0;

  // No shared in-flight promise: Workers forbids awaiting I/O started by another request.
  async get(now: number, make: () => Promise<{ value: T; ttlMs: number }>): Promise<T> {
    if (this.value !== null && now < this.until) return this.value;
    const { value, ttlMs } = await make();
    this.value = value;
    this.until = now + ttlMs;
    return value;
  }

  clear(): void {
    this.value = null;
    this.until = 0;
  }
}

/** Every provider call is bounded, well inside the 30 s reconcile lease. */
export const PROVIDER_TIMEOUT_MS = 10_000;

export function deadline(): AbortSignal {
  return AbortSignal.timeout(PROVIDER_TIMEOUT_MS);
}
