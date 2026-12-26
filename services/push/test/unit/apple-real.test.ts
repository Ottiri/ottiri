// The DER reader against Apple's real certificates (public, downloaded from apple.com/certificateauthority).
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { OID_APPLE_INTERMEDIATE, verifyIssuedBy } from "../../core/appstore.ts";
import { parseCertificate } from "../../core/der.ts";

const load = (f: string) => new Uint8Array(readFileSync(new URL(`../vectors/apple/${f}`, import.meta.url)));

describe("Apple's real PKI", () => {
  it("parses Apple Root CA - G3 and WWDR G6 and verifies the issuing signature", async () => {
    const rootDer = load("AppleRootCA-G3.cer");
    expect(createHash("sha256").update(rootDer).digest("hex")).toBe("63343abfb89a6a03ebb57e9b3f5fa7be7c4f5c756f3017b3a8c488c3653e9179");
    const root = parseCertificate(rootDer);
    const wwdr = parseCertificate(load("AppleWWDRCAG6.cer"));
    expect(root.curve).toBe("P-384");
    expect(root.isCA).toBe(true);
    expect(wwdr.isCA).toBe(true);
    expect(wwdr.extensionOids).toContain(OID_APPLE_INTERMEDIATE);
    expect(await verifyIssuedBy(wwdr, root)).toBe(true);
    expect(await verifyIssuedBy(root, root)).toBe(true);
    expect(await verifyIssuedBy(root, wwdr)).toBe(false);
  });
});
