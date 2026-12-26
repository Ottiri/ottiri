// Section 2: base64url, strict JSON, integers, SHA-256, strict Ed25519.

import { createHash } from "node:crypto";
import { describe, expect, it } from "vitest";
import { decode, decodeArray, decodedLen, encode } from "../../src/b64.ts";
import { decompress, isSignKey, isSmallOrder, signatureShapeOk, verifyStrict } from "../../src/ed25519.ts";
import { MAX_DEPTH, Num, overCap, parseObject, parseObjectBytes, readSafeInt, readU32, readU64, tryParseObject, utf8Len } from "../../src/json.ts";
import { sha256 } from "../../src/sha256.ts";
import { Keys } from "../helpers.ts";

describe("b64", () => {
  it("round-trips and knows decoded lengths", () => {
    for (let n = 0; n < 40; n++) {
      const b = Uint8Array.from({ length: n }, (_, i) => (i * 37) & 0xff);
      const s = encode(b);
      expect(decode(s)).toEqual(b);
      expect(decodedLen(s.length)).toBe(n);
    }
    expect(decodedLen(1)).toBeNull();
    expect(decodedLen(5)).toBeNull();
  });
  it("refuses every non-canonical spelling", () => {
    for (const bad of ["AA==", "AA=", "A", "AB", "AAB", "+/AA", "AA AA", "AA\n", "ÄA"]) expect(decode(bad), bad).toBeNull();
    expect(decode("AA")).toEqual(new Uint8Array([0]));
  });
  it("decodeArray checks the length first", () => {
    const s = encode(new Uint8Array(32).fill(7));
    expect(decodeArray(s, 32)).toEqual(new Uint8Array(32).fill(7));
    expect(decodeArray(s, 64)).toBeNull();
    expect(decodeArray(encode(new Uint8Array(31)), 32)).toBeNull();
  });
});

describe("strict JSON", () => {
  it("refuses duplicates at any depth", () => {
    expect(tryParseObject('{"a":1,"b":{"c":[{"d":1}]}}')).not.toBeNull();
    for (const bad of ['{"a":1,"a":2}', '{"a":{"b":1,"b":1}}', '{"a":[{"b":1,"b":1}]}', '{"a":1,"\\u0061":2}']) expect(tryParseObject(bad), bad).toBeNull();
  });
  it("is one object and nothing else", () => {
    for (const bad of ["", "[1]", "null", '"t"', "{", '{"a":1} x', '{"a":1,}', '{"a":[1,]}', "{'a':1}", '{"a":01}', '{"a":.5}', '{"a":1.}', '{"a":+1}', '{"a":NaN}', '{"a":"\t"}', '﻿{"a":1}', '{"a":"\\x"}', '{"a":tru}']) {
      expect(tryParseObject(bad), JSON.stringify(bad)).toBeNull();
    }
    expect(tryParseObject(' \t\r\n{"a" : [ 1 , "x" , true , false , null ] } \n')).not.toBeNull();
    expect(parseObject('{"__proto__":1}').__proto__).toBeInstanceOf(Num);
  });
  it("refuses lone surrogate escapes, keeps escaped pairs", () => {
    expect(tryParseObject('{"a":"\\ud800"}')).toBeNull();
    expect(tryParseObject('{"a":"\\udc00\\ud800"}')).toBeNull();
    expect(tryParseObject('{"a":"\\ud800\\u0041"}')).toBeNull();
    expect(tryParseObject('{"a":"\\ud800x"}')).toBeNull();
    expect(parseObject('{"a":"\\ud83d\\ude00"}').a).toBe("😀");
    expect(parseObject('{"a":"\\"\\\\\\/\\b\\f\\n\\r\\t\\u00e9"}').a).toBe('"\\/\b\f\n\r\té');
  });
  it("refuses invalid UTF-8 and non-finite numbers", () => {
    expect(parseObjectBytes(Uint8Array.from([0x7b, 0x22, 0xff, 0x22, 0x3a, 0x31, 0x7d]))).toBeNull();
    expect(parseObjectBytes(new TextEncoder().encode('{"é":1}'))).not.toBeNull();
    for (const n of ["1e999", "-1e999", "1e309", "1" + "0".repeat(400)]) expect(tryParseObject(`{"x":${n}}`), n).toBeNull();
    expect(tryParseObject('{"x":1.5e308}')).not.toBeNull();
    expect(tryParseObject('{"x":1e-400}')).not.toBeNull();
  });
  it("nests at most 127 levels, the top-level object included", () => {
    const deep = (n: number) => `{"x":${"[".repeat(n - 1)}${"]".repeat(n - 1)}}`;
    expect(MAX_DEPTH).toBe(127);
    expect(tryParseObject(deep(127))).not.toBeNull();
    expect(tryParseObject(deep(128))).toBeNull();
    expect(tryParseObject("[".repeat(100_000))).toBeNull();
  });
  it("reads integers by their lexeme (section 2)", () => {
    const n = (s: string) => parseObject(`{"x":${s}}`).x;
    expect(readU64(n("0"))).toEqual({ kind: "safe", n: 0 });
    expect(readU64(n("9007199254740991"))).toEqual({ kind: "safe", n: 9007199254740991 });
    expect(readU64(n("9007199254740992"))).toEqual({ kind: "big" });
    expect(readU64(n("18446744073709551615"))).toEqual({ kind: "big" });
    for (const bad of ["18446744073709551616", "-0", "-1", "1.0", "1e2", "1E2", '"1"', "null", "true"]) expect(readU64(n(bad)), bad).toEqual({ kind: "bad" });
    expect(readU32(n("4294967295"))).toBe(4294967295);
    expect(readU32(n("4294967296"))).toBeNull();
    expect(readSafeInt(n("9007199254740992"))).toBeNull();
    expect(readSafeInt(n("7"))).toBe(7);
  });
  it("counts UTF-8 bytes", () => {
    expect(utf8Len("a")).toBe(1);
    expect(utf8Len("é")).toBe(2);
    expect(utf8Len("€")).toBe(3);
    expect(utf8Len("😀")).toBe(4);
    expect(overCap("€".repeat(3), 8)).toBe(true);
    expect(overCap("€".repeat(2), 8)).toBe(false);
  });
});

