// A fake Apple PKI (root P-384, WWDR-like intermediate P-384, receipt-signing leaf P-256) and a JWS
// signer for StoreKit transactions, renewal info and App Store Server Notifications. Node only:
// @peculiar/x509 needs the reflect-metadata polyfill, which is why it never enters runtime code.

import "reflect-metadata";
import * as x509 from "@peculiar/x509";
import { webcrypto } from "node:crypto";
import { b64encode, b64u, utf8 } from "../../core/b64.ts";
import { OID_APPLE_INTERMEDIATE, OID_APPLE_LEAF } from "../../core/appstore.ts";

const crypto = webcrypto as unknown as Crypto;
x509.cryptoProvider.set(crypto);

const P384 = { name: "ECDSA", namedCurve: "P-384" } as const;
const P256 = { name: "ECDSA", namedCurve: "P-256" } as const;
const SHA384 = { name: "ECDSA", hash: "SHA-384" } as const;
const NULL_VALUE = new Uint8Array([0x05, 0x00]);

export type ChainOptions = {
  /** Omit Apple's marker OIDs. */
  noLeafOid?: boolean;
  noIntermediateOid?: boolean;
  /** Sign the intermediate with a key other than the root's. */
  brokenIntermediate?: boolean;
  /** Intermediate without basicConstraints cA. */
  intermediateNotCa?: boolean;
  notAfter?: Date;
};

export type FakeChain = { root: x509.X509Certificate; x5c: string[]; leafKey: CryptoKey };

let serial = 1;
const nextSerial = () => (serial++).toString(16).padStart(2, "0");

async function gen(alg: EcKeyGenParams) {
  return (await crypto.subtle.generateKey(alg, true, ["sign", "verify"])) as CryptoKeyPair;
}

export async function makeRoot(name = "CN=Fake Apple Root CA - G3, O=Apple Inc., C=US"): Promise<{ cert: x509.X509Certificate; keys: CryptoKeyPair }> {
  const keys = await gen(P384);
  const cert = await x509.X509CertificateGenerator.createSelfSigned({
    serialNumber: nextSerial(),
    name,
    notBefore: new Date("2020-01-01T00:00:00Z"),
    notAfter: new Date("2045-01-01T00:00:00Z"),
    keys,
    signingAlgorithm: SHA384,
    extensions: [new x509.BasicConstraintsExtension(true, undefined, true)],
  });
  return { cert, keys };
}

export async function makeChain(root: { cert: x509.X509Certificate; keys: CryptoKeyPair }, o: ChainOptions = {}): Promise<FakeChain> {
  const notBefore = new Date("2020-01-01T00:00:00Z");
  const notAfter = o.notAfter ?? new Date("2040-01-01T00:00:00Z");
  const intKeys = await gen(P384);
  const wrongKeys = o.brokenIntermediate ? await gen(P384) : null;
  const intExt: x509.Extension[] = [new x509.BasicConstraintsExtension(!o.intermediateNotCa, 0, true)];
  if (!o.noIntermediateOid) intExt.push(new x509.Extension(OID_APPLE_INTERMEDIATE, false, NULL_VALUE));
  const intermediate = await x509.X509CertificateGenerator.create({
    serialNumber: nextSerial(),
    subject: "CN=Fake Apple Worldwide Developer Relations Certification Authority, OU=G6, O=Apple Inc., C=US",
    issuer: root.cert.subject,
    notBefore,
    notAfter,
    publicKey: intKeys.publicKey,
    signingKey: (wrongKeys ?? root.keys).privateKey,
    signingAlgorithm: SHA384,
    extensions: intExt,
  });
  const leafKeys = await gen(P256);
  const leafExt: x509.Extension[] = [new x509.BasicConstraintsExtension(false, undefined, true)];
  if (!o.noLeafOid) leafExt.push(new x509.Extension(OID_APPLE_LEAF, false, NULL_VALUE));
  const leaf = await x509.X509CertificateGenerator.create({
    serialNumber: nextSerial(),
    subject: "CN=Fake Prod ECC Mac App Store and iTunes Store Receipt Signing, O=Apple Inc., C=US",
    issuer: intermediate.subject,
    notBefore,
    notAfter,
    publicKey: leafKeys.publicKey,
    signingKey: intKeys.privateKey,
    signingAlgorithm: SHA384,
    extensions: leafExt,
  });
  const der = (c: x509.X509Certificate) => b64encode(new Uint8Array(c.rawData));
  return { root: root.cert, x5c: [der(leaf), der(intermediate), der(root.cert)], leafKey: leafKeys.privateKey };
}

export function rootB64(root: x509.X509Certificate): string {
  return b64encode(new Uint8Array(root.rawData));
}

export async function signJws(chain: FakeChain, payload: unknown, header: Record<string, unknown> = {}): Promise<string> {
  const h = b64u(utf8(JSON.stringify({ alg: "ES256", x5c: chain.x5c, ...header })));
  const p = b64u(utf8(JSON.stringify(payload)));
  const sig = new Uint8Array(await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, chain.leafKey, utf8(`${h}.${p}`)));
  return `${h}.${p}.${b64u(sig)}`;
}

export type TxFields = {
  originalTransactionId: string;
  productId: string;
  bundleId: string;
  environment?: "Production" | "Sandbox";
  expiresDate: number;
  signedDate: number;
  revocationDate?: number;
  type?: string;
};

export function transactionPayload(f: TxFields): Record<string, unknown> {
  return {
    transactionId: `${f.originalTransactionId}-${f.signedDate}`,
    originalTransactionId: f.originalTransactionId,
    bundleId: f.bundleId,
    productId: f.productId,
    purchaseDate: f.signedDate - 1000,
    originalPurchaseDate: f.signedDate - 1000,
    expiresDate: f.expiresDate,
    type: f.type ?? "Auto-Renewable Subscription",
    inAppOwnershipType: "PURCHASED",
    signedDate: f.signedDate,
    environment: f.environment ?? "Production",
    ...(f.revocationDate !== undefined ? { revocationDate: f.revocationDate, revocationReason: 0 } : {}),
  };
}
