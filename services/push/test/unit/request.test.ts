// The signed registration request: the shared vectors (a Rust test in ottiri-protocol reuses the
// same file), and the measure of a body before it is read. What is refused field by field is in
// test/http/register.test.ts.
import { createPrivateKey, sign } from "node:crypto";
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { GatewayError } from "../../core/errors.ts";
import { isEnvelopeShaped, MAX_REGISTER_BODY, parseRegisterBody, registerMessage, verifyRegisterSignature } from "../../core/request.ts";
import { MAX_CHAIN_LEN } from "../../../relay/src/chain.ts";
import { registerBody, TestRing } from "../ring.ts";

type Case = { name: string; seed: string; signKey: string; requestJson: string; request: string; message: string; sig: string };
const vectors = JSON.parse(readFileSync(new URL("../vectors/gateway-register-v2.json", import.meta.url), "utf8")) as { context: string; cases: Case[] };
const b64u = (b: Uint8Array) => Buffer.from(b).toString("base64url");
const bytes = (v: unknown) => new TextEncoder().encode(typeof v === "string" ? v : JSON.stringify(v));

describe("the signed bytes (shared vectors)", () => {
  it("every kind of proof has a case", () => {
    expect(vectors.cases.map((c) => JSON.parse(c.requestJson).proof.type).sort()).toEqual(["appstore", "grant", "hosted", "play"]);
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

  it("accepts a well-formed body", () => {
    const e = parseRegisterBody(bytes(good()));
    expect(e.request).toEqual({ ringId: ring.id, platform: "ios", deviceToken: "t0", at: 1796000000, proof: { type: "grant" } });
    expect(e.signKey).toBe(ring.phone.signKey);
    expect(e.rosters).toEqual(ring.tokens);
    // A time after January 2038 is a time too.
    const late = registerBody({ ringId: ring, platform: "ios", deviceToken: "t0", at: 4_000_000_000, proof: { type: "grant" } }, ring.phone, ring.tokens);
    expect(parseRegisterBody(bytes(late)).request.at).toBe(4_000_000_000);
  });

  it("a body is measured before it is read: strings only, one object, one list, no more of them than a chain holds", () => {
    const enc = (s: string) => new TextEncoder().encode(s);
    const text = JSON.stringify(good());
    expect(isEnvelopeShaped(enc(text))).toBe(true);
    for (const space of [2, "\t"]) expect(isEnvelopeShaped(enc(JSON.stringify(good(), null, space)))).toBe(true);
    const tokens = (n: number) => JSON.stringify({ ...good(), rosters: Array.from({ length: n }, () => "x") });
    expect(parseRegisterBody(enc(tokens(MAX_CHAIN_LEN))).rosters).toHaveLength(MAX_CHAIN_LEN);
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
});
