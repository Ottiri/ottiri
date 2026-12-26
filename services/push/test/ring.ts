// Real Rings for the tests: Ed25519 keys, signed Roster chains with their consent
// proofs, and signed registration requests. Nothing here is mocked: the gateway verifies these with
// the Relay's own modules. The message builders come from relay/src; this file only signs.

import { createPrivateKey, createPublicKey, randomBytes, sign } from "node:crypto";
import { encode } from "../../relay/src/b64.ts";
import { deriveRingId } from "../../relay/src/keys.ts";
import { consentMessage, localConsentContext, pairingConsentContext, type RosterChange } from "../../relay/src/membership.ts";
import { FORMAT, type Member, type Role, type Roster, ROSTER_PREFIX } from "../../relay/src/roster.ts";
import { sha256 } from "../../relay/src/sha256.ts";
import { ACCESS_CONTEXT } from "../core/access-request.ts";
import { REGISTER_CONTEXT } from "../core/request.ts";

/** What signs: the Relay tests' seeded `Keys` fit as well as the random `TestKey`. */
export interface Signer {
  readonly signKey: string;
  readonly noiseKey: string;
  sign(msg: Uint8Array | string): Uint8Array<ArrayBuffer>;
}

const PKCS8_ED25519 = Buffer.from("302e020100300506032b657004220420", "hex");

