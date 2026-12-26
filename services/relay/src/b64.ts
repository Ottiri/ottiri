// Strict base64url (RELAY.md section 2) on top of the Push Gateway's b64.ts, whose fromB64u
// refuses padding, the standard alphabet, whitespace, a length of 1 mod 4 and non-zero trailing
// bits.

import { b64u, fromB64u } from "./gateway/b64.ts";

export function encode(bytes: Uint8Array): string {
  return b64u(bytes);
}

/** Decodes canonical unpadded base64url, or null. */
export function decode(s: string): Uint8Array<ArrayBuffer> | null {
  try {
    return fromB64u(s);
  } catch {
    return null;
  }
}

/** The decoded length of a canonical encoding of `n` characters, or null when none has it. */
export function decodedLen(n: number): number | null {
  const r = n % 4;
  if (r === 1) return null;
  return Math.floor(n / 4) * 3 + Math.max(r - 1, 0);
}

/** Decodes exactly `len` bytes, refusing by the length before decoding anything. */
export function decodeArray(s: string, len: number): Uint8Array<ArrayBuffer> | null {
  if (decodedLen(s.length) !== len) return null;
  return decode(s);
}
