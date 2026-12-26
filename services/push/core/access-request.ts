// The signed request of POST /v2/access (ACCESS.md): what a Desktop signs, and its strict parsing. The
// body, the signature and the chain are those of /v2/register (request.ts); only the context and the
// request differ. The shared vectors are in test/vectors/ottiri-access-v1.json.

import { decodeArray } from "../../relay/src/b64.ts";
import { has, isObject, type JObj, type JVal, parseObjectBytes, readSafeInt } from "../../relay/src/json.ts";
import { canonicalCode, MAX_END_S, MAX_LABEL_CHARS, MAX_LENGTH_S, MIN_LENGTH_S, type OwnerOp } from "./access.ts";
import { bad, type Envelope, fields, parseEnvelope, str } from "./request.ts";

/** The domain separator of the signed message. Never reuse it for anything else. */
export const ACCESS_CONTEXT = "ottiri-access-v1\n";

/** A typed code, with its spaces and dashes. */
const MAX_TYPED_CODE = 64;

export type AccessOp =
  | { type: "pass" }
  /** `code`: the canonical form, or null when what was typed is not an access code (no such code). */
  | { type: "redeem"; code: string | null }
  | OwnerOp;

export type AccessRequest = {
  ringId: string;
  /** Unix seconds, on the Desktop's clock. */
  at: number;
  op: AccessOp;
};

function grantId(o: JObj): string {
  if (typeof o.id !== "string" || !decodeArray(o.id, 16)) throw bad("request.op.id must be 16 bytes in base64url");
  return o.id;
}

function label(v: JVal | undefined): string {
  // The strict reader has refused lone surrogates, so this counts Unicode characters.
  if (typeof v !== "string" || v === "" || [...v].length > MAX_LABEL_CHARS || /\p{Cc}/u.test(v)) {
    throw bad(`request.op.label must be 1 to ${MAX_LABEL_CHARS} characters without control characters`);
  }
  return v;
}

function length(v: JVal | undefined): number | null {
  if (v === null) return null;
  const n = readSafeInt(v);
  if (n === null || n < MIN_LENGTH_S || n > MAX_LENGTH_S) throw bad(`request.op.length must be ${MIN_LENGTH_S} to ${MAX_LENGTH_S} seconds, or null for life`);
  return n;
}

function endsAt(v: JVal | undefined): number | null {
  if (v === null) return null;
  const n = readSafeInt(v);
  if (n === null || n < 1 || n > MAX_END_S) throw bad("request.op.endsAt must be Unix seconds, or null for life");
  return n;
}

function parseOp(o: JVal | undefined): AccessOp {
  if (!isObject(o)) throw bad("request.op is missing");
  const what = "request.op";
  switch (o.type) {
    case "pass":
    case "list":
      fields(o, what, ["type"]);
      return { type: o.type };
    case "redeem":
      fields(o, what, ["type", "code"]);
      return { type: "redeem", code: canonicalCode(str(o.code, "request.op.code", MAX_TYPED_CODE)) };
    case "create": {
      fields(o, what, ["type", "id", "label", "length", "code"]);
      const code = canonicalCode(str(o.code, "request.op.code", MAX_TYPED_CODE));
      if (code === null) throw bad("request.op.code is not an access code");
      return { type: "create", id: grantId(o), label: label(o.label), length: length(o.length), code };
    }
    case "set": {
      fields(o, what, ["type", "id"], ["label", "length", "endsAt"]);
      if (!has(o, "label") && !has(o, "length") && !has(o, "endsAt")) throw bad("request.op sets nothing");
      return {
        type: "set",
        id: grantId(o),
        ...(has(o, "label") ? { label: label(o.label) } : {}),
        ...(has(o, "length") ? { length: length(o.length) } : {}),
        ...(has(o, "endsAt") ? { endsAt: endsAt(o.endsAt) } : {}),
      };
    }
    case "revoke":
    case "delete":
      fields(o, what, ["type", "id"]);
      return { type: o.type, id: grantId(o) };
    default:
      throw bad('request.op.type must be "pass", "redeem", "list", "create", "set", "revoke" or "delete"');
  }
}

/** The signed request, from the bytes `body.request` encodes. */
export function parseAccessRequest(bytes: Uint8Array): AccessRequest {
  const o = parseObjectBytes(bytes);
  if (!o) throw bad("request is not a JSON object (strict: UTF-8, no duplicate fields)");
  fields(o, "request", ["v", "ringId", "at", "op"]);
  if (readSafeInt(o.v) !== 1) throw bad("request.v must be 1");
  if (typeof o.ringId !== "string" || !decodeArray(o.ringId, 32)) throw bad("request.ringId is not a Ring id");
  const at = readSafeInt(o.at);
  if (at === null) throw bad("request.at must be Unix seconds");
  return { ringId: o.ringId, at, op: parseOp(o.op) };
}

/** The body of POST /v2/access. Every refusal is 400 bad_request; nothing is verified here. */
export function parseAccessBody(body: Uint8Array): Envelope<AccessRequest> {
  return parseEnvelope(body, parseAccessRequest);
}
