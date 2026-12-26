// TEST ONLY, never deployed (see wrangler.test.jsonc): the clock comes from the x-test-now header (ms),
// and every storage write of every object is counted (GET /__test/writes, POST /__test/writes to reset).
import { makeWorker, type WorkerEnv } from "./worker.ts";
import { AccessBook as ProductionAccessBook } from "./access-do.ts";
import { AckQueue as ProductionAckQueue } from "./ack-do.ts";
import { RingPin as ProductionRingPin } from "./pin-do.ts";
import { GatewayState as ProductionGatewayState } from "./state-do.ts";

/** Local workerd runs the Worker and its objects in one isolate, so one module-level counter sees all. */
const writes = { put: 0, delete: 0, setAlarm: 0, rows: 0 };

function counting(s: DurableObjectStorage): DurableObjectStorage {
  return new Proxy(s, {
    get(t, prop) {
      const v = Reflect.get(t, prop, t) as unknown;
      if (typeof v !== "function") return v;
      return (...args: unknown[]) => {
        if (prop === "put") writes.put++;
        else if (prop === "delete" || prop === "deleteAll" || prop === "deleteAlarm") writes.delete++;
        else if (prop === "setAlarm") writes.setAlarm++;
        return (v as (...a: unknown[]) => unknown).apply(t, args);
      };
    },
  });
}

export class GatewayState extends ProductionGatewayState {
  protected override get kv(): DurableObjectStorage {
    return counting(this.ctx.storage);
  }
}

export class RingPin extends ProductionRingPin {
  protected override get kv(): DurableObjectStorage {
    return counting(this.ctx.storage);
  }
}

/** Set by POST /__test/book?down=1: the grant book's reads and changes fail, as when its object cannot be reached. */
let bookDown = false;

/** The grant book writes through SQL: its rows are counted, index rows included, as Cloudflare counts them. */
export class AccessBook extends ProductionAccessBook {
  protected override run(sql: string, ...values: (string | number | null)[]): Record<string, SqlStorageValue>[] {
    if (bookDown) throw new Error("the grant book is down");
    const cursor = this.ctx.storage.sql.exec(sql, ...values);
    const rows = cursor.toArray();
    writes.rows += cursor.rowsWritten;
    return rows;
  }
}

/** TEST ONLY: TEST_ACK_SCHEDULER=off stops the acknowledgement alarm (production's AckQueue has no such switch). */
export class AckQueue extends ProductionAckQueue {
  protected override get kv(): DurableObjectStorage {
    return counting(this.ctx.storage);
  }
  protected override scheduling(): boolean {
    return this.env.TEST_ACK_SCHEDULER !== "off";
  }
}
// x-test-now: a fixed clock; x-test-offset: the real clock shifted (it advances during a slow request).
const worker = makeWorker(
  (req) => Number(req.headers.get("x-test-now")) || Date.now() + Number(req.headers.get("x-test-offset") ?? 0),
  // TEST ONLY: a request with `x-test-hold: <point>:<id>` calls the test's fake server at that point and waits for its answer.
  (env) => async (req, point) => {
    const [at, id] = (req.headers.get("x-test-hold") ?? "").split(":");
    if (at === point && typeof env.TEST_HOLD_URL === "string") await fetch(`${env.TEST_HOLD_URL}/hold/${id}`).then((r) => r.body?.cancel());
  },
);

export default {
  async fetch(req, env, ctx) {
    let res: Response;
    if (new URL(req.url).pathname === "/__test/writes") {
      if (req.method === "POST") writes.put = writes.delete = writes.setAlarm = writes.rows = 0;
      res = Response.json(writes);
    } else if (req.method === "POST" && new URL(req.url).pathname === "/__test/book") {
      bookDown = new URL(req.url).searchParams.get("down") === "1";
      res = new Response("ok");
    } else {
      res = await worker.fetch!(req, env, ctx);
    }
    const out = new Response(res.body, res);
    out.headers.set("x-test-adapter", "workers");
    return out;
  },
} satisfies ExportedHandler<WorkerEnv>;
