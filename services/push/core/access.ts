// The grant book (ACCESS.md): the owner Ring, and the grants it hands out by access code. Every
// decision is a pure function that each store runs inside its own atomic section (the AccessBook
// Durable Object, a Deno KV compare-and-set, the memory store's synchronous section).
//
// Times in the book are Unix seconds. `endsAt: null` is a grant for life: no store ever holds a
// made-up date for it.

import { sha256 } from "../../relay/src/sha256.ts";
import { b64u, utf8 } from "./b64.ts";

export const DAY_S = 24 * 3600;
export const MIN_LENGTH_S = DAY_S;
/** 10 years, with as many leap days as 10 years can have. */
export const MAX_LENGTH_S = 3653 * DAY_S;
export const MAX_LABEL_CHARS = 60;
export const MAX_GRANTS = 1000;
/** The last second of the year 9999: no end is later, however many grants a Ring enters. */
export const MAX_END_S = 253_402_300_799;
/**
 * How long a deleted grant's id stays known, so that a repeated `create` cannot bring it back. A
 * signed request is accepted for at most 10 minutes.
 */
export const GONE_S = 3600;

/** The canonical form of an access code (`OTT` and 16 characters), or null when `typed` is not one. */
export function canonicalCode(typed: string): string | null {
  const s = typed.replace(/[\t\n\r -]/g, "");
  // ASCII only, checked before the case change: "ı" and "ſ" would turn into I and S.
  if (!/^[0-9A-Za-z]{19}$/.test(s)) return null;
  const c = s.toUpperCase().replace(/[IL]/g, "1").replace(/O/g, "0");
  return /^0TT[0-9A-HJKMNP-TV-Z]{16}$/.test(c) ? `OTT${c.slice(3)}` : null;
}

/** b64u SHA-256 of the canonical code: what the book looks a code up by, and OWNER_CODE_HASH. */
export function codeHash(canonical: string): string {
  return b64u(sha256(utf8(canonical)));
}

/** `OTT-XXXX-XXXX-XXXX-XXXX`, as the owner passes it on. */
export function displayCode(canonical: string): string {
  return canonical.replace(/^(...)(....)(....)(....)(....)$/, "$1-$2-$3-$4-$5");
}

const ALPHABET = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/** A fresh code in canonical form: 80 random bits. */
export function randomCode(): string {
  // 256 is a multiple of 32, so the low five bits of a random byte are uniform.
  return `OTT${[...crypto.getRandomValues(new Uint8Array(16))].map((b) => ALPHABET[b & 31]).join("")}`;
}

/** One grant in the book. */
export type GrantLine = {
  id: string;
  /** The order of creation. */
  seq: number;
  label: string;
  /** Seconds, or null for life. */
  length: number | null;
  createdAt: number;
  codeHash: string;
  /** The canonical code, only while the grant is unused. */
  code?: string;
  /** Label and length as created, once `set` changed one: a repeated `create` is compared with these. */
  made?: { label: string; length: number | null };
  // Once used:
  ringId?: string;
  redeemedAt?: number;
  /** When its time begins: later than redeemedAt while the Ring still had time. */
  startsAt?: number;
  endsAt?: number | null;
  /** The end of the Ring's configured grant (GRANTS) when the code was entered: its time never begins earlier. */
  notBefore?: number;
  /**
   * Only while it waits and its Ring has access for life: the seconds it lasts. Its time then begins
   * when the access for life ends; startsAt and endsAt are those from before and only keep the order.
   */
  kept?: number;
  revokedAt?: number;
};

export type OwnerOp =
  | { type: "list" }
  | { type: "create"; id: string; label: string; length: number | null; code: string }
  | { type: "set"; id: string; label?: string; length?: number | null; endsAt?: number | null }
  | { type: "revoke"; id: string }
  | { type: "delete"; id: string };

export type GrantState = "unused" | "active" | "ended" | "revoked";

/** A grant as the owner sees it. */
export type GrantView = {
  id: string;
  label: string;
  state: GrantState;
  length: number | null;
  createdAt: number;
  code?: string;
  ringId?: string;
  redeemedAt?: number;
  endsAt?: number | null;
};

/** What a Ring has from the book: `endsAt` null is for life. It may lie in the past. */
export type RingAccess = { owner: boolean; endsAt: number | null };

/** What a decision writes. */
export type BookChange = { put: GrantLine[]; remove: string[] };

