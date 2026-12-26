// The pairing pipe's Durable Objects (RELAY.md sections 16 and 18). The rules are in pair.ts;
// this file adapts them to the runtime.
//
//   PairSlot    one per slot (idFromName("pair:" + slot)): WebSocket Hibernation, the two
//               sockets, storage `firstOpen`, `used`, `ended`, `slot` and `prefix`, an alarm at
//               expiry and at the end of the tombstone.
//   PairLimits  in front of the slots, reached over RPC before the upgrade: one per client
//               address bucket (idFromName("pair-rate:" + bucket)) for the rate limit, and one
//               per Relay (idFromName("pair-slots")) that counts slot reservations for the caps
//               (per address prefix and per Relay) and knows the tombstones.

import { DurableObject } from "cloudflare:workers";
import { type Config, type ConfigEnv, loadConfig } from "./config.ts";
import { isSlot, PAIR_TOMBSTONE_MS, PairCore, rateSweep, rateTake, type Reserved, SlotLedger, type Terms } from "./pair.ts";
import { error, PING, PONG } from "./wire.ts";

export interface PairEnv extends ConfigEnv {
  PAIRS: DurableObjectNamespace<PairSlot>;
  PAIR_LIMITS: DurableObjectNamespace<PairLimits>;
}

/** The header the Worker passes the slot in: a Durable Object cannot learn its own name. */
export const SLOT_HEADER = "x-ottiri-pair-slot";
/** The header the Worker passes the reservation's generation in. */
export const GEN_HEADER = "x-ottiri-pair-gen";
const GEN_RE = /^[A-Za-z0-9-]{1,64}$/;
/** The header the Worker passes the client's address prefix in (pair.ts addressPrefix). */
export const PREFIX_HEADER = "x-ottiri-pair-prefix";
const PREFIX_RE = /^[0-9a-z.:/]{1,64}$/;
/** The header the Worker says whether the reservation is the open's own (`1`) or shared (`0`) in. */
export const FRESH_HEADER = "x-ottiri-pair-fresh";
/** The name of the Relay's one slot-counting PairLimits object. */
export const SLOTS_OBJECT = "pair-slots";

/** PairLimits storage: the time its alarm is set for. */
const ALARM = "alarm";

export function rateObjectName(bucket: string): string {
  return `pair-rate:${bucket}`;
}

export class PairSlot extends DurableObject<PairEnv> {
  #core: Promise<PairCore<WebSocket>> | null = null;

  constructor(ctx: DurableObjectState, env: PairEnv) {
    super(ctx, env);
    // Exact pings are answered by the runtime (sections 13 and 16).
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair(PING, PONG));
  }

  core(): Promise<PairCore<WebSocket>> {
    this.#core ??= loadConfig(this.env).then((cfg: Config) => {
      const ctx = this.ctx;
      const env = this.env;
      return new PairCore<WebSocket>(
        {
          kv: ctx.storage.kv,
          sockets: () => ctx.getWebSockets(),
          setAlarm: (at) => {
            ctx.storage.setAlarm(at).catch((e) => console.error("relay: setAlarm failed", e));
          },
          now: () => Date.now(),
          newId: () => crypto.randomUUID(),
          commit: async (slot, gen, terms) => {
            try {
              return await env.PAIR_LIMITS.get(env.PAIR_LIMITS.idFromName(SLOTS_OBJECT)).commit(slot, gen, terms, cfg.pairMaxSlotsPerPrefix);
            } catch (e) {
              // A provisional reservation lapses on its own; the next open of the slot commits again.
              console.error("relay: pair slot commit failed", e);
            }
          },
          renew: async (slot, staleGen, prefix) => {
            try {
              return await env.PAIR_LIMITS.get(env.PAIR_LIMITS.idFromName(SLOTS_OBJECT)).renew(slot, staleGen, prefix, cfg.pairMaxSlots, cfg.pairMaxSlotsPerPrefix);
            } catch (e) {
              // Fail closed: the open is refused with 503.
              console.error("relay: pair slot renew failed", e);
              return { ok: false, alarmAt: null };
            }
          },
          release: async (slot, gen) => {
            try {
              await env.PAIR_LIMITS.get(env.PAIR_LIMITS.idFromName(SLOTS_OBJECT)).release(slot, gen);
            } catch (e) {
              // The reservation lapses on its own, shortly after the state it covered.
              console.error("relay: pair slot release failed", e);
            }
          },
        },
        { ttlMs: cfg.pairTtlMs, tombMs: PAIR_TOMBSTONE_MS },
      );
    });
    return this.#core;
  }

  override async fetch(req: Request): Promise<Response> {
    let core: PairCore<WebSocket>;
    try {
      core = await this.core();
    } catch (e) {
      console.error(`relay: invalid configuration: ${String(e)}`);
      return new Response("relay misconfigured\n", { status: 500 });
    }
    if (req.headers.get("upgrade")?.toLowerCase() !== "websocket") return new Response("upgrade required\n", { status: 426 });
    const slot = req.headers.get(SLOT_HEADER) ?? "";
    const gen = req.headers.get(GEN_HEADER) ?? "";
    const prefix = req.headers.get(PREFIX_HEADER) ?? "";
    const fresh = req.headers.get(FRESH_HEADER);
    if (!isSlot(slot) || !GEN_RE.test(gen) || !PREFIX_RE.test(prefix) || (fresh !== "1" && fresh !== "0")) return new Response("not found\n", { status: 404 });
    const pair = new WebSocketPair();
    const server = pair[1];
    // The decision and the join run without an await between them, so opens never interleave.
    // Admitted or refused, the ledger covers the state the object holds (and only it) before
    // the client sees the upgrade, and a meeting before either peer hears pair.peer.
    const ok = await core.open(
      { slot, gen, prefix, fresh: fresh === "1" },
      {
        accept: () => {
          this.ctx.acceptWebSocket(server);
          return server;
        },
        refuse: (code, close) => {
          // A refused open is answered on a socket the object does not keep: it holds at most two.
          server.accept();
          server.send(error(code));
          server.close(close, "");
        },
      },
    );
    if (!ok) return new Response("too many pairing slots\n", { status: 503 });
    return new Response(null, { status: 101, webSocket: pair[0] });
  }

  override async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    await (await this.core()).receive(ws, message);
  }

  override async webSocketClose(ws: WebSocket, code: number, reason: string): Promise<void> {
    // Complete the closing handshake (needed at this compatibility date).
    try {
      ws.close(code, reason);
    } catch {
      try {
        ws.close(1000, "");
      } catch {
        // already closed
      }
    }
    await (await this.core()).closed(ws);
  }

  override async webSocketError(ws: WebSocket): Promise<void> {
    await (await this.core()).closed(ws);
  }

  override async alarm(): Promise<void> {
    await (await this.core()).alarm();
  }
}

