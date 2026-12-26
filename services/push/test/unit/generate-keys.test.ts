// scripts/generate-keys.ts (npm run keys): its output is a configuration the gateway loads, and its
// public key is the one /v1/keys lists.
import { execFileSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { loadConfig } from "../../core/config.ts";

const PUSH_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

describe("npm run keys", () => {
  it("prints a signing key, blob keys and the public key that match", async () => {
    const out = execFileSync(process.execPath, ["--experimental-strip-types", "--no-warnings=ExperimentalWarning", "scripts/generate-keys.ts", "--blob-kid", "k1"], {
      cwd: PUSH_DIR,
      encoding: "utf8",
    });
    const vars: Record<string, string> = {};
    for (const line of out.split("\n")) {
      const m = line.match(/^([A-Z_]+)=(.*)$/);
      if (m) vars[m[1]!] = m[2]!;
    }
    expect(Object.keys(vars).sort()).toEqual(["ENTITLEMENT_SIGNING_JWK", "GATEWAY_PUBLIC_KEY", "PUSH_BLOB_ACTIVE_KID", "PUSH_BLOB_KEYS"]);
    expect(vars.PUSH_BLOB_ACTIVE_KID).toBe("k1");
    const cfg = await loadConfig({ ...vars, PRODUCT_TIERS: "{}" });
    expect(cfg.publicKeys).toEqual([{ kid: cfg.signer.kid, x: vars.GATEWAY_PUBLIC_KEY }]);
    expect(cfg.sealKeys.activeKid).toBe("k1");
  });
});
