// The Ring's Relay logic with fake sockets and a fake clock, for the unit and property tests.

import { expect } from "vitest";
import { encode } from "../src/b64.ts";
import type { Config } from "../src/config.ts";
import { type Attachment, type Host, OPEN, type PresenceRecord, RingCore, type Sock } from "../src/core.ts";
import { verifyStrict, type Verifier } from "../src/ed25519.ts";
import { MemoryKv } from "../src/kv.ts";
import { authMessage } from "../src/wire.ts";
import { Keys, TestChain } from "./helpers.ts";

export class FakeSock implements Sock {
  readyState = OPEN;
  sent: string[] = [];
  closedWith: number | null = null;
  #att: unknown = null;
  send(m: string): void {
    if (this.readyState !== OPEN) throw new Error("not open");
    this.sent.push(m);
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
  frames(): Record<string, unknown>[] {
    return this.sent.map((s) => JSON.parse(s));
  }
  last(): Record<string, unknown> {
    return JSON.parse(this.sent[this.sent.length - 1]!);
  }
  att(): Attachment {
    return this.deserializeAttachment() as Attachment;
  }
}

export const ORIGIN = "ws://127.0.0.1:8787";
export const PAIR_DEFAULTS = { pairOpensPerMinute: 10, pairMaxSlots: 1000, pairMaxSlotsPerPrefix: 20, pairTtlMs: 600_000, clientIpHeader: null, pushGatewayUrl: null, foregroundLeaseMs: 75_000 };

export class World {
  kv = new MemoryKv();
  socks: FakeSock[] = [];
  clock = 1_767_225_600_000;
  alarms: number[] = [];
  logs: string[] = [];
  verify: Verifier = verifyStrict;
  /** The runtime's last auto-answered ping per socket (getWebSocketAutoResponseTimestamp). */
  pings = new Map<FakeSock, number>();
  /** The gateway: each request's URL and body, answered by `gateway` (default 200). */
  requests: { url: string; body: string; redirect?: RequestRedirect }[] = [];
  gateway: (body: string, signal: AbortSignal) => Promise<Response> = async () => new Response('{"delivered":true}', { status: 200 });
  pending: Promise<unknown>[] = [];
  core: RingCore<FakeSock>;
  host!: Host<FakeSock>;
  constructor(
    readonly ring: string,
    readonly cfg: Config = { ...PAIR_DEFAULTS, origin: null, keys: null, authTimeoutMs: 3000, quota: null },
  ) {
    this.core = this.fresh();
  }
  /** A new object over the same storage and sockets: a wake from hibernation. */
  fresh(): RingCore<FakeSock> {
    const host: Host<FakeSock> = {
      kv: this.kv,
      sockets: () => this.socks.filter((s) => s.readyState !== 3),
      setAlarm: (at) => this.alarms.push(at),
      now: () => this.clock,
      log: (m) => this.logs.push(m),
      random: (n) => crypto.getRandomValues(new Uint8Array(n)),
      verify: (k, m, s) => this.verify(k, m, s),
      autoResponseAt: (ws) => this.pings.get(ws) ?? null,
      fetch: (url, init) => {
        this.requests.push({ url, body: init.body as string, redirect: init.redirect });
        return this.gateway(init.body as string, init.signal!);
      },
      waitUntil: (p) => this.pending.push(p),
    };
    // A test's own additions to the host (a timer) carry over a wake.
    this.host = { ...this.host, ...host, ...(this.host?.setTimer ? { setTimer: this.host.setTimer } : {}) };
    this.core = new RingCore(this.host, this.cfg);
    return this.core;
  }
  async open(): Promise<FakeSock> {
    const s = new FakeSock();
    this.socks.push(s);
    this.core.open(s, this.ring, ORIGIN);
    return s;
  }
  send(s: FakeSock, frame: string | object): Promise<void> {
    const text = typeof frame === "string" ? frame : JSON.stringify(frame);
    return this.core.receive(s, text);
  }
  async login(c: TestChain, k: Keys, chain = true): Promise<FakeSock> {
    const s = await this.open();
    const nonce = (s.frames()[0] as { nonce: string }).nonce;
    if (chain) {
      // Packed as a client packs them: frames of at most 1 MiB.
      let frame: string[] = [];
      let size = 64;
      for (const t of c.tokens) {
        if (frame.length > 0 && size + t.length + 3 > 1024 * 1024) {
          await this.send(s, { t: "auth.chain", rosters: frame });
          frame = [];
          size = 64;
        }
        frame.push(t);
        size += t.length + 3;
      }
      await this.send(s, { t: "auth.chain", rosters: frame });
    }
    await this.send(s, auth(k, this.ring, nonce));
    expect(s.last().t, JSON.stringify(s.last())).toBe("welcome");
    return s;
  }
  /** The member's presence as the Relay reports it. */
  presence(k: Keys) {
    return this.core.presenceOf(k.signKey);
  }
  /** What storage holds of it. */
  stored(k: Keys): PresenceRecord | undefined {
    return this.kv.get(`presence:${k.signKey}`);
  }
}

export function auth(k: Keys, ring: string, nonce: string, origin = ORIGIN) {
  return { t: "auth", signKey: k.signKey, sig: encode(k.sign(authMessage(origin, ring, nonce, k.signKey))) };
}

export function ring3() {
  const desktop = new Keys(1);
  const daemon = new Keys(3);
  const mobile = new Keys(4);
  const c = new TestChain(desktop, ORIGIN, daemon);
  c.enroll(mobile, "mobile", "mobile");
  return { desktop, daemon, mobile, c, w: new World(c.ringId) };
}
