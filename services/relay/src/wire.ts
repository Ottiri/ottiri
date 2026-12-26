// The Relay's frames (RELAY.md sections 6 to 18), decoded as ottiri-protocol's
// ring/relay/wire.rs decodes them: the size cap of the frame's type, one strict JSON object
// with a string `t`, then the fields of a known type (bad fields are `invalid`, which the Relay
// answers with bad_request). Caps count UTF-8 bytes.

import type { ProposalFrame } from "./proposal.ts";
import { decodeArray, decodedLen, decode } from "./b64.ts";
import { type JObj, type JVal, get, has, isObject, overCap, readSafeInt, tryParseObject } from "./json.ts";
import type { Enrollment } from "./membership.ts";
import { isSignKey } from "./keys.ts";

export const RELAY_PROTOCOL = 1;
export const MAX_FRAME = 1024 * 1024;
export const MAX_ENVELOPE_PAYLOAD = 64 * 1024;
export const MAX_ENV_FRAME = 96 * 1024;
export const MAX_ROSTER_PUT_FRAME = 72 * 1024;
export const MAX_CONTROL_FRAME = 8 * 1024;
export const MAX_CANDIDATE_BYTES = 16 * 1024 * 1024;
export const MAX_STAGE_CHUNK = 96 * 1024;
export const MAX_STAGE_CHUNKS = 4096;
export const MAX_STAGE_BYTES = MAX_CANDIDATE_BYTES + 64 * 1024;
export const MAX_ENTITLEMENT_TOKEN = 4 * 1024;
export const HOSTED_QUOTA_FRAMES_PER_DAY = 2_000_000;
export const QUOTA_REFUSALS_BEFORE_CLOSE = 32;
export const PING = '{"t":"ping"}';
export const PONG = '{"t":"pong"}';
export const DROPPED = "dropped";

// Foreground and push (sections 17 and 18).
export const CAP_FOREGROUND = "foreground";
export const CAP_PUSH = "push";
/** A Mobile counts as foreground only while its last frame or ping is younger than this. */
export const FOREGROUND_LEASE_MS = 75_000;
/** A lease is renewed at the latest this long before it runs out. */
export const FOREGROUND_RENEW_BEFORE_MS = 25_000;
/** The deadline for the Push Gateway's answer. */
export const PUSH_GATEWAY_TIMEOUT_MS = 15_000;
/** Pushes forwarded at once per Ring; more are refused with `busy`. */
export const PUSH_MAX_IN_FLIGHT = 8;
export const PUSH_BLOB_PREFIX = "opb1.";
export const PUSH_MIN_BLOB = 8;
export const PUSH_MAX_BLOB = 4096;
export const PUSH_MAX_SEALED_PAYLOAD = 3072;
export const PUSH_MAX_COLLAPSE_ID = 64;

export const CLOSE = {
  NORMAL: 1000,
  TOO_LARGE: 1009,
  BAD_REQUEST: 4000,
  BAD_SIGNATURE: 4001,
  REFUSED: 4003,
  REMOVED: 4004,
  AUTH_TIMEOUT: 4008,
  REPLACED: 4009,
  QUOTA: 4029,
  PAIR_EXPIRED: 4008,
  PAIR_BUSY: 4010,
} as const;

export type ErrorCode =
  | "bad_request"
  | "unsupported"
  | "unknown_type"
  | "auth_timeout"
  | "no_roster"
  | "not_member"
  | "bad_signature"
  | "roster_invalid"
  | "roster_stale"
  | "roster_conflict"
  | "removed"
  | "replaced"
  | "offline"
  | "unknown_recipient"
  | "too_large"
  | "quota"
  | "rate_limited"
  | "entitlement_required"
  | "entitlement_invalid"
  | "internal"
  | "pair_busy"
  | "pair_expired"
  | "too_many"
  | "push_failed";

export function clientFrameCap(t: string): number {
  switch (t) {
    case "auth.chain":
      return MAX_FRAME;
    case "env":
      return MAX_ENV_FRAME;
    case "proposal.create":
    case "roster.put":
    case "leave.put":
      return MAX_ROSTER_PUT_FRAME;
    default:
      return MAX_CONTROL_FRAME;
  }
}

