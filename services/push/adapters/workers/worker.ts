// Shared Workers entry logic: config is loaded once per isolate from vars and secrets.

import type { Env } from "../../core/config.ts";
import { loadConfig } from "../../core/config.ts";
import { createGateway, type Gateway, type GatewayOptions } from "../../core/gateway.ts";
import { DoStore } from "./do-store.ts";
import type { AccessBook } from "./access-do.ts";
import type { AckQueue } from "./ack-do.ts";
import type { RingPin } from "./pin-do.ts";
import type { GatewayState } from "./state-do.ts";

export type WorkerEnv = Record<string, unknown> & { STATE: DurableObjectNamespace<GatewayState>; ACKS: DurableObjectNamespace<AckQueue>; PINS: DurableObjectNamespace<RingPin>; ACCESS: DurableObjectNamespace<AccessBook>;
  /** Requests per client address (a Cloudflare rate limit binding). Absent: no limit. */
  CLIENTS?: RateLimit;
};

/** `now` and `hold` are for the test entry only; the production entry passes neither. */
export function makeWorker(now?: (req: Request) => number, hold?: (env: WorkerEnv) => GatewayOptions["hold"]): ExportedHandler<WorkerEnv> {
  let gateway: Gateway | null = null;
  return {
    async fetch(req, env) {
      if (!gateway) {
        const vars: Env = {};
        for (const [k, v] of Object.entries(env)) if (typeof v === "string") vars[k] = v;
        const clients = env.CLIENTS;
        const limit = clients ? async (key: string) => (await clients.limit({ key })).success : undefined;
        try {
          gateway = createGateway({ config: await loadConfig(vars), store: new DoStore(env.STATE, () => env.ACKS.get(env.ACKS.idFromName("acks")), env.PINS, env.ACCESS), ...(limit ? { limit } : {}), ...(now ? { now } : {}), ...(hold ? { hold: hold(env) } : {}) });
        } catch (e) {
          console.error("push gateway: configuration error", e);
          return Response.json({ error: { code: "not_configured", message: "gateway configuration is invalid" } }, { status: 503 });
        }
      }
      return gateway.fetch(req as unknown as Request);
    },
  };
}
