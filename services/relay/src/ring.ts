// The Durable Object of one Ring (RELAY.md section 19): WebSocket Hibernation, synchronous KV
// storage on SQLite, an alarm for auth deadlines and sweeping. The protocol itself is in
// core.ts; this file adapts it to the runtime.

import { DurableObject } from "cloudflare:workers";
import { type Config, type ConfigEnv, loadConfig, requestOrigin } from "./config.ts";
import { type Host, RingCore } from "./core.ts";
import { isRingId } from "./keys.ts";
import { PING, PONG } from "./wire.ts";

export interface Env extends ConfigEnv {
  RINGS: DurableObjectNamespace<Ring>;
}

/** The header the Worker passes the Ring id in: a Durable Object cannot learn its own name. */
export const RING_HEADER = "x-ottiri-ring-id";

export class Ring extends DurableObject<Env> {
  #core: Promise<{ core: RingCore<WebSocket>; cfg: Config }> | null = null;
  #timer: ReturnType<typeof setTimeout> | null = null;
  #alarms: Promise<void> = Promise.resolve();

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    // Exact pings are answered by the runtime and never wake the object (section 13).
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair(PING, PONG));
  }

  core(): Promise<{ core: RingCore<WebSocket>; cfg: Config }> {
    this.#core ??= loadConfig(this.env).then((cfg) => {
      const ctx = this.ctx;
      const host: Host<WebSocket> = {
          kv: ctx.storage.kv,
          sockets: () => ctx.getWebSockets(),
          setAlarm: (at) => this.alarmAt(at, host.now()),
          setTimer: (at) => this.timerAt(at, host.now()),
          now: () => Date.now(),
          log: (m) => console.log(m),
          random: (n) => crypto.getRandomValues(new Uint8Array(n)),
          // Pings never reach the object (section 13); the runtime remembers the last one (section 17).
          autoResponseAt: (ws) => ctx.getWebSocketAutoResponseTimestamp(ws)?.getTime() ?? null,
          waitUntil: (p) => ctx.waitUntil(p),
      };
      const core = new RingCore<WebSocket>(host, cfg);
      return { core, cfg };
    });
    return this.#core;
  }

  /**
   * RingCore's timer: alarm() at `at` (on the clock that reads `now`), from memory. A storage
   * alarm costs a row written each time it is set; an auth deadline is at most seconds away,
   * the object stays in memory that long after an event anyway, and a pending timer keeps it
   * there. The timer is lost only with the instance, and RingCore asks again on the next wake.
   */
  timerAt(at: number, now: number): void {
    this.dropTimer();
    this.#timer = setTimeout(
      () => {
        this.#timer = null;
        this.alarm().catch((e) => console.error("relay: timer failed", e));
      },
      Math.max(0, at - now),
    );
  }

  dropTimer(): void {
    if (this.#timer !== null) clearTimeout(this.#timer);
    this.#timer = null;
  }

  /** RingCore's storage alarm: set only when none is due at or before `at` already. */
  alarmAt(at: number, now: number): void {
    const delay = Math.max(0, at - now);
    this.#alarms = this.#alarms
      .then(async () => {
        const due = Date.now() + delay;
        const set = await this.ctx.storage.getAlarm();
        if (set !== null && set <= due && set > Date.now()) return;
        await this.ctx.storage.setAlarm(due);
      })
      .catch((e) => console.error("relay: setAlarm failed", e));
  }

  override async fetch(req: Request): Promise<Response> {
    let c: { core: RingCore<WebSocket>; cfg: Config };
    try {
      c = await this.core();
    } catch (e) {
      console.error(`relay: invalid configuration: ${String(e)}`);
      return new Response("relay misconfigured\n", { status: 500 });
    }
    if (req.headers.get("upgrade")?.toLowerCase() !== "websocket") return new Response("upgrade required\n", { status: 426 });
    const ringId = req.headers.get(RING_HEADER) ?? "";
    if (!isRingId(ringId)) return new Response("not found\n", { status: 404 });
    // The origin this socket must sign, fixed now (RELAY_ORIGIN, else the request's own).
    const origin = c.cfg.origin ?? requestOrigin(req.url);
    const pair = new WebSocketPair();
    const server = pair[1];
    this.ctx.acceptWebSocket(server);
    c.core.open(server, ringId, origin);
    return new Response(null, { status: 101, webSocket: pair[0] });
  }

  override async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    const { core } = await this.core();
    await core.receive(ws, message);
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
    const { core } = await this.core();
    core.closed(ws);
  }

  override async webSocketError(ws: WebSocket): Promise<void> {
    const { core } = await this.core();
    core.closed(ws);
  }

  override async alarm(): Promise<void> {
    const { core } = await this.core();
    core.alarm();
  }
}
