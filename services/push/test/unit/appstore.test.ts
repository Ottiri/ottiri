import { beforeAll, describe, expect, it } from "vitest";
import { type AppleConfig, JwsError, verifyAppleJws, verifySignedTransaction } from "../../core/appstore.ts";
import { b64decode } from "../../core/b64.ts";
import { parseCertificate } from "../../core/der.ts";
import { type FakeChain, makeChain, makeRoot, rootB64, signJws, transactionPayload } from "../fakes/storekit.ts";

const NOW = Date.UTC(2026, 9, 1, 12);
let root: Awaited<ReturnType<typeof makeRoot>>;
let chain: FakeChain;
let cfg: AppleConfig;

const tx = (o: Partial<Parameters<typeof transactionPayload>[0]> = {}) =>
  transactionPayload({
    originalTransactionId: "2000000123",
    productId: "push.monthly",
    bundleId: "com.ottiri.app",
    expiresDate: NOW + 86400_000,
    signedDate: NOW,
    ...o,
  });

beforeAll(async () => {
  root = await makeRoot();
  chain = await makeChain(root);
  cfg = {
    rootCerts: [b64decode(rootB64(root.cert))],
    bundleId: "com.ottiri.app",
    environments: ["Production"],
    issuerId: "i",
    keyId: "k",
    privateKeyPem: "",
    apiBaseProd: "",
    apiBaseSandbox: "",
    productTiers: { "push.monthly": "push" },
  };
});

async function refused(p: Promise<unknown>, msg: RegExp) {
  await expect(p).rejects.toThrow(JwsError);
  await expect(p).rejects.toThrow(msg);
}

describe("StoreKit JWS", () => {
  it("parses the fake chain's certificates", () => {
    const [leaf, int, r] = chain.x5c.map((c) => parseCertificate(b64decode(c)));
    expect(leaf!.curve).toBe("P-256");
    expect(int!.isCA).toBe(true);
    expect(r!.curve).toBe("P-384");
    expect(leaf!.sigAlg).toBe("SHA-384");
  });

  it("accepts a valid transaction", async () => {
    const info = await verifySignedTransaction(await signJws(chain, tx()), cfg, NOW);
    expect(info).toMatchObject({ originalTransactionId: "2000000123", productId: "push.monthly", environment: "Production" });
  });

  it("refuses a foreign root", async () => {
    const other = await makeChain(await makeRoot());
    await refused(verifyAppleJws(await signJws(other, tx()), cfg.rootCerts, NOW), /pinned/);
  });

  it("refuses an intermediate not signed by the root", async () => {
    const bad = await makeChain(root, { brokenIntermediate: true });
    await refused(verifyAppleJws(await signJws(bad, tx()), cfg.rootCerts, NOW), /intermediate not signed/);
  });

  it("refuses a chain without Apple's marker OIDs", async () => {
    await refused(verifyAppleJws(await signJws(await makeChain(root, { noLeafOid: true }), tx()), cfg.rootCerts, NOW), /leaf lacks/);
    await refused(verifyAppleJws(await signJws(await makeChain(root, { noIntermediateOid: true }), tx()), cfg.rootCerts, NOW), /intermediate lacks/);
  });

  it("refuses an intermediate that is not a CA", async () => {
    await refused(verifyAppleJws(await signJws(await makeChain(root, { intermediateNotCa: true }), tx()), cfg.rootCerts, NOW), /not a CA/);
  });

  it("refuses certificates outside their validity at signedDate", async () => {
    const short = await makeChain(root, { notAfter: new Date(NOW - 1000) });
    await refused(verifyAppleJws(await signJws(short, tx()), cfg.rootCerts, NOW), /not valid/);
  });

  it("refuses a forged JWS signature", async () => {
    const jws = await signJws(chain, tx());
    const [h, , s] = jws.split(".");
    const forgedPayload = (await signJws(chain, tx({ productId: "hosted.monthly" }))).split(".")[1];
    await refused(verifyAppleJws(`${h}.${forgedPayload}.${s}`, cfg.rootCerts, NOW), /bad JWS signature/);
  });

  it("refuses alg other than ES256 and a wrong-length x5c", async () => {
    await refused(verifyAppleJws(await signJws(chain, tx(), { alg: "HS256" }), cfg.rootCerts, NOW), /ES256/);
    await refused(verifyAppleJws(await signJws(chain, tx(), { x5c: chain.x5c.slice(0, 2) }), cfg.rootCerts, NOW), /exactly three/);
  });

  it("refuses wrong bundleId, environment and type", async () => {
    await refused(verifySignedTransaction(await signJws(chain, tx({ bundleId: "com.other" })), cfg, NOW), /bundleId/);
    await refused(verifySignedTransaction(await signJws(chain, tx({ environment: "Sandbox" })), cfg, NOW), /environment/);
    await refused(verifySignedTransaction(await signJws(chain, tx({ type: "Consumable" })), cfg, NOW), /auto-renewable/);
  });

  it("refuses garbage", async () => {
    await refused(verifyAppleJws("a.b", cfg.rootCerts, NOW), /compact/);
    await refused(verifyAppleJws("e30.e30.AA", cfg.rootCerts, NOW), /ES256/);
  });
});
