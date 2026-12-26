// The registration request of POST /v2/register (ADR-0010): what a phone signs, and its strict
// parsing. The same constant and the same bytes are built by ottiri-protocol on the phone; the shared
// vectors are in test/vectors/gateway-register-v2.json.
//
//   body    = { "request": "<b64u of the UTF-8 JSON below>", "signKey", "sig": "<b64u Ed25519>", "rosters": ["oro…", …] }
//   request = { "v": 2, "ringId", "platform", "deviceToken"?, "apnsEnv"?, "at": <Unix s>, "proof": {…} }
//   sig     = Ed25519(signKey, ASCII("ottiri-gateway-register-v2\n") || ASCII(body.request))
//
// The signature covers the encoded string exactly as sent, so no side needs canonical JSON. Parsing is
// strict on both levels: canonical base64url, no duplicate or unknown fields, safe integers, small
// field limits. The JSON reader and the Ed25519 check are the Relay's (relay/src).

import { decode, decodeArray } from "../../relay/src/b64.ts";
import { isSignKey, type Verifier, verifyStrict } from "../../relay/src/ed25519.ts";
import { has, isObject, type JObj, type JVal, parseObjectBytes, readSafeInt } from "../../relay/src/json.ts";
import { MAX_CHAIN_LEN } from "../../relay/src/chain.ts";
import type { ApnsEnv, Platform } from "./blob.ts";
import { GatewayError } from "./errors.ts";

/** The domain separator of the signed message. Never reuse it for anything else. */
export const REGISTER_CONTEXT = "ottiri-gateway-register-v2\n";

/**
 * The whole body of POST /v2/register and /v2/access. Nearly all of it is the Roster chain, which only
 * grows: 300 versions are about 2.7 MB. The Relay accepts chains up to 16 MiB, so this is already the
 * lower limit, and a smaller one would lock out Rings that exist. What a body of this size can cost is
 * bounded by isEnvelopeShaped instead.
 */
export const MAX_REGISTER_BODY = 4 * 1024 * 1024;
/** `body.request` in base64url characters: an App Store transaction is the largest proof. */
export const MAX_REQUEST_CHARS = 32 * 1024;
/** How far `at` may be from the gateway's clock, either way. */
export const REQUEST_WINDOW_MS = 5 * 60 * 1000;

const MAX_PROOF_CHARS = 16 * 1024;
const DEVICE_TOKEN_RE = /^[\x21-\x7e]{1,4096}$/;

export type Proof =
  | { type: "appstore"; signedTransaction: string }
  | { type: "play"; purchaseToken: string }
  | { type: "grant" }
  | { type: "hosted"; token: string };

export type RegisterRequest = {
  ringId: string;
  platform: Platform;
  deviceToken?: string;
  apnsEnv?: ApnsEnv;
  /** Unix seconds, on the phone's clock. */
  at: number;
  proof: Proof;
};

/** The body of a signed request: /v2/register and /v2/access differ only in `request` and the context. */
export type Envelope<R> = {
  /** `body.request` exactly as sent: the signed string. */
  requestPart: string;
  request: R;
  signKey: string;
  sig: Uint8Array<ArrayBuffer>;
  rosters: string[];
};
export type RegisterEnvelope = Envelope<RegisterRequest>;

/** The bytes a member signs for `requestPart` (the base64url string, not the JSON it encodes). */
export function signedMessage(context: string, requestPart: string): Uint8Array<ArrayBuffer> {
  return new TextEncoder().encode(context + requestPart) as Uint8Array<ArrayBuffer>;
}
export const registerMessage = (requestPart: string) => signedMessage(REGISTER_CONTEXT, requestPart);

type Signed = Pick<Envelope<unknown>, "requestPart" | "signKey" | "sig">;
export function verifySignature(context: string, e: Signed, verify: Verifier = verifyStrict): Promise<boolean> {
  return verify(e.signKey, signedMessage(context, e.requestPart), e.sig);
}
export const verifyRegisterSignature = (e: Signed, verify?: Verifier) => verifySignature(REGISTER_CONTEXT, e, verify);

export const bad = (message: string) => new GatewayError("bad_request", message);

/** Exactly `required` plus any of `optional`: an unknown field is refused, like a duplicate one. */
export function fields(o: JObj, what: string, required: string[], optional: string[] = []): void {
  for (const k of required) if (!has(o, k)) throw bad(`${what}.${k} is missing`);
  for (const k of Object.keys(o)) if (!required.includes(k) && !optional.includes(k)) throw bad(`${what} has an unknown field`);
}

export function str(v: JVal | undefined, what: string, max: number): string {
  if (typeof v !== "string" || v.length === 0 || v.length > max) throw bad(`${what} is missing or too long`);
  return v;
}

function parseProof(v: JVal | undefined): Proof {
  if (!isObject(v)) throw bad("request.proof is missing");
  switch (v.type) {
    case "appstore":
      fields(v, "request.proof", ["type", "signedTransaction"]);
      return { type: "appstore", signedTransaction: str(v.signedTransaction, "request.proof.signedTransaction", MAX_PROOF_CHARS) };
    case "play": {
      fields(v, "request.proof", ["type", "purchaseToken"]);
      const purchaseToken = str(v.purchaseToken, "request.proof.purchaseToken", 4096);
      if (!DEVICE_TOKEN_RE.test(purchaseToken)) throw bad("request.proof.purchaseToken is malformed");
      return { type: "play", purchaseToken };
    }
    case "grant":
      fields(v, "request.proof", ["type"]);
      return { type: "grant" };
    case "hosted":
      fields(v, "request.proof", ["type", "token"]);
      return { type: "hosted", token: str(v.token, "request.proof.token", 2048) };
    default:
      throw bad('request.proof.type must be "appstore", "play", "grant" or "hosted"');
  }
}

