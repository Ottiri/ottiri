// The Roster chain rules (RELAY.md section 4.3), a port of ottiri-protocol's ring/chain.rs over the
// Relay's stored chain.

import { verifyMembershipGenesis, verifyMembershipTransition } from "./membership.ts";
import { deriveRingId } from "./keys.ts";
import type { RosterCode, SignedRoster } from "./roster.ts";

export const MAX_CHAIN_LEN = 4096;

export type ChainResult<T> = { ok: true; value: T } | { ok: false; code: RosterCode };

function err(code: RosterCode): { ok: false; code: RosterCode } {
  return { ok: false, code };
}

export function verifyGenesis(g: SignedRoster): RosterCode | null {
  const r = g.roster;
  if (r.version !== 1 || r.prev !== null) return "not_genesis";
  if (r.ringId !== deriveRingId(r.signedBy)) return "ring_mismatch";
  const m = g.member(r.signedBy);
  if (!m) return "signer_not_member";
  if (m.role !== "desktop") return "signer_not_desktop";
  return verifyMembershipGenesis(r) ? null : "invalid";
}

/** Checks that `next` directly succeeds `prev`. */
export function verifySuccessor(prev: SignedRoster, next: SignedRoster): RosterCode | null {
  const p = prev.roster;
  const n = next.roster;
  if (n.ringId !== p.ringId) return "ring_mismatch";
  if (n.version <= p.version) return "stale";
  if (n.version !== p.version + 1) return "gap";
  if (n.prev !== prev.hash()) return "prev_mismatch";
  return verifyMembershipTransition(prev, next);
}

/** RosterChain::from_chain: a whole chain from version 1. */
export function fromChain(chain: SignedRoster[]): ChainResult<SignedRoster[]> {
  const first = chain[0];
  if (!first) return err("not_genesis");
  if (chain.length > MAX_CHAIN_LEN) return err("too_large");
  const g = verifyGenesis(first);
  if (g) return err(g);
  for (let i = 1; i < chain.length; i++) {
    const e = verifySuccessor(chain[i - 1]!, chain[i]!);
    if (e) return err(e);
  }
  return { ok: true, value: chain };
}

/** A stored chain: its versions, 1 to the head. */
export type StoredChain = { history: SignedRoster[] };

export type Extension = {
  /** The versions appended, oldest first. */
  added: SignedRoster[];
  head: SignedRoster;
  /** Members of the old head the new head no longer lists. */
  removed: string[];
};

/**
 * RosterChain::extended: appends verified successors. Versions held byte for byte are skipped;
 * a known version with other bytes is refused (prev_mismatch at the head, a fork; stale below).
 */
export function extended(stored: StoredChain, newer: SignedRoster[], maxLen = MAX_CHAIN_LEN): ChainResult<Extension> {
  const history = [...stored.history];
  const base = history.at(-1);
  if (!base) return err("not_genesis");
  const added: SignedRoster[] = [];
  for (const r of newer) {
    const head = history.length;
    if (r.version <= head) {
      if (history[r.version - 1]!.token === r.token) continue;
      return err(r.version === head ? "prev_mismatch" : "stale");
    }
    if (head >= maxLen) return err("too_large");
    const e = verifySuccessor(history.at(-1)!, r);
    if (e) return err(e);
    history.push(r);
    added.push(r);
  }
  const head = history.at(-1)!;
  return { ok: true, value: { added, head, removed: removedBetween(base, head) } };
}

/** RosterChain::accept: like extended, but a list with nothing new is stale. */
export function accept(stored: StoredChain, newer: SignedRoster[], maxLen = MAX_CHAIN_LEN): ChainResult<Extension> {
  const r = extended(stored, newer, maxLen);
  if (r.ok && r.value.added.length === 0 && newer.length > 0) return err("stale");
  return r;
}

export function removedBetween(old: SignedRoster, now: SignedRoster): string[] {
  return old.roster.members.filter((m) => !now.keys.has(m.signKey)).map((m) => m.signKey);
}
