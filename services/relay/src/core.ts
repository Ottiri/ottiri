// One Ring's Relay logic (RELAY.md sections 6 to 15, 17, 18 and 19), independent of the Durable Object runtime
// so it runs under unit tests with fake sockets. src/ring.ts adapts it to a Durable Object with
// WebSocket Hibernation.
//
// Concurrency: each socket's messages run as jobs on that socket's own queue, in order. A job
// does its crypto first (at most VERIFY_SLOTS signature checks at once per Ring), then re-reads
// the socket's attachment and re-checks its phase, deadline, membership and the stored head,
// then commits in one synchronous stretch (storage is the synchronous KV API), so commits of
// different sockets never interleave. Opening a socket, closes and the alarm run at once,
// independently of any backlog. What needs no state is refused before anything is queued, and
// queued work is bounded per socket and per Ring.
//
// State lives in storage and in the sockets' attachments; memory only caches, and everything is
// rebuilt on wake. Storage is written only when durable state changes (kv.ts lists the keys and
// when each is written): connecting, relaying and the quota count of open sockets write nothing.
// Who is online, each socket's generation and its counted frames live in the attachments.

import { Proposals } from "./proposal.ts";
import { MAX_CLOCK_SKEW_SECS, type Enrollment } from "./membership.ts";
import { decodeArray, encode } from "./b64.ts";
import { accept, extended, fromChain, type StoredChain } from "./chain.ts";
import type { Config } from "./config.ts";
import { Ed25519Cache, type Verifier } from "./ed25519.ts";
import { checkPut, decidePut, entitled, type StoredEntitlement, welcomeToken } from "./entitlement.ts";
import type { Kv } from "./kv.ts";
import { parseRoster, parseRosters, parseUnverified, RosterCache, type RosterCode, SignedRoster } from "./roster.ts";
import { overCap, utf8Len } from "./json.ts";
import { addFrame, chunkTokens, dropStage, emptyManifest, type Manifest, type StageLimits, storeChunks, sweepStage, takeStage, DEFAULT_LIMITS } from "./staging.ts";
import * as w from "./wire.ts";
import { CAP_FOREGROUND, CAP_PUSH, CLOSE, DROPPED, FOREGROUND_RENEW_BEFORE_MS, MAX_FRAME, PING, PONG, PUSH_GATEWAY_TIMEOUT_MS, PUSH_MAX_IN_FLIGHT, QUOTA_REFUSALS_BEFORE_CLOSE } from "./wire.ts";

/** What the Relay needs of a WebSocket (a hibernatable server socket in production). */
export interface Sock {
  send(message: string): void;
  close(code?: number, reason?: string): void;
  readonly readyState: number;
  serializeAttachment(value: unknown): void;
  deserializeAttachment(): unknown;
}

export const OPEN = 1;

export interface Host<S extends Sock> {
  kv: Kv;
  /** Every socket the object holds (getWebSockets()). */
  sockets(): S[];
  /** Has alarm() called at `atMs`: the storage alarm, which survives the instance. Each call costs a row written. */
  setAlarm(atMs: number): void;
  /**
   * Has alarm() called at `atMs` from memory, at no storage cost, for the short deadlines of
   * sockets before auth. It may be lost with the instance: the next wake asks again. Without
   * it (tests), those deadlines use setAlarm too.
   */
  setTimer?(atMs: number): void;
  now(): number;
  log(message: string): void;
  random(bytes: number): Uint8Array;
  /** Signature verification; verify_strict over WebCrypto unless a test injects another. */
  verify?: Verifier;
  /** Staging caps (tests lower them). */
  stageLimits?: StageLimits;
  /** When the runtime last auto-answered a ping on `ws` (getWebSocketAutoResponseTimestamp), unix ms. */
  autoResponseAt?(ws: S): number | null;
  /** The global fetch unless a test injects another: forwards pushes to the Push Gateway. */
  fetch?: (url: string, init: RequestInit) => Promise<Response>;
  /** Keeps the object alive until `p` settles (ctx.waitUntil). */
  waitUntil?(p: Promise<unknown>): void;
}

/** A socket's attachment before `auth`. Never the candidate itself. */
export type PreAuth = {
  p: "pre";
  qr?: number;
  nonce: string;
  deadline: number;
  cid: string;
  /** The origin this socket must sign, fixed when it opened. */
  origin: string;
  /** The Ring id it asked for. Nothing is stored for a Ring before its first member authenticates. */
  ring: string;
  m: Manifest;
  closing?: true;
  cleanup?: { key:string; target:Enrollment };
};

/** A socket's attachment after `auth`. */
export type Authed = {
  p: "auth";
  key: string;
  /** Unique per socket of a key, growing: the time of auth (unix ms), or more. Never stored. */
  gen: number;
  /** When the socket authenticated (unix s): its presence's `lastSeen` while it is online. */
  at?: number;
  /** Frames this socket counted against the quota on the UTC day `qd` (section 14). */
  qd?: string;
  qn?: number;
  bye?: true;
  /** Quota refusals in a row. */
  qr?: number;
  closing?: true;
  /**
   * A Mobile in the foreground (section 17): the `foregroundUntil` its presence last announced
   * (unix ms). Absent when not in the foreground; it ends with the socket.
   */
  fg?: number;
  /** While `fg`: when the socket's last message reached the Relay (unix ms). */
  act?: number;
};

export type ProposalReader = { p: "proposal"; grant: string; qr?: number; closing?: true };
export type Attachment = PreAuth | Authed | ProposalReader;

/**
 * `presence:<signKey>`: how a member's last socket ended. Written when a key first connects and
 * when its socket ends; who is online comes from the sockets, never from storage.
 */
export type PresenceRecord = { lastSeen: number | null; lastReason: string | null };

/** A dropped socket's record is not rewritten more often than this (a reconnect loop writes little). */
export const DROPPED_WRITE_EVERY_S = 600;
/** A margin after the auth deadline before staged chunks are swept (the test Relay's 1 s). */
export const STAGE_MARGIN_MS = 1000;
/**
 * The quota counter in storage holds the frames of sockets that have closed; an open socket's
 * frames are in its attachment. It is written once this many frames are unsaved, so a wake
 * loses fewer than this.
 */
export const QUOTA_WRITE_EVERY = 64;
/**
 * The whole count (open sockets included) is also stored each time it has grown by this much,
 * so a restart that takes the open sockets with it loses fewer than this.
 */
export const QUOTA_CHECKPOINT_EVERY = 4096;
/** `quota:<day>`: `base` of closed sockets, `total` with the open ones when it was written. */
export type QuotaRecord = { base: number; total: number };
/** Signature checks running at once per Ring. */
export const VERIFY_SLOTS = 2;
/**
 * Admitted messages (queued or running), in count and UTF-8 bytes: per socket, per Ring, and
 * for all sockets before auth together (half the Ring's, so authenticated members always keep
 * the other half). A socket whose message does not fit gets too_large and close 4000.
 */
export const QUEUE_LIMITS = {
  socketEvents: 64,
  socketBytes: 2 * 1024 * 1024,
  ringEvents: 1024,
  ringBytes: 16 * 1024 * 1024,
  preEvents: 512,
  preBytes: 8 * 1024 * 1024,
};