export type RedeemFailure = "code_unknown" | "code_used" | "already_lifetime";
export type RedeemResult = { ok: true } | { ok: false; code: RedeemFailure };
export type OwnerFailure = "not_owner" | "grant_unknown" | "grant_conflict" | "too_many_grants";
export type OwnerResult = { ok: true; grants: GrantView[] } | { ok: false; code: OwnerFailure };

/** Who the owner is, and the `at` of the request that said so last. */
export type Owner = { ringId: string; at: number };

/**
 * A Ring enters the owner code with a request signed at `at`. A request that was signed before the
 * last change of ownership, or in the same second, comes late: carried out, it would take the
 * ownership back from the Ring that has it now. `next`: what to store, or null for nothing.
 */
export function claimOwner(owner: Owner | null, ringId: string, at: number): { ok: true; next: Owner | null } | { ok: false } {
  if (owner && at <= owner.at) return owner.ringId === ringId ? { ok: true, next: null } : { ok: false };
  return { ok: true, next: { ringId, at } };
}

const NOTHING: BookChange = { put: [], remove: [] };

function grantState(g: GrantLine, now: number): GrantState {
  if (g.revokedAt !== undefined) return "revoked";
  if (g.ringId === undefined) return "unused";
  return g.kept !== undefined || g.endsAt === null || g.endsAt! > now ? "active" : "ended";
}

function grantView(g: GrantLine, now: number): GrantView {
  return {
    id: g.id,
    label: g.label,
    state: grantState(g, now),
    length: g.length,
    createdAt: g.createdAt,
    ...(g.code !== undefined ? { code: displayCode(g.code) } : {}),
    ...(g.ringId !== undefined ? { ringId: g.ringId, redeemedAt: g.redeemedAt!, endsAt: g.kept !== undefined ? Math.min(now + g.kept, MAX_END_S) : g.endsAt! } : {}),
  };
}

/** A Ring's access from the owner's Ring id and the grants this Ring has entered; null when it never had any. */
export function ringAccess(owner: string | null, ringId: string, lines: GrantLine[]): RingAccess | null {
  if (owner === ringId) return { owner: true, endsAt: null };
  let end: number | null | undefined;
  for (const g of lines) {
    if (g.revokedAt !== undefined || end === null) continue;
    end = g.endsAt === null ? null : Math.max(end ?? 0, g.endsAt!);
  }
  return end === undefined ? null : { owner: false, endsAt: end };
}

/**
 * A Ring enters a code. `line` is the grant with that code's hash and `mine` the grants this Ring has
 * entered. A time-limited grant starts when the Ring's time ends; `notBefore` is the end of the Ring's
 * configured Hosted grant, if it has one.
 */
export function decideRedeem(
  owner: string | null,
  line: GrantLine | null,
  mine: GrantLine[],
  ringId: string,
  notBefore: number | null,
  now: number,
): { change: BookChange; result: RedeemResult } {
  const no = (code: RedeemFailure) => ({ change: NOTHING, result: { ok: false as const, code } });
  if (!line || line.revokedAt !== undefined) return no("code_unknown");
  if (line.ringId !== undefined) return line.ringId === ringId ? { change: NOTHING, result: { ok: true } } : no("code_used");
  const has = ringAccess(owner, ringId, mine);
  if (has?.endsAt === null) return no("already_lifetime");
  const { code: _used, ...kept } = line;
  const wait = line.length !== null && notBefore !== null && notBefore > now;
  const startsAt = line.length === null ? now : Math.max(now, has?.endsAt ?? 0, wait ? notBefore : 0);
  const next: GrantLine = {
    ...kept,
    ringId,
    redeemedAt: now,
    startsAt,
    endsAt: line.length === null ? null : Math.min(startsAt + line.length, MAX_END_S),
    ...(wait ? { notBefore } : {}),
  };
  // Entered for life: the grants that wait keep their time.
  return { change: { put: [next, ...(next.endsAt === null ? requeue([...mine, next], now) : [])], remove: [] }, result: { ok: true } };
}

/**
 * The grants of one Ring whose time has not begun, moved so that they follow each other without a
 * gap or an overlap after another grant of the Ring got a new end. While the Ring has access for life
 * their time is kept instead. Returns those that changed.
 */
