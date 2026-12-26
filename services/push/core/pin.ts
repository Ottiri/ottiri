// The pin: per Ring, the newest Roster head the gateway has verified (ADR-0010). It holds no
// Roster and no device name, only the head's version and hash and the keys of its phones and Desktops.
//
// A registration carries the Ring's whole chain. The chain rules and the token parser are the
// Relay's (relay/src), imported, never copied. Without a pin every signature is verified. With a
// pin, the chain must contain the pinned hash at the pinned version; the versions up to it are
// accepted through the Relay's checked checkpoint (every `prev` hash link from genesis to the pinned
// hash, on the exact tokens), and only the versions after it have their signatures verified.
//
// An operator anchor (ROSTER_ANCHORS) repairs a wrong pin, and only one at or above the pin's version
// does anything: then every chain must contain the anchored version, and a pin with another hash at
// its version is replaced by such a chain. An anchor below the pin's version is ignored. The pin's
// version never goes down.
//
// The pin moves forward only, by compare-and-set in the Ring's own atomic section (a Durable Object
// per Ring, a Deno KV versionstamp, the memory store's synchronous swap). An unchanged pin is not
// written. The longest chain never wins: the gateway follows the first valid branch it sees.

import { decodeArray, encode } from "../../relay/src/b64.ts";
import { extended, fromChain, MAX_CHAIN_LEN, verifyGenesis } from "../../relay/src/chain.ts";
import { Ed25519Cache } from "../../relay/src/ed25519.ts";
import { deriveRingId } from "../../relay/src/keys.ts";
import { type Checkpoint, parseCheckedPrefix, parseRosters, parseUnverified, type RosterCode, type SignedRoster } from "../../relay/src/roster.ts";
import { sha256 } from "../../relay/src/sha256.ts";

export type { Checkpoint };

export type Pin = {
  version: number;
  /** b64u(SHA-256(token)) of that version's exact token. */
  hash: string;
  /** signKeys of the head's members with role `mobile`. A push under a Ring grant needs its key here. */
  mobiles: string[];
  /** signKeys of the head's members with role `desktop`: who may use /v2/access. */
  desktops: string[];
  /**
   * The pin's generation: 1 for a Ring's first pin, one more with every write of the pin. It orders
   * two pins of one Ring in every case, also an operator recovery that replaces a pin by another
   * branch at the same version, where version and hash alone say only "different", not "later".
   */
  seq: number;
};

/** Who a request must be signed by: a phone (/v2/register) or a Desktop (/v2/access). */
export type SignerRole = "mobile" | "desktop";

/** Whether the pinned head lists `signKey` with `role`. */
export function pinLists(pin: Pin, role: SignerRole, signKey: string): boolean {
  return (role === "mobile" ? pin.mobiles : pin.desktops).includes(signKey);
}

export type MembershipFailure = "roster_invalid" | "roster_stale" | "roster_conflict" | "ring_mismatch" | "not_a_member" | "busy";

export type MembershipResult =
  | { ok: true; pin: Pin }
  | { ok: false; code: MembershipFailure; detail?: RosterCode; pinned?: Checkpoint };

/** The Ring's stored pin and its atomic replacement. */
export interface PinCell {
  read(): Promise<Pin | null>;
  /** Stores `next` only if the stored pin is still `expected` (as read); returns whether it did. */
  swap(expected: Pin | null, next: Pin): Promise<boolean>;
}

const sameKeys = (a: string[], b: string[]) => a.length === b.length && a.every((k, i) => k === b[i]);

/** The same head with the same phones and Desktops (whatever the generation). */
function sameHead(a: Omit<Pin, "seq">, b: Omit<Pin, "seq">): boolean {
  return a.version === b.version && a.hash === b.hash && sameKeys(a.mobiles, b.mobiles) && sameKeys(a.desktops, b.desktops);
}

/** Exactly the same stored pin: what a compare-and-set compares. */
export function samePin(a: Pin | null, b: Pin | null): boolean {
  if (a === null || b === null) return a === b;
  return a.seq === b.seq && sameHead(a, b);
}

/**
 * Whether an operator anchor applies to a pin: only at or above the pin's version. An anchor below
 * the pin's version does nothing at all: the gateway holds only the pin's version and hash, so below
 * the pin it cannot tell the real branch from a fork, and an older anchor must never be a reason to
 * replace, unmark or weaken a pin.
 */
function applies(anchor: Checkpoint | null, pin: Pin | null): anchor is Checkpoint {
  return !!anchor && (!pin || anchor.version >= pin.version);
}

/**
 * The pin a push (and a registration's last check) may rely on without a chain at hand. Under an
 * anchor that applies, a pin that is not the anchored version itself is not relied on: it is either
 * on another branch or behind the anchor, and the next registration settles which.
 */
export function effectivePin(stored: Pin | null, anchor: Checkpoint | null): Pin | null {
  if (!stored) return null;
  if (applies(anchor, stored) && !(anchor.version === stored.version && anchor.hash === stored.hash)) return null;
  return stored;
}

const hashOf = (token: string) => encode(sha256(new TextEncoder().encode(token)));

const invalid = (detail: RosterCode): Extract<MembershipResult, { ok: false }> => ({ ok: false, code: "roster_invalid", detail });

/** Key checks cost a point decompression each; a chain repeats the same keys in every version. */
const keys = new Ed25519Cache();

/** 32 bytes in base64url. Whether they are a point on the curve costs more, and is checked with the chain. */
const looksLikeKey = (s: string) => decodeArray(s, 32) !== null;

