// Deno Deploy entry for the Push Gateway (Deno KV storage). Configuration comes from the environment.
// Owed Play acknowledgements are retried by a Deno KV queue message enqueued for each record's nextAt,
// and by a Deno.cron backstop that scans the due index every minute (needs --unstable-cron locally;
// Deno Deploy runs Deno.cron natively).
import { loadConfig } from "../../core/config.ts";
import { createGateway } from "../../core/gateway.ts";
import { KvStore } from "./kv-store.ts";

const kv = await Deno.openKv();
const config = await loadConfig(Deno.env.toObject());
// The scheduler is always on here: no setting turns it off in production (tests use test-main.ts).
const gateway = createGateway({ config, store: new KvStore(kv, { schedule: true }) });
const run = () => gateway.runDueAcks(Date.now()).then(() => {}, () => {});
kv.listenQueue(run);
Deno.cron("push gateway: owed Play acknowledgements", "* * * * *", run);

Deno.serve((req) => gateway.fetch(req));
