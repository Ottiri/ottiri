// The Push Gateway's HTTP API as the app uses it: `POST /v2/register` (services/push/README.md
// "HTTP API", services/push/ACCESS.md, ADR-0010). Pure TypeScript with `fetch` injected and no
// React Native import, so it also runs against a real gateway outside the app.
//
// The body is built and signed by the Rust core (`RingClient.gatewayRequest`): this client
// only carries it. It can be large (the Ring's whole Roster chain, several hundred KiB).

/** What entitles a registration. `hosted` only renews the Ring's routing pass. */
export type RegisterProof =
  /** The Ring's access (a code entered on a computer); the signature is the proof. */
  | { type: 'grant' }
  | { type: 'hosted'; token: string };

/** The body of `POST /v2/register`, as the Rust core signs it. */
export interface SignedRegistration {
  /** b64u of the request JSON; the signature covers this string as it is. */
  request: string;
  /** The phone's public member key. */
  signKey: string;
  sig: string;
  /** The Ring's whole Roster chain, version 1 first. */
  rosters: string[];
}

/** The Ring's routing pass on the Hosted Relay. */
export interface HostedPass {
  ringId: string;
  /** The entitlement token (`oet1.…`) for `putEntitlement`. */
  token: string;
  /** Unix seconds (at most 7 days ahead). */
  expiresAt: number;
}

export interface RegisterResponse {
  /**
   * This phone's own entitlement; absent in the answer to a `hosted` proof (a renewal of the
   * Ring's pass says nothing about this phone).
   */
  own?: {
    /** `grant:ring:…` or `grant:phone:…`. */
    ref: string;
    tier: 'push' | 'hosted';
    /** Unix seconds: the end of the grant. */
    entitledUntil: number;
    /** For life: `entitledUntil` is a rolling 10 years then. */
    lifetime?: boolean;
  };
  /** Only when the request had a device token. */
  pushBlob?: string;
  /** Unix seconds: the blob's own expiry (at most 30 days ahead). */
  pushBlobExpiresAt?: number;
  /** The Ring's routing pass, when this entitlement credits this Ring; else `null`. */
  hosted: HostedPass | null;
}

/**
 * The gateway's error codes (push/core/errors.ts), plus `network` for a request that got
 * no answer (offline, a timeout) and `bad_response` for an answer this app cannot read.
 */
export type GatewayErrorCode =
  | 'bad_request'
  | 'not_found'
  | 'request_timeout'
  | 'payload_too_large'
  | 'request_expired'
  | 'signature_invalid'
  | 'proof_invalid'
  | 'subscription_inactive'
  | 'platform_mismatch'
  | 'roster_invalid'
  | 'roster_stale'
  | 'roster_conflict'
  | 'ring_mismatch'
  | 'not_a_member'
  | 'ring_not_credited'
  | 'registration_superseded'
  | 'lineage_unresolved'
  | 'quota_exceeded'
  | 'attempts_exceeded'
  | 'provider_error'
  | 'not_configured'
  /** The gateway cannot read its grants now: says nothing about the Ring's access. */
  | 'storage_busy'
  /** Too many requests from this address: `retryAfterS` says how long to wait. */
  | 'rate_limited'
  | 'reconcile_pending'
  | 'internal'
  | 'network'
  | 'bad_response'
  | (string & {});

export class GatewayError extends Error {
  constructor(
    readonly code: GatewayErrorCode,
    message: string,
    /** The HTTP status; absent for `network`. */
    readonly status?: number,
    /** Unix seconds: when a daily budget resets. */
    readonly resetAt?: number,
    /** Seconds to wait before the next request (the Retry-After header). */
    readonly retryAfterS?: number,
  ) {
    super(message);
    this.name = 'GatewayError';
  }
}

/** The gateway's proper answer "this proof gives nothing". */
export const DEFINITIVE: readonly GatewayErrorCode[] = ['subscription_inactive', 'proof_invalid'];

/**
 * The gateway does not take this phone as a member of its Ring, and asking again does not
 * change that (`roster_conflict` needs the operator; `not_a_member` a new pairing).
 */
export const MEMBERSHIP_FINAL: readonly GatewayErrorCode[] = ['roster_conflict', 'not_a_member'];

/**
 * Every refusal about this phone's place in the Ring: shown, and not asked again in a loop.
 */
export const MEMBERSHIP: readonly GatewayErrorCode[] = [...MEMBERSHIP_FINAL, 'roster_invalid', 'ring_mismatch'];

/**
 * Refusals that waiting a few minutes does not fix (the long spacing applies).
 */
export const NOT_SOON: readonly GatewayErrorCode[] = [...MEMBERSHIP, 'platform_mismatch'];

export type FetchLike = (
  url: string,
  init: { method: string; headers: Record<string, string>; body: string; signal: AbortSignal },
) => Promise<{ status: number; headers?: { get(name: string): string | null }; text(): Promise<string> }>;

