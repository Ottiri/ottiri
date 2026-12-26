// The Relay's configuration, from Worker variables (wrangler) or the environment (workerd's
// fromEnvironment bindings, which are null when unset). Invalid configuration fails closed: the
// Worker answers 500 and logs why.

import { type GatewayKeys, importGatewayKeys } from "./entitlement.ts";
import { normalizeOrigin, parseRelayUrl, UrlError } from "./url.ts";
import { FOREGROUND_LEASE_MS, HOSTED_QUOTA_FRAMES_PER_DAY } from "./wire.ts";
import { PAIR_MAX_SLOTS, PAIR_MAX_SLOTS_PER_PREFIX, PAIR_OPENS_PER_MINUTE, PAIR_SLOT_TTL_MS } from "./pair.ts";

export type ConfigEnv = {
  RELAY_ORIGIN?: string | null;
  HOSTED?: string | null;
  GATEWAY_PUBLIC_KEYS?: string | null;
  AUTH_TIMEOUT_MS?: string | null;
  QUOTA_FRAMES_PER_DAY?: string | null;
  PAIR_OPENS_PER_MINUTE?: string | null;
  PAIR_MAX_SLOTS?: string | null;
  PAIR_MAX_SLOTS_PER_PREFIX?: string | null;
  PAIR_TTL_MS?: string | null;
  CLIENT_IP_HEADER?: string | null;
  PUSH_GATEWAY_URL?: string | null;
  FOREGROUND_LEASE_MS?: string | null;
};

const VARS = [
  "RELAY_ORIGIN",
  "HOSTED",
  "GATEWAY_PUBLIC_KEYS",
  "AUTH_TIMEOUT_MS",
  "QUOTA_FRAMES_PER_DAY",
  "PAIR_OPENS_PER_MINUTE",
  "PAIR_MAX_SLOTS",
  "PAIR_MAX_SLOTS_PER_PREFIX",
  "PAIR_TTL_MS",
  "CLIENT_IP_HEADER",
  "PUSH_GATEWAY_URL",
  "FOREGROUND_LEASE_MS",
] as const;

export type Config = {
  /** The origin devices sign, normalized; null: the request's own origin. */
  origin: string | null;
  /** The gateway's keys; non-null exactly when the Relay is Hosted. */
  keys: GatewayKeys | null;
  authTimeoutMs: number;
  /** Client frames per Ring per UTC day; null: no quota. */
  quota: number | null;
  /** Pairing pipe (section 16): slot opens per client address per minute before HTTP 429. */
  pairOpensPerMinute: number;
  /** Pairing pipe: slots outstanding at once before HTTP 503. */
  pairMaxSlots: number;
  /** Pairing pipe: slots outstanding per client address prefix (IPv4 /24, IPv6 /64) before HTTP 503. */
  pairMaxSlotsPerPrefix: number;
  /** Pairing pipe: a slot's lifetime after its first open (at most the protocol's 600 s). */
  pairTtlMs: number;
  /**
   * Off Cloudflare: the request header (lower case) a trusted reverse proxy puts the client's
   * address in; null: no address is known, and every client shares one rate-limit bucket and
   * one prefix.
   */
  clientIpHeader: string | null;
  /**
   * The Push Gateway pushes are forwarded to (section 18), without a trailing slash; null: no
   * `push` cap, and pushes are refused with `unavailable`.
   */
  pushGatewayUrl: string | null;
  /** How long a Mobile counts as foreground after its last frame or ping (section 17). */
  foregroundLeaseMs: number;
};

export const DEFAULT_AUTH_TIMEOUT_MS = 10_000;

function set(v: string | null | undefined): string | null {
  return typeof v === "string" && v.trim() !== "" ? v.trim() : null;
}

function positiveInt(name: string, v: string): number {
  if (!/^[0-9]+$/.test(v) || Number(v) < 1 || !Number.isSafeInteger(Number(v))) throw new Error(`${name} must be a positive integer, got ${JSON.stringify(v)}`);
  return Number(v);
}

