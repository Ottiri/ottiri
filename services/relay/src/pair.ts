// The pairing pipe (RELAY.md section 16), independent of the Durable Object runtime so it runs
// under unit tests with fake sockets and a fake clock. src/pairslot.ts adapts it to Durable
// Objects: one PairSlot per slot (PairCore), and PairLimits objects in front of them for the
// per-address rate limit (rateTake) and the slot caps, per address prefix and per Relay
// (SlotLedger).
//
// The pipe is not a security boundary (section 16): these rules keep the Relay tidy and bound
// abuse. A slot's state is one generation of `firstOpen`, `used` and `ended` in its object's
// storage, with the slot's name, the generation and the address prefix (so the object can keep
// its ledger entry right); the sockets' attachments hold their identity, generation,
// counterpart and message count.

import { decode, decodedLen } from "./b64.ts";
import { get, overCap, tryParseObject } from "./json.ts";
import type { Kv } from "./kv.ts";
import { CLOSE, type ErrorCode, error, PONG } from "./wire.ts";

/** A pairing pipe frame, either way, is at most this many UTF-8 bytes. */
export const MAX_PAIR_FRAME = 16 * 1024;
/** A socket sends at most this many `pair.msg`. */
export const MAX_PAIR_MSGS = 8;
/** A `pair.msg` payload decodes to at most this many bytes. */
export const MAX_PAIR_MESSAGE = 8192;
/** A slot expires this long after its first open. */
export const PAIR_SLOT_TTL_MS = 600_000;
/** A used-up or expired slot keeps its tombstone this long (`wire::PAIR_TOMBSTONE`). */
export const PAIR_TOMBSTONE_MS = 60_000;
/** Slot opens per client address per minute (`wire::PAIR_OPENS_PER_MINUTE`). */
export const PAIR_OPENS_PER_MINUTE = 10;
/** Slots outstanding per client address prefix (`wire::PAIR_MAX_SLOTS_PER_PREFIX`). */
export const PAIR_MAX_SLOTS_PER_PREFIX = 20;
/** Slots outstanding per Relay (`wire::PAIR_MAX_SLOTS`). */
export const PAIR_MAX_SLOTS = 1000;
/** The rate limit's window. */
export const RATE_WINDOW_MS = 60_000;

const SLOT_RE = /^[A-Za-z0-9_-]{43}$/;

export function isSlot(s: string): boolean {
  return SLOT_RE.test(s);
}

/** The slot a request path names: `…/v1/pair/{slot}` as a path suffix (section 16). */
export function slotOfPath(path: string): string | null {
  const i = path.lastIndexOf("/v1/pair/");
  if (i < 0) return null;
  const slot = path.slice(i + "/v1/pair/".length);
  return isSlot(slot) ? slot : null;
}

// ---- Frames ----------------------------------------------------------------------------------

export const PAIR_WAIT = '{"t":"pair.wait","v":1}';
export const PAIR_PEER = '{"t":"pair.peer"}';

/** A forwarded message; `payload` is canonical b64u, which needs no escaping. */
export function pairMsg(payload: string): string {
  return `{"t":"pair.msg","payload":"${payload}"}`;
}

export type PairDecoded =
  | { ok: true; frame: { t: "ping" } | { t: "pair.msg"; payload: string } }
  | { ok: false; code: ErrorCode; close: number };

/**
 * A client frame on the pipe: at most 16 KiB (`too_large`, 1009), one strict JSON object with a
 * string `t` that is `ping` or `pair.msg` (else `bad_request`, 4000), and a `pair.msg` payload
 * that is canonical b64u of at most 8192 bytes (else `bad_request`, 4000). Other fields are
 * ignored, as `wire::decode_pair_client` ignores them.
 */
export function decodePairClient(text: string): PairDecoded {
  const bad: PairDecoded = { ok: false, code: "bad_request", close: CLOSE.BAD_REQUEST };
  if (overCap(text, MAX_PAIR_FRAME)) return { ok: false, code: "too_large", close: CLOSE.TOO_LARGE };
  const o = tryParseObject(text);
  if (!o) return bad;
  const t = get(o, "t");
  if (t === "ping") return { ok: true, frame: { t } };
  if (t !== "pair.msg") return bad;
  const payload = get(o, "payload");
  if (typeof payload !== "string") return bad;
  const n = decodedLen(payload.length);
  if (n === null || n > MAX_PAIR_MESSAGE || !decode(payload)) return bad;
  return { ok: true, frame: { t, payload } };
}

