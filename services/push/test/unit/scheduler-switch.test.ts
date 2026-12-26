// The acknowledgement scheduler cannot be switched off in production: only the test entries read the
// test switch, and the configuration has no setting for it.
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { loadConfig } from "../../core/config.ts";
import { ed25519Jwk } from "../fakes/keys.ts";

const PUSH_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const source = (p: string) => readFileSync(path.join(PUSH_DIR, p), "utf8");

describe("acknowledgement scheduler switch", () => {
  it("the configuration ignores any scheduler switch", async () => {
    const base = { ENTITLEMENT_SIGNING_JWK: JSON.stringify(await ed25519Jwk()), PUSH_BLOB_KEYS: JSON.stringify({ k1: Buffer.alloc(32, 1).toString("base64") }), PUSH_BLOB_ACTIVE_KID: "k1", PRODUCT_TIERS: "{}" };
    for (const v of ["off", "false", "0"]) {
      const cfg = await loadConfig({ ...base, ACK_SCHEDULER: v, TEST_ACK_SCHEDULER: v });
      expect(Object.keys(cfg).filter((k) => /sched/i.test(k))).toEqual([]);
    }
  });

  it("production entries never read a switch; the scheduler is always on there", () => {
    for (const p of ["adapters/workers/index.ts", "adapters/workers/worker.ts", "adapters/workers/ack-do.ts", "adapters/deno/main.ts", "core/config.ts", "core/gateway.ts"]) {
      expect(source(p), p).not.toMatch(/ACK_SCHEDULER/);
    }
    expect(source("adapters/workers/ack-do.ts")).toMatch(/protected scheduling\(\): boolean \{\s*return true;\s*\}/);
    expect(source("adapters/deno/main.ts")).toMatch(/new KvStore\(kv, \{ schedule: true \}\)/);
    expect(source("adapters/deno/main.ts")).toMatch(/Deno\.cron\(/);
    // The production Worker exports the AckQueue whose scheduling is always on.
    expect(source("adapters/workers/index.ts")).toMatch(/export \{ AckQueue \} from "\.\/ack-do\.ts";/);
    // Only the test entries know the switch.
    expect(source("adapters/workers/test-entry.ts")).toMatch(/TEST_ACK_SCHEDULER/);
    expect(source("adapters/deno/test-main.ts")).toMatch(/TEST_ACK_SCHEDULER/);
  });
});