export type ClientFrame =
  | ProposalFrame
  | { t: "leave.sync"; id:number; since:number; pinVersion:number; pinHash:string; target:Enrollment; signKey:string; sig:Uint8Array<ArrayBuffer> }
  | { t: "leave.put"; id:number; roster:string }
  | { t: "auth.chain"; rosters: string[] }
  | { t: "auth"; signKey: string; sig: Uint8Array<ArrayBuffer> }
  | { t: "env"; to: string; payload: string }
  | { t: "bye"; reason: string }
  | { t: "roster.put"; id: number; roster: string }
  | { t: "roster.get"; id: number; since: number }
  | { t: "entitlement.put"; id: number; token: string }
  | { t: "ping" }
  | { t: "state"; foreground: boolean }
  | { t: "push"; id: number; blob: string; sealedPayload: string; collapseId: string }
  | { t: "unknown"; type: string };

export type Decoded = { ok: true; frame: ClientFrame } | { ok: false; error: "too_large" | "malformed" | "invalid" };

/** `^[a-z][a-z0-9_.-]{0,31}$` over the whole string (no line terminator either), never "dropped". */
export function isByeReason(s: string): boolean {
  if (s.length < 1 || s.length > 32 || s === DROPPED) return false;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    const lower = c >= 0x61 && c <= 0x7a;
    if (i === 0 ? !lower : !(lower || (c >= 0x30 && c <= 0x39) || c === 0x5f || c === 0x2e || c === 0x2d)) return false;
  }
  return true;
}

function strings(v: JVal | undefined): string[] | null {
  if (!Array.isArray(v)) return null;
  for (const x of v) if (typeof x !== "string") return null;
  return v as string[];
}

function typed(t: string, o: JObj, isKey: (s: string) => boolean): ClientFrame | null {
  switch (t) {
    case "proposal.create": {
      const id=readSafeInt(get(o,"id")),expiresAt=readSafeInt(get(o,"expiresAt"));
      const operation=get(o,"operation"),head=get(o,"head"),guest=get(o,"guest"),context=get(o,"context"),proposal=get(o,"proposal");
      if(id===null||expiresAt===null||typeof operation!=="string"||!decodeArray(operation,32)||typeof head!=="string"||!decodeArray(head,32)||typeof guest!=="string"||!isKey(guest)||typeof context!=="string"||!decodeArray(context,32)||typeof proposal!=="string")return null;
      return {t,id,expiresAt,operation,head,guest,context,proposal};
    }
    case "proposal.read": {
      const h=get(o,"handle"),sig=get(o,"sig");
      if(!isObject(h)||Object.keys(h).length!==10||typeof sig!=="string"||!decodeArray(sig,64))return null;
      for(const k of ["operation","head","context","grant","resource","ringId"])if(typeof h[k]!=="string"||!decodeArray(h[k] as string,32))return null;
      if(typeof h.guest!=="string"||!isKey(h.guest)||typeof h.relayUrl!=="string"||readSafeInt(h.expiresAt)===null||readSafeInt(h.version)===null)return null;
      return {t,handle:{ringId:h.ringId as string,relayUrl:h.relayUrl,operation:h.operation as string,head:h.head as string,version:readSafeInt(h.version)!,guest:h.guest,context:h.context as string,expiresAt:readSafeInt(h.expiresAt)!,grant:h.grant as string,resource:h.resource as string},sig:decodeArray(sig,64)!};
    }
    case "proposal.get": {const cursor=readSafeInt(get(o,"cursor"));return cursor===null?null:{t,cursor};}
    case "proposal.cancel": {const id=readSafeInt(get(o,"id")),grant=get(o,"grant");return id===null||typeof grant!=="string"||!decodeArray(grant,32)?null:{t,id,grant};}
    case "leave.sync": {
      const id=readSafeInt(get(o,"id")),since=readSafeInt(get(o,"since")),pinVersion=readSafeInt(get(o,"pinVersion"));
      const pinHash=get(o,"pinHash"),signKey=get(o,"signKey"),sig=get(o,"sig"),target=get(o,"target");
      if(id===null||since===null||pinVersion===null||typeof pinHash!=="string"||!decodeArray(pinHash,32)||typeof signKey!=="string"||!isKey(signKey)||typeof sig!=="string"||!decodeArray(sig,64)||!isObject(target))return null;
      const enrolledAt=readSafeInt(get(target,"enrolledAt")),members=strings(get(target,"members")),kind=get(target,"kind"),unitId=get(target,"id");
      if(Object.keys(target).length!==4||typeof unitId!=="string"||!decodeArray(unitId,32)||enrolledAt===null||!members||members.length<1||members.length>2||!members.every(isKey)||!["computer","daemon","mobile"].includes(String(kind)))return null;
      return {t,id,since,pinVersion,pinHash,signKey,sig:decodeArray(sig,64)!,target:{id:unitId,kind:kind as Enrollment["kind"],members,enrolledAt}};
    }
    case "auth.chain": {
      const rosters = strings(get(o, "rosters"));
      return rosters ? { t, rosters } : null;
    }
    case "auth": {
      const signKey = get(o, "signKey");
      const sig = get(o, "sig");
      if (typeof signKey !== "string" || !isKey(signKey)) return null;
      if (typeof sig !== "string") return null;
      const sigBytes = decodeArray(sig, 64);
      if (!sigBytes) return null;
      if (has(o, "caps") && !strings(o.caps)) return null;
      return { t, signKey, sig: sigBytes };
    }
    case "env": {
      const to = get(o, "to");
      const payload = get(o, "payload");
      if (typeof to !== "string" || !isKey(to) || typeof payload !== "string") return null;
      return { t, to, payload };
    }
    case "bye": {
      const reason = get(o, "reason");
      return typeof reason === "string" && isByeReason(reason) ? { t, reason } : null;
    }
    case "roster.put": case "leave.put": {
      const id = readSafeInt(get(o, "id"));
      const roster = get(o, "roster");
      return id !== null && typeof roster === "string" ? { t, id, roster } : null;
    }
    case "roster.get": {
      const id = readSafeInt(get(o, "id"));
      const since = readSafeInt(get(o, "since"));
      return id !== null && since !== null ? { t, id, since } : null;
    }
    case "entitlement.put": {
      const id = readSafeInt(get(o, "id"));
      const token = get(o, "token");
      return id !== null && typeof token === "string" ? { t, id, token } : null;
    }
    case "ping":
      return { t };
    case "state": {
      const foreground = get(o, "foreground");
      return typeof foreground === "boolean" ? { t, foreground } : null;
    }
    case "push": {
      const id = readSafeInt(get(o, "id"));
      const blob = get(o, "blob");
      const sealedPayload = get(o, "sealedPayload");
      const collapseId = get(o, "collapseId");
      if (id === null || typeof blob !== "string" || typeof sealedPayload !== "string" || typeof collapseId !== "string") return null;
      return { t, id, blob, sealedPayload, collapseId };
    }
    default:
      return { t: "unknown", type: t };
  }
}