// ---- Client addresses ------------------------------------------------------------------------

/** The bucket of opens no address is known for: all such opens share it (fail closed). */
export const UNKNOWN_BUCKET = "unknown";

function ipv4(s: string): number[] | null {
  const parts = s.split(".");
  if (parts.length !== 4) return null;
  const out: number[] = [];
  for (const p of parts) {
    if (!/^[0-9]{1,3}$/.test(p) || Number(p) > 255) return null;
    out.push(Number(p));
  }
  return out;
}

/** The eight 16-bit groups of an IPv6 address (an embedded IPv4 tail allowed), or null. */
function ipv6(s: string): number[] | null {
  if (!/^[0-9A-Fa-f:.]{2,45}$/.test(s)) return null;
  const halves = s.split("::");
  if (halves.length > 2) return null;
  const groups = (h: string): number[] | null => {
    if (h === "") return [];
    const out: number[] = [];
    const parts = h.split(":");
    for (let i = 0; i < parts.length; i++) {
      const p = parts[i]!;
      if (i === parts.length - 1 && p.includes(".")) {
        const v4 = ipv4(p);
        if (!v4) return null;
        out.push((v4[0]! << 8) | v4[1]!, (v4[2]! << 8) | v4[3]!);
      } else if (/^[0-9A-Fa-f]{1,4}$/.test(p)) out.push(parseInt(p, 16));
      else return null;
    }
    return out;
  };
  const head = groups(halves[0]!);
  const tail = halves.length === 2 ? groups(halves[1]!) : [];
  if (!head || !tail) return null;
  if (halves.length === 1) return head.length === 8 ? head : null;
  const fill = 8 - head.length - tail.length;
  if (fill < 1) return null;
  return [...head, ...new Array<number>(fill).fill(0), ...tail];
}

/** A client address as the pairing limits count it: IPv4 octets, or IPv6 16-bit groups. */
type Addr = { v4: number[] } | { v6: number[] };

/**
 * Parses a client address: IPv4, or IPv6 (in brackets or not); an IPv4-mapped IPv6 address
 * (`::ffff:a.b.c.d`) is its IPv4 address (section 16). Anything else is null.
 */
function parseAddress(raw: string | null | undefined): Addr | null {
  if (typeof raw !== "string") return null;
  let s = raw.trim();
  if (s.startsWith("[") && s.endsWith("]")) s = s.slice(1, -1);
  const v4 = ipv4(s);
  if (v4) return { v4 };
  const v6 = ipv6(s);
  if (!v6) return null;
  if (v6.slice(0, 5).every((g) => g === 0) && v6[5] === 0xffff) {
    return { v4: [v6[6]! >> 8, v6[6]! & 0xff, v6[7]! >> 8, v6[7]! & 0xff] };
  }
  return { v6 };
}

function slash64(v6: number[]): string {
  return `${v6
    .slice(0, 4)
    .map((g) => g.toString(16))
    .join(":")}::/64`;
}

/**
 * The rate-limit bucket of a client address: an IPv4 address as itself, an IPv6 address by its
 * /64 (one subscriber's usual allocation, so rotating within it does not escape the limit), an
 * IPv4-mapped IPv6 address as its IPv4 address. Anything else is UNKNOWN_BUCKET.
 */
export function addressBucket(raw: string | null | undefined): string {
  const a = parseAddress(raw);
  if (!a) return UNKNOWN_BUCKET;
  return "v4" in a ? a.v4.join(".") : slash64(a.v6);
}

/**
 * The address prefix the per-prefix slot cap counts by: an IPv4 address's /24, an IPv6
 * address's /64 (an IPv4-mapped one as IPv4). Anything else is UNKNOWN_BUCKET, one shared prefix.
 */
export function addressPrefix(raw: string | null | undefined): string {
  const a = parseAddress(raw);
  if (!a) return UNKNOWN_BUCKET;
  return "v4" in a ? `${a.v4.slice(0, 3).join(".")}.0/24` : slash64(a.v6);
}

/**
 * The client address of a pairing open, from the first source of section 16 that applies:
 *
 * 1. on Cloudflare (the request came through its edge: `cf.colo`), CF-Connecting-IP, which
 *    Cloudflare sets itself (off Cloudflare a client can send any value, so it is never read);
 * 2. the header a trusted reverse proxy sets (`clientIpHeader`), its last list entry (the one
 *    the nearest proxy added, as in X-Forwarded-For); when one is configured, nothing else is used;
 * 3. the socket's peer address: a Worker gets none;
 * 4. none (null): the open counts against UNKNOWN_BUCKET, as does a value that is no address.
 */
