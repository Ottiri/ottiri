import { beforeAll, describe, expect, it } from "vitest";
import { type AppleConfig, JwsError, verifySignedTransaction } from "../../core/appstore.ts";
import { b64decode } from "../../core/b64.ts";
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

describe("StoreKit JWS", () => {
  it("accepts a valid transaction", async () => {
    const info = await verifySignedTransaction(await signJws(chain, tx()), cfg, NOW);
    expect(info).toMatchObject({ originalTransactionId: "2000000123", productId: "push.monthly", environment: "Production" });
  });

  const jws = (o: Parameters<typeof makeChain>[1]) => async () => signJws(await makeChain(root, o), tx());
  const cases: [name: string, jws: () => Promise<string>, reason: RegExp][] = [
    ["a foreign root", async () => signJws(await makeChain(await makeRoot()), tx()), /pinned/],
    ["an intermediate not signed by the root", jws({ brokenIntermediate: true }), /intermediate not signed/],
    ["a leaf without Apple's marker", jws({ noLeafOid: true }), /leaf lacks/],
    ["an intermediate without Apple's marker", jws({ noIntermediateOid: true }), /intermediate lacks/],
    ["an intermediate that is not a CA", jws({ intermediateNotCa: true }), /not a CA/],
    ["a certificate that had ended at signedDate", jws({ notAfter: new Date(NOW - 1000) }), /not valid/],
    [
      "a payload that was not signed",
      async () => {
        const [h, , s] = (await signJws(chain, tx())).split(".");
        return `${h}.${(await signJws(chain, tx({ productId: "hosted.monthly" }))).split(".")[1]}.${s}`;
      },
      /bad JWS signature/,
    ],
    ["another alg", () => signJws(chain, tx(), { alg: "HS256" }), /ES256/],
    ["two certificates", () => signJws(chain, tx(), { x5c: chain.x5c.slice(0, 2) }), /exactly three/],
    ["another app", () => signJws(chain, tx({ bundleId: "com.other" })), /bundleId/],
    ["another environment", () => signJws(chain, tx({ environment: "Sandbox" })), /environment/],
    ["another kind of purchase", () => signJws(chain, tx({ type: "Consumable" })), /auto-renewable/],
    ["two parts", async () => "a.b", /compact/],
    ["an empty header", async () => "e30.e30.AA", /ES256/],
  ];
  it("refuses everything else, each for its own reason", async () => {
    for (const [name, make, reason] of cases) {
      const e = await verifySignedTransaction(await make(), cfg, NOW).then(() => null, (x: unknown) => x);
      expect(e, name).toBeInstanceOf(JwsError);
      expect((e as Error).message, name).toMatch(reason);
    }
  });
});
