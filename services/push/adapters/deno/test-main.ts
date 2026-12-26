// TEST ONLY, never deployed: in-memory KV, a random port, and the clock from the x-test-now header (ms)
// or the real clock shifted by x-test-offset. Owed acknowledgements are retried by the KV queue only
// (Deno.cron's one-minute resolution is too coarse for tests; main.ts runs both), and only this test
// entry lets TEST_ACK_SCHEDULER=off turn that off.
import { loadConfig } from "../../core/config.ts";
import { createGateway } from "../../core/gateway.ts";
import { KvStore } from "./kv-store.ts";

// TEST_KV_PATH: a file instead of memory, so a second test gateway can start on the same storage.
const kv = await Deno.openKv(Deno.env.get("TEST_KV_PATH") || ":memory:");
const config = await loadConfig(Deno.env.toObject());
const schedule = Deno.env.get("TEST_ACK_SCHEDULER") !== "off";
const gateway = createGateway({
  config,
  store: new KvStore(kv, { schedule }),
  now: (req) => Number(req.headers.get("x-test-now")) || Date.now() + Number(req.headers.get("x-test-offset") ?? 0),
  // TEST ONLY: a request with `x-test-hold: <point>:<id>` calls the test's fake server at that point and waits for its answer.
  hold: async (req, point) => {
    const [at, id] = (req.headers.get("x-test-hold") ?? "").split(":");
    const url = Deno.env.get("TEST_HOLD_URL");
    if (at === point && url) await fetch(`${url}/hold/${id}`).then((r) => r.body?.cancel());
  },
});
if (schedule) kv.listenQueue(() => gateway.runDueAcks(Date.now()).then(() => {}, () => {}));

Deno.serve(
  { hostname: "127.0.0.1", port: 0, onListen: ({ port }) => console.log(`LISTENING ${port}`) },
  async (req) => {
    const res = await gateway.fetch(req);
    res.headers.set("x-test-adapter", "deno");
    return res;
  },
);
