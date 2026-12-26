// Test key material: generated per run, never real credentials.

import { webcrypto } from "node:crypto";
import { b64encode } from "../../core/b64.ts";

const subtle = webcrypto.subtle as SubtleCrypto;

function toPem(der: ArrayBuffer, label: string): string {
  const b64 = b64encode(new Uint8Array(der)).replace(/(.{64})/g, "$1\n");
  return `-----BEGIN ${label}-----\n${b64}\n-----END ${label}-----\n`;
}

export async function ed25519Jwk(): Promise<JsonWebKey> {
  const kp = (await subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])) as CryptoKeyPair;
  return subtle.exportKey("jwk", kp.privateKey);
}

export async function es256P8(): Promise<{ pem: string; publicKey: CryptoKey }> {
  const kp = (await subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"])) as CryptoKeyPair;
  return { pem: toPem(await subtle.exportKey("pkcs8", kp.privateKey), "PRIVATE KEY"), publicKey: kp.publicKey };
}

export async function rsaServiceAccount(tokenUri: string, email = "gateway@test.iam.gserviceaccount.com"): Promise<{ json: string; publicKey: CryptoKey }> {
  const kp = (await subtle.generateKey(
    { name: "RSASSA-PKCS1-v1_5", modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: "SHA-256" },
    true,
    ["sign", "verify"],
  )) as CryptoKeyPair;
  const json = JSON.stringify({
    type: "service_account",
    client_email: email,
    private_key: toPem(await subtle.exportKey("pkcs8", kp.privateKey), "PRIVATE KEY"),
    token_uri: tokenUri,
  });
  return { json, publicKey: kp.publicKey };
}

export function aesKeyB64(): string {
  return b64encode(webcrypto.getRandomValues(new Uint8Array(32)));
}

export function randomId(prefix = ""): string {
  return prefix + b64encode(webcrypto.getRandomValues(new Uint8Array(18))).replace(/\+/g, "-").replace(/\//g, "_");
}