/** decode_client: the type's size cap, strict JSON, then the type's fields. `isKey` checks signKeys (a cached check in the Relay). */
export function decodeClient(text: string, isKey: (s: string) => boolean = isSignKey): Decoded {
  if (overCap(text, MAX_FRAME)) return { ok: false, error: "too_large" };
  const o = tryParseObject(text);
  if (!o) return { ok: false, error: "malformed" };
  const t = get(o, "t");
  if (typeof t !== "string") return { ok: false, error: "malformed" };
  if (overCap(text, clientFrameCap(t))) return { ok: false, error: "too_large" };
  const f = typed(t, o, isKey);
  return f ? { ok: true, frame: f } : { ok: false, error: "invalid" };
}

/** check_payload: the decoded size from the encoded length first, then canonical b64u. */
export function checkPayload(payload: string): "too_large" | "bad_request" | null {
  const n = decodedLen(payload.length);
  if (n === null) return "bad_request";
  if (n > MAX_ENVELOPE_PAYLOAD) return "too_large";
  return decode(payload) ? null : "bad_request";
}

/** The well-formedness a Relay that is not Hosted checks (section 12). */
export function entitlementWellFormed(token: string): boolean {
  if (overCap(token, MAX_ENTITLEMENT_TOKEN)) return false;
  if (!token.startsWith("oet1.")) return false;
  const rest = token.slice(5);
  const dot = rest.indexOf(".");
  if (dot < 0) return false;
  const payload = decode(rest.slice(0, dot));
  if (!payload) return false;
  const text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
  let s: string;
  try {
    s = text.decode(payload);
  } catch {
    return false;
  }
  return tryParseObject(s) !== null && decodeArray(rest.slice(dot + 1), 64) !== null;
}

