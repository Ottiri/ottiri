// Which members of a Roster belong to one device, how that may change from one version to the
// next, and who has to agree: a port of ottiri-protocol's ring/membership.rs.
import { decodeArray, encode } from "./b64.ts";
import type { Verifier } from "./ed25519.ts";
import { isObject, u64, type JObj, type JVal } from "./json.ts";
import type { Roster, RosterCode, SignedRoster } from "./roster.ts";
import { sha256 } from "./sha256.ts";

export type EnrollmentKind = "computer" | "daemon" | "mobile";
export type Enrollment = {
  id: string;
  kind: EnrollmentKind;
  members: string[];
  enrolledAt: number;
};
export type ConsentContext = {
  kind: "pairing" | "localGenesis";
  hash: string;
};
export type ConsentProof = {
  key: string;
  expiresAt: number;
  context: ConsentContext;
  signature: string;
};
export type RosterChange =
  | { type: "genesis"; proofs: ConsentProof[] }
  | { type: "enroll"; enrollmentId: string; proofs: ConsentProof[] }
  | { type: "remove"; enrollmentId: string };
export type Membership = {
  enrollments: Enrollment[];
  /** Every enrollment id that ever left, so none is used twice. */
  retired: string[];
  change: RosterChange;
};

const MAX_UNITS = 64;
const MAX_PROOFS = 64;
const MAX_RETIRED = 4096;
const bytes = (s: string): Uint8Array<ArrayBuffer> => new TextEncoder().encode(s) as Uint8Array<ArrayBuffer>;
const hash = (s: string) => encode(sha256(bytes(s)));
const exact = (o: JObj, keys: string[]) => Object.keys(o).length === keys.length && keys.every(k => Object.hasOwn(o, k));
const strings = (v: JVal | undefined): v is string[] => Array.isArray(v) && v.every(x => typeof x === "string");
const unique = (s: string[]) => new Set(s).size === s.length;
const sameSet = (a: string[], b: string[]) => a.length === b.length && a.every(x => b.includes(x));
function equal(a: unknown, b: unknown): boolean {
  if (a === b)
    return true;
  if (Array.isArray(a) || Array.isArray(b))
    return Array.isArray(a) && Array.isArray(b) && a.length === b.length && a.every((v, i) => equal(v, b[i]));
  if (a === null || b === null || typeof a !== "object" || typeof b !== "object")
    return false;
  const x = a as Record<string, unknown>, y = b as Record<string, unknown>, keys = Object.keys(x);
  return keys.length === Object.keys(y).length && keys.every(k => Object.hasOwn(y, k) && equal(x[k], y[k]));
}

type IsKey = (s: string) => boolean;

function readEnrollment(e: JVal, isKey: IsKey): Enrollment | null {
  if (!isObject(e) || !exact(e, ["id", "kind", "members", "enrolledAt"])) return null;
  const enrolledAt = u64(e.enrolledAt);
  if (typeof e.id !== "string" || !strings(e.members) || !e.members.every(isKey) || enrolledAt === null) return null;
  if (e.kind !== "computer" && e.kind !== "daemon" && e.kind !== "mobile") return null;
  return { id: e.id, kind: e.kind, members: e.members, enrolledAt };
}

function readProof(p: JVal, isKey: IsKey): ConsentProof | null {
  if (!isObject(p) || !exact(p, ["key", "expiresAt", "context", "signature"])) return null;
  const expiresAt = u64(p.expiresAt), c = p.context;
  if (typeof p.key !== "string" || !isKey(p.key) || expiresAt === null) return null;
  if (typeof p.signature !== "string" || !decodeArray(p.signature, 64)) return null;
  if (!isObject(c) || !exact(c, ["kind", "hash"]) || typeof c.hash !== "string") return null;
  if (c.kind !== "pairing" && c.kind !== "localGenesis") return null;
  return { key: p.key, expiresAt, context: { kind: c.kind, hash: c.hash }, signature: p.signature };
}

/** Every element read, or null when one cannot be. */
function readAll<T>(v: JVal | undefined, read: (x: JVal) => T | null): T[] | null {
  if (!Array.isArray(v)) return null;
  const out: T[] = [];
  for (const x of v) {
    const r = read(x);
    if (r === null) return null;
    out.push(r);
  }
  return out;
}

function readChange(c: JVal | undefined, isKey: IsKey): RosterChange | null {
  if (!isObject(c)) return null;
  const proofs = () => readAll(c.proofs, p => readProof(p, isKey));
  switch (c.type) {
    case "genesis": {
      const ps = exact(c, ["type", "proofs"]) ? proofs() : null;
      return ps && { type: "genesis", proofs: ps };
    }
    case "enroll": {
      const ps = exact(c, ["type", "enrollmentId", "proofs"]) ? proofs() : null;
      return ps && typeof c.enrollmentId === "string" ? { type: "enroll", enrollmentId: c.enrollmentId, proofs: ps } : null;
    }
    case "remove":
      return exact(c, ["type", "enrollmentId"]) && typeof c.enrollmentId === "string" ? { type: "remove", enrollmentId: c.enrollmentId } : null;
    default:
      return null;
  }
}