/**
 * Whether the chain says, about itself, that `signKey` belongs to `ringId` with `role`: the first token
 * is signed by the key the Ring id is made of, and the last one lists `signKey`. Null when it does.
 * Two tokens are read and no signature is checked, so it proves nothing. It keeps out who only knows
 * a Ring id, before anything stored about that Ring is read or told.
 */
export function claimsMembership(ringId: string, signKey: string, role: SignerRole, tokens: string[]): Extract<MembershipResult, { ok: false }> | null {
  if (tokens.length === 0) return invalid("not_genesis");
  if (tokens.length > MAX_CHAIN_LEN) return invalid("too_large");
  const first = parseUnverified(tokens[0]!, looksLikeKey);
  if (!first.ok) return invalid(first.code);
  if (first.value.roster.ringId !== ringId) return { ok: false, code: "ring_mismatch" };
  if (deriveRingId(first.value.roster.signedBy) !== ringId) return invalid("ring_mismatch");
  const last = tokens.length === 1 ? first : parseUnverified(tokens[tokens.length - 1]!, looksLikeKey);
  if (!last.ok) return invalid(last.code);
  if (last.value.roster.members.find((m) => m.signKey === signKey)?.role !== role) return { ok: false, code: "not_a_member" };
  return null;
}

type Checked = { ok: true; pin: Omit<Pin, "seq"> } | Extract<MembershipResult, { ok: false }>;

async function check(stored: Pin | null, anchor: Checkpoint | null, ringId: string, signKey: string, role: SignerRole, tokens: string[], cache: Ed25519Cache): Promise<Checked> {
  // Cheap refusals first, before any signature: another Ring, or a head that does not list this key
  // with this role; then older than the pin, or another branch. In this order, so that only a chain
  // that at least claims its signer is told what is pinned.
  const lie = claimsMembership(ringId, signKey, role, tokens);
  if (lie) return lie;
  let pin = stored;
  const pinned = pin ? { version: pin.version, hash: pin.hash } : undefined;
  if (applies(anchor, pin)) {
    // The operator's anchor, at or above the pin: every chain must contain it.
    if (tokens.length < anchor.version) return { ok: false, code: "roster_stale", pinned: anchor };
    if (hashOf(tokens[anchor.version - 1]!) !== anchor.hash) return { ok: false, code: "roster_conflict", pinned: anchor };
    // The chain reaches the pin's version (the anchor is at or above it). With another hash there, the
    // pin is on another branch than the anchored one: this chain replaces it, verified in full from
    // the genesis as if there were no pin. Its head is at or above the anchor, so the pin's version
    // does not go down. With the pinned hash there, the pin is kept and moved forward as always.
    if (pin && hashOf(tokens[pin.version - 1]!) !== pin.hash) pin = null;
  } else if (pin) {
    // No anchor, or one below the pin: the pin's own rules, unchanged.
    if (tokens.length < pin.version) return { ok: false, code: "roster_stale", pinned: pinned! };
    if (hashOf(tokens[pin.version - 1]!) !== pin.hash) return { ok: false, code: "roster_conflict", pinned: pinned! };
  }

  let chain: SignedRoster[];
  if (!pin) {
    const parsed = await parseRosters(tokens, cache.verify, { isKey: cache.isSignKey });
    if (!parsed.ok) return invalid(parsed.code);
    const whole = fromChain(parsed.value);
    if (!whole.ok) return invalid(whole.code);
    chain = whole.value;
  } else {
    const prefix = parseCheckedPrefix(tokens.slice(0, pin.version), pin, cache.isSignKey);
    if (!prefix.ok) return invalid(prefix.code);
    const genesis = verifyGenesis(prefix.value[0]!);
    if (genesis) return invalid(genesis);
    const newer = await parseRosters(tokens.slice(pin.version), cache.verify, { isKey: cache.isSignKey });
    if (!newer.ok) return invalid(newer.code);
    const base = prefix.value;
    const ext = extended({ history: base }, newer.value);
    if (!ext.ok) return invalid(ext.code);
    chain = [...base, ...ext.value.added];
  }
  const head = chain[chain.length - 1]!;
  if (chain[0]!.roster.ringId !== ringId) return { ok: false, code: "ring_mismatch" };
  if (head.member(signKey)?.role !== role) return { ok: false, code: "not_a_member" };
  const keysOf = (r: SignerRole) => head.roster.members.filter((m) => m.role === r).map((m) => m.signKey);
  return { ok: true, pin: { version: head.version, hash: head.hash(), mobiles: keysOf("mobile"), desktops: keysOf("desktop") } };
}

/**
 * Verifies that `signKey` is a member of `ringId` with `role` by the chain `tokens`, against the Ring's
 * pin, and moves the pin forward when the chain is newer: the same for a phone and for a Desktop. Runs in the Ring's atomic section; the verification
 * itself awaits, so the write is a compare-and-set and a lost race verifies again against the winner.
 */
export async function verifyMembership(cell: PinCell, ringId: string, signKey: string, role: SignerRole, tokens: string[], anchor: Checkpoint | null, cache: Ed25519Cache = keys): Promise<MembershipResult> {
  for (let i = 0; i < 8; i++) {
    const stored = await cell.read();
    const r = await check(stored, anchor, ringId, signKey, role, tokens, cache);
    if (!r.ok) return r;
    // The version never goes down: `check` accepts only a chain that reaches the pinned version.
    if (stored && r.pin.version < stored.version) return { ok: false, code: "roster_stale", pinned: { version: stored.version, hash: stored.hash } };
    // The same head: nothing to write.
    if (stored && sameHead(stored, r.pin)) return { ok: true, pin: stored };
    const next: Pin = { ...r.pin, seq: (stored?.seq ?? 0) + 1 };
    if (await cell.swap(stored, next)) return { ok: true, pin: next };
  }
  return { ok: false, code: "busy" };
}