export function clientAddress(headers: { get(name: string): string | null }, onCloudflare: boolean, clientIpHeader: string | null): string | null {
  if (onCloudflare) {
    const cf = headers.get("cf-connecting-ip");
    if (cf !== null) return cf;
  }
  if (clientIpHeader === null) return null;
  const v = headers.get(clientIpHeader);
  if (v === null) return null;
  const parts = v.split(",");
  return parts[parts.length - 1]!.trim();
}

// ---- The per-address rate limit --------------------------------------------------------------

/** Open times within the window, oldest first; in the storage of the address's PairLimits object. */
const OPENS = "opens";

/**
 * A sliding window of opens. `take` admits an open when fewer than `limit` were admitted in the
 * last minute (refused opens are not counted), and returns when the window next changes, for
 * the alarm that forgets it.
 */
export function rateTake(kv: Kv, now: number, limit: number): { ok: boolean; alarmAt: number | null } {
  const opens = (kv.get<number[]>(OPENS) ?? []).filter((t) => t > now - RATE_WINDOW_MS && t <= now);
  if (opens.length >= limit) return { ok: false, alarmAt: opens[0]! + RATE_WINDOW_MS };
  opens.push(now);
  kv.put(OPENS, opens);
  return { ok: true, alarmAt: opens[0]! + RATE_WINDOW_MS };
}

/** Drops opens older than the window; the next alarm time, or null when nothing is left. */
export function rateSweep(kv: Kv, now: number): number | null {
  const all = kv.get<number[]>(OPENS);
  if (all === undefined) return null;
  const opens = all.filter((t) => t > now - RATE_WINDOW_MS);
  if (opens.length === 0) {
    kv.delete(OPENS);
    return null;
  }
  if (opens.length !== all.length) kv.put(OPENS, opens);
  return opens[0]! + RATE_WINDOW_MS;
}

// ---- The slot caps ---------------------------------------------------------------------------

/** A provisional reservation (taken before the slot's object admitted the open) lapses after this. */
export const PROVISIONAL_MS = 30_000;
/** A committed entry outlives the state it covers by this much (clocks of two objects). */
export const COMMIT_MARGIN_MS = 5_000;

/**
 * What the ledger knows of one slot. `gen` names the generation of slot state it covers: the one
 * the slot's object creates from it, or the one the object already holds (it commits that one).
 * The entry counts against the caps (the slot is *outstanding*) until `countUntil`, and is kept
 * until `until`: after `countUntil` it only marks a slot the Relay still holds state for (a
 * tombstone), so an open of it is no new slot. `prefix` is the address prefix of the open that
 * created the slot.
 */
export type Reservation = { gen: string; prefix: string; countUntil: number; until: number; provisional: boolean };

/**
 * What a slot's object tells the ledger about the state it holds: the prefix it counts against,
 * how long it stays outstanding (0: used up, burnt or expired) and how long it is kept.
 */
export type Terms = { prefix: string; countMs: number; keepMs: number };

/**
 * An open's reservation: the generation and the prefix it counts against (for a shared entry,
 * the prefix of the open that created the slot, not the opener's), and whether it is new.
 */
export type Reserved = { ok: true; gen: string; prefix: string; fresh: boolean; alarmAt: number | null } | { ok: false; alarmAt: null };

const RES = "res:";

/** An entry as stored, also as written before the per-prefix cap (no prefix, `committed`). */
type StoredReservation = Partial<Reservation> & { gen: string; until: number; committed?: boolean };

function normalize(r: StoredReservation): Reservation {
  return {
    gen: r.gen,
    prefix: r.prefix ?? UNKNOWN_BUCKET,
    countUntil: r.countUntil ?? r.until,
    until: r.until,
    provisional: r.provisional ?? r.committed === false,
  };
}

