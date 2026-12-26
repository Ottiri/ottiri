// Test only (workerd/config.test.capnp): the production bundle behind three test endpoints.
//   GET /__test/evict?ws=hibernate|close  evicts every Durable Object; "hibernate" keeps the
//                                         sockets (forced hibernation), "close" drops them.
//   GET /__test/abort                     aborts every Durable Object (a restart).
//   GET /__test/writes/<ringId>           how many rows the Ring's object wrote: every kv put and
//                                         delete and every setAlarm of the production code.
//   GET /__test/messages/<ringId>         how many messages reached the Ring's webSocketMessage,
//                                         and how many times its object was constructed.
import unsafe from "workerd:unsafe";
import worker, { Ring as ProductionRing } from "./index.js";

export { PairLimits, PairSlot } from "./index.js";

const COUNT = "__test:messages";
const CONSTRUCTED = "__test:constructed";

// The Rings this Relay was asked for. A forced eviction cannot evict an object with a pending
// timer (it "still has active references"), and a real eviction takes the timer with it: so
// the eviction endpoints first have every Ring drop its timer. (The objects do not share this
// module's state, hence the request.)
const rings = new Set();
async function dropTimers(env) {
  await Promise.all([...rings].map((ring) => env.RINGS.get(env.RINGS.idFromName(ring)).fetch("http://ring/__test/droptimer").then((r) => r.text())));
}

// Rows written per object id, by the production code only (not by this adapter's own keys).
const writes = new Map();

export class Ring extends ProductionRing {
  constructor(ctx, env) {
    super(ctx, env);
    const id = ctx.id.toString(), kv = ctx.storage.kv, storage = ctx.storage;
    const count = (what, key = "") => {
      const w = writes.get(id) ?? { put: 0, delete: 0, setAlarm: 0, keys: [] };
      w[what]++;
      w.keys.push(`${what} ${String(key).slice(0, 24)}`);
      writes.set(id, w);
    };
    const { put, delete: del } = kv, setAlarm = storage.setAlarm;
    kv.put = (k, v) => { if (!k.startsWith("__test:")) count("put", k); return put.call(kv, k, v); };
    kv.delete = (k) => { count("delete", k); return del.call(kv, k); };
    storage.setAlarm = (...a) => { count("setAlarm"); return setAlarm.apply(storage, a); };
    ctx.storage.kv.put(CONSTRUCTED, (ctx.storage.kv.get(CONSTRUCTED) ?? 0) + 1);
  }

  async fetch(req) {
    if (new URL(req.url).pathname === "/__test/droptimer") {
      this.dropTimer();
      return new Response("dropped");
    }
    if (new URL(req.url).pathname.startsWith("/__test/clock/")) {
      const at=Number(new URL(req.url).searchParams.get("at"));
      if(!Number.isSafeInteger(at)||at<0)return new Response("invalid clock",{status:400});
      const {core}=await this.core();
      this.ctx.storage.kv.put("__test:clock",at);
      core.host.now=()=>this.ctx.storage.kv.get("__test:clock")??Date.now();
      return new Response("clock set");
    }
    if (new URL(req.url).pathname.startsWith("/__test/writes/")) {
      const w = writes.get(this.ctx.id.toString()) ?? { put: 0, delete: 0, setAlarm: 0, keys: [] };
      return Response.json({ ...w, keys: w.keys.slice(-40), total: w.put + w.delete + w.setAlarm });
    }
    if (new URL(req.url).pathname.startsWith("/__test/messages/")) {
      const kv = this.ctx.storage.kv;
      return Response.json({ messages: kv.get(COUNT) ?? 0, constructed: kv.get(CONSTRUCTED) ?? 0 });
    }
    return super.fetch(req);
  }

  async webSocketMessage(ws, message) {
    const kv = this.ctx.storage.kv;
    kv.put(COUNT, (kv.get(COUNT) ?? 0) + 1);
    return super.webSocketMessage(ws, message);
  }
}

export default {
  async fetch(req, env, ctx) {
    const url = new URL(req.url);
    if (url.pathname === "/__test/evict") {
      await dropTimers(env);
      await unsafe.evictAllDurableObjects({ webSockets: url.searchParams.get("ws") ?? "hibernate" });
      return new Response("evicted");
    }
    if (url.pathname === "/__test/abort") {
      await dropTimers(env);
      await unsafe.abortAllDurableObjects();
      return new Response("aborted");
    }
    if (url.pathname.startsWith("/__test/clock/")) {
      const ring=url.pathname.slice("/__test/clock/".length);
      return env.RINGS.get(env.RINGS.idFromName(ring)).fetch(req);
    }
    if (url.pathname.startsWith("/__test/writes/")) {
      const ring = url.pathname.slice("/__test/writes/".length);
      return env.RINGS.get(env.RINGS.idFromName(ring)).fetch(req);
    }
    if (url.pathname.startsWith("/__test/messages/")) {
      const ring = url.pathname.slice("/__test/messages/".length);
      return env.RINGS.get(env.RINGS.idFromName(ring)).fetch(req);
    }
    const m = /^\/v1\/ring\/([^/]+)$/.exec(url.pathname);
    if (m) rings.add(m[1]);
    return worker.fetch(req, env, ctx);
  },
};
