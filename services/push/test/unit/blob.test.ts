import { describe, expect, it } from "vitest";
import { destinationHash, importSealKeys, openBlob, openPlayToken, sealBlob, sealPlayToken } from "../../core/blob.ts";
import { aesKeyB64 } from "../fakes/keys.ts";

const claims = {
  ref: "ios:1",
  signKey: "k".repeat(43),
  tokenHash: "h".repeat(43),
  platform: "ios" as const,
  deviceToken: "abcd",
  apnsEnv: "production" as const,
  expiresAt: 1000,
};

describe("push blobs", () => {
  it("round-trips and fails closed on tampering", async () => {
    const keys = await importSealKeys({ k1: aesKeyB64() }, "k1");
    const blob = await sealBlob(keys, claims);
    expect(blob).toMatch(/^opb1\.k1\./);
    expect(await openBlob(keys, blob)).toEqual({ v: 2, ...claims });
    const body = blob.split(".")[2]!;
    const flipped = body.slice(0, 20) + (body[20] === "A" ? "B" : "A") + body.slice(21);
    expect(await openBlob(keys, `opb1.k1.${flipped}`)).toBeNull();
    expect(await openBlob(keys, "opb1.k1.AAAA")).toBeNull();
    expect(await openBlob(keys, "nonsense")).toBeNull();
  });

  it("keeps opening blobs sealed with an older kid after rotation; unknown kid fails", async () => {
    const old = aesKeyB64();
    const before = await importSealKeys({ k1: old }, "k1");
    const blob = await sealBlob(before, claims);
    const after = await importSealKeys({ k1: old, k2: aesKeyB64() }, "k2");
    expect(await openBlob(after, blob)).not.toBeNull();
    expect(await sealBlob(after, claims)).toMatch(/^opb1\.k2\./);
    const other = await importSealKeys({ k9: aesKeyB64() }, "k9");
    expect(await openBlob(other, blob)).toBeNull();
    // The kid is bound into the AAD: relabelling a blob does not open it.
    const twin = await importSealKeys({ k1: old, k3: old }, "k1");
    expect(await openBlob(twin, blob.replace("opb1.k1.", "opb1.k3."))).toBeNull();
  });

  it("the destination hash covers platform, APNs environment and token", async () => {
    const h = await destinationHash("ios", "production", "abcd");
    expect(h).toMatch(/^[A-Za-z0-9_-]{43}$/);
    expect(await destinationHash("ios", "production", "abcd")).toBe(h);
    for (const other of [await destinationHash("ios", "development", "abcd"), await destinationHash("android", undefined, "abcd"), await destinationHash("ios", "production", "abce")]) {
      expect(other).not.toBe(h);
    }
  });

  it("seals Play tokens under a separate context", async () => {
    const keys = await importSealKeys({ k1: aesKeyB64() }, "k1");
    const sealed = await sealPlayToken(keys, "purchase-token");
    expect(await openPlayToken(keys, sealed)).toBe("purchase-token");
    expect(await openBlob(keys, sealed)).toBeNull();
  });

  it("rejects bad key configuration", async () => {
    await expect(importSealKeys({ k1: aesKeyB64() }, "k2")).rejects.toThrow(/ACTIVE_KID/);
    await expect(importSealKeys({ k1: "AAAA" }, "k1")).rejects.toThrow(/32 bytes/);
  });
});
