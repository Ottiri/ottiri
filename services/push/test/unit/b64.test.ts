import { describe, expect, it } from "vitest";
import { b64u, fromB64u } from "../../core/b64.ts";

describe("fromB64u", () => {
  it("round-trips every length", () => {
    for (let n = 0; n < 40; n++) {
      const bytes = Uint8Array.from({ length: n }, (_, i) => (i * 37) & 0xff);
      expect(fromB64u(b64u(bytes))).toEqual(bytes);
    }
  });

  it("refuses every non-canonical spelling (ottiri RELAY.md section 2)", () => {
    for (const bad of ["AA==", "AA=", "A", "AB", "AAB", "+/AA", "AA AA", "AA\n", "ÄA", "AAAAB"]) {
      expect(() => fromB64u(bad), JSON.stringify(bad)).toThrow();
    }
    expect(fromB64u("AA")).toEqual(new Uint8Array([0]));
    expect(fromB64u("AAA")).toEqual(new Uint8Array([0, 0]));
    expect(fromB64u("")).toEqual(new Uint8Array([]));
  });
});