export async function parseConfig(env: ConfigEnv): Promise<Config> {
  const rawOrigin = set(env.RELAY_ORIGIN);
  let origin: string | null = null;
  if (rawOrigin !== null) {
    try {
      // A Relay URL with a path is fine; the origin drops it.
      parseRelayUrl(rawOrigin);
      origin = normalizeOrigin(rawOrigin);
    } catch (e) {
      throw new Error(`RELAY_ORIGIN ${JSON.stringify(rawOrigin)}: ${e instanceof UrlError ? e.message : String(e)}`);
    }
  }
  const rawKeys = set(env.GATEWAY_PUBLIC_KEYS);
  let keys: GatewayKeys | null = null;
  if (rawKeys !== null) {
    try {
      keys = await importGatewayKeys(rawKeys);
    } catch (e) {
      throw new Error(`GATEWAY_PUBLIC_KEYS: ${String(e)}`);
    }
  }
  // HOSTED says that this Relay is meant to be Hosted. Without a key it would verify no pass and serve
  // every Ring, so a key that got lost in a deployment stops the Relay instead of opening it.
  const hosted = set(env.HOSTED);
  if (hosted !== null && hosted !== "1") throw new Error(`HOSTED must be "1" or unset, got ${JSON.stringify(hosted)}`);
  if (hosted !== null && keys === null) throw new Error("HOSTED is set, but GATEWAY_PUBLIC_KEYS holds no key");
  const t = set(env.AUTH_TIMEOUT_MS);
  const authTimeoutMs = t === null ? DEFAULT_AUTH_TIMEOUT_MS : positiveInt("AUTH_TIMEOUT_MS", t);
  const q = set(env.QUOTA_FRAMES_PER_DAY);
  const quota = q !== null ? positiveInt("QUOTA_FRAMES_PER_DAY", q) : keys ? HOSTED_QUOTA_FRAMES_PER_DAY : null;
  const po = set(env.PAIR_OPENS_PER_MINUTE);
  const pairOpensPerMinute = po === null ? PAIR_OPENS_PER_MINUTE : positiveInt("PAIR_OPENS_PER_MINUTE", po);
  const ps = set(env.PAIR_MAX_SLOTS);
  const pairMaxSlots = ps === null ? PAIR_MAX_SLOTS : positiveInt("PAIR_MAX_SLOTS", ps);
  const pp = set(env.PAIR_MAX_SLOTS_PER_PREFIX);
  const pairMaxSlotsPerPrefix = pp === null ? PAIR_MAX_SLOTS_PER_PREFIX : positiveInt("PAIR_MAX_SLOTS_PER_PREFIX", pp);
  const pt = set(env.PAIR_TTL_MS);
  const pairTtlMs = pt === null ? PAIR_SLOT_TTL_MS : positiveInt("PAIR_TTL_MS", pt);
  if (pairTtlMs > PAIR_SLOT_TTL_MS) throw new Error(`PAIR_TTL_MS must be at most ${PAIR_SLOT_TTL_MS} (the protocol's slot lifetime), got ${pairTtlMs}`);
  const h = set(env.CLIENT_IP_HEADER);
  // An HTTP token (RFC 9110), so a typo cannot silently name a header nobody sets.
  if (h !== null && !/^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/.test(h)) throw new Error(`CLIENT_IP_HEADER must be a header name, got ${JSON.stringify(h)}`);
  const clientIpHeader = h === null ? null : h.toLowerCase();
  const g = set(env.PUSH_GATEWAY_URL);
  const pushGatewayUrl = g === null ? null : gatewayUrl(g);
  const fl = set(env.FOREGROUND_LEASE_MS);
  const foregroundLeaseMs = fl === null ? FOREGROUND_LEASE_MS : positiveInt("FOREGROUND_LEASE_MS", fl);
  if (foregroundLeaseMs > FOREGROUND_LEASE_MS) throw new Error(`FOREGROUND_LEASE_MS must be at most ${FOREGROUND_LEASE_MS} (the protocol's lease), got ${foregroundLeaseMs}`);
  return { origin, keys, authTimeoutMs, quota, pairOpensPerMinute, pairMaxSlots, pairMaxSlotsPerPrefix, pairTtlMs, clientIpHeader, pushGatewayUrl, foregroundLeaseMs };
}

const LOOPBACK = /^(localhost|127(\.[0-9]{1,3}){3}|\[::1\])$/;

/**
 * PUSH_GATEWAY_URL: an https URL (a path is kept, the trailing slash dropped), or plain http to
 * a loopback address (tests, or a gateway beside the Relay). No credentials, query or fragment.
 */
export function gatewayUrl(raw: string): string {
  const bad = (why: string) => new Error(`PUSH_GATEWAY_URL ${JSON.stringify(raw)}: ${why}`);
  let u: URL;
  try {
    u = new URL(raw);
  } catch {
    throw bad("not a URL");
  }
  if (u.protocol !== "https:" && !(u.protocol === "http:" && LOOPBACK.test(u.hostname))) throw bad("must be https, or http to a loopback address");
  if (u.username || u.password || u.search || u.hash || raw.includes("?") || raw.includes("#")) throw bad("must not carry credentials, a query or a fragment");
  return `${u.origin}${u.pathname.replace(/\/+$/, "")}`;
}

const cache = new Map<string, Promise<Config>>();

/** parseConfig, once per distinct environment. */
export function loadConfig(env: ConfigEnv): Promise<Config> {
  const k = JSON.stringify(VARS.map((v) => env[v] ?? null));
  let c = cache.get(k);
  if (!c) {
    c = parseConfig(env);
    cache.set(k, c);
  }
  return c;
}

/** The request's origin with https mapped to wss and http to ws (section 5). */
export function requestOrigin(url: string): string {
  const u = new URL(url);
  const scheme = u.protocol === "https:" || u.protocol === "wss:" ? "wss" : "ws";
  const raw = `${scheme}://${u.host}`;
  try {
    return normalizeOrigin(raw);
  } catch {
    return raw.toLowerCase();
  }
}
