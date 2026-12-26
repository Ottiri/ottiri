// The push Worker in local workerd, for tests of a client of POST /v2/access (npm run dev:access). It
// runs the regular entry on the real clock, on loopback, with throwaway keys and no store or push
// provider; its storage is gone when it stops. Never deploy it.
//
//   npm run --silent dev:access -- --port 47831 [--owner-code-hash <hash>]
//
// It prints one NAME=value per line, then "ready". GATEWAY_PUBLIC_KEYS is what a local Hosted Relay
// needs to accept the passes. Without --owner-code-hash it makes an owner code and prints it as well.
// SIGTERM or SIGINT stops it.

import net from "node:net";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { unstable_dev } from "wrangler";
import { b64encode } from "../core/b64.ts";
import { codeHash, displayCode, randomCode } from "../core/access.ts";

function arg(name: string): string | undefined {
  const i = process.argv.indexOf(name);
  return i >= 0 ? process.argv[i + 1] : undefined;
}

const port = Number(arg("--port") ?? "47831");
if (!Number.isInteger(port) || port <= 0 || port > 65535) throw new Error("--port must be a TCP port");
let hash = arg("--owner-code-hash");
if (hash !== undefined && !/^[A-Za-z0-9_-]{43}$/.test(hash)) throw new Error("--owner-code-hash must be a base64url SHA-256");
const lines: string[] = [];
if (hash === undefined) {
  const code = randomCode();
  hash = codeHash(code);
  lines.push(`OWNER_CODE=${displayCode(code)}`);
}

// A port in use would leave unstable_dev waiting forever.
await new Promise<void>((free, taken) => {
  const probe = net.createServer();
  probe.once("error", taken);
  probe.listen(port, "127.0.0.1", () => probe.close(() => free()));
});

const pair = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])) as CryptoKeyPair;
const jwk = await crypto.subtle.exportKey("jwk", pair.privateKey);
const dir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../adapters/workers");
const worker = await unstable_dev(path.join(dir, "index.ts"), {
  config: path.join(dir, "wrangler.local.jsonc"),
  // Not the developer's .dev.vars: only what is below.
  envFiles: [],
  vars: {
    ENTITLEMENT_SIGNING_JWK: JSON.stringify({ kty: "OKP", crv: "Ed25519", d: jwk.d, x: jwk.x }),
    PUSH_BLOB_KEYS: JSON.stringify({ k1: b64encode(crypto.getRandomValues(new Uint8Array(32))) }),
    PUSH_BLOB_ACTIVE_KID: "k1",
    PRODUCT_TIERS: "{}",
    OWNER_CODE_HASH: hash,
  },
  ip: "127.0.0.1",
  port,
  persist: false,
  logLevel: "warn",
  experimental: { disableExperimentalWarning: true, disableDevRegistry: true },
});

let stopping = false;
async function stop(): Promise<void> {
  if (stopping) return;
  stopping = true;
  await worker.stop();
  process.exit(0);
}
for (const s of ["SIGINT", "SIGTERM"] as const) process.on(s, () => void stop());

const url = `http://127.0.0.1:${port}`;
if (!(await fetch(`${url}/v1/keys`)).ok) throw new Error("the gateway did not start");
console.log([`GATEWAY_URL=${url}`, `GATEWAY_PUBLIC_KEYS=${jwk.x}`, ...lines, "ready"].join("\n"));