/**
 * The slots a Relay holds state for, in the storage of its one coordinating PairLimits object,
 * one entry per slot, mirrored in memory.
 *
 * - `reserve`, before the upgrade: a slot without a live entry is new. It gets a provisional
 *   reservation with a new generation (`fresh`), unless `maxAll` slots are outstanding, or
 *   `maxPrefix` from its address prefix. A slot with an entry (outstanding or a tombstone) is
 *   not capped and shares it: the slot itself answers the open.
 * - `renew`, by the slot's object when an open shared an entry but the object holds no live
 *   state for it (its tombstone ended, or the object forgot it while the entry lived on): the
 *   open is of a new slot after all, and needs a cap-checked reservation of its own. An entry
 *   of another generation, or the provisional one of a first open still on its way, is shared.
 * - `commit`, by the slot's object once it decided an open, and whenever its state changes (two
 *   sockets met, a socket burnt the slot, the slot expired, the last socket of a used slot
 *   left): the entry now covers the generation the object holds, on the object's terms
 *   (durations, so the two objects' clocks need not agree; the keeping plus a margin). It
 *   replaces whatever the slot had. An outstanding slot moves to another prefix only if that
 *   prefix has room; else it stays counted where it was, and the commit says so.
 * - `cancel`, by the opener that took a fresh reservation, when its open never reached the
 *   object: drops it if it is still that provisional generation. An abort leaves it to lapse.
 * - `release`, by the slot's object when it forgets a generation: drops it if it is that one.
 */
export class SlotLedger {
  #mem: Map<string, Reservation> | null = null;
  constructor(
    readonly kv: Kv,
    readonly newGen: () => string,
  ) {}

  #entries(): Map<string, Reservation> {
    if (this.#mem === null) {
      this.#mem = new Map();
      for (const [k, r] of this.kv.list<StoredReservation>({ prefix: RES })) this.#mem.set(k.slice(RES.length), normalize(r));
    }
    return this.#mem;
  }

  #put(slot: string, r: Reservation): void {
    this.kv.put<Reservation>(RES + slot, r);
    this.#entries().set(slot, r);
  }

  #drop(slot: string): void {
    this.kv.delete(RES + slot);
    this.#entries().delete(slot);
  }

  /** Forgets lapsed entries; the next lapse, or null when none is left. */
  sweep(now: number): number | null {
    let next: number | null = null;
    for (const [slot, r] of [...this.#entries()]) {
      if (r.until <= now) this.#drop(slot);
      else next = next === null ? r.until : Math.min(next, r.until);
    }
    return next;
  }

  /** Slots outstanding (counted against the caps): all of them, and those of `prefix`. */
  counts(now: number, prefix: string): { all: number; mine: number } {
    let all = 0;
    let mine = 0;
    for (const r of this.#entries().values()) {
      if (r.countUntil <= now || r.until <= now) continue;
      all++;
      if (r.prefix === prefix) mine++;
    }
    return { all, mine };
  }

  get(slot: string): Reservation | undefined {
    return this.#entries().get(slot);
  }

  reserve(slot: string, prefix: string, now: number, maxAll: number, maxPrefix: number): Reserved {
    const r = this.get(slot);
    if (r && r.until > now) return { ok: true, gen: r.gen, prefix: r.prefix, fresh: false, alarmAt: null };
    if (r) this.#drop(slot);
    const { all, mine } = this.counts(now, prefix);
    if (all >= maxAll || mine >= maxPrefix) return { ok: false, alarmAt: null };
    const gen = this.newGen();
    const until = now + PROVISIONAL_MS;
    this.#put(slot, { gen, prefix, countUntil: until, until, provisional: true });
    return { ok: true, gen, prefix, fresh: true, alarmAt: until };
  }

  /** `reserve` for an open whose shared entry (generation `staleGen`) the object holds no state for. */
  renew(slot: string, staleGen: string, prefix: string, now: number, maxAll: number, maxPrefix: number): Reserved {
    const r = this.get(slot);
    if (r && r.until > now && (r.gen !== staleGen || r.provisional)) return { ok: true, gen: r.gen, prefix: r.prefix, fresh: false, alarmAt: null };
    if (r) this.#drop(slot);
    return this.reserve(slot, prefix, now, maxAll, maxPrefix);
  }

  /**
   * Returns the alarm time and the prefix the slot counts against. A commit for a slot without
   * a live entry (recovery) may pass the caps.
   */
  commit(slot: string, gen: string, now: number, terms: Terms, maxPrefix: number): { until: number; prefix: string } {
    const cur = this.get(slot);
    let prefix = terms.prefix;
    if (cur && cur.until > now && cur.prefix !== prefix && terms.countMs > 0) {
      // Moving an outstanding slot to another prefix is cap-checked like a new one there.
      const { mine } = this.counts(now, prefix);
      if (mine >= maxPrefix) prefix = cur.prefix;
    }
    const until = now + Math.max(0, terms.keepMs) + COMMIT_MARGIN_MS;
    this.#put(slot, { gen, prefix, countUntil: now + Math.max(0, terms.countMs), until, provisional: false });
    return { until, prefix };
  }

  cancel(slot: string, gen: string): void {
    const r = this.get(slot);
    if (r && r.gen === gen && r.provisional) this.#drop(slot);
  }

  release(slot: string, gen: string): void {
    const r = this.get(slot);
    if (r && r.gen === gen) this.#drop(slot);
  }
}