/** Thrown into a closed socket's work: its waiting and later verifications are cancelled. */
export class Cancelled extends Error {}

type Pool = "pre" | "auth";
/** A message admitted to a socket's queue; `at`: when it reached the Relay (unix ms). */
type Item = { data: string; size: number; pool: Pool; at: number; done: () => void };
type SocketQueue = { items: Item[]; running: Item | null; pumping: boolean };

function attachment(ws: Sock): Attachment | null {
  const a = ws.deserializeAttachment() as Attachment | null | undefined;
  return a && (a.p === "pre" || a.p === "auth" || a.p === "proposal") ? a : null;
}

function utcDay(ms: number): string {
  const d = new Date(ms);
  return `${d.getUTCFullYear()}${String(d.getUTCMonth() + 1).padStart(2, "0")}${String(d.getUTCDate()).padStart(2, "0")}`;
}

export class RingCore<S extends Sock> {
  #inited = false;
  readonly #queues = new Map<S, SocketQueue>();
  /** Sockets whose work is cancelled (closed, or being closed). */
  readonly #cancelled = new WeakSet<S>();
  /** A goodbye received but not yet handled, by socket: kept if the socket's work is cancelled. */
  readonly #pendingBye = new Map<S, string>();
  readonly #pools = { pre: { events: 0, bytes: 0 }, auth: { events: 0, bytes: 0 } };
  #slotsFree = VERIFY_SLOTS;
  readonly #slotWaiters: { owner: S; go: () => void; cancel: (e: Error) => void }[] = [];
  /** Key checks and imported keys, cached for this instance. */
  readonly ed = new Ed25519Cache();
  /** The committed chain's verified versions, cached for this instance. */
  readonly rosters = new RosterCache();
  readonly isKey: (s: string) => boolean;
  #head: SignedRoster | null = null;
  /** The current authenticated socket per key. */
  readonly index = new Map<string, { ws: S; gen: number }>();
  /** `base`: frames of closed sockets; `open`: those in open sockets' attachments; `saved`: what storage holds. */
  #quota: { day: string; base: number; open: number; lost: number; saved: QuotaRecord } | null = null;
  /** What each socket contributes to today's `open`. */
  #counted = new WeakMap<S, number>();
  /** Sockets whose count has moved to `base`. */
  readonly #folded = new WeakSet<S>();
  /** How each member's last socket ended, and what storage holds of it. */
  readonly #seen = new Map<string, PresenceRecord>();
  readonly #seenSaved = new Map<string, PresenceRecord>();
  /** The last generation given per key by this instance. */
  readonly #gens = new Map<string, number>();
  #entitlement: StoredEntitlement | undefined;
  #alarmAt: number | null = null;
  #timerAt: number | null = null;
  /** Pushes being forwarded to the gateway now (section 18). */
  #pushes = 0;
  /** When each authenticated socket's latest message reached the Relay, before it is handled. */
  readonly #received = new WeakMap<S, number>();
  readonly #verify: Verifier;
  readonly limits: StageLimits;
  readonly proposals = new Proposals(this);

  constructor(
    readonly host: Host<S>,
    readonly cfg: Config,
  ) {
    this.#verify = host.verify ?? this.ed.verify;
    this.isKey = this.ed.isSignKey;
    this.limits = host.stageLimits ?? DEFAULT_LIMITS;
  }