export const REQUEST_TIMEOUT_MS = 15_000;

/**
 * The gateway's base URL must be https, or http to this device (loopback: the emulator
 * check's fake gateway through `adb reverse`), the same rule as the Relay's
 * PUSH_GATEWAY_URL (relay/src/config.ts).
 */
export function gatewayUrlAllowed(url: string): boolean {
  let u: URL;
  try {
    u = new URL(url);
  } catch {
    return false;
  }
  if (u.username || u.password || u.search || u.hash) {
    return false;
  }
  if (u.protocol === 'https:') {
    return true;
  }
  if (u.protocol !== 'http:') {
    return false;
  }
  const host = u.hostname.replace(/^\[|\]$/g, '');
  return host === 'localhost' || host === '::1' || /^127(\.\d{1,3}){3}$/.test(host);
}

/** Longest Retry-After that is followed: an odd answer must not silence the app for long. */
export const MAX_RETRY_AFTER_S = 3600;

/** The Retry-After header in seconds; its date form is not used by the gateway. */
function retryAfter(v: string | null | undefined): number | undefined {
  return v && /^\d{1,9}$/.test(v.trim()) ? Math.min(Number(v), MAX_RETRY_AFTER_S) : undefined;
}

const num = (v: unknown): number | undefined => (typeof v === 'number' && Number.isFinite(v) ? v : undefined);

export class GatewayClient {
  private readonly base: string;

  constructor(
    private readonly fetchImpl: FetchLike,
    url: string,
    private readonly timeoutMs: number = REQUEST_TIMEOUT_MS,
  ) {
    if (!gatewayUrlAllowed(url)) {
      throw new Error('the Push Gateway URL must be https (or http to loopback)');
    }
    this.base = url.replace(/\/+$/, '');
  }

  /** Posts a signed registration. Throws a GatewayError. */
  async register(body: SignedRegistration): Promise<RegisterResponse> {
    const json = await this.post('/v2/register', {
      request: body.request,
      signKey: body.signKey,
      sig: body.sig,
      rosters: body.rosters,
    });
    const r = json as Record<string, unknown>;
    const out: RegisterResponse = { hosted: null };
    const h = r.hosted as Record<string, unknown> | null | undefined;
    if (h !== null && h !== undefined) {
      if (typeof h !== 'object' || typeof h.ringId !== 'string' || typeof h.token !== 'string' || num(h.expiresAt) === undefined) {
        throw new GatewayError('bad_response', 'unexpected register response', 200);
      }
      out.hosted = { ringId: h.ringId, token: h.token, expiresAt: num(h.expiresAt)! };
    }
    if (r.ref !== undefined || r.tier !== undefined || r.entitledUntil !== undefined) {
      if (typeof r.ref !== 'string' || (r.tier !== 'push' && r.tier !== 'hosted') || num(r.entitledUntil) === undefined) {
        throw new GatewayError('bad_response', 'unexpected register response', 200);
      }
      out.own = { ref: r.ref, tier: r.tier, entitledUntil: num(r.entitledUntil)!, ...(r.lifetime === true ? { lifetime: true } : {}) };
    } else if (!out.hosted) {
      // Neither this phone's entitlement nor a pass: not an answer of this API.
      throw new GatewayError('bad_response', 'unexpected register response', 200);
    }
    if (out.own && typeof r.pushBlob === 'string' && num(r.pushBlobExpiresAt) !== undefined) {
      out.pushBlob = r.pushBlob;
      out.pushBlobExpiresAt = num(r.pushBlobExpiresAt)!;
    }
    return out;
  }

  private async post(path: string, body: unknown): Promise<unknown> {
    const abort = new AbortController();
    const timer = setTimeout(() => abort.abort(), this.timeoutMs);
    let status: number;
    let text: string;
    let wait: number | undefined;
    try {
      const res = await this.fetchImpl(this.base + path, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(body),
        signal: abort.signal,
      });
      status = res.status;
      wait = retryAfter(res.headers?.get('retry-after'));
      text = await res.text();
    } catch (e) {
      throw new GatewayError('network', abort.signal.aborted ? 'timed out' : String(e));
    } finally {
      clearTimeout(timer);
    }
    let json: unknown;
    try {
      json = JSON.parse(text);
    } catch {
      json = undefined;
    }
    if (status === 200 && json !== undefined) {
      return json;
    }
    const err = (json as { error?: Record<string, unknown> } | undefined)?.error;
    if (err && typeof err.code === 'string') {
      throw new GatewayError(
        err.code,
        typeof err.message === 'string' ? err.message : err.code,
        status,
        num(err.resetAt),
        wait,
      );
    }
    throw new GatewayError(status >= 500 ? 'provider_error' : 'bad_response', `HTTP ${status}`, status, undefined, wait);
  }
}
