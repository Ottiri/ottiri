// Test helpers: the pinned vectors, and Ed25519 signing from seeds (node:crypto) to build
// Roster tokens and challenge answers.

import { createPrivateKey, createPublicKey, sign } from "node:crypto";
import { readFileSync } from "node:fs";
import { encode } from "../src/b64.ts";
import { deriveRingId } from "../src/keys.ts";
import { consentMessage, type EnrollmentKind, localConsentContext, pairingConsentContext, type RosterChange } from "../src/membership.ts";
import { FORMAT, type Member, type Role, type Roster, ROSTER_PREFIX } from "../src/roster.ts";
import { sha256 } from "../src/sha256.ts";

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export function vectors(name: string): any {
  return JSON.parse(readFileSync(new URL(`./vectors/ring/${name}`, import.meta.url), "utf8"));
}

const PKCS8_ED25519 = Buffer.from("302e020100300506032b657004220420", "hex");

export class Keys {
  readonly signKey: string;
  readonly noiseKey: string;
  readonly #priv: ReturnType<typeof createPrivateKey>;
  constructor(seed: number, noise?: string) {
    this.#priv = createPrivateKey({ key: Buffer.concat([PKCS8_ED25519, Buffer.alloc(32, seed)]), format: "der", type: "pkcs8" });
    this.signKey = createPublicKey(this.#priv).export({ format: "jwk" }).x!;
    // Any canonical, non-small-order u will do for the Relay: it never uses Noise keys.
    this.noiseKey = noise ?? encode(Uint8Array.from({ length: 32 }, (_, i) => (i === 31 ? seed & 0x3f : (seed * 7 + i) & 0xff)));
  }
  sign(msg: Uint8Array | string): Uint8Array<ArrayBuffer> {
    return new Uint8Array(sign(null, typeof msg === "string" ? Buffer.from(msg) : msg, this.#priv));
  }
}

export function memberOf(k: Keys, name: string, role: Role, at = 1767225600): Member {
  return { name, role, signKey: k.signKey, noiseKey: k.noiseKey, addedAt: at };
}

export function signRoster(payload: object, by: Keys): string {
  const part = encode(Buffer.from(JSON.stringify(payload)));
  return `${ROSTER_PREFIX}${part}.${encode(by.sign(`ottiri-roster-v1\n${part}`))}`;
}

export function tokenHash(token: string): string {
  return encode(sha256(Buffer.from(token)));
}

/** An enrollment id. */
export const eid = (n: number): string => encode(new Uint8Array(32).fill(n));

export const contextFor = (r: Roster) => (r.membership.change.type === "enroll" ? pairingConsentContext(r, new Uint8Array(32).fill(42)) : localConsentContext(r));

/** Fills in the consent of every one of `keys` to the change `r` makes. */
export function consent(r: Roster, keys: Keys[], expiresAt = r.issuedAt + 600): Roster {
  const context = contextFor(r);
  const proofs = keys.map((k) => ({ key: k.signKey, expiresAt, context, signature: encode(k.sign(consentMessage(r, expiresAt, context))) }));
  if ("proofs" in r.membership.change) r.membership.change.proofs = proofs;
  return r;
}

/** Version 1 of a Ring of computers (each a Desktop and its Daemon, enrollment ids `eid(ids[i])`), by the first Desktop. */
export function genesis(relayUrl: string, at: number, computers: [Keys, Keys][], ids = computers.map((_, i) => i + 1)): Roster {
  const name = (role: string, i: number) => (i === 0 ? role : `${role}-${i + 1}`);
  const r: Roster = {
    v: FORMAT,
    ringId: deriveRingId(computers[0]![0].signKey)!,
    version: 1,
    prev: null,
    relayUrl,
    signedBy: computers[0]![0].signKey,
    issuedAt: at,
    members: computers.flatMap(([a, d], i) => [memberOf(a, name("desktop", i), "desktop", at), memberOf(d, name("daemon", i), "daemon", at)]),
    membership: {
      enrollments: computers.map(([a, d], i) => ({ id: eid(ids[i]!), kind: "computer" as const, members: [a.signKey, d.signKey], enrolledAt: at })),
      retired: [],
      change: { type: "genesis", proofs: [] },
    },
  };
  return consent(r, computers.flat());
}

/** The standalone Daemon that `TestChain.touch` adds and removes. */
const SPARE = new Keys(250);

/** A small Ring: version 1 with the computers `[desktop, daemon]` and `more`, then a version per call. */
export class TestChain {
  readonly tokens: string[] = [];
  readonly rosters: Roster[] = [];
  constructor(
    readonly desktop: Keys,
    readonly relayUrl = "ws://127.0.0.1:8787",
    readonly daemon = new Keys(3),
    more: [Keys, Keys][] = [],
  ) {
    this.push(genesis(relayUrl, 1767225600, [[desktop, daemon], ...more]), desktop);
  }
  get ringId(): string {
    return this.rosters[0]!.ringId;
  }
  get head(): Roster {
    return this.rosters[this.rosters.length - 1]!;
  }
  push(r: Roster, by: Keys): string {
    const t = signRoster(r, by);
    this.tokens.push(t);
    this.rosters.push(r);
    return t;
  }
  /** The next version, unsigned, a second later. */
  draft(change: RosterChange, by: Keys): Roster {
    const r = structuredClone(this.head);
    r.version++;
    r.prev = tokenHash(this.tokens[this.tokens.length - 1]!);
    r.signedBy = by.signKey;
    r.issuedAt++;
    r.membership.change = change;
    return r;
  }
  /** `by` adds a phone or a standalone Daemon. */
  enroll(k: Keys, name: string, kind: Exclude<EnrollmentKind, "computer">, by = this.desktop): string {
    const id = eid(100 + this.head.version);
    const r = this.draft({ type: "enroll", enrollmentId: id, proofs: [] }, by);
    r.members.push(memberOf(k, name, kind, r.issuedAt));
    r.membership.enrollments.push({ id, kind, members: [k.signKey], enrolledAt: r.issuedAt });
    return this.push(consent(r, [k]), by);
  }
  /** `by` removes the device `k` belongs to. */
  remove(k: Keys, by = this.desktop): string {
    const u = this.head.membership.enrollments.find((e) => e.members.includes(k.signKey))!;
    const r = this.draft({ type: "remove", enrollmentId: u.id }, by);
    r.members = r.members.filter((m) => !u.members.includes(m.signKey));
    r.membership.enrollments = r.membership.enrollments.filter((e) => e.id !== u.id);
    r.membership.retired.push(u.id);
    return this.push(r, by);
  }
  /** `by` adds a spare Daemon, or removes it again: one more version, whatever it changes. */
  touch(by = this.desktop): string {
    const added = this.head.members.some((m) => m.signKey === SPARE.signKey);
    return added ? this.remove(SPARE, by) : this.enroll(SPARE, "spare", "daemon", by);
  }
}
