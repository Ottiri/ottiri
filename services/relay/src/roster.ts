// Roster tokens (RELAY.md section 4): "oro1." + b64u(payloadJSON) + "." + b64u(signature). The
// checks run exactly in the order of ottiri-protocol's SignedRoster::parse, so a refused token
// gets the same `detail` here as on a device: too_large, malformed, invalid, bad_signature.
// The exact token is kept and never re-encoded.

import { decode, decodeArray, encode } from "./b64.ts";
import { type Verifier, verifyStrict } from "./ed25519.ts";
import { type JObj, type JVal, get, has, isObject, MAX_SAFE, overCap, parseObjectBytes, readU32, u64, utf8Len } from "./json.ts";
import { isNoiseKey, isRingId, isSignKey } from "./keys.ts";
import { sha256 } from "./sha256.ts";
import { readMembership, validMembership, verifyEmbeddedSignatures, type Membership } from "./membership.ts";
import { isRelayUrl } from "./url.ts";

export const MAX_ROSTER_TOKEN = 64 * 1024;
export const MAX_MEMBERS = 64;
export const MAX_NAME_BYTES = 64;
export const ROSTER_PREFIX = "oro1.";
/** The Roster format. */
export const FORMAT = 1;
const ROSTER_CONTEXT = "ottiri-roster-v1\n";

export type Role = "desktop" | "daemon" | "mobile";

export type Member = {
  name: string;
  role: Role;
  signKey: string;
  noiseKey: string;
  addedAt: number;
};

export type Roster = {
  v: number;
  ringId: string;
  version: number;
  prev: string | null;
  relayUrl: string;
  signedBy: string;
  issuedAt: number;
  members: Member[];
  /** Which members belong to one device, and what this version changed. */
  membership: Membership;
};

/** A Roster detail code (section 4.4). */
export type RosterCode =
  | "too_large"
  | "malformed"
  | "invalid"
  | "bad_signature"
  | "not_genesis"
  | "ring_mismatch"
  | "stale"
  | "gap"
  | "prev_mismatch"
  | "signer_not_member"
  | "signer_not_desktop";

/** One version whose signature verified: the exact token and what it says. */
export class SignedRoster {
  #hash: string | undefined;
  readonly keys: Set<string>;
  constructor(
    readonly token: string,
    readonly roster: Roster,
  ) {
    this.keys = new Set(roster.members.map((m) => m.signKey));
  }
  get version(): number {
    return this.roster.version;
  }
  member(key: string): Member | undefined {
    return this.keys.has(key) ? this.roster.members.find((m) => m.signKey === key) : undefined;
  }
  /** b64u(SHA-256(ASCII(token))): the next version's `prev`. */
  hash(): string {
    this.#hash ??= encode(sha256(new TextEncoder().encode(this.token)));
    return this.#hash;
  }
}

/** A token that passed every check but the signature. */
export type Unverified = { token: string; roster: Roster; payloadPart: string; sig: Uint8Array<ArrayBuffer> };

export type ParseResult = { ok: true; value: Unverified } | { ok: false; code: RosterCode };

const REQUIRED_FIELDS = ["v", "ringId", "version", "prev", "relayUrl", "signedBy", "issuedAt", "members", "membership"];
const REQUIRED_MEMBER_FIELDS = ["name", "role", "signKey", "noiseKey", "addedAt"];

const malformed = { ok: false, code: "malformed" } as const;
const invalid = { ok: false, code: "invalid" } as const;

/** Zero-width and bidirectional formatting characters (section 4.2). */
const INVISIBLE = /[​-‏‪-‮⁠-⁩﻿]/;
/** Unicode Cc: what Rust's char::is_control means. */
const CONTROL = /[\u0000-\u001F\u007F-\u009F]/;

