// Prints fresh gateway key material for a deployment (npm run keys). Nothing is written to disk and
// nothing is sent anywhere: copy each value into the place named next to it, then clear the terminal.
//
//   ENTITLEMENT_SIGNING_JWK   gateway secret (signs entitlement tokens)
//   its public x              GATEWAY_PUBLIC_KEYS of the Hosted Relay, and the app's gateway keys
//   PUSH_BLOB_KEYS            gateway secret (seals push blobs and stored Play tokens)
//   PUSH_BLOB_ACTIVE_KID      gateway var
//
// Run: node --experimental-strip-types scripts/generate-keys.ts [--blob-kid <kid>]

import { b64encode } from "../core/b64.ts";
import { entitlementKid } from "../core/entitlement.ts";

const KID_RE = /^[A-Za-z0-9_-]{1,32}$/;

function arg(name: string): string | undefined {
  const i = process.argv.indexOf(name);
  return i >= 0 ? process.argv[i + 1] : undefined;
}

const blobKid = arg("--blob-kid") ?? `k${new Date().toISOString().slice(0, 10).replace(/-/g, "")}`;
if (!KID_RE.test(blobKid)) throw new Error(`--blob-kid must match ${KID_RE}`);

const pair = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])) as CryptoKeyPair;
const jwk = await crypto.subtle.exportKey("jwk", pair.privateKey);
const signingJwk = { kty: "OKP", crv: "Ed25519", d: jwk.d, x: jwk.x };
const kid = await entitlementKid(new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey)));
const blobKey = b64encode(crypto.getRandomValues(new Uint8Array(32)));

const lines = [
  "# Push Gateway secrets (wrangler secret put NAME, or Deno Deploy environment variables):",
  `ENTITLEMENT_SIGNING_JWK=${JSON.stringify(signingJwk)}`,
  `PUSH_BLOB_KEYS=${JSON.stringify({ [blobKid]: blobKey })}`,
  "# Push Gateway var:",
  `PUSH_BLOB_ACTIVE_KID=${blobKid}`,
  "",
  `# Public (kid ${kid}): the Hosted Relay's GATEWAY_PUBLIC_KEYS and the app's gateway keys. /v1/keys lists it too.`,
  `GATEWAY_PUBLIC_KEY=${jwk.x}`,
  "",
  "# Rotating later: keep the old x in ENTITLEMENT_PREVIOUS_PUBLIC_KEYS and the old blob kid in PUSH_BLOB_KEYS (push/README).",
];
console.log(lines.join("\n"));