// ---- One slot --------------------------------------------------------------------------------

/** What the pipe needs of a WebSocket (a hibernatable server socket in production). */
export interface PairSock {
  send(message: string): void;
  close(code?: number, reason?: string): void;
  readonly readyState: number;
  serializeAttachment(value: unknown): void;
  deserializeAttachment(): unknown;
}

/**
 * A socket's attachment: its identity, the generation of slot state it joined, its counterpart
 * (null while it waits) and its `pair.msg` count. `closing`: the Relay closed it, and its close
 * handshake may not have finished. `told: false`: it has a counterpart but has not been sent
 * `pair.peer` yet (the ledger is hearing of the meeting); nothing is forwarded to or from it.
 */
export type PairAttachment = { p: "pair"; id: string; gen: string; peer: string | null; sent: number; closing?: true; told?: false };

/** A socket the object still holds: its close event has not arrived. */
type Held = { id: string; gen: string };

export interface PairHost<S extends PairSock> {
  kv: Kv;
  /** Every socket the object holds (getWebSockets()). */
  sockets(): S[];
  setAlarm(atMs: number): void;
  now(): number;
  /** A new socket id. */
  newId(): string;
  /**
   * The ledger: the object holds generation `gen` of `slot`, on these terms. Resolves to the
   * prefix the ledger counts the slot against (it keeps the old one when the new has no room),
   * or nothing when the ledger could not be reached.
   */
  commit(slot: string, gen: string, terms: Terms): Promise<string | void>;
  /** The ledger's `renew`: a cap-checked reservation for an open of a slot without live state. */
  renew(slot: string, staleGen: string, prefix: string): Promise<Reserved>;
  /** The ledger: generation `gen` of `slot` was forgotten. */
  release(slot: string, gen: string): Promise<void>;
}

/** `ttlMs`: a slot's lifetime after its first open. `tombMs`: how long its tombstone lasts. */
export type PairOpts = { ttlMs: number; tombMs: number };

type Decided = { slot: string; gen: string };
/** An open as the Worker passes it: the slot and its reservation (`Reserved` without `ok`). */
export type PairOpen = { slot: string; gen: string; prefix: string; fresh: boolean };
/** How an open's socket is taken on (held by the object) or refused (answered, then closed). */
export type PairIo<S> = { accept(): S; refuse(code: ErrorCode, close: number): void };
export type Admission = (Decided & { ok: true; peer: string | null }) | (Decided & { ok: false; code: ErrorCode; close: number });

/**
 * The state of one generation of a slot (RELAY.md section 18: `firstOpen`, `used`). `used`: two
 * sockets met, or a socket was refused for a protocol violation (burnt). `ended`, for a used
 * slot: when its tombstone runs from (the meeting or refusal, or its last socket leaving,
 * whichever is later). `prefix`: the address prefix its reservation counts against.
 */
type SlotState = { firstOpen: number; used: boolean; ended?: number; slot: string; gen: string; prefix: string };

/** The refusals that burn a slot (section 16, Single use). */
const BURNS: ReadonlySet<ErrorCode> = new Set<ErrorCode>(["bad_request", "unsupported", "too_large", "too_many"]);

// Storage keys.
const STATE = "state";
const HELD = "held";

function pairAttachment(ws: PairSock): PairAttachment | null {
  try {
    const a = ws.deserializeAttachment() as PairAttachment | null | undefined;
    return a && a.p === "pair" ? a : null;
  } catch {
    return null;
  }
}

/**
 * One slot's pipe. `admit` and `join` run in one synchronous stretch for each new socket, so two
 * opens never interleave. Admission counts every socket the object still holds, those the Relay
 * is closing included, so the object holds at most two (refused opens are answered on a socket
 * it does not keep), and a place frees only when a socket's close event arrives. Messages and
 * closes go only to a socket's recorded counterpart of the same generation.
 *
 * The state lives until its tombstone ends (section 16): for a used (met or burnt) slot,
 * `tombMs` after `ended` once no socket is held; for one that expired unused, `tombMs` after its
 * expiry. Whatever its sockets do, it is forgotten `ttlMs + 2 * tombMs` after the first open.
 * The ledger hears of every change that matters to it (`commit`) before the client that caused
 * it hears anything more.
 */