/** The signed request, from the bytes `body.request` encodes. */
export function parseRegisterRequest(bytes: Uint8Array): RegisterRequest {
  const o = parseObjectBytes(bytes);
  if (!o) throw bad("request is not a JSON object (strict: UTF-8, no duplicate fields)");
  fields(o, "request", ["v", "ringId", "platform", "at", "proof"], ["deviceToken", "apnsEnv"]);
  if (readSafeInt(o.v) !== 2) throw bad("request.v must be 2");
  const ringId = o.ringId;
  if (typeof ringId !== "string" || !decodeArray(ringId, 32)) throw bad("request.ringId is not a Ring id");
  const platform = o.platform;
  if (platform !== "ios" && platform !== "android") throw bad('request.platform must be "ios" or "android"');
  const at = readSafeInt(o.at);
  if (at === null) throw bad("request.at must be Unix seconds");
  let deviceToken: string | undefined;
  if (has(o, "deviceToken")) {
    // Optional (a phone without push permission, or before it has a token): no push blob then.
    if (typeof o.deviceToken !== "string" || !DEVICE_TOKEN_RE.test(o.deviceToken)) throw bad("request.deviceToken is malformed");
    deviceToken = o.deviceToken;
  }
  let apnsEnv: ApnsEnv | undefined;
  if (has(o, "apnsEnv")) {
    if (platform !== "ios" || (o.apnsEnv !== "production" && o.apnsEnv !== "development")) throw bad('request.apnsEnv is "production" or "development", for ios only');
    if (deviceToken === undefined) throw bad("request.apnsEnv needs a deviceToken");
    apnsEnv = o.apnsEnv;
  }
  return { ringId, platform, at, proof: parseProof(o.proof), ...(deviceToken !== undefined ? { deviceToken } : {}), ...(apnsEnv !== undefined ? { apnsEnv } : {}) };
}

/** The body of POST /v2/register. Every refusal is 400 bad_request; nothing is verified here. */
export function parseRegisterBody(body: Uint8Array): RegisterEnvelope {
  return parseEnvelope(body, parseRegisterRequest);
}

/** The strings of the largest body: a full chain, the four field names and the three other values. */
const MAX_BODY_STRINGS = MAX_CHAIN_LEN + 7;

/**
 * Whether the bytes can be an envelope at all: one object with one array in it, and nothing else but
 * strings, no more of them than an envelope has. Read before the body is parsed and before anything is
 * known about the sender: a few megabytes of `{},` would otherwise become a tree of over 100 MB. A
 * backslash is refused, because no field holds a character that needs one, and a string of escapes is
 * put together piece by piece. The strict reader still decides what is valid.
 */
export function isEnvelopeShaped(body: Uint8Array): boolean {
  if (body.includes(0x5c)) return false;
  let [objects, arrays, strings] = [0, 0, 0];
  for (let i = 0; i < body.length; i++) {
    switch (body[i]) {
      case 0x22: // "
        i = body.indexOf(0x22, i + 1);
        if (i < 0 || ++strings > MAX_BODY_STRINGS) return false;
        break;
      case 0x7b: // {
        if (++objects > 1) return false;
        break;
      case 0x5b: // [
        if (++arrays > 1) return false;
        break;
      // Space, tab, line ends, and } ] , :
      case 0x20: case 0x09: case 0x0a: case 0x0d: case 0x7d: case 0x5d: case 0x2c: case 0x3a:
        break;
      default:
        return false;
    }
  }
  return objects === 1;
}

/** A signed request's body, its `request` read by `parse`. */
export function parseEnvelope<R>(body: Uint8Array, parse: (bytes: Uint8Array) => R): Envelope<R> {
  if (!isEnvelopeShaped(body)) throw bad("body is not a JSON object of strings and one list of strings, without escapes");
  const o = parseObjectBytes(body);
  if (!o) throw bad("body is not a JSON object (strict: UTF-8, no duplicate fields)");
  fields(o, "body", ["request", "signKey", "sig", "rosters"]);
  const requestPart = str(o.request, "body.request", MAX_REQUEST_CHARS);
  const requestBytes = decode(requestPart);
  if (!requestBytes) throw bad("body.request is not canonical base64url");
  if (typeof o.signKey !== "string" || !isSignKey(o.signKey)) throw bad("body.signKey is not a member key");
  const sig = typeof o.sig === "string" ? decodeArray(o.sig, 64) : null;
  if (!sig) throw bad("body.sig is not a base64url signature");
  const rosters = o.rosters;
  if (!Array.isArray(rosters) || rosters.length === 0 || rosters.length > MAX_CHAIN_LEN || !rosters.every((t) => typeof t === "string")) {
    throw bad(`body.rosters must hold 1 to ${MAX_CHAIN_LEN} Roster tokens`);
  }
  return { requestPart, request: parse(requestBytes), signKey: o.signKey, sig, rosters: rosters as string[] };
}

/** Whether `at` (Unix seconds) is within the window around `nowMs`. Checked at entry and again before anything is issued. */
export function withinWindow(at: number, nowMs: number): boolean {
  return Math.abs(at * 1000 - nowMs) <= REQUEST_WINDOW_MS;
}