/** Every check of SignedRoster::parse except the signature, in its order. */
export function parseUnverified(token: string, isKey: (s: string) => boolean = isSignKey): ParseResult {
  if (overCap(token, MAX_ROSTER_TOKEN)) return { ok: false, code: "too_large" };
  if (!token.startsWith(ROSTER_PREFIX)) return malformed;
  const rest = token.slice(ROSTER_PREFIX.length);
  const dot = rest.indexOf(".");
  if (dot < 0) return malformed;
  const payloadPart = rest.slice(0, dot);
  const payload = decode(payloadPart);
  if (!payload) return malformed;
  const sig = decodeArray(rest.slice(dot + 1), 64);
  if (!sig) return malformed;
  const obj = parseObjectBytes(payload);
  if (!obj) return malformed;
  for (const f of REQUIRED_FIELDS) if (!has(obj, f)) return malformed;
  const members = obj.members;
  if (Array.isArray(members)) {
    for (const m of members) {
      if (!isObject(m)) return malformed;
      for (const f of REQUIRED_MEMBER_FIELDS) if (!has(m, f)) return malformed;
    }
  }
  // Typed fields, as serde reads them: any failure is malformed, an unknown field too.
  if (Object.keys(obj).length !== REQUIRED_FIELDS.length) return malformed;
  const v = readU32(obj.v);
  const ringId = obj.ringId;
  const version = u64(obj.version);
  const prev = obj.prev;
  const relayUrl = obj.relayUrl;
  const signedBy = obj.signedBy;
  const issuedAt = u64(obj.issuedAt);
  if (v === null || version === null || issuedAt === null) return malformed;
  if (typeof ringId !== "string" || !isRingId(ringId)) return malformed;
  if (prev !== null && typeof prev !== "string") return malformed;
  if (typeof relayUrl !== "string") return malformed;
  if (typeof signedBy !== "string" || !isKey(signedBy)) return malformed;
  if (!Array.isArray(members)) return malformed;
  const typed: Member[] = [];
  for (const m of members as JObj[]) {
    if (Object.keys(m).length !== REQUIRED_MEMBER_FIELDS.length) return malformed;
    const name = get(m, "name");
    const role = get(m, "role");
    const signKey = get(m, "signKey");
    const noiseKey = get(m, "noiseKey");
    const addedAt = u64(get(m, "addedAt"));
    if (typeof name !== "string") return malformed;
    if (role !== "desktop" && role !== "daemon" && role !== "mobile") return malformed;
    if (typeof signKey !== "string" || !isKey(signKey)) return malformed;
    if (typeof noiseKey !== "string" || !isNoiseKey(noiseKey)) return malformed;
    if (addedAt === null) return malformed;
    typed.push({ name, role, signKey, noiseKey, addedAt });
  }
  const membership = readMembership(obj.membership, isKey);
  if (!membership) return malformed;
  // Structural rules (Roster::validate): invalid.
  if (v !== FORMAT) return invalid;
  if (version === 0) return invalid;
  if (version > MAX_SAFE || issuedAt > MAX_SAFE) return invalid;
  if (prev !== null && !decodeArray(prev, 32)) return invalid;
  if (!isRelayUrl(relayUrl)) return invalid;
  if (typed.length > MAX_MEMBERS) return invalid;
  const signs = new Set<string>();
  const noises = new Set<string>();
  for (const m of typed) {
    if (m.name.length === 0 || utf8Len(m.name) > MAX_NAME_BYTES) return invalid;
    if (CONTROL.test(m.name) || INVISIBLE.test(m.name)) return invalid;
    if (m.addedAt > MAX_SAFE) return invalid;
    if (signs.has(m.signKey)) return invalid;
    signs.add(m.signKey);
    if (noises.has(m.noiseKey)) return invalid;
    noises.add(m.noiseKey);
  }
  const roster: Roster = {
    v,
    ringId,
    version,
    prev,
    relayUrl,
    signedBy,
    issuedAt,
    members: typed,
    membership,
  };
  if (!validMembership(roster)) return invalid;
  return { ok: true, value: { token, roster, payloadPart, sig } };
}

export function signedBytes(payloadPart: string): Uint8Array<ArrayBuffer> {
  return new TextEncoder().encode(ROSTER_CONTEXT + payloadPart) as Uint8Array<ArrayBuffer>;
}

export type RosterResult = { ok: true; value: SignedRoster } | { ok: false; code: RosterCode };

/**
 * Verified versions of the Ring's committed chain, by token, so a version a device sends again
 * is not verified again. One per Durable Object instance, bounded by token bytes (least
 * recently used evicted first). Candidates that did not commit never enter it.
 */