function requeue(ringLines: GrantLine[], now: number): GrantLine[] {
  const live = ringLines.filter((g) => g.revokedAt === undefined);
  const waiting = live.filter((g) => g.kept !== undefined || g.startsAt! > now);
  if (live.some((g) => g.endsAt === null)) return waiting.filter((g) => g.kept === undefined).map((g) => ({ ...g, kept: g.endsAt! - g.startsAt! }));
  const moved: GrantLine[] = [];
  let end = live.reduce((m, g) => (waiting.includes(g) ? m : Math.max(m, g.endsAt!)), now);
  for (const g of waiting.sort((a, b) => a.startsAt! - b.startsAt! || a.seq - b.seq)) {
    const { kept, ...line } = g;
    const startsAt = Math.max(end, g.notBefore ?? 0);
    end = Math.min(startsAt + (kept ?? g.endsAt! - g.startsAt!), MAX_END_S);
    if (kept !== undefined || startsAt !== g.startsAt || end !== g.endsAt) moved.push({ ...line, startsAt, endsAt: end });
  }
  return moved;
}

/**
 * One owner operation on the whole book. `gone`: the operation's id is that of a grant deleted within
 * GONE_S. The answer is the list after the change.
 */
export function decideOwner(owner: string | null, ringId: string, lines: GrantLine[], gone: boolean, op: OwnerOp, now: number): { change: BookChange; result: OwnerResult } {
  const no = (code: OwnerFailure) => ({ change: NOTHING, result: { ok: false as const, code } });
  const done = (change: BookChange = NOTHING) => {
    const after = new Map(lines.map((g) => [g.id, g]));
    for (const g of change.put) after.set(g.id, g);
    for (const id of change.remove) after.delete(id);
    const grants = [...after.values()].sort((a, b) => b.seq - a.seq).map((g) => grantView(g, now));
    return { change, result: { ok: true as const, grants } };
  };
  /** The changed grant, and the Ring's waiting grants moved to fit it. */
  const withRing = (next: GrantLine) =>
    done({ put: [next, ...requeue(lines.filter((g) => g.ringId === next.ringId).map((g) => (g.id === next.id ? next : g)), now)], remove: [] });

  if (owner === null || owner !== ringId) return no("not_owner");
  if (op.type === "list") return done();
  const cur = lines.find((g) => g.id === op.id);
  if (op.type === "create") {
    const hash = codeHash(op.code);
    if (cur) {
      const made = cur.made ?? cur;
      return cur.codeHash === hash && made.label === op.label && made.length === op.length ? done() : no("grant_conflict");
    }
    if (gone || lines.some((g) => g.codeHash === hash)) return no("grant_conflict");
    if (lines.length >= MAX_GRANTS) return no("too_many_grants");
    const seq = lines.reduce((m, g) => Math.max(m, g.seq), 0) + 1;
    return done({ put: [{ id: op.id, seq, label: op.label, length: op.length, createdAt: now, codeHash: hash, code: op.code }], remove: [] });
  }
  if (!cur) return no("grant_unknown");
  const state = grantState(cur, now);
  switch (op.type) {
    case "set": {
      if (op.length !== undefined && state !== "unused") return no("grant_conflict");
      if (op.endsAt !== undefined && state !== "active" && state !== "ended") return no("grant_conflict");
      const next: GrantLine = { ...cur, made: cur.made ?? { label: cur.label, length: cur.length } };
      if (op.label !== undefined) next.label = op.label;
      if (op.length !== undefined) next.length = op.length;
      if (op.endsAt === undefined || (op.endsAt === cur.endsAt && cur.kept === undefined)) {
        return next.label === cur.label && next.length === cur.length ? done() : done({ put: [next], remove: [] });
      }
      // A date the owner sets stays: this grant no longer waits for another one's end.
      next.endsAt = op.endsAt;
      next.startsAt = Math.min(cur.startsAt!, now);
      delete next.notBefore;
      delete next.kept;
      return withRing(next);
    }
    case "revoke": {
      if (state === "ended" || state === "revoked") return done();
      const { code: _code, kept: _kept, ...line } = cur;
      const next: GrantLine = { ...line, revokedAt: now };
      if (state === "unused") return done({ put: [next], remove: [] });
      return withRing({ ...next, endsAt: now });
    }
    case "delete":
      return state === "active" ? no("grant_conflict") : done({ put: [], remove: [cur.id] });
  }
}