/** The typed field of a Roster; null when a field is missing, unknown or of another type (malformed). */
export function readMembership(o: JVal | undefined, isKey: IsKey): Membership | null {
  if (!isObject(o) || !exact(o, ["enrollments", "retired", "change"]) || !strings(o.retired)) return null;
  const enrollments = readAll(o.enrollments, e => readEnrollment(e, isKey));
  const change = readChange(o.change, isKey);
  return enrollments && change ? { enrollments, retired: o.retired, change } : null;
}

/** The rules one version's membership must meet on its own (Membership::validate). */
export function validMembership(r: Roster): boolean {
  const m = r.membership, c = m.change;
  if (m.enrollments.length > MAX_UNITS || m.retired.length > MAX_RETIRED) return false;
  if ("proofs" in c && (c.proofs.length > MAX_PROOFS || c.proofs.some(p => !Number.isSafeInteger(p.expiresAt) || !decodeArray(p.context.hash, 32)))) return false;
  const ids = new Set<string>(), keys = new Set<string>();
  for (const id of m.retired) {
    if (!decodeArray(id, 32) || ids.has(id)) return false;
    ids.add(id);
  }
  const roleOf = new Map(r.members.map(x => [x.signKey, x.role]));
  for (const e of m.enrollments) {
    if (!decodeArray(e.id, 32) || ids.has(e.id) || e.enrolledAt > r.issuedAt) return false;
    ids.add(e.id);
    const roles = e.members.map(k => roleOf.get(k));
    const fits = e.kind === "computer" ? roles.length === 2 && roles.includes("desktop") && roles.includes("daemon") : roles.length === 1 && roles[0] === e.kind;
    if (!fits) return false;
    for (const k of e.members) {
      if (keys.has(k)) return false;
      keys.add(k);
    }
  }
  return keys.size === r.members.length;
}

export const unitFor = (m: Membership, k: string) => m.enrollments.find(e => e.members.includes(k));
function proposalStatement(r: Roster): string {
  const m = r.membership, c = m.change;
  if (c.type !== "genesis" && c.type !== "enroll") throw Error("no consent operation");
  const targets = c.type === "enroll" ? [c.enrollmentId] : [];
  const lines = ["ottiri-computer-consent-v1", r.ringId, r.relayUrl, r.prev ?? "", String(r.version), String(r.issuedAt), r.signedBy, c.type, ...targets];
  for (const e of [...m.enrollments].sort((a, b) => a.id < b.id ? -1 : a.id > b.id ? 1 : 0)) {
    lines.push(`${e.id}:${e.kind}:${e.enrolledAt}`);
    for (const k of [...e.members].sort()) {
      const a = r.members.find(a => a.signKey === k)!;
      lines.push(`${k}:${a.noiseKey}:${a.role}:${a.addedAt}:${encode(bytes(a.name))}`);
    }
  }
  lines.push(...[...m.retired].sort());
  return lines.join("\n");
}
export function consentProposalHash(r: Roster): string { return hash(proposalStatement(r)); }
/** Creating a Ring has no Noise session: its transcript commits the exact proposal. */
export function localConsentContext(r: Roster): ConsentContext {
  if (r.membership.change.type !== "genesis") throw Error("not a local consent flow");
  return { kind: "localGenesis", hash: hash(`ottiri-local-consent-transcript-v1\nlocalGenesis\n${consentProposalHash(r)}`) };
}
/** The caller of a Pairing must compare the actual authenticated Noise transcript. */
export function pairingConsentContext(r: Roster, transcriptHash: Uint8Array): ConsentContext {
  if (r.membership.change.type !== "enroll" || transcriptHash.length !== 32)
    throw Error("not a Pairing flow/transcript");
  return { kind: "pairing", hash: hash(`ottiri-pairing-consent-transcript-v1\n${encode(transcriptHash)}\n${consentProposalHash(r)}`) };
}
export function consentMessage(r: Roster, expiresAt: number, context: ConsentContext): Uint8Array<ArrayBuffer> {
  return bytes(`ottiri-computer-consent-v1\n${consentProposalHash(r)}\n${expiresAt}\n${context.kind}\n${context.hash}`);
}
function validContext(r: Roster, c: ConsentContext): boolean { return r.membership.change.type === "enroll" ? c.kind === "pairing" : equal(c, localConsentContext(r)); }
/** The consent signatures inside a Roster, checked where its own is. */
export async function verifyEmbeddedSignatures(r: Roster, verify: Verifier): Promise<RosterCode | null> {
  const c = r.membership.change;
  if ("proofs" in c) {
    for (const p of c.proofs) {
      if (!await verify(p.key, consentMessage(r, p.expiresAt, p.context), decodeArray(p.signature, 64)!)) return "bad_signature";
    }
  }
  return null;
}
/** How far apart two machines' clocks may be, in seconds (ottiri-protocol `ring::MAX_CLOCK_SKEW_SECS`).
 * Every comparison of a time a client stamped with the Relay's clock or with another client's
 * stamp allows this much either way; signatures, operation binding and a live
 * operation's expiry at Relay time stay exact. */