export class RosterCache {
  readonly #m = new Map<string, SignedRoster>();
  #bytes = 0;
  constructor(readonly maxBytes = 8 * 1024 * 1024) {}
  get(token: string): SignedRoster | undefined {
    const r = this.#m.get(token);
    if (r) {
      this.#m.delete(token);
      this.#m.set(token, r);
    }
    return r;
  }
  add(r: SignedRoster): void {
    if (this.#m.has(r.token) || r.token.length > this.maxBytes) return;
    this.#m.set(r.token, r);
    this.#bytes += r.token.length;
    while (this.#bytes > this.maxBytes) {
      const [k] = this.#m.keys();
      this.#m.delete(k!);
      this.#bytes -= k!.length;
    }
  }
  get bytes(): number {
    return this.#bytes;
  }
  get size(): number {
    return this.#m.size;
  }
}

/** `check` runs before each verification window and may throw to stop (a cancelled socket). */
export type ParseOptions = { cache?: RosterCache; isKey?: (s: string) => boolean; check?: () => void };

/** SignedRoster::parse: every check, the signature last. */
export async function parseRoster(token: string, verify: Verifier = verifyStrict, opts: ParseOptions = {}): Promise<RosterResult> {
  const r = await parseRosters([token], verify, opts);
  return r.ok ? { ok: true, value: r.value[0]! } : r;
}

/** The version's own signature, then those inside it. */
async function checkSignatures(x: Unverified, verify: Verifier): Promise<RosterCode | null> {
  if (!(await verify(x.roster.signedBy, signedBytes(x.payloadPart), x.sig))) return "bad_signature";
  return verifyEmbeddedSignatures(x.roster, verify);
}

/** How many signatures of one candidate are verified at once. */
export const VERIFY_WINDOW = 2;

/**
 * Parses several tokens with the result of parsing them one by one (the first failing token's
 * detail), but cheaply: every structural check first, stopping at the first bad token, then
 * the signatures of the tokens before it, a few at a time and in order, stopping at the first
 * that fails. Nothing after a bad token is verified.
 */
export async function parseRosters(tokens: string[], verify: Verifier = verifyStrict, opts: ParseOptions = {}): Promise<{ ok: true; value: SignedRoster[] } | { ok: false; code: RosterCode }> {
  const items: (SignedRoster | Unverified)[] = [];
  let structural: RosterCode | null = null;
  for (const t of tokens) {
    const known = opts.cache?.get(t);
    if (known) {
      items.push(known);
      continue;
    }
    const p = parseUnverified(t, opts.isKey);
    if (!p.ok) {
      structural = p.code;
      break;
    }
    items.push(p.value);
  }
  const out: SignedRoster[] = [];
  for (let i = 0; i < items.length; i += VERIFY_WINDOW) {
    opts.check?.();
    const window = items.slice(i, i + VERIFY_WINDOW);
    const codes = await Promise.all(window.map((x) => (x instanceof SignedRoster ? null : checkSignatures(x, verify))));
    for (let j = 0; j < window.length; j++) {
      const code = codes[j];
      if (code) return { ok: false, code };
      const x = window[j]!;
      out.push(x instanceof SignedRoster ? x : new SignedRoster(x.token, x.roster));
    }
  }
  if (structural) return { ok: false, code: structural };
  return { ok: true, value: out };
}

/** The pinned head of a chain whose every version was verified in full once (signatures, rules). */
export type Checkpoint = { version: number; hash: string };

/**
 * The checked checkpoint (Push Gateway, ADR-0010): the versions 1 to `pin.version` of a chain
 * whose head was verified earlier, without verifying their signatures again. It is not a way to skip
 * signatures: a token is accepted only as the SHA-256 preimage of a hash that is already trusted.
 * `tokens` must be exactly the versions 1..pin.version; the last token must hash to `pin.hash`, and
 * every token's `prev` must be the hash of the exact token before it, down to a genesis without
 * `prev`, with contiguous versions of one Ring. Each token still passes every structural check.
 * Anything else is refused: `prev_mismatch` when the hashes do not lead to the pin, the token's own
 * detail when it does not parse, `gap` or `ring_mismatch` for a broken sequence.
 */
export function parseCheckedPrefix(tokens: string[], pin: Checkpoint, isKey?: (s: string) => boolean): { ok: true; value: SignedRoster[] } | { ok: false; code: RosterCode } {
  if (!Number.isSafeInteger(pin.version) || pin.version < 1 || tokens.length !== pin.version) return { ok: false, code: "gap" };
  const out = new Array<SignedRoster>(tokens.length);
  let expected: string | null = pin.hash;
  let ringId: string | null = null;
  for (let i = tokens.length - 1; i >= 0; i--) {
    const token = tokens[i]!;
    if (overCap(token, MAX_ROSTER_TOKEN)) return { ok: false, code: "too_large" };
    // The hash first: nothing a token says counts before it is known to be the trusted preimage.
    if (expected === null || encode(sha256(new TextEncoder().encode(token))) !== expected) return { ok: false, code: "prev_mismatch" };
    const p = parseUnverified(token, isKey);
    if (!p.ok) return p;
    const r = new SignedRoster(p.value.token, p.value.roster);
    if (r.version !== i + 1) return { ok: false, code: "gap" };
    if (ringId !== null && r.roster.ringId !== ringId) return { ok: false, code: "ring_mismatch" };
    ringId = r.roster.ringId;
    expected = r.roster.prev;
    out[i] = r;
  }
  if (expected !== null) return { ok: false, code: "not_genesis" };
  return { ok: true, value: out };
}

export { MAX_SAFE };
