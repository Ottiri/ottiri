// The signed registration request: the shared vectors (a Rust test in ottiri-protocol reuses the
// same file), and the strict parsing of the body and of the request.
import { createPrivateKey, sign } from "node:crypto";
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { GatewayError } from "../../core/errors.ts";
import { isEnvelopeShaped, MAX_REGISTER_BODY, parseRegisterBody, REGISTER_CONTEXT, registerMessage, verifyRegisterSignature, withinWindow } from "../../core/request.ts";
import { MAX_CHAIN_LEN } from "../../../relay/src/chain.ts";
import { registerBody, TestKey, TestRing } from "../ring.ts";

type Case = { name: string; seed: string; signKey: string; requestJson: string; request: string; message: string; sig: string };
const vectors = JSON.parse(readFileSync(new URL("../vectors/gateway-register-v2.json", import.meta.url), "utf8")) as { context: string; cases: Case[] };
const b64u = (b: Uint8Array) => Buffer.from(b).toString("base64url");
const bytes = (v: unknown) => new TextEncoder().encode(typeof v === "string" ? v : JSON.stringify(v));

describe("the signed bytes (shared vectors)", () => {
  it("the context is the one constant", () => {
    expect(REGISTER_CONTEXT).toBe("ottiri-gateway-register-v2\n");
    expect(vectors.context).toBe(REGISTER_CONTEXT);
    expect(vectors.cases.length).toBeGreaterThanOrEqual(4);
  });

  for (const c of vectors.cases) {
    it(c.name, async () => {
      expect(c.request).toBe(b64u(Buffer.from(c.requestJson, "utf8")));
      const message = registerMessage(c.request);
      expect(b64u(message)).toBe(c.message);
      const priv = createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b657004220420", "hex"), Buffer.from(c.seed, "hex")]), format: "der", type: "pkcs8" });
      expect(b64u(sign(null, message, priv))).toBe(c.sig);
      const sig = new Uint8Array(Buffer.from(c.sig, "base64url"));
      expect(await verifyRegisterSignature({ requestPart: c.request, signKey: c.signKey, sig })).toBe(true);
      // The gateway's parser reads the same request.
      const env = parseRegisterBody(bytes({ request: c.request, signKey: c.signKey, sig: c.sig, rosters: ["oro1.a.b"] }));
      expect(env.request.at).toBe(JSON.parse(c.requestJson).at);
      expect(env.request.proof.type).toBe(JSON.parse(c.requestJson).proof.type);
      // Any other request string, key or signature fails.
      const other = vectors.cases.find((x) => x.signKey !== c.signKey)!;
      expect(await verifyRegisterSignature({ requestPart: c.request, signKey: other.signKey, sig })).toBe(false);
      expect(await verifyRegisterSignature({ requestPart: `${c.request}A`, signKey: c.signKey, sig })).toBe(false);
      const flipped = sig.slice();
      flipped[40]! ^= 1;
      expect(await verifyRegisterSignature({ requestPart: c.request, signKey: c.signKey, sig: flipped })).toBe(false);
      // The signature does not cover the JSON alone: the same JSON under another context is another message.
      expect(Buffer.from(message).toString()).toBe(`ottiri-gateway-register-v2\n${c.request}`);
    });
  }
});

