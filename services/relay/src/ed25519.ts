// Strict Ed25519 (RELAY.md section 2), exactly as ed25519-dalek 2.2's verify_strict: S < L, R
// and the key decode as curve25519-dalek decompresses a point (y read modulo p) and are not of
// small order, and the cofactorless equation holds with R compared as sent. WebCrypto checks the
// last part and S < L but accepts small-order R and keys, so the point checks are done here,
// with BigInt, before crypto.subtle.verify is called.

import { decodeArray } from "./b64.ts";

const P = (1n << 255n) - 19n;
const L = (1n << 252n) + 27742317777372353535851937790883648493n;
const D = mod(-121665n * inv(121666n));
const D2 = mod(2n * D);
const SQRT_M1 = pow(2n, (P - 1n) / 4n);

function mod(a: bigint): bigint {
  const r = a % P;
  return r < 0n ? r + P : r;
}

function pow(b: bigint, e: bigint): bigint {
  let r = 1n;
  b = mod(b);
  while (e > 0n) {
    if (e & 1n) r = (r * b) % P;
    b = (b * b) % P;
    e >>= 1n;
  }
  return r;
}

function inv(a: bigint): bigint {
  return pow(a, P - 2n);
}

function leInt(b: Uint8Array): bigint {
  let n = 0n;
  for (let i = b.length - 1; i >= 0; i--) n = (n << 8n) | BigInt(b[i]!);
  return n;
}

type Point = { x: bigint; y: bigint; z: bigint; t: bigint };

function add(p: Point, q: Point): Point {
  const a = mod((p.y - p.x) * (q.y - q.x));
  const b = mod((p.y + p.x) * (q.y + q.x));
  const c = mod(p.t * D2 * q.t);
  const d = mod(2n * p.z * q.z);
  const e = b - a;
  const f = d - c;
  const g = d + c;
  const h = b + a;
  return { x: mod(e * f), y: mod(g * h), t: mod(e * h), z: mod(f * g) };
}

/** Decompresses 32 bytes as curve25519-dalek does, or null when they are not a curve point. */
export function decompress(bytes: Uint8Array): Point | null {
  if (bytes.length !== 32) return null;
  const sign = bytes[31]! >> 7;
  const yb = bytes.slice();
  yb[31] = bytes[31]! & 0x7f;
  const y = mod(leInt(yb)); // a y >= p is accepted and means y - p
  const yy = mod(y * y);
  const u = mod(yy - 1n);
  const v = mod(D * yy + 1n);
  // sqrt_ratio_i(u, v)
  const v3 = mod(v * v * v);
  const v7 = mod(v3 * v3 * v);
  let x = mod(u * v3 * pow(u * v7, (P - 5n) / 8n));
  const check = mod(v * x * x);
  if (check === u) {
    // x is a root
  } else if (check === mod(-u)) {
    x = mod(x * SQRT_M1);
  } else {
    return null;
  }
  if (x & 1n) x = P - x; // the non-negative root
  if (sign) x = mod(-x);
  return { x, y, z: 1n, t: mod(x * y) };
}

/** Whether 8·P is the identity. */
export function isSmallOrder(p: Point): boolean {
  let q = p;
  for (let i = 0; i < 3; i++) q = add(q, q);
  return q.x === 0n && q.y === q.z;
}

/** Whether `s` is a usable signKey: 43 characters of canonical b64u, a curve point, not of small order. */
export function isSignKey(s: string): boolean {
  if (s.length !== 43) return false;
  const bytes = decodeArray(s, 32);
  const p = bytes && decompress(bytes);
  return !!p && !isSmallOrder(p);
}

/** Checks a signature's S and R without the key: S < L, R a point not of small order. */
export function signatureShapeOk(sig: Uint8Array): boolean {
  if (sig.length !== 64) return false;
  if (leInt(sig.subarray(32)) >= L) return false;
  const r = decompress(sig.subarray(0, 32));
  return !!r && !isSmallOrder(r);
}

/** A strict verifier: what the Relay checks signatures with. Injectable for tests. */
export type Verifier = (key: string, msg: Uint8Array<ArrayBuffer>, sig: Uint8Array<ArrayBuffer>) => Promise<boolean>;

async function importKey(key: string): Promise<CryptoKey> {
  return crypto.subtle.importKey("raw", decodeArray(key, 32)!, { name: "Ed25519" }, false, ["verify"]);
}

async function verifyWith(ck: Promise<CryptoKey>, msg: Uint8Array<ArrayBuffer>, sig: Uint8Array<ArrayBuffer>): Promise<boolean> {
  try {
    return await crypto.subtle.verify({ name: "Ed25519" }, await ck, sig, msg);
  } catch {
    return false;
  }
}

/** verify_strict over WebCrypto, without caches. `key` is the signKey in b64u. */
export const verifyStrict: Verifier = async (key, msg, sig) => {
  if (!isSignKey(key) || !signatureShapeOk(sig)) return false;
  return verifyWith(importKey(key), msg, sig);
};

/** A small least-recently-used map with a fixed number of entries, evicting one at a time. */
export class Lru<V> {
  readonly #m = new Map<string, V>();
  constructor(readonly max: number) {}
  get(k: string): V | undefined {
    const v = this.#m.get(k);
    if (v !== undefined) {
      this.#m.delete(k);
      this.#m.set(k, v);
    }
    return v;
  }
  set(k: string, v: V): V {
    this.#m.delete(k);
    this.#m.set(k, v);
    while (this.#m.size > this.max) this.#m.delete(this.#m.keys().next().value!);
    return v;
  }
  delete(k: string): void {
    this.#m.delete(k);
  }
  get size(): number {
    return this.#m.size;
  }
}

/**
 * Key checks and verification with caches, one per Durable Object instance. Only strings of
 * exactly a key's length are looked up or remembered, so each cache holds at most `max` entries
 * of 43 characters (plus one CryptoKey each).
 */
export class Ed25519Cache {
  readonly keys: Lru<boolean>;
  readonly cryptoKeys: Lru<Promise<CryptoKey>>;
  constructor(max = 4096) {
    this.keys = new Lru(max);
    this.cryptoKeys = new Lru(max);
  }

  isSignKey = (s: string): boolean => {
    if (s.length !== 43) return false;
    const known = this.keys.get(s);
    if (known !== undefined) return known;
    return this.keys.set(s, isSignKey(s));
  };

  verify: Verifier = async (key, msg, sig) => {
    if (!this.isSignKey(key) || !signatureShapeOk(sig)) return false;
    const ck = this.cryptoKeys.get(key) ?? this.cryptoKeys.set(key, importKey(key));
    const ok = await verifyWith(ck, msg, sig);
    return ok;
  };
}