/** push_core's blob_well_formed: `opb1.`, 8 to 4096 bytes of `[A-Za-z0-9_.-]`. */
export function blobWellFormed(blob: string): boolean {
  return blob.length >= PUSH_MIN_BLOB && blob.length <= PUSH_MAX_BLOB && blob.startsWith(PUSH_BLOB_PREFIX) && /^[A-Za-z0-9_.-]*$/.test(blob);
}

/** sealed_well_formed: canonical b64u of 1 to 3072 characters. */
export function sealedWellFormed(sealed: string): boolean {
  return sealed.length >= 1 && sealed.length <= PUSH_MAX_SEALED_PAYLOAD && decode(sealed) !== null;
}

/** collapse_id_well_formed: 1 to 64 bytes. */
export function collapseIdWellFormed(id: string): boolean {
  return id.length >= 1 && !overCap(id, PUSH_MAX_COLLAPSE_ID);
}

/** A gateway refusal's `error.code` becomes the `push_failed` detail when it matches this. */
export function gatewayDetail(code: unknown): string {
  return typeof code === "string" && /^[a-z_]{1,32}$/.test(code) ? code : "gateway";
}

/** The bytes a device signs to answer a challenge. */
export function authMessage(origin: string, ringId: string, nonce: string, signKey: string): Uint8Array<ArrayBuffer> {
  return new TextEncoder().encode(`ottiri-relay-auth-v1\n${origin}\n${ringId}\n${nonce}\n${signKey}`) as Uint8Array<ArrayBuffer>;
}

// ---- Relay frames ----------------------------------------------------------------------------

/** A presence record; `foregroundUntil` (unix ms) is set exactly while a Mobile is in the foreground (section 17). */
export type Presence = { signKey: string; online: boolean; lastSeen: number | null; lastReason: string | null; foregroundUntil?: number };

const j = JSON.stringify;

export function challenge(nonce: string, rosterVersion: number, caps: string[]): string {
  return j({ t: "challenge", v: RELAY_PROTOCOL, nonce, rosterVersion, caps });
}

/** A presence record as it goes on the wire: `foreground` and `foregroundUntil` only while foreground. */
function presenceFields(p: Presence) {
  const fg = p.foregroundUntil !== undefined ? { foreground: true, foregroundUntil: p.foregroundUntil } : {};
  return { signKey: p.signKey, online: p.online, lastSeen: p.lastSeen, lastReason: p.lastReason, ...fg };
}

export function welcome(you: string, rosterVersion: number, presence: Presence[], entitlement: string | null, limited: boolean, caps: string[]): string {
  return j({ t: "welcome", you, rosterVersion, presence: presence.map(presenceFields), entitlement, ...(limited ? { limited: true } : {}), caps });
}

export function presenceFrame(p: Presence): string {
  return j({ t: "presence", ...presenceFields(p) });
}

/** An envelope; `from` and `payload` are canonical b64u, which needs no escaping. */
export function envFrame(from: string, payload: string): string {
  return `{"t":"env","from":"${from}","payload":"${payload}"}`;
}

export function ok(id: number): string {
  return j({ t: "ok", id });
}

export function error(code: ErrorCode, extra: { id?: number; to?: string; detail?: string } = {}): string {
  const f: Record<string, unknown> = { t: "error", code };
  if (extra.id !== undefined) f.id = extra.id;
  if (extra.to !== undefined) f.to = extra.to;
  if (extra.detail !== undefined) f.detail = extra.detail;
  return j(f);
}

export function rosterFrame(roster: string): string {
  return j({ t: "roster", roster });
}

export function rosterChain(id: number, rosters: string[], more: boolean): string {
  return j({ t: "roster.chain", id, rosters, more });
}

export function entitlementFrame(token: string | null, limited: boolean): string {
  return j({ t: "entitlement", token, ...(limited ? { limited: true } : {}) });
}

/** Dedicated historical-key query proof; never an authentication or Roster signature. */
export function leaveMessage(origin:string,ring:string,nonce:string,key:string,target:Enrollment,pinVersion:number,pinHash:string,since:number):Uint8Array<ArrayBuffer>{
 return new TextEncoder().encode(["ottiri-ring-leave-query-v1",origin,ring,nonce,key,target.id,target.kind,String(target.enrolledAt),...[...target.members].sort(),String(pinVersion),pinHash,String(since)].join("\n")) as Uint8Array<ArrayBuffer>;
}
