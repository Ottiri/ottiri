// The Relay Worker (ADR-0005, RELAY.md): routes `…/v1/ring/{ringId}` WebSocket upgrades to
// the Ring's Durable Object, and `…/v1/pair/{slot}` upgrades (the pairing pipe, section 16) to
// the slot's object after the per-address rate limit and the slot caps (per address prefix and
// per Relay). The same bundle
// runs on Cloudflare and, in the Docker image, on workerd (workerd/config.capnp).

import { type Config, loadConfig } from "./config.ts";
import { isRingId } from "./keys.ts";
import { addressBucket, addressPrefix, clientAddress, slotOfPath } from "./pair.ts";
import { FRESH_HEADER, GEN_HEADER, PairLimits, type PairEnv, PairSlot, PREFIX_HEADER, rateObjectName, SLOT_HEADER, SLOTS_OBJECT } from "./pairslot.ts";
import { type Env as RingEnv, Ring, RING_HEADER } from "./ring.ts";

export { PairLimits, PairSlot, Ring };

export type Env = RingEnv & PairEnv;

/** The Ring a request path names: `…/v1/ring/{ringId}` as a path suffix (section 6). */
export function ringOfPath(path: string): string | null {
  const i = path.lastIndexOf("/v1/ring/");
  if (i < 0) return null;
  const id = path.slice(i + "/v1/ring/".length);
  return isRingId(id) ? id : null;
}

/** A pairing open, after the upgrade check: 429 over the rate limit, 503 over a slot cap. */
async function pairOpen(req: Request, env: Env, cfg: Config, slot: string): Promise<Response> {
  // Cloudflare's edge fills `cf` (its `colo` included) and sets CF-Connecting-IP itself; workerd
  // gives an empty or no `cf`, and a client may send any CF-Connecting-IP there.
  const cf = (req as { cf?: { colo?: unknown } }).cf;
  const onCloudflare = typeof cf?.colo === "string";
  const addr = clientAddress(req.headers, onCloudflare, cfg.clientIpHeader);
  const bucket = addressBucket(addr);
  const prefix = addressPrefix(addr);
  const rate = env.PAIR_LIMITS.get(env.PAIR_LIMITS.idFromName(rateObjectName(bucket)));
  if (!(await rate.rate(cfg.pairOpensPerMinute))) return new Response("too many pairing opens\n", { status: 429 });
  const slots = env.PAIR_LIMITS.get(env.PAIR_LIMITS.idFromName(SLOTS_OBJECT));
  const r = await slots.reserve(slot, prefix, cfg.pairMaxSlots, cfg.pairMaxSlotsPerPrefix);
  if (!r.ok) return new Response("too many pairing slots\n", { status: 503 });
  const headers = new Headers(req.headers);
  headers.set(SLOT_HEADER, slot);
  // The reservation's own prefix: for a shared one, that of the open that created the slot.
  headers.set(GEN_HEADER, r.gen);
  headers.set(PREFIX_HEADER, r.prefix);
  headers.set(FRESH_HEADER, r.fresh ? "1" : "0");
  // A fresh (provisional) reservation is this open's own: give it back when the open never reached
  // the slot's object (the upgrade failed or never reached it). The object commits it once it
  // decided the open; after an abort it lapses (PROVISIONAL_MS). A reservation shared with
  // another opener is never cancelled here.
  const cancel = async () => {
    if (r.fresh) await slots.cancel(slot, r.gen).catch((e: unknown) => console.error("relay: pair cancel failed", e));
  };
  let res: Response;
  try {
    res = await env.PAIRS.get(env.PAIRS.idFromName(`pair:${slot}`)).fetch(new Request(req, { headers }));
  } catch (e) {
    await cancel();
    console.error("relay: pair slot unreachable", e);
    return new Response("pairing slot unavailable\n", { status: 503 });
  }
  if (res.status !== 101) await cancel();
  return res;
}

export default {
  async fetch(req: Request, env: Env): Promise<Response> {
    let cfg: Config;
    try {
      cfg = await loadConfig(env);
    } catch (e) {
      console.error(`relay: invalid configuration: ${String(e)}`);
      return new Response("relay misconfigured\n", { status: 500 });
    }
    const url = new URL(req.url);
    if (req.method === "GET" && url.pathname === "/healthz") return new Response("ok");
    const ring = ringOfPath(url.pathname);
    const slot = ring ? null : slotOfPath(url.pathname);
    if (!ring && !slot) return new Response("not found\n", { status: 404 });
    if (req.headers.get("upgrade")?.toLowerCase() !== "websocket") return new Response("upgrade required\n", { status: 426 });
    if (slot) return pairOpen(req, env, cfg, slot);
    const headers = new Headers(req.headers);
    headers.set(RING_HEADER, ring!);
    const stub = env.RINGS.get(env.RINGS.idFromName(ring!));
    return stub.fetch(new Request(req, { headers }));
  },
} satisfies ExportedHandler<Env>;