export class PairCore<S extends PairSock> {
  constructor(
    readonly host: PairHost<S>,
    readonly opts: PairOpts,
  ) {}

  get kv(): Kv {
    return this.host.kv;
  }

  state(): SlotState | null {
    return this.kv.get<SlotState>(STATE) ?? null;
  }

  #find(id: string): S | undefined {
    return this.host.sockets().find((s) => pairAttachment(s)?.id === id);
  }

  /** The sockets held, without those the runtime no longer has (lost without a close event). */
  held(): Held[] {
    const held = this.kv.get<Held[]>(HELD) ?? [];
    const ids = new Set(this.host.sockets().map((s) => pairAttachment(s)?.id));
    const kept = held.filter((h) => ids.has(h.id));
    if (kept.length !== held.length) this.kv.put(HELD, kept);
    return kept;
  }

  #expiry(st: SlotState): number {
    return st.firstOpen + this.opts.ttlMs;
  }

  /** When the state is forgotten, as things stand. */
  #forgetAt(st: SlotState): number {
    const ceiling = this.#expiry(st) + 2 * this.opts.tombMs;
    if (!st.used) return this.#expiry(st) + this.opts.tombMs;
    if (this.held().some((h) => h.gen === st.gen)) return ceiling;
    return Math.min(ceiling, (st.ended ?? st.firstOpen) + this.opts.tombMs);
  }

  /** The ledger's terms for `st`: outstanding until it is used or expires, kept until forgotten. */
  terms(st: SlotState): Terms {
    const now = this.host.now();
    const countMs = st.used ? 0 : Math.max(0, this.#expiry(st) - now);
    return { prefix: st.prefix, countMs, keepMs: Math.max(0, this.#forgetAt(st) - now) };
  }

  #schedule(st: SlotState): void {
    // The expiry matters while it is ahead (the sockets are closed then); the forgetting always.
    const now = this.host.now();
    const forget = this.#forgetAt(st);
    this.host.setAlarm(now < this.#expiry(st) ? Math.min(this.#expiry(st), forget) : forget);
  }

  async #commit(st: SlotState): Promise<void> {
    const prefix = await this.host.commit(st.slot, st.gen, this.terms(st));
    // The ledger kept the slot counted where it was: the state follows it.
    const cur = this.state();
    if (typeof prefix === "string" && cur && cur.gen === st.gen && cur.prefix !== prefix) this.kv.put(STATE, { ...cur, prefix });
  }

  /** The state, if it is still kept (its tombstone has not ended). */
  #live(): SlotState | null {
    const st = this.state();
    return st && this.host.now() < this.#forgetAt(st) ? st : null;
  }

  /**
   * An open, as PairSlot.fetch runs it: false when it must be refused with HTTP 503 (an open of
   * a new slot after all, over a cap). State whose tombstone ended is forgotten first, its
   * release awaited. An open that shared a reservation (not fresh) while no live state is held
   * is of a new slot: it takes a cap-checked reservation of its own (`renew`). The decision and
   * the join run in one synchronous stretch; the ledger hears of it before either peer hears
   * `pair.peer`, and before the opener sees the upgrade.
   */
  async open(o: PairOpen, io: PairIo<S>): Promise<boolean> {
    let { gen, prefix } = o;
    const stale = this.state();
    if (stale && !this.#live()) {
      this.#expireGen(stale.gen);
      await this.#forget(stale);
    }
    if (!o.fresh && !this.#live()) {
      const r = await this.host.renew(o.slot, gen, prefix);
      if (r.ok) ({ gen, prefix } = r);
      // Refused, unless another open created the state meanwhile (then this one is not new).
      else if (!this.#live()) return false;
    }
    const adm = this.admit(o.slot, gen, prefix);
    let tell: (() => void) | null = null;
    if (adm.ok) tell = this.join(io.accept(), adm);
    else io.refuse(adm.code, adm.close);
    try {
      await this.settle();
    } finally {
      tell?.();
    }
    return true;
  }

  /** Forgets generation `st`; its sockets were expired first. */
  #forget(st: SlotState): Promise<void> {
    this.kv.delete(STATE);
    return this.host.release(st.slot, st.gen);
  }

  /** A new open of `slot`, with the generation of its reservation and its address prefix. */
  admit(slot: string, gen: string, prefix: string): Admission {
    const now = this.host.now();
    let st = this.state();
    if (st && now >= this.#forgetAt(st)) {
      // The alarm is late: expire the old generation's sockets, then forget it.
      this.#expireGen(st.gen);
      void this.#forget(st).catch(() => {});
      st = null;
    }
    if (!st) {
      st = { firstOpen: now, used: false, slot, gen, prefix };
      this.kv.put(STATE, st);
      this.#schedule(st);
    }
    const d: Decided = { slot, gen: st.gen };
    const held = this.held();
    // A used-up or burnt slot answers pair_busy for its whole tombstone, before its lifetime.
    if (held.length >= 2 || st.used) return { ...d, ok: false, code: "pair_busy", close: CLOSE.PAIR_BUSY };
    if (now >= this.#expiry(st)) return { ...d, ok: false, code: "pair_expired", close: CLOSE.PAIR_EXPIRED };
    // The one held socket is a counterpart only if it waits in this generation.
    let peer: string | null = null;
    for (const h of held) {
      if (h.gen !== st.gen) continue;
      const s = this.#find(h.id);
      const a = s && pairAttachment(s);
      if (a && !a.closing && a.peer === null) peer = a.id;
    }
    return { ...d, ok: true, peer };
  }

  /**
   * The admitted socket, now held by the object: `pair.wait`, or a meeting. A meeting returns
   * the function that sends both `pair.peer`, to call once the ledger heard of it.
   */
  join(ws: S, adm: Admission & { ok: true }): (() => void) | null {
    const a: PairAttachment = { p: "pair", id: this.host.newId(), gen: adm.gen, peer: adm.peer, sent: 0 };
    ws.serializeAttachment(a);
    this.kv.put(HELD, [...this.held(), { id: a.id, gen: a.gen }]);
    const peer = adm.peer === null ? undefined : this.#find(adm.peer);
    const pa = peer && pairAttachment(peer);
    if (!peer || !pa) {
      a.peer = null;
      ws.serializeAttachment(a);
      this.#send(ws, PAIR_WAIT);
      return null;
    }
    pa.peer = a.id;
    pa.told = false;
    peer.serializeAttachment(pa);
    a.told = false;
    ws.serializeAttachment(a);
    // Used up: the reservation goes (settle), a tombstone remains.
    const st: SlotState = { ...this.state()!, used: true, ended: this.host.now() };
    this.kv.put(STATE, st);
    this.#schedule(st);
    return () => {
      for (const s of [peer, ws]) {
        const x = pairAttachment(s);
        if (!x || x.told !== false) continue;
        delete x.told;
        try {
          s.serializeAttachment(x);
        } catch {
          // gone
        }
        if (!x.closing) this.#send(s, PAIR_PEER);
      }
    };
  }

  /** After an open was decided (admitted or refused): the ledger covers the state held. */
  settle(): Promise<void> {
    const st = this.state();
    return st ? this.#commit(st) : Promise.resolve();
  }

  #send(ws: PairSock, text: string): void {
    try {
      ws.send(text);
    } catch {
      // closing; its close event follows
    }
  }

  /** Marks `ws` as being closed by the Relay: nothing more is handled on it. */
  #markClosing(ws: PairSock): void {
    const a = pairAttachment(ws);
    if (a && !a.closing) {
      a.closing = true;
      try {
        ws.serializeAttachment(a);
      } catch {
        // a socket that is gone may refuse a new attachment
      }
    }
  }

  #close(ws: PairSock, code: number): void {
    this.#markClosing(ws);
    this.#closeSocket(ws, code);
  }

  #closeSocket(ws: PairSock, code: number): void {
    try {
      ws.close(code, "");
    } catch {
      // already closing
    }
  }

  /** Closes `a`'s recorded counterpart with 1000 (section 16, Peers), if it is still that. */
  #closePeer(a: PairAttachment): void {
    if (a.peer === null) return;
    const p = this.#find(a.peer);
    const pa = p && pairAttachment(p);
    if (p && pa && pa.gen === a.gen && pa.peer === a.id && !pa.closing) this.#close(p, CLOSE.NORMAL);
  }

  /** The counterpart `pair.msg` goes to: `a`'s recorded peer, if it is still open on the pipe. */
  #peerOf(a: PairAttachment): S | undefined {
    if (a.peer === null) return undefined;
    const p = this.#find(a.peer);
    const pa = p && pairAttachment(p);
    return p && pa && pa.gen === a.gen && pa.peer === a.id && !pa.closing && a.told !== false && pa.told !== false ? p : undefined;
  }

  /** `error{code}` and close `ws`, then close its counterpart with 1000. */
  refuse(ws: PairSock, code: ErrorCode, close: number): void {
    const a = pairAttachment(ws);
    this.#send(ws, error(code));
    this.#close(ws, close);
    if (a) this.#closePeer(a);
  }

  /**
   * A refusal for a protocol violation: the slot is burnt (used up, its reservation released, a
   * tombstone remains). The ledger hears of it before the socket hears its refusal, so the
   * client's next open already finds the place free.
   */
  async #burn(ws: S, st: SlotState, code: ErrorCode, close: number): Promise<void> {
    const a = pairAttachment(ws);
    const peer = a ? this.#peerOf(a) : undefined;
    // Nothing more is handled on either socket while the ledger hears of it.
    this.#markClosing(ws);
    if (peer) this.#markClosing(peer);
    const burnt: SlotState = { ...st, used: true, ended: this.host.now() };
    this.kv.put(STATE, burnt);
    this.#schedule(burnt);
    try {
      await this.#commit(burnt);
    } finally {
      this.#send(ws, error(code));
      this.#closeSocket(ws, close);
      if (peer) this.#closeSocket(peer, CLOSE.NORMAL);
    }
  }

  /** Every open socket of generation `gen` gets `pair_expired` and close 4008. */
  #expireGen(gen: string): void {
    for (const s of this.host.sockets()) {
      const a = pairAttachment(s);
      if (!a || a.closing || a.gen !== gen) continue;
      this.#send(s, error("pair_expired"));
      this.#close(s, CLOSE.PAIR_EXPIRED);
    }
  }

  /** A message on `ws`. The promise settles once the ledger heard of a burn. */
  receive(ws: S, message: string | ArrayBuffer): Promise<void> | void {
    const a = pairAttachment(ws);
    if (!a || a.closing) return;
    const st = this.state();
    // A socket of a generation the object no longer holds, or past the lifetime.
    if (!st || st.gen !== a.gen) return this.refuse(ws, "pair_expired", CLOSE.PAIR_EXPIRED);
    if (this.host.now() >= this.#expiry(st)) return this.#expire(st);
    if (typeof message !== "string") return this.#burn(ws, st, "unsupported", CLOSE.BAD_REQUEST);
    const d = decodePairClient(message);
    if (!d.ok) return BURNS.has(d.code) ? this.#burn(ws, st, d.code, d.close) : this.refuse(ws, d.code, d.close);
    if (d.frame.t === "ping") return this.#send(ws, PONG);
    a.sent++;
    if (a.sent > MAX_PAIR_MSGS) return this.#burn(ws, st, "too_many", CLOSE.BAD_REQUEST);
    ws.serializeAttachment(a);
    const peer = this.#peerOf(a);
    // Nobody to forward to: the other side has not come yet.
    if (!peer) return this.#burn(ws, st, "bad_request", CLOSE.BAD_REQUEST);
    this.#send(peer, pairMsg(d.frame.payload));
  }

  /**
   * The socket closed or failed (webSocketClose / webSocketError): its place frees, its
   * counterpart is closed. When it was the last socket of a used slot, the tombstone runs from now.
   */
  closed(ws: S): Promise<void> | void {
    const a = pairAttachment(ws);
    if (!a) return;
    const held = this.kv.get<Held[]>(HELD) ?? [];
    const kept = held.filter((h) => h.id !== a.id);
    if (kept.length !== held.length) this.kv.put(HELD, kept);
    this.#markClosing(ws);
    this.#closePeer(a);
    const st = this.state();
    if (!st || !st.used || st.gen !== a.gen || kept.length !== held.length - 1) return;
    if (this.held().some((h) => h.gen === st.gen)) return;
    const ended: SlotState = { ...st, ended: Math.max(st.ended ?? st.firstOpen, this.host.now()) };
    this.kv.put(STATE, ended);
    this.#schedule(ended);
    return this.#commit(ended);
  }

  /** At expiry: close the sockets, and release the reservation of an unused slot. */
  #expire(st: SlotState): Promise<void> {
    this.#expireGen(st.gen);
    this.#schedule(st);
    return this.#commit(st);
  }

  /** At expiry, close the sockets; at the end of the tombstone, forget the state. */
  async alarm(): Promise<void> {
    const st = this.state();
    if (!st) return;
    const now = this.host.now();
    if (now >= this.#forgetAt(st)) {
      this.#expireGen(st.gen);
      await this.#forget(st);
      return;
    }
    if (now >= this.#expiry(st)) return this.#expire(st);
    this.#schedule(st);
  }
}