export const MAX_CLOCK_SKEW_SECS = 300;
/** A consent expiry (the consenting machine's clock) within the 600 s operation window that starts
 * at the proposal's issue time (the approver's clock), allowing MAX_CLOCK_SKEW_SECS either way
 * (Rust `membership::consent_window`). */
export function consentWindow(issuedAt: number, expiresAt: number): boolean {
  return expiresAt + MAX_CLOCK_SKEW_SECS >= issuedAt && expiresAt - issuedAt <= 600 + MAX_CLOCK_SKEW_SECS;
}
function proofs(r: Roster, required: string[], ps: ConsentProof[]): boolean { return ps.length === required.length && unique(ps.map(p => p.key)) && ps.every(p => required.includes(p.key) && consentWindow(r.issuedAt, p.expiresAt) && validContext(r, p.context) && equal(ps[0]!.context, p.context)); }
export function verifyMembershipGenesis(r: Roster): boolean {
  const m = r.membership, c = m.change;
  return c.type === "genesis" && m.retired.length === 0 && m.enrollments.every(e => e.enrolledAt === r.issuedAt)
    && unitFor(m, r.signedBy)?.kind === "computer" && proofs(r, r.members.map(x => x.signKey), c.proofs);
}
/** The whole allowed difference between two versions and the signer's authority over it. */
export function verifyMembershipTransition(prev: SignedRoster, next: SignedRoster): RosterCode | null {
  return verifyTransitionRoster(prev, next.roster, false);
}
/** An Enroll nobody consented to yet, by the rules of the completed one.
 * The approver is a Desktop or a phone, never a Daemon. */
export function verifyEnrollProposal(prev: SignedRoster, n: Roster): boolean {
  const c = n.membership.change, role = prev.member(n.signedBy)?.role;
  return c.type === "enroll" && c.proofs.length === 0
    && n.ringId === prev.roster.ringId && n.version === prev.version + 1 && n.prev === prev.hash()
    && (role === "desktop" || role === "mobile") && verifyTransitionRoster(prev, n, true) === null;
}
function verifyTransitionRoster(prev: SignedRoster, n: Roster, unsignedProposal: boolean): RosterCode | null {
  const p = prev.roster, m = n.membership, old = p.membership, c = m.change;
  if (p.relayUrl !== n.relayUrl || n.issuedAt < p.issuedAt) return "invalid";
  const signer = prev.member(n.signedBy), own = unitFor(old, n.signedBy);
  if (!signer || !own) return "signer_not_member";
  const admin = signer.role === "desktop" || signer.role === "mobile";
  let removed: string[] = [], added: Enrollment | undefined, consents: ConsentProof[] = [];
  if (c.type === "enroll" && admin) {
    added = m.enrollments.find(e => e.id === c.enrollmentId);
    consents = c.proofs;
    if (!added) return "invalid";
  } else if (c.type === "remove" && (admin || own.id === c.enrollmentId)) removed = [c.enrollmentId];
  else return "invalid";
  if (removed.some(id => !old.enrollments.some(e => e.id === id))) return "invalid";
  if (!sameSet([...old.retired, ...removed], m.retired)) return "invalid";
  const survivors = old.enrollments.filter(e => !removed.includes(e.id));
  if (m.enrollments.length !== survivors.length + Number(!!added) || survivors.some(e => !equal(e, m.enrollments.find(x => x.id === e.id)))) return "invalid";
  const removedKeys = old.enrollments.filter(e => removed.includes(e.id)).flatMap(e => e.members);
  if (p.members.some(a => !removedKeys.includes(a.signKey) && !equal(a, n.members.find(x => x.signKey === a.signKey)))) return "invalid";
  if (added) {
    if (old.enrollments.some(e => e.id === added.id) || old.retired.includes(added.id) || added.enrolledAt !== n.issuedAt) return "invalid";
    if (added.members.some(k => prev.member(k))) return "invalid";
    if (!unsignedProposal && !proofs(n, added.members, consents)) return "invalid";
  }
  const keys = [...survivors.flatMap(e => e.members), ...(added?.members ?? [])];
  if (!sameSet(keys, n.members.map(x => x.signKey))) return "invalid";
  return null;
}
