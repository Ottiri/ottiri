// The pairing pipe (RELAY.md section 16) with fake sockets and a fake clock: the frame rules,
// client address buckets and prefixes, the rate window, the slot ledger and one slot's lifecycle,
// including what the contract suite cannot reach quickly (tombstones, a late alarm).

import { describe, expect, it } from "vitest";
import { encode } from "../../src/b64.ts";
import { MemoryKv } from "../../src/kv.ts";
import {
  addressBucket,
  addressPrefix,
  clientAddress,
  decodePairClient,
  MAX_PAIR_MSGS,
  PAIR_PEER,
  PAIR_TOMBSTONE_MS,
  PAIR_WAIT,
  type PairOpen,
  type Reserved,
  COMMIT_MARGIN_MS,
  PairCore,
  PROVISIONAL_MS,
  type PairSock,
  pairMsg,
  rateSweep,
  rateTake,
  SlotLedger,
  slotOfPath,
  type Terms,
  UNKNOWN_BUCKET,
} from "../../src/pair.ts";
import { CLOSE, PONG } from "../../src/wire.ts";

const SLOT = "A".repeat(42) + "_";
const P = "203.0.113.0/24";

class FakeSock implements PairSock {
  readyState = 1;
  sent: string[] = [];
  closedWith: number | null = null;
  #att: unknown = null;
  onSend: ((m: string) => void) | null = null;
  send(m: string): void {
    if (this.readyState !== 1) throw new Error("not open");
    this.sent.push(m);
    this.onSend?.(m);
  }
  close(code?: number): void {
    this.closedWith = code ?? 1000;
    this.readyState = 2;
  }
  serializeAttachment(v: unknown): void {
    this.#att = structuredClone(v);
  }
  deserializeAttachment(): unknown {
    return structuredClone(this.#att);
  }
  last(): Record<string, unknown> {
    return JSON.parse(this.sent[this.sent.length - 1]!);
  }
}


/** The slot ledger's side, for Worlds wired to a real SlotLedger (Net). */
type LedgerSide = {
  commit(slot: string, gen: string, terms: Terms): string;
  renew(slot: string, staleGen: string, prefix: string): Reserved;
  release(slot: string, gen: string): void;
};

class World {
  kv = new MemoryKv();
  /** The sockets the object holds (getWebSockets()). */
  socks: FakeSock[] = [];
  clock = 1_767_225_600_000;
  alarms: number[] = [];
  released: [string, string][] = [];
  commits: [string, string, Terms][] = [];
  #ids = 0;
  core: PairCore<FakeSock>;
  constructor(ttlMs = 600_000, ledger?: LedgerSide) {
    this.core = new PairCore<FakeSock>(
      {
        kv: this.kv,
        sockets: () => this.socks,
        setAlarm: (at) => this.alarms.push(at),
        now: () => this.clock,
        newId: () => `s${this.#ids++}`,
        commit: async (slot, gen, terms) => {
          this.commits.push([slot, gen, terms]);
          return ledger?.commit(slot, gen, terms);
        },
        renew: async (slot, staleGen, prefix) => ledger?.renew(slot, staleGen, prefix) ?? { ok: true, gen: staleGen, prefix, fresh: false, alarmAt: null },
        release: async (slot, gen) => {
          this.released.push([slot, gen]);
          ledger?.release(slot, gen);
        },
      },
      { ttlMs, tombMs: PAIR_TOMBSTONE_MS },
    );
  }
  /** An open as PairSlot.fetch runs it; null: refused with 503. */
  async openAs(o: PairOpen): Promise<FakeSock | null> {
    const ws = new FakeSock();
    const ok = await this.core.open(o, {
      accept: () => {
        this.socks.push(ws);
        return ws;
      },
      refuse: (code, close) => {
        ws.send(JSON.stringify({ t: "error", code }));
        ws.close(close);
      },
    });
    return ok ? ws : null;
  }
  /** An open with a fresh reservation of generation `gen`. */
  async open(gen = "g1", prefix = P): Promise<FakeSock> {
    return (await this.openAs({ slot: SLOT, gen, prefix, fresh: true }))!;
  }
  /** The client closes `ws`: the close event arrives and the runtime lets the socket go. */
  drop(ws: FakeSock): void {
    ws.readyState = 3;
    void this.core.closed(ws);
    this.socks = this.socks.filter((s) => s !== ws);
  }
  /** The close handshake of a socket the Relay closed finishes now. */
  finish(ws: FakeSock): void {
    this.drop(ws);
  }
  /** The ledger terms last committed. */
  last(): Terms {
    return this.commits[this.commits.length - 1]![2];
  }
}

/** One slot ledger and the slots' objects, with the Worker's part of an open (reserve, cancel). */
class Net {
  ledger: SlotLedger;
  clock = 1_767_225_600_000;
  worlds = new Map<string, World>();
  constructor(
    readonly maxAll: number,
    readonly maxPrefix: number,
    readonly ttlMs = 600_000,
  ) {
    let n = 0;
    this.ledger = new SlotLedger(new MemoryKv(), () => `n${n++}`);
  }
  world(slot: string): World {
    let w = this.worlds.get(slot);
    if (!w) {
      const l = this.ledger;
      w = new World(this.ttlMs, {
        commit: (s, g, t) => l.commit(s, g, this.clock, t, this.maxPrefix).prefix,
        renew: (s, g, p) => l.renew(s, g, p, this.clock, this.maxAll, this.maxPrefix),
        release: (s, g) => l.release(s, g),
      });
      w.clock = this.clock;
      this.worlds.set(slot, w);
    }
    return w;
  }
  tick(ms: number): void {
    this.clock += ms;
    for (const w of this.worlds.values()) w.clock = this.clock;
  }
  /** The Worker's reservation, before the open reaches the object. */
  reserve(slot: string, prefix: string): Reserved {
    return this.ledger.reserve(slot, prefix, this.clock, this.maxAll, this.maxPrefix);
  }
  /** The open reaches the object; null: 503 (from the ledger or the object). */
  async reach(slot: string, r: Reserved): Promise<FakeSock | null> {
    if (!r.ok) return null;
    const ws = await this.world(slot).openAs({ slot, gen: r.gen, prefix: r.prefix, fresh: r.fresh });
    if (!ws && r.fresh) this.ledger.cancel(slot, r.gen);
    return ws;
  }
  open(slot: string, prefix: string): Promise<FakeSock | null> {
    return this.reach(slot, this.reserve(slot, prefix));
  }
}

const msg = (bytes: Uint8Array) => JSON.stringify({ t: "pair.msg", payload: encode(bytes) });

describe("pairing pipe frames", () => {
  it("routes slots by path suffix", () => {
    expect(slotOfPath(`/v1/pair/${SLOT}`)).toBe(SLOT);
    expect(slotOfPath(`/base/x/v1/pair/${SLOT}`)).toBe(SLOT);
    for (const bad of [`/v1/pair/${SLOT}x`, `/v1/pair/${SLOT.slice(1)}`, `/v1/pair/${SLOT.slice(1)}=`, `/v1/pair/${SLOT}/`, `/v1/pairs/${SLOT}`, "/v1/pair/"]) {
      expect(slotOfPath(bad), bad).toBeNull();
    }
  });

  it("decodes as decode_pair_client does", () => {
    expect(decodePairClient('{"t":"ping"}')).toEqual({ ok: true, frame: { t: "ping" } });
    expect(decodePairClient('{"t": "ping", "x": 1}')).toEqual({ ok: true, frame: { t: "ping" } });
    const p = encode(new Uint8Array(8192).fill(7));
    expect(decodePairClient(JSON.stringify({ t: "pair.msg", payload: p }))).toEqual({ ok: true, frame: { t: "pair.msg", payload: p } });
    const bad = { ok: false, code: "bad_request", close: CLOSE.BAD_REQUEST };
    for (const f of [
      msg(new Uint8Array(8193)),
      '{"t":"pair.msg","payload":"AB"}', // non-zero trailing bits
      '{"t":"pair.msg","payload":"A"}',
      '{"t":"pair.msg","payload":"AA=="}',
      '{"t":"pair.msg"}',
      '{"t":"pair.msg","payload":1}',
      '{"t":"env","to":"x","payload":""}',
      '{"t":"ping","t":"ping"}',
      "[]",
      "not json",
      '{"t":1}',
    ]) {
      expect(decodePairClient(f), f).toEqual(bad);
    }
    expect(decodePairClient(JSON.stringify({ t: "ping", pad: "x".repeat(17 * 1024) }))).toEqual({ ok: false, code: "too_large", close: CLOSE.TOO_LARGE });
    // The cap counts UTF-8 bytes: 6000 three-byte characters are over 16 KiB.
    expect(decodePairClient(JSON.stringify({ t: "ping", pad: "€".repeat(6000) }))).toMatchObject({ code: "too_large" });
    expect(pairMsg("AAAA")).toBe('{"t":"pair.msg","payload":"AAAA"}');
  });
});

describe("client addresses", () => {
  it("buckets IPv4 as itself and IPv6 by its /64", () => {
    expect(addressBucket("203.0.113.7")).toBe("203.0.113.7");
    expect(addressBucket(" 203.0.113.7 ")).toBe("203.0.113.7");
    expect(addressBucket("2001:db8:1:2:3:4:5:6")).toBe("2001:db8:1:2::/64");
    expect(addressBucket("2001:DB8:1:2::9")).toBe("2001:db8:1:2::/64");
    expect(addressBucket("[2001:db8::1]")).toBe("2001:db8:0:0::/64");
    expect(addressBucket("::ffff:198.51.100.1")).toBe("198.51.100.1");
    expect(addressBucket("[::FFFF:198.51.100.1]")).toBe("198.51.100.1");
    expect(addressBucket("::ffff:c633:6401")).toBe("198.51.100.1");
    expect(addressBucket("::1")).toBe("0:0:0:0::/64");
    for (const bad of [null, undefined, "", "unknown", "256.1.1.1", "1.2.3", "1.2.3.4.5", "01234.1.1.1", "2001:db8::1::2", "1:2:3:4:5:6:7:8:9", "g::1", "1.2.3.4:80", "pair-rate:x", "[1.2.3.4"]) {
      expect(addressBucket(bad), String(bad)).toBe(UNKNOWN_BUCKET);
    }
  });

  it("prefixes IPv4 by its /24 and IPv6 by its /64, an IPv4-mapped address as IPv4", () => {
    expect(addressPrefix("203.0.113.7")).toBe("203.0.113.0/24");
    expect(addressPrefix("203.0.113.250")).toBe("203.0.113.0/24");
    expect(addressPrefix("203.0.114.7")).toBe("203.0.114.0/24");
    expect(addressPrefix("::ffff:203.0.113.9")).toBe("203.0.113.0/24");
    expect(addressPrefix("[::ffff:203.0.113.9]")).toBe("203.0.113.0/24");
    expect(addressPrefix("2001:db8:1:2:aaaa::1")).toBe("2001:db8:1:2::/64");
    expect(addressPrefix("[2001:db8:1:2::ffff]")).toBe("2001:db8:1:2::/64");
    expect(addressPrefix("2001:db8:1:3::1")).toBe("2001:db8:1:3::/64");
    // An address the ::ffff:0:0/96 test does not cover is IPv6.
    expect(addressPrefix("::ffff:0:203.0.113.9")).toBe("0:0:0:0::/64");
    for (const bad of [null, "", "not an address", "1.2.3.4:80", "203.0.113"]) expect(addressPrefix(bad), String(bad)).toBe(UNKNOWN_BUCKET);
  });

  it("takes the first source of section 16 that applies", () => {
    const h = new Headers({ "cf-connecting-ip": "203.0.113.7", "x-forwarded-for": "10.0.0.1, 198.51.100.2" });
    // 1. On Cloudflare, CF-Connecting-IP, also when a proxy header is configured.
    expect(clientAddress(h, true, null)).toBe("203.0.113.7");
    expect(clientAddress(h, true, "x-forwarded-for")).toBe("203.0.113.7");
    // Off Cloudflare a client can send CF-Connecting-IP itself: it is never read there.
    expect(clientAddress(h, false, null)).toBeNull();
    // 2. The configured header's last entry, and nothing else when it is missing.
    expect(clientAddress(h, false, "x-forwarded-for")).toBe("198.51.100.2");
    expect(clientAddress(h, false, "x-real-ip")).toBeNull();
    expect(clientAddress(new Headers({ "x-forwarded-for": "[2001:db8::1]" }), false, "x-forwarded-for")).toBe("[2001:db8::1]");
    // On Cloudflare without CF-Connecting-IP, the configured header is the next source.
    const noCf = new Headers({ "x-real-ip": "198.51.100.3" });
    expect(clientAddress(noCf, true, "x-real-ip")).toBe("198.51.100.3");
    expect(clientAddress(noCf, true, null)).toBeNull();
  });
});

describe("rate window", () => {
  it("admits `limit` opens a minute and forgets them", () => {
    const kv = new MemoryKv();
    const t = 1_000_000;
    for (let i = 0; i < 3; i++) expect(rateTake(kv, t + i, 3).ok).toBe(true);
    expect(rateTake(kv, t + 10, 3)).toEqual({ ok: false, alarmAt: t + 60_000 });
    expect(rateTake(kv, t + 59_999, 3).ok).toBe(false);
    // The first open leaves the window; refusals were not counted.
    expect(rateTake(kv, t + 60_000, 3).ok).toBe(true);
    expect(rateTake(kv, t + 60_000, 3).ok).toBe(false);
    expect(rateSweep(kv, t + 60_000)).toBe(t + 1 + 60_000);
    expect(rateSweep(kv, t + 200_000)).toBeNull();
    expect(kv.m.size).toBe(0);
  });
});


describe("slot ledger", () => {
  const gens = () => {
    let n = 0;
    return () => `g${n++}`;
  };
  const A = "198.51.100.0/24";
  const B = "2001:db8:1:2::/64";
  const terms = (countMs: number, keepMs: number, prefix = A): Terms => ({ prefix, countMs, keepMs });

  it("caps outstanding slots per Relay; a slot already reserved is no new slot", () => {
    const kv = new MemoryKv();
    const l = new SlotLedger(kv, gens());
    const t = 5_000_000;
    expect(l.reserve("a", A, t, 2, 20)).toEqual({ ok: true, gen: "g0", prefix: A, fresh: true, alarmAt: t + PROVISIONAL_MS });
    expect(l.reserve("b", B, t, 2, 20)).toMatchObject({ ok: true, gen: "g1", fresh: true });
    // A shared reservation names the prefix of the open that created the slot.
    expect(l.reserve("a", B, t + 1, 2, 20)).toEqual({ ok: true, gen: "g0", prefix: A, fresh: false, alarmAt: null });
    expect(l.reserve("c", B, t + 2, 2, 20).ok).toBe(false);
    // A refused or shared opener cancelling changes nothing; the fresh one's cancel frees it.
    l.cancel("a", "g9");
    expect(l.reserve("c", B, t + 3, 2, 20).ok).toBe(false);
    l.cancel("b", "g1");
    expect(l.reserve("c", B, t + 4, 2, 20)).toMatchObject({ ok: true, gen: "g2" });
  });

  it("caps outstanding slots per address prefix", () => {
    const l = new SlotLedger(new MemoryKv(), gens());
    const t = 5_000_000;
    for (let i = 0; i < 3; i++) expect(l.reserve(`a${i}`, A, t, 1000, 3).ok).toBe(true);
    expect(l.reserve("a3", A, t, 1000, 3).ok).toBe(false);
    // Another prefix is not affected; a slot outstanding from A is not new from anywhere.
    expect(l.reserve("b0", B, t, 1000, 3).ok).toBe(true);
    expect(l.reserve("a0", B, t, 1000, 3)).toMatchObject({ ok: true, fresh: false });
    expect(l.counts(t, A)).toEqual({ all: 4, mine: 3 });
    // A meeting releases the reservation at once, and the tombstone keeps the slot known.
    l.commit("a0", "g0", t + 10, terms(0, 60_000), 20);
    expect(l.counts(t + 10, A)).toEqual({ all: 3, mine: 2 });
    expect(l.reserve("a3", A, t + 11, 1000, 3)).toMatchObject({ ok: true, fresh: true });
    expect(l.reserve("a4", A, t + 12, 1000, 3).ok).toBe(false);
    expect(l.reserve("a0", A, t + 13, 1000, 3)).toEqual({ ok: true, gen: "g0", prefix: A, fresh: false, alarmAt: null });
  });

  it("counts a committed slot until its expiry and keeps it until its tombstone ends", () => {
    const kv = new MemoryKv();
    const l = new SlotLedger(kv, gens());
    const t = 5_000_000;
    l.reserve("a", A, t, 1, 20);
    // The slot's object, whose clock may differ, says how long it has left.
    expect(l.commit("a", "g0", t + 50, terms(600_000, 660_000), 20)).toEqual({ until: t + 50 + 660_000 + COMMIT_MARGIN_MS, prefix: A });
    expect(l.get("a")).toMatchObject({ gen: "g0", provisional: false, prefix: A });
    // A committed reservation is never cancelled, and outlives the provisional lapse.
    l.cancel("a", "g0");
    expect(l.reserve("b", A, t + PROVISIONAL_MS + 1, 1, 20).ok).toBe(false);
    // At expiry the reservation goes, though the entry stays (a tombstone).
    expect(l.reserve("b", A, t + 50 + 600_000, 1, 20).ok).toBe(true);
    expect(l.reserve("a", A, t + 50 + 600_001, 1, 20)).toMatchObject({ ok: true, gen: "g0", fresh: false });
    // Only the release of its own generation frees it.
    l.release("a", "gX");
    expect(l.get("a")).toBeDefined();
    l.release("a", "g0");
    expect(l.get("a")).toBeUndefined();
  });

  it("lets an aborted open's provisional reservation lapse, and recovers a delayed commit", () => {
    const kv = new MemoryKv();
    const l = new SlotLedger(kv, gens());
    const t = 5_000_000;
    l.reserve("a", A, t, 1, 20);
    // The opener was aborted between reserve and admit: nobody cancels or commits.
    expect(l.reserve("b", A, t + PROVISIONAL_MS - 1, 1, 20).ok).toBe(false);
    expect(l.reserve("b", A, t + PROVISIONAL_MS, 1, 20)).toMatchObject({ ok: true, gen: "g1" });
    // The aborted open reaches the slot after all: its commit is counted again (over the cap,
    // since the state exists either way).
    l.commit("a", "g0", t + PROVISIONAL_MS + 5, terms(60_000, 60_000), 20);
    expect(l.counts(t + PROVISIONAL_MS + 5, A)).toEqual({ all: 2, mine: 2 });
    // A commit for a slot holding a newer provisional generation replaces it.
    l.commit("b", "g7", t + PROVISIONAL_MS + 6, terms(60_000, 60_000, B), 20);
    expect(l.get("b")).toMatchObject({ gen: "g7", provisional: false, prefix: B });
    expect(l.counts(t + PROVISIONAL_MS + 6, A)).toEqual({ all: 2, mine: 1 });
    l.release("b", "g1");
    expect(l.counts(t + PROVISIONAL_MS + 6, A).all).toBe(2);
    expect(l.sweep(t + PROVISIONAL_MS + 5 + 60_000 + COMMIT_MARGIN_MS)).toBe(t + PROVISIONAL_MS + 6 + 60_000 + COMMIT_MARGIN_MS);
    expect(l.sweep(t + 10 * 60_000)).toBeNull();
    expect(kv.m.size).toBe(0);
  });

  it("reads its entries back from storage, also those written before the per-prefix cap", () => {
    const kv = new MemoryKv();
    const t = 5_000_000;
    new SlotLedger(kv, gens()).reserve("a", A, t, 10, 20);
    kv.put("res:old", { gen: "gOld", until: t + 100_000, committed: true });
    const l = new SlotLedger(kv, gens());
    expect(l.get("a")).toMatchObject({ prefix: A, provisional: true });
    expect(l.get("old")).toEqual({ gen: "gOld", prefix: UNKNOWN_BUCKET, countUntil: t + 100_000, until: t + 100_000, provisional: false });
    expect(l.counts(t, UNKNOWN_BUCKET)).toEqual({ all: 2, mine: 1 });
  });
});

describe("one slot", async () => {
  const TTL = 600_000;
  const TOMB = PAIR_TOMBSTONE_MS;

  it("joins two, forwards both ways, answers spaced pings, uses the slot up", async () => {
    const w = new World();
    const first = w.clock;
    const a = (await w.open());
    expect(a.sent).toEqual([PAIR_WAIT]);
    expect(w.alarms).toEqual([first + TTL]);
    // Outstanding until its expiry, kept until the tombstone after it.
    expect(w.commits).toEqual([[SLOT, "g1", { prefix: P, countMs: TTL, keepMs: TTL + TOMB }]]);
    w.clock += 10;
    const b = (await w.open("g1", "198.51.100.0/24"));
    expect(a.sent.slice(1)).toEqual([PAIR_PEER]);
    expect(b.sent).toEqual([PAIR_PEER]);
    // The meeting released the reservation (counted against the first open's prefix); while the
    // sockets are held, the tombstone is kept for as long as they may be.
    expect(w.last()).toEqual({ prefix: P, countMs: 0, keepMs: TTL + 2 * TOMB - 10 });
    w.core.receive(a, msg(new Uint8Array([1, 2])));
    expect(b.last()).toEqual({ t: "pair.msg", payload: encode(new Uint8Array([1, 2])) });
    w.core.receive(b, msg(new Uint8Array(8192)));
    expect(a.last()).toEqual({ t: "pair.msg", payload: encode(new Uint8Array(8192)) });
    w.core.receive(a, '{"t": "ping"}');
    expect(a.sent[a.sent.length - 1]).toBe(PONG);
    // A third socket is refused, and so is any socket after both left.
    const c = (await w.open());
    expect(c.last()).toEqual({ t: "error", code: "pair_busy" });
    expect(c.closedWith).toBe(CLOSE.PAIR_BUSY);
    expect(w.socks.length).toBe(2);
    w.clock += 1000;
    w.drop(a);
    expect(b.closedWith).toBe(CLOSE.NORMAL);
    w.clock += 1000;
    w.finish(b);
    // The tombstone runs from the last socket leaving.
    expect(w.last()).toEqual({ prefix: P, countMs: 0, keepMs: TOMB });
    expect(w.alarms[w.alarms.length - 1]).toBe(w.clock + TOMB);
    expect((await w.open()).closedWith).toBe(CLOSE.PAIR_BUSY);
  });

  it("may be opened again when its only socket left first, and stays outstanding", async () => {
    const w = new World();
    w.drop((await w.open()));
    expect(w.last().countMs).toBe(TTL);
    const a = (await w.open());
    expect(a.sent).toEqual([PAIR_WAIT]);
    expect((await w.open()).sent).toEqual([PAIR_PEER]);
  });

  it("is burnt by a protocol refusal, which the ledger hears before the client", async () => {
    const cases: [string | ArrayBuffer, string, number][] = [
      [msg(new Uint8Array([1])), "bad_request", CLOSE.BAD_REQUEST],
      ["{", "bad_request", CLOSE.BAD_REQUEST],
      [JSON.stringify({ t: "ping", pad: "x".repeat(17 * 1024) }), "too_large", CLOSE.TOO_LARGE],
      [new ArrayBuffer(2), "unsupported", CLOSE.BAD_REQUEST],
    ];
    for (const [frame, code, close] of cases) {
      const w = new World();
      const a = (await w.open());
      let heard = false;
      const commit = w.core.host.commit;
      w.core.host.commit = async (slot, gen, terms) => {
        // The client has heard nothing yet when the ledger hears of the burn.
        expect(a.sent).toEqual([PAIR_WAIT]);
        heard = true;
        return commit(slot, gen, terms);
      };
      const done = w.core.receive(a, frame);
      // Burnt at once: a concurrent open is busy.
      expect((await w.open()).closedWith).toBe(CLOSE.PAIR_BUSY);
      await done;
      w.core.host.commit = commit;
      expect(heard).toBe(true);
      expect(a.last()).toEqual({ t: "error", code });
      expect(a.closedWith).toBe(close);
      expect(w.last()).toMatchObject({ countMs: 0 });
      // Still busy after the socket left, until the tombstone ends.
      w.finish(a);
      expect(w.last()).toEqual({ prefix: P, countMs: 0, keepMs: TOMB });
      w.clock += TOMB - 1;
      expect((await w.open()).closedWith).toBe(CLOSE.PAIR_BUSY);
      w.clock += 1;
      await w.core.alarm();
      expect(w.core.state()).toBeNull();
      expect(w.released).toEqual([[SLOT, "g1"]]);
      expect((await w.open("g2")).sent).toEqual([PAIR_WAIT]);
    }
  });

  it("closes the peer with 1000 on a burn, and keeps it from sending meanwhile", async () => {
    const w = new World();
    const a = (await w.open());
    const b = (await w.open());
    let release!: () => void;
    const gate = new Promise<void>((r) => (release = r));
    w.core.host.commit = () => gate;
    const done = w.core.receive(a, new ArrayBuffer(1));
    // b's message while the ledger is told is not forwarded, and does not burn b.
    void w.core.receive(b, msg(new Uint8Array([1])));
    expect(b.sent).toEqual([PAIR_PEER]);
    release();
    await done;
    expect(a.last()).toEqual({ t: "error", code: "unsupported" });
    expect(a.closedWith).toBe(CLOSE.BAD_REQUEST);
    expect(b.closedWith).toBe(CLOSE.NORMAL);
    expect(b.sent).toEqual([PAIR_PEER]);
  });

  it("propagates a close only to the recorded counterpart", async () => {
    const w = new World();
    const a = (await w.open());
    w.drop(a);
    const c = (await w.open());
    const d = (await w.open());
    expect(d.sent).toEqual([PAIR_PEER]);
    // A late, repeated close event of the replaced socket touches nobody.
    void w.core.closed(a);
    expect([c.closedWith, d.closedWith]).toEqual([null, null]);
    w.core.receive(c, msg(new Uint8Array([5])));
    expect(d.last()).toMatchObject({ t: "pair.msg" });
  });

  it("caps messages, closing the peer with 1000", async () => {
    const w = new World();
    const a = (await w.open());
    const b = (await w.open());
    for (let i = 0; i < MAX_PAIR_MSGS; i++) w.core.receive(a, msg(new Uint8Array([i])));
    expect(b.sent.length).toBe(1 + MAX_PAIR_MSGS);
    // The count is the socket's own: b may still send.
    w.core.receive(b, msg(new Uint8Array([9])));
    await w.core.receive(a, msg(new Uint8Array([9])));
    expect(a.sent.filter((s) => s.includes('"too_many"')).length).toBe(1);
    expect(a.closedWith).toBe(CLOSE.BAD_REQUEST);
    expect(b.closedWith).toBe(CLOSE.NORMAL);
    expect(b.sent.length).toBe(1 + MAX_PAIR_MSGS);
    // Nothing more is handled on a socket the Relay closed.
    const n = a.sent.length;
    w.core.receive(a, '{"t":"ping"}');
    expect(a.sent.length).toBe(n);
  });

  it("expires at its lifetime, releases its reservation, then answers pair_expired for its tombstone", async () => {
    const w = new World(3000);
    const first = w.clock;
    const a = (await w.open());
    w.clock += 2999;
    await w.core.alarm();
    expect(a.closedWith).toBeNull();
    w.clock = first + 3000;
    await w.core.alarm();
    expect(a.last()).toEqual({ t: "error", code: "pair_expired" });
    expect(a.closedWith).toBe(CLOSE.PAIR_EXPIRED);
    expect(w.last()).toEqual({ prefix: P, countMs: 0, keepMs: TOMB });
    expect(w.alarms[w.alarms.length - 1]).toBe(first + 3000 + TOMB);
    w.finish(a);
    // A refused open commits the generation the object holds, not the opener's (no phantom).
    w.clock = first + 4000;
    const b = (await w.open("g2"));
    expect(b.last()).toEqual({ t: "error", code: "pair_expired" });
    expect(b.closedWith).toBe(CLOSE.PAIR_EXPIRED);
    expect(w.commits[w.commits.length - 1]).toEqual([SLOT, "g1", { prefix: P, countMs: 0, keepMs: 3000 + TOMB - 4000 }]);
    w.clock = first + 3000 + TOMB;
    await w.core.alarm();
    expect(w.core.state()).toBeNull();
    expect(w.released).toEqual([[SLOT, "g1"]]);
    // A fresh generation after that.
    expect((await w.open("g3")).sent).toEqual([PAIR_WAIT]);
    expect(w.core.state()).toMatchObject({ gen: "g3", used: false });
  });

  it("answers pair_busy, not pair_expired, after the lifetime of a used slot", async () => {
    const w = new World(3000);
    const first = w.clock;
    const a = (await w.open());
    const b = (await w.open());
    w.drop(a);
    w.finish(b);
    // The tombstone (from the last leave) outlasts the lifetime.
    w.clock = first + 3000 + 1;
    await w.core.alarm();
    expect(w.core.state()).not.toBeNull();
    const c = (await w.open("g2"));
    expect(c.last()).toEqual({ t: "error", code: "pair_busy" });
    w.clock = first + TOMB;
    await w.core.alarm();
    expect(w.core.state()).toBeNull();
  });

  it("closes a used slot's sockets at expiry and keeps the tombstone from their leaving", async () => {
    const w = new World(3000);
    const first = w.clock;
    const a = (await w.open());
    const b = (await w.open());
    w.clock = first + 3000;
    await w.core.alarm();
    expect(a.last()).toEqual({ t: "error", code: "pair_expired" });
    expect(b.closedWith).toBe(CLOSE.PAIR_EXPIRED);
    w.clock = first + 3500;
    w.finish(a);
    w.finish(b);
    expect(w.alarms[w.alarms.length - 1]).toBe(first + 3500 + TOMB);
    expect((await w.open("g2")).closedWith).toBe(CLOSE.PAIR_BUSY);
  });

  it("forgets a used slot whose sockets never leave at the latest after twice the tombstone past expiry", async () => {
    const w = new World(3000);
    const first = w.clock;
    (await w.open());
    (await w.open());
    expect(w.last().keepMs).toBe(3000 + 2 * TOMB);
    w.clock = first + 3000 + 2 * TOMB;
    await w.core.alarm();
    expect(w.core.state()).toBeNull();
  });

  it("on a late alarm, expires the old generation's sockets before forgetting it, and keeps them apart", async () => {
    const w = new World(3000);
    const first = w.clock;
    const a = (await w.open("g1"));
    // Neither alarm ran.
    w.clock = first + 3000 + TOMB + 1;
    const b = (await w.open("g2"));
    expect(a.last()).toEqual({ t: "error", code: "pair_expired" });
    expect(a.closedWith).toBe(CLOSE.PAIR_EXPIRED);
    expect(w.released).toEqual([[SLOT, "g1"]]);
    expect(w.core.state()).toMatchObject({ gen: "g2", firstOpen: w.clock });
    // b waits: a belongs to the old generation (and is closing), it never becomes b's peer.
    expect(b.sent).toEqual([PAIR_WAIT]);
    // a is still held until its close event: the object keeps at most two sockets.
    expect((await w.open("g2")).closedWith).toBe(CLOSE.PAIR_BUSY);
    w.finish(a);
    expect(b.closedWith).toBeNull();
    const c = (await w.open("g2"));
    expect(c.sent).toEqual([PAIR_PEER]);
  });

  it("refuses a message from a socket of a generation the object no longer holds", async () => {
    const w = new World(3000);
    const a = (await w.open("g1"));
    // The state was forgotten while a's expiry was lost (a socket the runtime kept).
    w.kv.delete("state");
    w.core.receive(a, msg(new Uint8Array([1])));
    expect(a.last()).toEqual({ t: "error", code: "pair_expired" });
    expect(a.closedWith).toBe(CLOSE.PAIR_EXPIRED);
  });

  it("forgets held sockets the runtime no longer has", async () => {
    const w = new World();
    const a = (await w.open());
    (await w.open());
    // Both lost without a close event (the runtime dropped them).
    w.socks = [];
    expect(w.core.held()).toEqual([]);
    expect(a.closedWith).toBeNull();
    // The slot was used, so it stays busy.
    expect((await w.open()).closedWith).toBe(CLOSE.PAIR_BUSY);
  });
});

describe("the ledger and the slots together", () => {
  const A = "198.51.100.0/24";
  const B = "203.0.113.0/24";
  const S = "S".repeat(43);
  const TOMB = PAIR_TOMBSTONE_MS;

  it("moves an outstanding slot to another prefix only if that prefix has room", () => {
    const l = new SlotLedger(new MemoryKv(), () => "g");
    const t = 5_000_000;
    l.reserve("x", A, t, 1000, 1);
    l.reserve("y", B, t, 1000, 1);
    // y's object says it counts against A, which is full: it stays counted in B.
    expect(l.commit("y", "g", t, { prefix: A, countMs: 1000, keepMs: 2000 }, 1).prefix).toBe(B);
    expect(l.counts(t, A).mine).toBe(1);
    expect(l.counts(t, B).mine).toBe(1);
    // Once x is used up, A has room.
    l.commit("x", "g", t, { prefix: A, countMs: 0, keepMs: 2000 }, 1);
    expect(l.commit("y", "g", t, { prefix: A, countMs: 1000, keepMs: 2000 }, 1).prefix).toBe(A);
    expect(l.counts(t, B).mine).toBe(0);
    // A used-up slot moves freely: it counts nowhere.
    expect(l.commit("x", "g", t, { prefix: B, countMs: 0, keepMs: 2000 }, 1).prefix).toBe(B);
  });

  it("caps a reopen of a slot whose tombstone ended while its ledger entry lives on (late alarm)", async () => {
    for (const room of [false, true]) {
      const net = new Net(1000, room ? 3 : 2);
      const a = await net.open(S, A);
      const b = await net.open(S, A);
      expect(b!.sent).toEqual([PAIR_PEER]);
      net.world(S).drop(a!);
      net.world(S).finish(b!);
      // The prefix fills up with other waiting slots.
      expect(await net.open("x1".padEnd(43, "x"), A)).not.toBeNull();
      expect(await net.open("x2".padEnd(43, "x"), A)).not.toBeNull();
      // The slot's tombstone ended; its alarm has not run, and the ledger entry is in its margin.
      net.tick(TOMB + 1000);
      const r = net.reserve(S, A);
      expect(r).toMatchObject({ ok: true, fresh: false });
      const c = await net.reach(S, r);
      expect(net.world(S).released.map((x) => x[1])).toEqual([r.ok && r.gen]);
      if (!room) {
        // A new slot after all, over the prefix's cap: 503, and nothing is held for it.
        expect(c).toBeNull();
        expect(net.world(S).core.state()).toBeNull();
        expect(net.ledger.get(S)).toBeUndefined();
        expect(net.ledger.counts(net.clock, A).mine).toBe(2);
      } else {
        // With room, it is a new slot with a reservation (and a generation) of its own.
        expect(c!.sent).toEqual([PAIR_WAIT]);
        const st = net.world(S).core.state()!;
        expect(st.gen).not.toBe(r.ok && r.gen);
        expect(net.ledger.get(S)).toMatchObject({ gen: st.gen, prefix: A });
        expect(net.ledger.counts(net.clock, A).mine).toBe(3);
      }
    }
  });

  it("counts a slot against the prefix of its first reservation, whichever open arrives first", async () => {
    const net = new Net(1000, 1);
    const rA = net.reserve(S, A);
    const rB = net.reserve(S, B);
    expect(rB).toMatchObject({ ok: true, fresh: false, prefix: A });
    // B's open reaches the object first.
    const b = await net.reach(S, rB);
    expect(b!.sent).toEqual([PAIR_WAIT]);
    expect(net.world(S).core.state()!.prefix).toBe(A);
    expect(net.ledger.counts(net.clock, A).mine).toBe(1);
    expect(net.ledger.counts(net.clock, B).mine).toBe(0);
    // B's prefix still has its place.
    expect(await net.open("T".repeat(43), B)).not.toBeNull();
    expect(await net.open("U".repeat(43), A)).toBeNull();
    const a = await net.reach(S, rA);
    expect(a!.sent).toEqual([PAIR_PEER]);
    expect(net.ledger.counts(net.clock, A).mine).toBe(0);
  });

  it("releases a meeting's reservation before either peer hears pair.peer", async () => {
    const net = new Net(1000, 1);
    const a = (await net.open(S, A))!;
    const w = net.world(S);
    let release!: () => void;
    const gate = new Promise<void>((r) => (release = r));
    const commit = w.core.host.commit;
    w.core.host.commit = async (slot, gen, terms) => {
      await gate;
      return commit(slot, gen, terms);
    };
    // When a hears pair.peer, its client opens a new slot from the same full prefix at once.
    let next: Promise<FakeSock | null> | null = null;
    a.onSend = (m) => {
      if (m === PAIR_PEER) next = net.open("T".repeat(43), A);
    };
    const opening = net.open(S, A);
    await Promise.resolve();
    // The ledger has not heard of the meeting: nobody was told.
    expect(a.sent).toEqual([PAIR_WAIT]);
    expect(w.socks.length).toBe(2);
    release();
    const b = (await opening)!;
    expect(b.sent).toEqual([PAIR_PEER]);
    expect(a.sent).toEqual([PAIR_WAIT, PAIR_PEER]);
    const t = await next!;
    expect(t!.sent).toEqual([PAIR_WAIT]);
  });

  it("forwards nothing between peers that have not heard pair.peer", async () => {
    const w = new World();
    const a = await w.open();
    let release!: () => void;
    const gate = new Promise<void>((r) => (release = r));
    w.core.host.commit = () => gate;
    const opening = w.open();
    await Promise.resolve();
    const refused = w.core.receive(a, msg(new Uint8Array([1])));
    release();
    await refused;
    const b = await opening;
    expect(a.last()).toEqual({ t: "error", code: "bad_request" });
    expect(b.sent.some((m) => m.includes("pair.msg"))).toBe(false);
  });
});
