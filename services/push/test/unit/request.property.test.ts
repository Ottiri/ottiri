// Properties of the signed request's readers that fixed bugs left behind (see CONTRIBUTING.md).

import fc from "fast-check";
import { describe, expect, it } from "vitest";
import { MAX_CHAIN_LEN } from "../../../relay/src/chain.ts";
import { b64u, fromB64u } from "../../core/b64.ts";
import { isEnvelopeShaped, parseRegisterBody } from "../../core/request.ts";
import { registerBody, TestKey } from "../ring.ts";

const bytes = (s: string) => new TextEncoder().encode(s);

/** How many objects, lists and strings (names included) a parsed value is made of. */
function parts(v: unknown): { objects: number; lists: number; strings: number; other: number } {
  const n = { objects: 0, lists: 0, strings: 0, other: 0 };
  const walk = (x: unknown) => {
    if (typeof x === "string") n.strings++;
    else if (Array.isArray(x)) {
      n.lists++;
      x.forEach(walk);
    } else if (x !== null && typeof x === "object") {
      n.objects++;
      for (const [, y] of Object.entries(x)) {
        n.strings++;
        walk(y);
      }
    } else n.other++;
  };
  walk(v);
  return n;
}

describe("a body from nobody we know", () => {
  // Bug: a body was parsed before anything was known about its sender. A few megabytes of `{},`
  // became a tree of over 100 MB, so one stranger could bring the gateway down.
  it("is parsed only when it has no more parts than an envelope", () => {
    const names = fc.constantFrom("request", "signKey", "sig", "rosters", "x");
    const json = fc.oneof(
      fc.json({ maxDepth: 3 }),
      fc.dictionary(names, fc.oneof(fc.base64String({ maxLength: 8 }), fc.array(fc.base64String({ maxLength: 4 }), { maxLength: 5 }))).map((o) => JSON.stringify(o)),
      // Many small parts: the cheapest way to a large tree.
      fc.tuple(fc.constantFrom("{}", "[]", '""', "0", "null", '{"a":"b"}'), fc.constantFrom(2, 3, MAX_CHAIN_LEN + 8, 9000)).map(([p, n]) => `{"rosters":[${Array(n).fill(p).join(",")}]}`),
    );
    fc.assert(
      fc.property(json, (text) => {
        if (!isEnvelopeShaped(bytes(text))) return;
        const n = parts(JSON.parse(text));
        expect(n).toMatchObject({ objects: 1, other: 0 });
        expect(n.lists).toBeLessThanOrEqual(1);
        expect(n.strings).toBeLessThanOrEqual(MAX_CHAIN_LEN + 7);
      }),
      { numRuns: 500 },
    );
  });

  it("is never refused for its shape when it is an envelope, however long its chain is", () => {
    const by = new TestKey(new Uint8Array(32).fill(7));
    fc.assert(
      fc.property(fc.constantFrom(1, 2, 300, MAX_CHAIN_LEN), fc.integer({ min: 0, max: 4e9 }), fc.constantFrom(undefined, 1, "\t"), (n, at, space) => {
        const body = registerBody({ ringId: b64u(new Uint8Array(32).fill(1)), platform: "ios", proof: { type: "grant" }, at }, by, Array(n).fill("oro1.a.b"));
        expect(parseRegisterBody(bytes(JSON.stringify(body, null, space))).rosters).toHaveLength(n);
      }),
      { numRuns: 30 },
    );
  });
});

describe("base64url", () => {
  // Bug: unused bits in the last character were ignored, so one value had several spellings, and a
  // changed token or hash passed as another text for the same bytes.
  it("bytes have exactly one spelling", () => {
    const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    fc.assert(
      fc.property(fc.uint8Array({ maxLength: 40, size: "max" }), fc.constantFrom(...alphabet), (raw, last) => {
        const text = b64u(raw);
        expect(fromB64u(text)).toEqual(new Uint8Array(raw));
        const other = text.slice(0, -1) + last;
        if (raw.length === 0 || other === text) return;
        let decoded: Uint8Array | null = null;
        try {
          decoded = fromB64u(other);
        } catch {
          return;
        }
        expect(decoded).not.toEqual(new Uint8Array(raw));
      }),
      { numRuns: 1000 },
    );
  });
});