  /** Throws Cancelled when `ws`'s work is cancelled. */
  check(ws: S): void {
    if (this.#cancelled.has(ws)) throw new Cancelled("socket closed");
  }

  /** Runs `f` for `owner` when one of the Ring's VERIFY_SLOTS is free; Cancelled if the owner's work is cancelled first. */
  async slot<T>(owner: S, f: () => Promise<T>): Promise<T> {
    this.check(owner);
    if (this.#slotsFree > 0) this.#slotsFree--;
    else await new Promise<void>((go, cancel) => this.#slotWaiters.push({ owner, go, cancel }));
    try {
      this.check(owner);
      return await f();
    } finally {
      const next = this.#slotWaiters.shift();
      if (next) next.go();
      else this.#slotsFree++;
    }
  }

  /** A verifier for `ws`'s work: it takes a slot, and refuses to start once `ws` is cancelled. */
  verifierFor(ws: S): Verifier {
    return (k, m, sig) => this.slot(ws, () => this.#verify(k, m, sig));
  }

  parseOptions(ws: S) {
    return { cache: this.rosters, isKey: this.isKey, check: () => this.check(ws) };
  }

  get kv(): Kv {
    return this.host.kv;
  }

  /** Admitted messages and their bytes, Ring-wide and before auth (for tests). */
  get backlog(): { events: number; bytes: number; pre: number } {
    const { pre, auth } = this.#pools;
    return { events: pre.events + auth.events, bytes: pre.bytes + auth.bytes, pre: pre.events };
  }

  /**
   * A message from `ws` (webSocketMessage). What needs no state is answered at once; the rest
   * is queued behind the socket's earlier messages. Resolves when the message is handled.
   */
  receive(ws: S, data: string | ArrayBuffer): Promise<void> {
    this.init();
    const a = attachment(ws);
    if (!a) return Promise.resolve();
    if (a.closing) {
      this.lateFrame(ws, a, data);
      return Promise.resolve();
    }
    if (typeof data !== "string") {
      this.refuse(ws, a, "unsupported", CLOSE.BAD_REQUEST);
      return Promise.resolve();
    }
    if (overCap(data, MAX_FRAME)) {
      this.refuse(ws, a, "too_large", CLOSE.TOO_LARGE);
      return Promise.resolve();
    }
    if (a.p === "pre" && this.host.now() >= a.deadline) {
      this.timeout(ws, a);
      return Promise.resolve();
    }
    const size = utf8Len(data);
    // A goodbye stands even if the socket closes before it is handled.
    if (a.p === "auth" && size <= w.MAX_CONTROL_FRAME) {
      const d = w.decodeClient(data, this.isKey);
      if (d.ok && d.frame.t === "bye") this.#pendingBye.set(ws, d.frame.reason);
    }
    let q = this.#queues.get(ws);
    const L = QUEUE_LIMITS;
    const mine = q ? q.items.length + (q.running ? 1 : 0) : 0;
    const mineBytes = q ? q.items.reduce((n, i) => n + i.size, q.running?.size ?? 0) : 0;
    const { pre, auth } = this.#pools;
    const pool: Pool = a.p === "auth" ? "auth" : "pre";
    const over =
      mine + 1 > L.socketEvents ||
      mineBytes + size > L.socketBytes ||
      pre.events + auth.events + 1 > L.ringEvents ||
      pre.bytes + auth.bytes + size > L.ringBytes ||
      (pool === "pre" && (pre.events + 1 > L.preEvents || pre.bytes + size > L.preBytes));
    if (over) {
      this.host.log(`relay: backlog over its limit, closing a ${pool === "pre" ? "pre-auth" : "member"} socket (${mine} admitted for it)`);
      this.refuse(ws, a, "too_large", CLOSE.BAD_REQUEST);
      return Promise.resolve();
    }
    if (!q) {
      q = { items: [], running: null, pumping: false };
      this.#queues.set(ws, q);
    }
    this.#pools[pool].events++;
    this.#pools[pool].bytes += size;
    let done!: () => void;
    const handled = new Promise<void>((r) => (done = r));
    // A foreground lease counts from a frame's receipt, not from when its turn in the queue
    // comes (section 17).
    const at = this.host.now();
    if (a.p === "auth") this.#received.set(ws, at);
    q.items.push({ data, size, pool, at, done });
    if (!q.pumping) void this.pump(ws, q);
    return handled;
  }

  release(it: Item): void {
    this.#pools[it.pool].events--;
    this.#pools[it.pool].bytes -= it.size;
    it.done();
  }

  /** Handles a socket's messages one at a time, until its queue is empty or cancelled. */
  async pump(ws: S, q: SocketQueue): Promise<void> {
    q.pumping = true;
    while (q.items.length > 0 && !this.#cancelled.has(ws)) {
      const it = q.items.shift()!;
      q.running = it;
      try {
        await this.message(ws, it.data, it.at);
      } catch (e) {
        if (!(e instanceof Cancelled)) this.host.log(`relay: message failed: ${e instanceof Error ? (e.stack ?? e.message) : String(e)}`);
      } finally {
        q.running = null;
        this.release(it);
      }
    }
    q.pumping = false;
    if (this.#queues.get(ws) === q && q.items.length === 0) this.#queues.delete(ws);
  }

  /**
   * Cancels a socket's work (it closed, or is being closed): its queued messages are released
   * at once, its waits for a verification slot fail, and its running message stops at its next
   * check. The running message stays accounted until it settles.
   */
  dropQueue(ws: S): void {
    this.#cancelled.add(ws);
    const q = this.#queues.get(ws);
    if (q) {
      for (const it of q.items.splice(0)) this.release(it);
      if (!q.running) this.#queues.delete(ws);
    }
    for (let i = this.#slotWaiters.length - 1; i >= 0; i--) {
      const wtr = this.#slotWaiters[i]!;
      if (wtr.owner === ws) {
        this.#slotWaiters.splice(i, 1);
        wtr.cancel(new Cancelled("socket closed"));
      }
    }
  }

  /** How an authenticated socket that is going away ends: its goodbye if one arrived, else dropped. */
  goneReason(ws: S, a: Authed): string | null {
    if (a.bye) return null;
    return this.#pendingBye.get(ws) ?? DROPPED;
  }

  /** A frame from a socket being closed (a replaced device's goodbye): only presence bookkeeping, guarded by the generation. */
  lateFrame(ws: S, a: Attachment, data: string | ArrayBuffer): void {
    if (a.p !== "auth" || typeof data !== "string" || overCap(data, w.MAX_CONTROL_FRAME)) return;
    const d = w.decodeClient(data, this.isKey);
    if (d.ok && d.frame.t === "bye") {
      this.terminal(a.key, a.gen, d.frame.reason);
      a.bye = true;
      ws.serializeAttachment(a);
    }
  }

  // ---- Wake ------------------------------------------------------------------------------

  /** On wake: cache the head and the small records, and rebuild the socket index. Writes nothing. */
  init(): void {
    if (this.#inited) return;
    this.#inited = true;
    this.#head = this.loadHead();
    this.#entitlement = this.kv.get<StoredEntitlement>("entitlement");
    for (const [k, rec] of this.kv.list<PresenceRecord>({ prefix: "presence:" })) {
      this.#seen.set(k.slice("presence:".length), rec);
      this.#seenSaved.set(k.slice("presence:".length), rec);
    }
    for (const ws of this.host.sockets()) {
      const a = attachment(ws);
      if (!a || a.p !== "auth") continue;
      this.#gens.set(a.key, Math.max(this.#gens.get(a.key) ?? 0, a.gen));
      if (a.closing || ws.readyState !== OPEN) continue;
      // The current socket of a key is its newest: a replaced one is marked closing at once.
      if ((this.index.get(a.key)?.gen ?? -1) < a.gen) this.index.set(a.key, { ws, gen: a.gen });
    }
    // A timer does not outlive the instance: set what the sockets need again.
    this.reschedule();
  }

  loadHead(): SignedRoster | null {
    const v = this.kv.get<number>("head");
    if (v === undefined) return null;
    const token = this.kv.get<string>(`roster:${v}`);
    // Stored versions were verified before they were stored.
    const p = token === undefined ? null : parseUnverified(token, this.isKey);
    if (!p || !p.ok) throw new Error(`stored head ${v} does not parse`);
    const head = new SignedRoster(token!, p.value.roster);
    this.rosters.add(head);
    return head;
  }

  get head(): SignedRoster | null {
    return this.#head;
  }

  stored(): StoredChain {
    return { history: this.history() };
  }

  history(): SignedRoster[] {
    const out: SignedRoster[] = [];
    for (let v = 1; v <= (this.#head?.version ?? 0); v++) {
      const t = this.kv.get<string>(`roster:${v}`)!;
      let r = this.rosters.get(t);
      if (!r) {
        const p = parseUnverified(t, this.isKey);
        if (!p.ok)
          throw Error("corrupt stored history");
        r = new SignedRoster(t, p.value.roster);
        this.rosters.add(r);
      }
      out.push(r);
    }
    return out;
  }

  /** Whether versions about to be stored fit the Relay's clock: each issue time and consent expiry. */
  timely(added: SignedRoster[]): boolean {
    const now = this.nowSec();
    return added.every(({ roster }) => {
      const c = roster.membership.change;
      // issuedAt is the signer's clock, which may run MAX_CLOCK_SKEW_SECS ahead of the Relay's.
      // A consent's signed expiry stays exact at Relay time, as the live grant's does.
      return roster.issuedAt <= now + MAX_CLOCK_SKEW_SECS && !("proofs" in c && c.proofs.some((p) => p.expiresAt < now));
    });
  }

  async leaveSync(ws: S, a0: PreAuth, f: Extract<w.ClientFrame, {
    t: "leave.sync";
  }>): Promise<void> {
    const proof = w.leaveMessage(a0.origin, a0.ring, a0.nonce, f.signKey, f.target, f.pinVersion, f.pinHash, f.since);
    const valid = await this.verifierFor(ws)(f.signKey, proof, f.sig), a = this.stillPre(ws, a0.cid);
    if (!a)
      return;
    if (this.host.now() >= a.deadline)
      return this.timeout(ws, a);
    const history = this.history(), pin = history.find(r => r.version === f.pinVersion);
    const known = history.slice(0, f.pinVersion).some(r => r.roster.membership.enrollments.some(u => u.id === f.target.id && u.kind === f.target.kind && u.enrolledAt === f.target.enrolledAt && u.members.length === f.target.members.length && u.members.every(k => f.target.members.includes(k))));
    if (!valid || !pin || pin.hash() !== f.pinHash || !known || !f.target.members.includes(f.signKey) || f.since < f.pinVersion || f.since > (this.#head?.version ?? 0))
      return this.refuse(ws, a, "bad_signature", CLOSE.REFUSED);
    a.cleanup = { key: f.signKey, target: f.target };
    ws.serializeAttachment(a);
    this.rosterGet(ws, f.id, f.since);
  }
  async leavePut(ws: S, a0: PreAuth, id: number, token: string): Promise<void> {
    const parsed = await parseRoster(token, this.verifierFor(ws), this.parseOptions(ws)), a = this.stillPre(ws, a0.cid);
    if (!a?.cleanup)
      return;
    if (this.host.now() >= a.deadline)
      return this.timeout(ws, a);
    if (!parsed.ok)
      return this.send(ws, w.error("roster_invalid", { id, detail: parsed.code }));
    const c = parsed.value.roster.membership.change;
    if (c.type !== "remove" || c.enrollmentId !== a.cleanup.target.id || parsed.value.roster.signedBy !== a.cleanup.key)
      return this.send(ws, w.error("roster_invalid", { id, detail: "invalid" }));
    const r = accept(this.stored(), [parsed.value]);
    if (!r.ok)
      return this.send(ws, w.error(r.code === "prev_mismatch" ? "roster_conflict" : "roster_invalid", { id, detail: r.code }));
    if (!this.timely(r.value.added))
      return this.send(ws, w.error("roster_invalid", { id, detail: "invalid" }));
    this.commitVersions(r.value.added, r.value.head);
    this.announce(r.value.added, r.value.removed);
    this.send(ws, w.ok(id));
  }

  // ---- Small helpers ---------------------------------------------------------------------

  send(ws: Sock, text: string): void {
    try {
      ws.send(text);
    } catch {
      // A socket closing under us; its close event does the bookkeeping.
    }
  }

  broadcast(text: string, except?: string): void {
    for (const [k, e] of this.index) if (k !== except) this.send(e.ws, text);
  }

  presenceOf(key: string): w.Presence {
    // Online is the current socket's, and so is foreground: both end with that socket (section 17).
    const e = this.index.get(key);
    const a = e ? attachment(e.ws) : null;
    if (e && a?.p === "auth" && !a.closing && a.gen === e.gen) {
      const p: w.Presence = { signKey: key, online: true, lastSeen: a.at ?? null, lastReason: null };
      if (a.fg !== undefined && this.isMobile(key)) p.foregroundUntil = a.fg;
      return p;
    }
    const r = this.#seen.get(key);
    return { signKey: key, online: false, lastSeen: r?.lastSeen ?? null, lastReason: r?.lastReason ?? null };
  }

  /** The caps of `challenge` and `welcome` (section 7). */
  caps(): string[] {
    return this.cfg.pushGatewayUrl ? [CAP_FOREGROUND, CAP_PUSH] : [CAP_FOREGROUND];
  }

  nowSec(): number {
    return Math.floor(this.host.now() / 1000);
  }

  /** A terminal transition for `key`'s socket of generation `gen`; nothing unless that is the key's current socket. */
  terminal(key: string, gen: number, reason: string): void {
    if (this.index.get(key)?.gen !== gen) return;
    this.index.delete(key);
    this.saw(key, reason);
    this.broadcast(w.presenceFrame(this.presenceOf(key)), key);
  }

  /**
   * Records that `key`'s socket ended now, for `reason`. Stored at once, except a drop that
   * follows a stored drop within DROPPED_WRITE_EVERY_S: a device in a reconnect loop then keeps
   * its older `lastSeen` across a wake.
   */
  saw(key: string, reason: string): void {
    const now = this.nowSec();
    const rec: PresenceRecord = { lastSeen: now, lastReason: reason };
    this.#seen.set(key, rec);
    const saved = this.#seenSaved.get(key);
    if (saved && reason === DROPPED && saved.lastReason === DROPPED && now - (saved.lastSeen ?? 0) < DROPPED_WRITE_EVERY_S) return;
    this.kv.put(`presence:${key}`, rec);
    this.#seenSaved.set(key, rec);
  }

  /** Closes `ws` with `code`. An authenticated socket without a goodbye counts as dropped. */
  closeSocket(ws: S, a: Attachment, code: number): void {
    this.dropQueue(ws);
    try {
      ws.close(code, "");
    } catch {
      // already closing
    }
    if (a.p === "auth") {
      const reason = this.goneReason(ws, a);
      if (reason) this.terminal(a.key, a.gen, reason);
      if (this.index.get(a.key)?.gen === a.gen) this.index.delete(a.key);
      this.foldQuota(ws, a);
    } else if (a.p === "pre") {
      if (a.m.chunks > 0) dropStage(this.kv, a.cid);
    }
    this.#pendingBye.delete(ws);
    a.closing = true;
    ws.serializeAttachment(a);
    this.proposals.sweep();
  }

  refuse(ws: S, a: Attachment, code: w.ErrorCode, close: number, extra: { detail?: string } = {}): void {
    this.send(ws, w.error(code, extra));
    this.closeSocket(ws, a, close);
  }

  stillPre(ws: S, cid: string): PreAuth | null {
    const a = attachment(ws);
    return ws.readyState === OPEN && a?.p === "pre" && !a.closing && a.cid === cid ? a : null;
  }

  // ---- Events ----------------------------------------------------------------------------

  /** A new socket for `ringId`: challenge it. */
  open(ws: S, ringId: string, origin: string): void {
    this.init();
    // The object's Ring is its stored chain's. An object without a chain stores nothing: a
    // socket that never authenticates costs no write.
    const ring = this.#head?.roster.ringId;
    if (ring !== undefined && ring !== ringId) throw new Error(`object of ring ${ring} asked to serve ${ringId}`);
    const a: PreAuth = {
      p: "pre",
      nonce: encode(this.host.random(32)),
      deadline: this.host.now() + this.cfg.authTimeoutMs,
      cid: encode(this.host.random(16)),
      origin,
      ring: ringId,
      m: emptyManifest(),
    };
    ws.serializeAttachment(a);
    this.send(ws, w.challenge(a.nonce, this.#head?.version ?? 0, this.caps()));
    this.reschedule();
  }

  /** The socket closed or failed (webSocketClose / webSocketError). */
  closed(ws: S): void {
    this.init();
    this.dropQueue(ws);
    const a = attachment(ws);
    if (!a) return;
    let folded = false;
    if (a.p === "auth") {
      // A close that woke the object: init() saw the socket closed already and left it out.
      // A socket not marked closing was its key's current one, unless a newer one is there.
      if (!a.closing && (this.index.get(a.key)?.gen ?? -1) < a.gen) this.index.set(a.key, { ws, gen: a.gen });
      const reason = this.goneReason(ws, a);
      if (reason) this.terminal(a.key, a.gen, reason);
      if (this.index.get(a.key)?.gen === a.gen) this.index.delete(a.key);
      folded = this.foldQuota(ws, a);
    } else if (a.p === "pre") {
      if (a.m.chunks > 0) dropStage(this.kv, a.cid);
    }
    this.#pendingBye.delete(ws);
    if (!a.closing || folded) {
      a.closing = true;
      try {
        ws.serializeAttachment(a);
      } catch {
        // a socket that is gone may refuse a new attachment
      }
    }
    this.proposals.sweep();
  }

  async message(ws: S, data: string | ArrayBuffer, at: number = this.host.now()): Promise<void> {
    const a = attachment(ws);
    if (!a) return;
    if (a.closing) return this.lateFrame(ws, a, data);
    if (a.p === "proposal") {
      const g = this.proposals.get(a.grant);
      if (!g || !this.proposals.valid(g)) { if (g) this.proposals.drop(g); return this.closeSocket(ws,a,CLOSE.REFUSED); }
    }
    if (typeof data !== "string") return this.refuse(ws, a, "unsupported", CLOSE.BAD_REQUEST);
    if (a.p === "pre" && this.host.now() >= a.deadline) return this.timeout(ws, a);
    // A foreground Mobile's lease counts from its last frame (section 17).
    if (a.p === "auth" && a.fg !== undefined && at > (a.act ?? 0)) {
      a.act = at;
      ws.serializeAttachment(a);
    }
    const decoded = w.decodeClient(data, this.isKey);
    // The quota counts authenticated frames past the size cap and the parse, except the exact
    // ping (auto-answered, it never gets here) and `bye` (always honoured).
    if (
      (a.p === "auth" || a.p === "proposal") &&
      data !== PING &&
      !(decoded.ok && decoded.frame.t === "bye") &&
      !(!decoded.ok && (decoded.error === "too_large" || decoded.error === "malformed")) &&
      !this.quotaAllows(ws, a, decoded)
    ) {
      return;
    }
    if (!decoded.ok) {
      if (decoded.error === "too_large") return this.refuse(ws, a, "too_large", CLOSE.TOO_LARGE);
      if (decoded.error === "malformed") return this.refuse(ws, a, "bad_request", CLOSE.BAD_REQUEST);
      if (a.p !== "auth") return this.refuse(ws, a, "bad_request", CLOSE.BAD_REQUEST);
      return this.send(ws, w.error("bad_request"));
    }
    const f = decoded.frame;
    if (a.p === "proposal") {
      this.flushQuota();
      if (f.t === "proposal.get") return this.proposals.page(ws, a, f.cursor);
      if (f.t === "ping") return this.send(ws, PONG);
      return this.refuse(ws, a, "bad_request", CLOSE.BAD_REQUEST);
    }
    if (f.t === "ping") return this.send(ws, PONG);
    if (a.p === "pre") return this.pre(ws, a, f);
    return this.authed(ws, a, f, at);
  }

  /** The alarm or the timer: auth deadlines, stale staged chunks, proposals, foreground leases. */
  alarm(): void {
    this.init();
    this.#alarmAt = null;
    this.#timerAt = null;
    const now = this.host.now();
    for (const ws of this.host.sockets()) {
      const a = attachment(ws);
      if (a?.p === "pre" && !a.closing && a.deadline <= now) this.timeout(ws, a);
    }
    this.proposals.sweep();
    this.sweepLeases();
    this.reschedule();
  }

  timeout(ws: S, a: PreAuth): void {
    this.refuse(ws, a, "auth_timeout", CLOSE.AUTH_TIMEOUT);
  }

  /**
   * Asks the host to call alarm() at the next auth deadline, stage or proposal expiry or
   * lease check; nothing when none is due or an earlier call is already pending.
   */
  reschedule(): void {
    const now = this.host.now();
    const ttl = this.cfg.authTimeoutMs + STAGE_MARGIN_MS;
    // Sockets before auth: short, and gone with their sockets, so a timer will do.
    let soon = Infinity;
    for (const ws of this.host.sockets()) {
      const a = attachment(ws);
      if (a?.p === "pre" && !a.closing) soon = Math.min(soon, a.deadline);
    }
    for (const at of sweepStage(this.kv, now, ttl)) soon = Math.min(soon, at + ttl);
    // What must happen even if the instance is gone by then: the storage alarm.
    let next = Infinity;
    for (const deadline of this.proposals.sweep()) next = Math.min(next, deadline);
    for (const [, e] of this.leases()) next = Math.min(next, this.leaseCheckAt(e.ws, e.a, now));
    if (!this.host.setTimer) next = Math.min(next, soon);
    else if (soon !== Infinity) {
      soon = Math.max(soon, now);
      if (!(this.#timerAt !== null && this.#timerAt <= soon && this.#timerAt > now)) {
        this.#timerAt = soon;
        this.host.setTimer(soon);
      }
    }
    if (next === Infinity) return;
    next = Math.max(next, now);
    if (this.#alarmAt !== null && this.#alarmAt <= next && this.#alarmAt > now) return;
    this.#alarmAt = next;
    this.host.setAlarm(next);
  }

  // ---- Quota (section 14) ----------------------------------------------------------------

  /** Today's counter: from storage and the open sockets' attachments on first use and at midnight UTC. */
  quota(): { day: string; base: number; open: number; lost: number; saved: QuotaRecord } {
    const day = utcDay(this.host.now());
    if (this.#quota?.day !== day) {
      for (const [k] of [...this.kv.list({ prefix: "quota:" })]) if (k !== `quota:${day}`) this.kv.delete(k);
      const saved = this.kv.get<QuotaRecord>(`quota:${day}`) ?? { base: 0, total: 0 };
      let open = 0;
      this.#counted = new WeakMap();
      for (const ws of this.host.sockets()) {
        const a = attachment(ws);
        if (a?.p !== "auth" || a.closing || a.qd !== day || !a.qn || this.#folded.has(ws)) continue;
        open += a.qn;
        this.#counted.set(ws, a.qn);
      }
      // The part of the stored total that no socket here accounts for: its sockets are gone
      // (a restart), so it counts as closed. If one of them turns up after all (its close
      // woke the object before sockets() listed it), foldQuota() takes its share back out.
      const lost = Math.max(0, saved.total - saved.base - open);
      this.#quota = { day, base: saved.base + lost, open, lost, saved };
    }
    return this.#quota;
  }

  quotaAllows(ws: S, a: Authed | ProposalReader | PreAuth, decoded: w.Decoded): boolean {
    const limit = this.cfg.quota;
    if (limit === null) return true;
    const q = this.quota();
    if (q.base + q.open < limit) {
      if (a.p === "auth") {
        // An authenticated socket's frames are counted in its attachment: no storage write.
        if (a.qd !== q.day) {
          a.qd = q.day;
          a.qn = 0;
        }
        a.qn = (a.qn ?? 0) + 1;
        q.open++;
        this.#counted.set(ws, a.qn);
        if (q.base + q.open - q.saved.total >= QUOTA_CHECKPOINT_EVERY) this.flushQuota();
      } else {
        q.base++;
        if (q.base - q.saved.base >= QUOTA_WRITE_EVERY) this.flushQuota();
      }
      delete a.qr;
      ws.serializeAttachment(a);
      return true;
    }
    const extra: { id?: number; to?: string } = {};
    if (decoded.ok) {
      const f = decoded.frame;
      if (f.t === "env") extra.to = f.to;
      else if (f.t === "roster.put" || f.t === "roster.get" || f.t === "entitlement.put" || f.t === "push" || f.t === "proposal.create" || f.t === "proposal.cancel") extra.id = f.id;
    }
    this.send(ws, w.error("quota", extra));
    a.qr = (a.qr ?? 0) + 1;
    ws.serializeAttachment(a);
    if (a.qr >= QUOTA_REFUSALS_BEFORE_CLOSE) this.closeSocket(ws, a, CLOSE.QUOTA);
    return false;
  }

  /**
   * A closing socket's counted frames move to the stored counter, once; the caller stores the
   * attachment. True if the attachment changed. The socket may be missing from sockets()
   * already (its close woke the object): what it contributed to `open` is what is taken out.
   */
  foldQuota(ws: S, a: Authed): boolean {
    if (this.cfg.quota === null || !a.qn) return false;
    const q = this.quota();
    if (!this.#folded.has(ws)) {
      this.#folded.add(ws);
      if (a.qd === q.day) {
        const counted = this.#counted.get(ws);
        if (counted === undefined) {
          const again = Math.min(q.lost, a.qn);
          q.lost -= again;
          q.base -= again;
        }
        q.open -= counted ?? 0;
        q.base += a.qn;
      }
      this.#counted.delete(ws);
      if (q.base - q.saved.base >= QUOTA_WRITE_EVERY) this.flushQuota();
    }
    a.qn = 0;
    return true;
  }

  flushQuota(): void {
    const q = this.#quota;
    if (!q) return;
    const total = q.base + q.open;
    if (q.base === q.saved.base && total === q.saved.total) return;
    q.saved = { base: q.base, total };
    this.kv.put<QuotaRecord>(`quota:${q.day}`, q.saved);
  }

  // ---- Before auth (section 7) -----------------------------------------------------------

  async pre(ws: S, a: PreAuth, f: w.ClientFrame): Promise<void> {
    if (f.t === "proposal.read" && !a.cleanup) return this.proposals.read(ws,a,f);
    if (f.t === "leave.sync") return this.leaveSync(ws,a,f);
    if (f.t === "leave.put" && a.cleanup) return this.leavePut(ws,a,f.id,f.roster);
    if (a.cleanup) return this.refuse(ws,a,"bad_request",CLOSE.BAD_REQUEST);
    if (f.t === "auth.chain") return this.stage(ws, a, f.rosters);
    if (f.t === "auth") return this.auth(ws, a, f.signKey, f.sig);
    return this.refuse(ws, a, "bad_request", CLOSE.BAD_REQUEST);
  }

  refuseRoster(ws: S, a: Attachment, code: RosterCode | "invalid"): void {
    this.refuse(ws, a, "roster_invalid", CLOSE.REFUSED, { detail: code });
  }

  async stage(ws: S, a0: PreAuth, rosters: string[]): Promise<void> {
    if (rosters.length === 0) return this.refuse(ws, a0, "bad_request", CLOSE.BAD_REQUEST);
    // The candidate's caps first, from sizes alone: an over-cap frame is never parsed.
    const chunks = chunkTokens(rosters);
    if (!addFrame(a0.m, rosters, chunks, this.limits)) return this.refuseRoster(ws, a0, "too_large");
    // Then each token, so a bad candidate fails early.
    const parsed = await parseRosters(rosters, this.verifierFor(ws), this.parseOptions(ws));
    const a = this.stillPre(ws, a0.cid);
    if (!a) return;
    if (this.host.now() >= a.deadline) return this.timeout(ws, a);
    if (!parsed.ok) return this.refuseRoster(ws, a, parsed.code);
    const m = addFrame(a.m, rosters, chunks, this.limits);
    if (!m) return this.refuseRoster(ws, a, "too_large");
    storeChunks(this.kv, a.cid, a.m.chunks, chunks, this.host.now());
    a.m = m;
    ws.serializeAttachment(a);
    this.reschedule();
  }

  async auth(ws: S, a0: PreAuth, signKey: string, sig: Uint8Array<ArrayBuffer>): Promise<void> {
    const ring = a0.ring;
    // Reconstruct the candidate (its keys are deleted whatever the outcome) and do all the
    // crypto before anything is decided.
    const tokens = a0.m.chunks > 0 ? takeStage(this.kv, a0.cid, a0.m) : [];
    const candidate = tokens === null ? null : await parseRosters(tokens, this.verifierFor(ws), this.parseOptions(ws));
    const sigOk = await this.verifierFor(ws)(signKey, w.authMessage(a0.origin, ring, a0.nonce, signKey), sig);
    const a = this.stillPre(ws, a0.cid);
    if (!a) return;
    if (this.host.now() >= a.deadline) return this.timeout(ws, a);
    if (!candidate || !candidate.ok) return this.refuseRoster(ws, a, "invalid");
    const cand = candidate.value;
    // 1. The resulting head.
    let head: SignedRoster;
    let added: SignedRoster[];
    let removed: string[] = [];
    const existed = this.#head !== null;
    if (!existed) {
      if (cand.length === 0) return this.refuse(ws, a, "no_roster", CLOSE.REFUSED);
      const c = fromChain(cand);
      if (!c.ok) return this.refuseRoster(ws, a, c.code);
      if (cand[0]!.roster.ringId !== ring) return this.refuseRoster(ws, a, "ring_mismatch");
      added = cand;
      head = cand[cand.length - 1]!;
    } else {
      const e = extended(this.stored(), cand);
      if (!e.ok) return this.refuseRoster(ws, a, e.code);
      ({ added, head, removed } = e.value);
    }
    if (!this.timely(added)) return this.refuseRoster(ws, a, "invalid");
    // 2. Membership.
    if (!head.member(signKey)) return this.refuse(ws, a, "not_member", CLOSE.REFUSED);
    // 3. Signature.
    if (!sigOk) {
      this.host.log(`relay: bad_signature for ${signKey} in ring ${ring}; this Relay expects the origin ${a.origin} (set RELAY_ORIGIN behind a proxy or tunnel)`);
      return this.refuse(ws, a, "bad_signature", CLOSE.BAD_SIGNATURE);
    }
    // 4. Commit.
    this.commitVersions(added, head);
    if (existed) this.announce(added, removed, signKey);
    // 5. Replace, and the new socket's presence.
    // Nothing is stored for a socket that authenticates: its generation and that it is online
    // are in its attachment. Only a key's first socket ever leaves a record, so that a restart
    // can tell "was connected" from "never connected" (section 8).
    const gen = Math.max(this.host.now(), (this.#gens.get(signKey) ?? 0) + 1);
    this.#gens.set(signKey, gen);
    const old = this.index.get(signKey);
    this.index.set(signKey, { ws, gen });
    if (!this.#seen.has(signKey)) {
      const first: PresenceRecord = { lastSeen: this.nowSec(), lastReason: DROPPED };
      this.kv.put(`presence:${signKey}`, first);
      this.#seen.set(signKey, first);
      this.#seenSaved.set(signKey, first);
    }
    const authed: Authed = { p: "auth", key: signKey, gen, at: this.nowSec() };
    ws.serializeAttachment(authed);
    if (old && old.ws !== ws) {
      const oa = attachment(old.ws);
      this.send(old.ws, w.error("replaced"));
      if (oa) this.closeSocket(old.ws, oa, CLOSE.REPLACED);
    }
    this.broadcast(w.presenceFrame(this.presenceOf(signKey)), signKey);
    // 6. Welcome.
    const now = this.host.now();
    const ent = this.#entitlement;
    const presence = head.roster.members.map((m) => this.presenceOf(m.signKey));
    const limited = !entitled(ent, now, this.cfg.keys);
    this.send(ws, w.welcome(signKey, head.version, presence, welcomeToken(ent, now, this.cfg.keys), limited, this.caps()));
    this.reschedule();
  }

  commitVersions(added: SignedRoster[], head: SignedRoster): void {
    for (const r of added) {
      this.kv.put(`roster:${r.version}`, r.token);
      this.rosters.add(r);
    }
    // An auth that brings nothing new commits nothing.
    if (added.length > 0 || this.#head?.version !== head.version) this.kv.put("head", head.version);
    const before = this.#head;
    this.#head = head;
    this.proposals.sweep();
    if (before) this.dropForegroundOfNonMobiles();
  }

  /** After the chain grew: tell the others, and disconnect members the head dropped. */
  announce(added: SignedRoster[], removed: string[], except?: string): void {
    for (const r of added) this.broadcast(w.rosterFrame(r.token), except);
    this.disconnectRemoved(removed);
  }

  disconnectRemoved(removed: string[]): void {
    for (const k of removed) {
      const e = this.index.get(k);
      if (this.#seen.delete(k)) this.kv.delete(`presence:${k}`);
      this.#seenSaved.delete(k);
      this.index.delete(k);
      if (e) {
        const ea = attachment(e.ws);
        this.send(e.ws, w.error("removed"));
        if (ea) this.closeSocket(e.ws, ea, CLOSE.REMOVED);
      }
    }
  }

  // ---- After auth ------------------------------------------------------------------------

  /** Whether this socket still speaks for a member: its key in the head, its generation current. If not, refuses and closes. */
  stillCurrent(ws: S, a: Authed): boolean {
    const now = attachment(ws);
    if (!now || now.p !== "auth" || now.closing || now.gen !== a.gen || ws.readyState !== OPEN) return false;
    if (!this.#head?.member(a.key)) {
      this.refuse(ws, now, "removed", CLOSE.REMOVED);
      return false;
    }
    if (this.index.get(a.key)?.gen !== a.gen) {
      this.refuse(ws, now, "replaced", CLOSE.REPLACED);
      return false;
    }
    return true;
  }

  async authed(ws: S, a: Authed, f: w.ClientFrame, at: number = this.host.now()): Promise<void> {
    if (!this.stillCurrent(ws,a)) return;
    if ((f.t === "env" || f.t === "roster.put" || f.t === "entitlement.put" || f.t === "state" || f.t === "push") && !this.stillCurrent(ws, a)) return;
    switch (f.t) {
      case "proposal.create": return this.proposals.create(ws,a,f);
      case "proposal.cancel": return this.proposals.cancel(ws,a,f.id,f.grant);
      case "proposal.get": case "proposal.read": return this.send(ws,w.error("bad_request"));
      case "leave.sync": case "leave.put":
        return this.send(ws,w.error("bad_request",{id:f.id}));
      case "env":
        return this.env(ws, a, f.to, f.payload);
      case "bye":
        this.terminal(a.key, a.gen, f.reason);
        a.bye = true;
        ws.serializeAttachment(a);
        this.closeSocket(ws, a, CLOSE.NORMAL);
        return;
      case "roster.put":
        return this.rosterPut(ws, a, f.id, f.roster);
      case "roster.get":
        return this.rosterGet(ws, f.id, f.since);
      case "entitlement.put":
        return this.entitlementPut(ws, a, f.id, f.token);
      case "state":
        return this.state(ws, a, f.foreground, at);
      case "push":
        return this.push(ws, a, f);
      case "unknown":
        return this.send(ws, w.error("unknown_type"));
      case "auth.chain":
      case "auth":
        return this.send(ws, w.error("bad_request"));
      case "ping":
        return;
    }
  }

  env(ws: S, a: Authed, to: string, payload: string): void {
    const bad = w.checkPayload(payload);
    if (bad) return this.send(ws, w.error(bad, { to }));
    if (to === a.key) return this.send(ws, w.error("bad_request", { to }));
    if (!entitled(this.#entitlement, this.host.now(), this.cfg.keys)) return this.send(ws, w.error("entitlement_required", { to }));
    if (!this.#head?.member(to)) return this.send(ws, w.error("unknown_recipient", { to }));
    const r = this.index.get(to);
    if (!r || r.ws.readyState !== OPEN) return this.send(ws, w.error("offline", { to }));
    this.send(r.ws, w.envFrame(a.key, payload));
  }

  async rosterPut(ws: S, a: Authed, id: number, token: string): Promise<void> {
    const parsed = await parseRoster(token, this.verifierFor(ws), this.parseOptions(ws));
    if (!parsed.ok) return this.send(ws, w.error("roster_invalid", { id, detail: parsed.code }));
    // The head may have moved while the signature was checked.
    if (!this.stillCurrent(ws, a)) return;
    const head = this.#head!;
    if (head.token === token) return this.send(ws, w.ok(id));
    const r = accept(this.stored(), [parsed.value]);
    if (!r.ok) {
      const code = r.code === "stale" ? "roster_stale" : r.code === "prev_mismatch" ? "roster_conflict" : "roster_invalid";
      return this.send(ws, w.error(code, { id, detail: r.code }));
    }
    if (!this.timely(r.value.added)) return this.send(ws, w.error("roster_conflict", { id, detail: "invalid" }));
    this.commitVersions(r.value.added, r.value.head);
    for (const v of r.value.added) this.broadcast(w.rosterFrame(v.token));
    this.send(ws, w.ok(id));
    this.disconnectRemoved(r.value.removed);
  }

  rosterGet(ws: S, id: number, since: number): void {
    const headV = this.#head?.version ?? 0;
    const out: string[] = [];
    // The frame's exact length: the empty frame, then per token its quoted bytes and, after
    // the first, a comma. Tokens are ASCII b64u, which JSON does not escape.
    // A token that is not the head's must fit with "more":true (the frame ends there or goes
    // on), the head's with "more":false (the frame ends with it).
    const base = { more: utf8Len(w.rosterChain(id, [], true)), last: utf8Len(w.rosterChain(id, [], false)) };
    let body = 0;
    let v = since + 1;
    for (; v <= headV; v++) {
      const t = this.kv.get<string>(`roster:${v}`)!;
      const add = utf8Len(t) + 2 + (out.length > 0 ? 1 : 0);
      const limit = MAX_FRAME - (v === headV ? base.last : base.more);
      if (out.length > 0 && body + add > limit) break;
      body += add;
      out.push(t);
    }
    this.send(ws, w.rosterChain(id, out, v <= headV));
  }

  async entitlementPut(ws: S, a: Authed, id: number, token: string): Promise<void> {
    const ring = this.#head!.roster.ringId;
    const r = await this.slot(ws, () => checkPut(token, ring, this.host.now(), this.cfg.keys));
    if (!r.ok) return this.send(ws, w.error("entitlement_invalid", { id, ...(r.detail ? { detail: r.detail } : {}) }));
    if (!this.stillCurrent(ws, a)) return;
    // Section 12: from here to the write there is no await, so of two puts the Durable Object
    // decides one after the other (atomic per Ring). One decision time for the put token's
    // expiry, the stored token's validity and the limit.
    const at = this.host.now();
    const d = decidePut(this.kv.get<StoredEntitlement>("entitlement"), r.stored, at, this.cfg.keys);
    if (d === "expired") return this.send(ws, w.error("entitlement_invalid", { id, detail: "expired" }));
    // A kept slot: acknowledged, nothing stored or broadcast.
    if (d === "keep") return this.send(ws, w.ok(id));
    this.kv.put("entitlement", r.stored);
    this.#entitlement = r.stored;
    // Every socket of the Ring routes (or not) by the stored token from now on.
    const limited = !entitled(r.stored, at, this.cfg.keys);
    this.broadcast(w.entitlementFrame(token, limited));
    this.send(ws, w.ok(id));
  }

  // ---- Foreground (section 17) -----------------------------------------------------------

  /** The authenticated, current sockets whose Mobile said it is in the foreground. */
  *leases(): Iterable<[string, { ws: S; a: Authed & { fg: number } }]> {
    for (const [key, e] of this.index) {
      const a = attachment(e.ws);
      if (a?.p === "auth" && !a.closing && a.gen === e.gen && a.fg !== undefined && e.ws.readyState === OPEN && this.isMobile(key)) yield [key, { ws: e.ws, a: a as Authed & { fg: number } }];
    }
  }

  /** Whether `key`'s role in the committed head is `mobile`: only a Mobile is ever foreground. */
  isMobile(key: string): boolean {
    return this.#head?.member(key)?.role === "mobile";
  }

  /**
   * After the head changed: a member whose role is no longer `mobile` stops being foreground at
   * once (its presence was already sent without the flag), and the others hear of it.
   */
  dropForegroundOfNonMobiles(): void {
    for (const [key, e] of this.index) {
      const a = attachment(e.ws);
      if (a?.p !== "auth" || a.fg === undefined || this.isMobile(key)) continue;
      delete a.fg;
      delete a.act;
      e.ws.serializeAttachment(a);
      // A member the head dropped is disconnected right after; the others hear of that instead.
      if (!a.closing && a.gen === e.gen && this.#head?.member(key)) this.broadcast(w.presenceFrame(this.presenceOf(key)), key);
    }
  }

  /** When `ws`'s lease runs out, counted from its last message or auto-answered ping. */
  liveUntil(ws: S, a: Authed): number {
    const ping = this.host.autoResponseAt?.(ws) ?? 0;
    return Math.max(a.act ?? 0, this.#received.get(ws) ?? 0, ping) + this.cfg.foregroundLeaseMs;
  }

  /** How long before a lease runs out the Relay renews it (25 s; a third of a shorter test lease). */
  get renewBeforeMs(): number {
    return Math.min(FOREGROUND_RENEW_BEFORE_MS, Math.floor(this.cfg.foregroundLeaseMs / 3));
  }

  /** Whether any Mobile of the Ring is in the foreground now, its lease running. */
  anyForeground(): boolean {
    const now = this.host.now();
    for (const [, e] of this.leases()) if (this.liveUntil(e.ws, e.a) > now) return true;
    return false;
  }

  /** Renews leases close to running out whose socket was active since, and clears those that ran out; each change is broadcast. */
  sweepLeases(): void {
    const now = this.host.now();
    for (const [key, e] of [...this.leases()]) {
      const live = this.liveUntil(e.ws, e.a);
      if (live <= now) {
        delete (e.a as Authed).fg;
        delete e.a.act;
      } else if (live > e.a.fg && e.a.fg - now <= this.renewBeforeMs) {
        e.a.fg = live;
      } else continue;
      e.ws.serializeAttachment(e.a);
      this.broadcast(w.presenceFrame(this.presenceOf(key)), key);
    }
  }

  /** When the alarm must look at `ws`'s lease next: its renewal point, or, while no activity is known since, a few times until it runs out. */
  leaseCheckAt(ws: S, a: Authed & { fg: number }, now: number): number {
    const renewAt = a.fg - this.renewBeforeMs;
    if (renewAt > now) return renewAt;
    const live = this.liveUntil(ws, a);
    if (live > a.fg) return now;
    return Math.min(live, now + Math.max(50, Math.floor(this.renewBeforeMs / 5)));
  }

  state(ws: S, a: Authed, foreground: boolean, at: number = this.host.now()): void {
    if (this.#head?.member(a.key)?.role !== "mobile") return this.send(ws, w.error("bad_request", { detail: "state" }));
    if ((a.fg !== undefined) === foreground) return;
    if (foreground) {
      a.act = Math.max(at, a.act ?? 0);
      a.fg = this.liveUntil(ws, a);
    } else {
      delete a.fg;
      delete a.act;
    }
    ws.serializeAttachment(a);
    this.broadcast(w.presenceFrame(this.presenceOf(a.key)), a.key);
    this.reschedule();
  }

  // ---- Push (section 18) -----------------------------------------------------------------

  push(ws: S, a: Authed, f: { id: number; blob: string; sealedPayload: string; collapseId: string }): void {
    const id = f.id;
    const failed = (detail: string) => this.send(ws, w.error("push_failed", { id, detail }));
    if (this.#head?.member(a.key)?.role !== "daemon") return failed("role");
    if (!w.blobWellFormed(f.blob) || !w.sealedWellFormed(f.sealedPayload) || !w.collapseIdWellFormed(f.collapseId)) return this.send(ws, w.error("bad_request", { id }));
    if (this.anyForeground()) return failed("foreground");
    const gateway = this.cfg.pushGatewayUrl;
    if (!gateway) return failed("unavailable");
    if (this.#pushes >= PUSH_MAX_IN_FLIGHT) return failed("busy");
    this.#pushes++;
    // Forwarded off the socket's queue, so its later frames need not wait for the gateway.
    const body = JSON.stringify({ blob: f.blob, sealedPayload: f.sealedPayload, collapseId: f.collapseId });
    const done = this.forward(gateway, body)
      .then((detail) => {
        const now = attachment(ws);
        // The answer goes to the sending socket only while it is still open.
        if (ws.readyState !== OPEN || !now || now.closing || now.p !== "auth" || now.gen !== a.gen) return;
        this.send(ws, detail === null ? w.ok(id) : w.error("push_failed", { id, detail }));
      })
      .finally(() => this.#pushes--);
    this.host.waitUntil?.(done);
  }

  /** `POST {gateway}/v1/push` with a 15 s deadline: null on 200, else the `push_failed` detail. */
  async forward(gateway: string, body: string): Promise<string | null> {
    const fetcher = this.host.fetch ?? ((url, init) => fetch(url, init));
    try {
      const res = await fetcher(`${gateway}/v1/push`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body,
        // A redirect is never followed: the push goes to the configured gateway or nowhere.
        redirect: "manual",
        signal: AbortSignal.timeout(PUSH_GATEWAY_TIMEOUT_MS),
      });
      if (res.status === 200) {
        await res.body?.cancel().catch(() => {});
        return null;
      }
      if (res.status >= 300 && res.status < 400) {
        await res.body?.cancel().catch(() => {});
        return "gateway";
      }
      let code: unknown;
      try {
        const v = JSON.parse(await res.text()) as unknown;
        if (v && typeof v === "object" && "error" in v) {
          const e = (v as { error: unknown }).error;
          if (e && typeof e === "object" && "code" in e) code = (e as { code: unknown }).code;
        }
      } catch (e) {
        // A body that is no JSON is a refusal without a code; one cut off by the deadline is a network failure.
        if (e instanceof Error && (e.name === "TimeoutError" || e.name === "AbortError")) return "unreachable";
      }
      return w.gatewayDetail(code);
    } catch {
      return "unreachable";
    }
  }
}

export { decodeArray };
