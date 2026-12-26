// Every refusal the Push Gateway returns. The codes are part of the HTTP API.

export type ErrorCode =
  | "bad_request"
  | "not_found"
  | "payload_too_large"
  | "request_timeout"
  | "proof_invalid"
  | "subscription_inactive"
  | "request_expired"
  | "signature_invalid"
  | "platform_mismatch"
  | "ring_mismatch"
  | "ring_not_credited"
  | "roster_invalid"
  | "roster_stale"
  | "roster_conflict"
  | "not_a_member"
  | "registration_superseded"
  | "phone_not_registered"
  | "lineage_unresolved"
  | "blob_invalid"
  | "blob_expired"
  | "quota_exceeded"
  | "attempts_exceeded"
  | "device_gone"
  | "provider_error"
  | "not_configured"
  | "storage_busy"
  | "reconcile_pending"
  | "notification_in_progress"
  | "no_access"
  | "code_unknown"
  | "code_used"
  | "already_lifetime"
  | "not_owner"
  | "grant_unknown"
  | "grant_conflict"
  | "too_many_grants"
  | "owner_changed"
  | "rate_limited"
  | "internal";

const STATUS: Record<ErrorCode, number> = {
  bad_request: 400,
  not_found: 404,
  payload_too_large: 413,
  request_timeout: 408,
  proof_invalid: 401,
  subscription_inactive: 402,
  request_expired: 401,
  signature_invalid: 401,
  platform_mismatch: 403,
  ring_mismatch: 403,
  ring_not_credited: 403,
  roster_invalid: 400,
  roster_stale: 409,
  roster_conflict: 409,
  not_a_member: 403,
  registration_superseded: 409,
  phone_not_registered: 403,
  lineage_unresolved: 409,
  blob_invalid: 400,
  blob_expired: 403,
  quota_exceeded: 429,
  attempts_exceeded: 429,
  device_gone: 410,
  provider_error: 502,
  not_configured: 503,
  storage_busy: 503,
  reconcile_pending: 503,
  notification_in_progress: 409,
  no_access: 402,
  code_unknown: 404,
  code_used: 409,
  already_lifetime: 409,
  not_owner: 403,
  grant_unknown: 404,
  grant_conflict: 409,
  too_many_grants: 409,
  owner_changed: 409,
  rate_limited: 429,
  internal: 500,
};

/** Every code the gateway can answer with. */
export const ERROR_CODES = Object.keys(STATUS) as ErrorCode[];

/**
 * `pinned`: with roster_stale and roster_conflict, the Roster head the gateway holds for the Ring.
 * `retryAfter`: seconds, sent as the Retry-After header.
 */
export type ErrorExtra = { resetAt?: number; pinned?: { version: number; hash: string }; retryAfter?: number };

export class GatewayError extends Error {
  readonly status: number;
  constructor(
    readonly code: ErrorCode,
    message: string,
    readonly extra: ErrorExtra = {},
  ) {
    super(message);
    this.status = STATUS[code];
  }
}

export function errorResponse(e: GatewayError): Response {
  const { retryAfter, ...extra } = e.extra;
  return Response.json({ error: { code: e.code, message: e.message, ...extra } }, { status: e.status, ...(retryAfter !== undefined ? { headers: { "retry-after": String(retryAfter) } } : {}) });
}