export class TestKey implements Signer {
  readonly signKey: string;
  readonly noiseKey: string;
  readonly #priv: ReturnType<typeof createPrivateKey>;
  constructor(seed: Uint8Array = randomBytes(32)) {
    this.#priv = createPrivateKey({ key: Buffer.concat([PKCS8_ED25519, seed]), format: "der", type: "pkcs8" });
    this.signKey = createPublicKey(this.#priv).export({ format: "jwk" }).x!;
    // Any canonical, non-small-order u will do: nobody here uses Noise keys.
    const noise = randomBytes(32);
    noise[31]! &= 0x3f;
    this.noiseKey = encode(noise);
  }
  sign(msg: Uint8Array | string): Uint8Array<ArrayBuffer> {
    return new Uint8Array(sign(null, typeof msg === "string" ? Buffer.from(msg) : msg, this.#priv));
  }
}

export const tokenHash = (token: string) => encode(sha256(Buffer.from(token)));
const newId = () => encode(randomBytes(32));
const RELAY_URL = "ws://127.0.0.1:8787";
const T = 1767225600;

function memberOf(k: Signer, name: string, role: Role, at: number): Member {
  return { name, role, signKey: k.signKey, noiseKey: k.noiseKey, addedAt: at };
}

function signToken(r: Roster, by: Signer): string {
  const part = encode(new TextEncoder().encode(JSON.stringify(r)));
  return `${ROSTER_PREFIX}${part}.${encode(by.sign(`ottiri-roster-v1\n${part}`))}`;
}

const contextFor = (r: Roster) => (r.membership.change.type === "enroll" ? pairingConsentContext(r, new Uint8Array(32).fill(42)) : localConsentContext(r));

export type RingOptions = {
  /** Phones enrolled at once (default 1); `phone` is the first. */
  phones?: number;
  desktop?: Signer;
  daemon?: Signer;
  /** Keys for the phones, instead of new random ones. */
  phoneKeys?: Signer[];
  /** For a Ring on a real Relay: its URL and the genesis time (Unix s). */
  relay?: { url: string; at: number };
};

/** One Ring: its chain of exact tokens, and the keys that can extend it. */
export class TestRing {
  readonly desktop: Signer;
  readonly daemon: Signer;
  readonly id: string;
  tokens: string[] = [];
  head!: Roster;
  phones: Signer[] = [];
  private at = T;

  constructor(o: RingOptions = {}) {
    this.desktop = o.desktop ?? new TestKey();
    this.daemon = o.daemon ?? new TestKey();
    if (o.relay) this.at = o.relay.at;
    this.id = deriveRingId(this.desktop.signKey)!;
    const r: Roster = {
      v: FORMAT,
      ringId: this.id,
      version: 1,
      prev: null,
      relayUrl: o.relay?.url ?? RELAY_URL,
      signedBy: this.desktop.signKey,
      issuedAt: this.at,
      members: [memberOf(this.desktop, "desktop", "desktop", this.at), memberOf(this.daemon, "daemon", "daemon", this.at)],
      membership: {
        enrollments: [{ id: newId(), kind: "computer", members: [this.desktop.signKey, this.daemon.signKey], enrolledAt: this.at }],
        retired: [],
        change: { type: "genesis", proofs: [] },
      },
    };
    this.prove(r, [this.desktop, this.daemon]);
    this.commit(r, this.desktop);
    const n = o.phones ?? 1;
    for (let i = 0; i < n; i++) this.enroll(o.phoneKeys?.[i]);
  }

  /** The first phone. */
  get phone(): Signer {
    return this.phones[0]!;
  }
  get version(): number {
    return this.head.version;
  }
  get headHash(): string {
    return tokenHash(this.tokens[this.tokens.length - 1]!);
  }
  toString(): string {
    return this.id;
  }

  private prove(r: Roster, by: Signer[]): void {
    const c = r.membership.change;
    if (!("proofs" in c)) return;
    const expiresAt = r.issuedAt + 600;
    c.proofs = by.map((k) => ({ key: k.signKey, expiresAt, context: contextFor(r), signature: encode(k.sign(consentMessage(r, expiresAt, contextFor(r)))) }));
  }

  private commit(r: Roster, by: Signer): string {
    const t = signToken(r, by);
    this.tokens.push(t);
    this.head = r;
    return t;
  }

  /** The next version's payload: version, prev and issue time set, the rest copied from the head. */
  draft(by: Signer): Roster {
    const r = structuredClone(this.head);
    r.version++;
    r.prev = this.headHash;
    r.issuedAt = ++this.at;
    r.signedBy = by.signKey;
    return r;
  }

  /** A successor: `change` with `edit` applied, consent proofs by `proofs`, signed by `by`. */
  next(change: RosterChange, by: Signer, edit: (r: Roster) => void = () => {}, proofs: Signer[] = []): string {
    const r = this.draft(by);
    r.membership.change = change;
    edit(r);
    this.prove(r, proofs);
    return this.commit(r, by);
  }

  /** Enrolls a phone, with the phone's consent. */
  enroll(key: Signer = new TestKey(), by: Signer = this.desktop): Signer {
    const id = newId();
    this.next(
      { type: "enroll", enrollmentId: id, proofs: [] },
      by,
      (r) => {
        r.members.push(memberOf(key, "phone", "mobile", r.issuedAt));
        r.membership.enrollments.push({ id, kind: "mobile", members: [key.signKey], enrolledAt: r.issuedAt });
      },
      [key],
    );
    this.phones.push(key);
    return key;
  }

  /** Enrolls a second Computer: its Desktop and its Daemon. Returns the Desktop's key. */
  enrollComputer(by: Signer = this.desktop): Signer {
    const [desktop, daemon] = [new TestKey(), new TestKey()];
    const id = newId();
    this.next(
      { type: "enroll", enrollmentId: id, proofs: [] },
      by,
      (r) => {
        r.members.push(memberOf(desktop, "desktop", "desktop", r.issuedAt), memberOf(daemon, "daemon", "daemon", r.issuedAt));
        r.membership.enrollments.push({ id, kind: "computer", members: [desktop.signKey, daemon.signKey], enrolledAt: r.issuedAt });
      },
      [desktop, daemon],
    );
    return desktop;
  }

  /** Removes the enrollment `key` belongs to. */
  remove(key: Signer, by: Signer = this.desktop): string {
    this.phones = this.phones.filter((p) => p.signKey !== key.signKey);
    const unit = this.head.membership.enrollments.find((e) => e.members.includes(key.signKey))!;
    return this.next({ type: "remove", enrollmentId: unit.id }, by, (r) => {
      r.members = r.members.filter((m) => !unit.members.includes(m.signKey));
      r.membership.enrollments = r.membership.enrollments.filter((e) => e.id !== unit.id);
      r.membership.retired.push(unit.id);
    });
  }

  /** The same Ring up to now, to grow apart from this one: a fork by people who hold its keys. */
  fork(): TestRing {
    const f = Object.create(TestRing.prototype) as TestRing;
    Object.assign(f, this, { tokens: [...this.tokens], head: structuredClone(this.head), phones: [...this.phones] });
    return f;
  }
}

export type RegisterFields = {
  ringId: TestRing | string;
  platform: unknown;
  deviceToken?: unknown;
  apnsEnv?: unknown;
  proof: unknown;
  at: number;
};

/** The body of POST /v2/register: the request, encoded, signed by `by`, with the chain. */
export function registerBody(f: RegisterFields & Record<string, unknown>, by: Signer, rosters: string[]): { request: string; signKey: string; sig: string; rosters: string[] } {
  const { ringId, ...rest } = f;
  const request = encode(new TextEncoder().encode(JSON.stringify({ v: 2, ringId: String(ringId), ...rest })));
  return { request, signKey: by.signKey, sig: encode(by.sign(REGISTER_CONTEXT + request)), rosters };
}

/** The body of POST /v2/access: `request` over the default fields, signed by `by`, with the chain. */
export function accessBody(request: { ringId: TestRing | string; at: number; op: unknown } & Record<string, unknown>, by: Signer, rosters: string[]): { request: string; signKey: string; sig: string; rosters: string[] } {
  const part = encode(new TextEncoder().encode(JSON.stringify({ v: 1, ...request, ringId: String(request.ringId) })));
  return { request: part, signKey: by.signKey, sig: encode(by.sign(ACCESS_CONTEXT + part)), rosters };
}