describe("sha256", () => {
  it("matches node:crypto", () => {
    for (const n of [0, 1, 55, 56, 63, 64, 65, 1000, 100_000]) {
      const b = Uint8Array.from({ length: n }, (_, i) => (i * 131 + 7) & 0xff);
      expect(Buffer.from(sha256(b)).toString("hex"), String(n)).toBe(createHash("sha256").update(b).digest("hex"));
    }
  });
});

const L = (1n << 252n) + 27742317777372353535851937790883648493n;

function addLtoS(sig: Uint8Array): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(sig);
  let s = 0n;
  for (let i = 63; i >= 32; i--) s = (s << 8n) | BigInt(out[i]!);
  s += L;
  for (let i = 32; i < 64; i++) {
    out[i] = Number(s & 0xffn);
    s >>= 8n;
  }
  return out;
}

describe("strict Ed25519", () => {
  const k = new Keys(3);
  const msg = new TextEncoder().encode("m");
  it("verifies a good signature and refuses another message", async () => {
    const sig = k.sign(msg);
    expect(await verifyStrict(k.signKey, msg, sig)).toBe(true);
    expect(await verifyStrict(k.signKey, new TextEncoder().encode("n"), sig)).toBe(false);
  });
  it("refuses S + L", async () => {
    const sig = addLtoS(k.sign(msg));
    expect(signatureShapeOk(sig)).toBe(false);
    expect(await verifyStrict(k.signKey, msg, sig)).toBe(false);
  });
  it("refuses a small-order R and small-order keys", async () => {
    const sig = k.sign(msg);
    const identity = new Uint8Array(32);
    identity[0] = 1;
    const bad = new Uint8Array(sig);
    bad.set(identity, 0);
    expect(signatureShapeOk(bad)).toBe(false);
    expect(isSmallOrder(decompress(identity)!)).toBe(true);
    expect(isSignKey(encode(identity))).toBe(false);
    expect(isSignKey(encode(new Uint8Array(32)))).toBe(false); // y = 0: order 4
    expect(isSignKey(k.signKey)).toBe(true);
  });
  it("refuses what is not a point", () => {
    // y = 2 has no x on the curve.
    const y2 = new Uint8Array(32);
    y2[0] = 2;
    expect(decompress(y2)).toBeNull();
    expect(isSignKey("not a key")).toBe(false);
  });
});