describe("strict parsing", () => {
  const ring = new TestRing();
  const good = () => registerBody({ ringId: ring, platform: "ios", deviceToken: "t0", at: 1796000000, proof: { type: "grant" } }, ring.phone, ring.tokens);
  const refused = (body: unknown) => {
    try {
      parseRegisterBody(bytes(body));
    } catch (e) {
      expect(e).toBeInstanceOf(GatewayError);
      return (e as GatewayError).code;
    }
    return "accepted";
  };
  const withRequest = (json: string) => ({ ...good(), request: b64u(Buffer.from(json)) });

  it("accepts a well-formed body", () => {
    const e = parseRegisterBody(bytes(good()));
    expect(e.request).toEqual({ ringId: ring.id, platform: "ios", deviceToken: "t0", at: 1796000000, proof: { type: "grant" } });
    expect(e.signKey).toBe(ring.phone.signKey);
    expect(e.rosters).toEqual(ring.tokens);
  });

  it("the body: not JSON, duplicate or unknown or missing fields, bad key, bad signature, bad rosters", () => {
    const g = good();
    const cases: unknown[] = [
      "{not json",
      "[]",
      `{"request":"${g.request}","request":"${g.request}","signKey":"${g.signKey}","sig":"${g.sig}","rosters":["x"]}`,
      { ...g, extra: 1 },
      { request: g.request, signKey: g.signKey, sig: g.sig },
      { ...g, signKey: "short" },
      { ...g, signKey: "A".repeat(43) /* a small-order point */ },
      { ...g, sig: g.sig.slice(2) },
      { ...g, sig: `${g.sig}=` },
      { ...g, rosters: [] },
      { ...g, rosters: "oro1.a.b" },
      { ...g, rosters: [1] },
      { ...g, rosters: Array(4097).fill("x") },
      { ...g, request: "" },
      { ...g, request: `${g.request}=` },
      { ...g, request: `${g.request.slice(0, -1)}+` },
      { ...g, request: "A".repeat(32 * 1024 + 4) },
      // Non-canonical base64url: unused trailing bits set.
      { ...g, request: "e30B" + "B" },
    ];
    for (const c of cases) expect(refused(c), JSON.stringify(c).slice(0, 80)).toBe("bad_request");
  });

  it("a body is measured before it is read: strings only, one object, one list, no more of them than a chain holds", () => {
    const enc = (s: string) => new TextEncoder().encode(s);
    const text = JSON.stringify(good());
    expect(isEnvelopeShaped(enc(text))).toBe(true);
    expect(isEnvelopeShaped(enc(JSON.stringify(good(), null, 2)))).toBe(true);
    const tokens = (n: number) => JSON.stringify({ ...good(), rosters: Array.from({ length: n }, () => "x") });
    expect(isEnvelopeShaped(enc(tokens(MAX_CHAIN_LEN)))).toBe(true);
    expect(isEnvelopeShaped(enc(tokens(MAX_CHAIN_LEN + 8)))).toBe(false);
    // Small values without end: a body of 4 MiB would become a tree of more than 100 MB.
    for (const unit of ["{}", "0", "[]", '{"a":0}', "null", "true", '""', '"a":"b"']) {
      const n = Math.floor((MAX_REGISTER_BODY - 20) / (unit.length + 1));
      const body = enc(`{"rosters":[${Array.from({ length: n }, () => unit).join(",")}]}`);
      expect(body.length).toBeLessThanOrEqual(MAX_REGISTER_BODY);
      expect(isEnvelopeShaped(body), unit).toBe(false);
      expect(refused(new TextDecoder().decode(body)), unit).toBe("bad_request");
    }
    for (const s of ["", '"', '{"a":"b', '{"a":"b\\n"}', '{"a":-1}', '[["a"]]']) expect(isEnvelopeShaped(enc(s)), s).toBe(false);
    // Escapes never occur in what the fields hold, and each one costs memory: not accepted.
    expect(refused(text.replace("oro1", "\\u006fro1"))).toBe("bad_request");
  });

  it("the request: version, duplicate and unknown fields, integers, field limits", () => {
    const base = { v: 2, ringId: ring.id, platform: "ios", at: 1796000000, proof: { type: "grant" } };
    const j = (o: unknown) => JSON.stringify(o);
    const cases: string[] = [
      j({ ...base, v: 1 }),
      j({ ...base, v: "2" }),
      j({ ...base, extra: true }),
      `{"v":2,"ringId":"${ring.id}","platform":"ios","platform":"android","at":1796000000,"proof":{"type":"grant"}}`,
      `{"v":2,"ringId":"${ring.id}","platform":"ios","at":1796000000,"proof":{"type":"grant","type":"hosted"}}`,
      j({ ...base, ringId: "short" }),
      j({ ...base, ringId: `${ring.id}A` }),
      j({ ...base, platform: "windows" }),
      `{"v":2,"ringId":"${ring.id}","platform":"ios","at":1796000000.5,"proof":{"type":"grant"}}`,
      `{"v":2,"ringId":"${ring.id}","platform":"ios","at":1e9,"proof":{"type":"grant"}}`,
      `{"v":2,"ringId":"${ring.id}","platform":"ios","at":-1,"proof":{"type":"grant"}}`,
      `{"v":2,"ringId":"${ring.id}","platform":"ios","at":9007199254740993,"proof":{"type":"grant"}}`,
      j({ ...base, at: "1796000000" }),
      j({ ...base, deviceToken: "" }),
      j({ ...base, deviceToken: "has space" }),
      j({ ...base, deviceToken: 42 }),
      j({ ...base, deviceToken: null }),
      j({ ...base, deviceToken: "x".repeat(4097) }),
      j({ ...base, apnsEnv: "production" }),
      j({ ...base, deviceToken: "t", apnsEnv: "staging" }),
      j({ ...base, platform: "android", deviceToken: "t", apnsEnv: "development" }),
      j({ v: 2, ringId: ring.id, platform: "ios", at: 1 }),
      j({ ...base, proof: { type: "paypal" } }),
      j({ ...base, proof: { type: "entitlement", token: "oet1.a.b" } }),
      j({ ...base, proof: { type: "grant", claim: "A".repeat(43) } }),
      j({ ...base, proof: { type: "appstore" } }),
      j({ ...base, proof: { type: "appstore", signedTransaction: "x".repeat(16 * 1024 + 1) } }),
      j({ ...base, proof: { type: "play", purchaseToken: "has space" } }),
      j({ ...base, proof: { type: "hosted" } }),
      j({ ...base, proof: { type: "hosted", token: 7 } }),
      "[]",
      "﻿" + j(base),
    ];
    for (const c of cases) expect(refused(withRequest(c)), c.slice(0, 120)).toBe("bad_request");
    expect(refused(withRequest(j(base)))).toBe("accepted");
    expect(refused({ ...good(), request: b64u(Uint8Array.from([0x7b, 0xff, 0x7d])) })).toBe("bad_request");
  });

  it("a tampered request, key, platform or proof no longer verifies", async () => {
    const g = good();
    const ok = parseRegisterBody(bytes(g));
    expect(await verifyRegisterSignature(ok)).toBe(true);
    const edit = (f: (r: Record<string, unknown>) => void) => {
      const r = JSON.parse(Buffer.from(g.request, "base64url").toString());
      f(r);
      return parseRegisterBody(bytes({ ...g, request: b64u(Buffer.from(JSON.stringify(r))) }));
    };
    for (const e of [
      edit((r) => (r.platform = "android")),
      edit((r) => (r.proof = { type: "hosted", token: "oet1.a.b" })),
      edit((r) => (r.deviceToken = "other")),
      edit((r) => (r.at = 1796000001)),
      edit((r) => (r.ringId = new TestRing().id)),
      parseRegisterBody(bytes({ ...g, signKey: new TestKey().signKey })),
    ]) {
      expect(await verifyRegisterSignature(e)).toBe(false);
    }
  });

  it("the timestamp window is 5 minutes either way, inclusive", () => {
    const now = 1796000000_000;
    expect(withinWindow(1796000000, now)).toBe(true);
    expect(withinWindow(1796000000 - 300, now)).toBe(true);
    expect(withinWindow(1796000000 + 300, now)).toBe(true);
    expect(withinWindow(1796000000 - 301, now)).toBe(false);
    expect(withinWindow(1796000000 + 301, now)).toBe(false);
    expect(withinWindow(1796000000 - 300, now + 1)).toBe(false);
  });
});