export class PairLimits extends DurableObject<PairEnv> {
  #ledger: SlotLedger | null = null;

  get ledger(): SlotLedger {
    this.#ledger ??= new SlotLedger(this.ctx.storage.kv, () => crypto.randomUUID());
    return this.#ledger;
  }

  /** Moves the alarm earlier to `at` when needed; the scheduled time is mirrored in `alarm`. */
  #alarmBy(at: number | null): void {
    if (at === null) return;
    const kv = this.ctx.storage.kv;
    const cur = kv.get<number>(ALARM);
    // A time already past is stale (an alarm that failed): set it again.
    if (cur !== undefined && cur > Date.now() && cur <= at) return;
    kv.put(ALARM, at);
    this.ctx.storage.setAlarm(at).catch((e) => console.error("relay: setAlarm failed", e));
  }

  /** The rate limit, on a client address bucket's object: whether this open may go on. */
  rate(limit: number): boolean {
    const r = rateTake(this.ctx.storage.kv, Date.now(), limit);
    this.#alarmBy(r.alarmAt);
    return r.ok;
  }

  /** The slot caps, on the Relay's slot-counting object: whether an open of `slot` may go on. */
  reserve(slot: string, prefix: string, maxAll: number, maxPrefix: number): Reserved {
    const r = this.ledger.reserve(slot, prefix, Date.now(), maxAll, maxPrefix);
    this.#alarmBy(r.alarmAt);
    return r;
  }

  /** Returns the prefix the slot counts against. */
  commit(slot: string, gen: string, terms: Terms, maxPrefix: number): string {
    const r = this.ledger.commit(slot, gen, Date.now(), terms, maxPrefix);
    this.#alarmBy(r.until);
    return r.prefix;
  }

  renew(slot: string, staleGen: string, prefix: string, maxAll: number, maxPrefix: number): Reserved {
    const r = this.ledger.renew(slot, staleGen, prefix, Date.now(), maxAll, maxPrefix);
    this.#alarmBy(r.alarmAt);
    return r;
  }

  cancel(slot: string, gen: string): void {
    this.ledger.cancel(slot, gen);
  }

  release(slot: string, gen: string): void {
    this.ledger.release(slot, gen);
  }

  override async alarm(): Promise<void> {
    const kv = this.ctx.storage.kv;
    const now = Date.now();
    kv.delete(ALARM);
    const next = [rateSweep(kv, now), this.ledger.sweep(now)].filter((t): t is number => t !== null);
    if (next.length) this.#alarmBy(Math.min(...next));
  }
}
