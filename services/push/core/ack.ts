// Play acknowledgement obligations: one record per
// purchase token that still awaits acknowledgement, retried with bounded exponential backoff by a
// scheduler (a Durable Object alarm, Deno KV queues and Deno.cron, or the memory adapter's tick) until
// Play has it or ACK_GIVE_UP_MS has passed. Pure; every store runs these atomically.

/** One owed acknowledgement, keyed by the token's hash. */
export type AckObligation = {
  /** b64u(SHA-256(purchase token)). */
  hash: string;
  /** The purchase it belongs to (`play:<root>`). */
  ref: string;
  /** The token, sealed with the blob keys (never plaintext). */
  sealed: string;
  /** The subscription id to acknowledge it under. */
  productId: string;
  /** When the gateway first found it owed (ms). */
  firstAt: number;
  /** Failed attempts so far. */
  attempts: number;
  /** When the scheduler should try next (ms). */
  nextAt: number;
  /** Version: incremented by every write, so a completion applies only to the version it attempted. */
  v: number;
};

export type NewAck = Pick<AckObligation, "hash" | "ref" | "sealed" | "productId">;

/** The first retry waits this long by default (ACK_RETRY_BASE_MS); each failure doubles it. */
export const ACK_RETRY_BASE_MS = 60_000;
/** The backoff never waits longer than this. */
export const ACK_RETRY_CAP_MS = 6 * 3600 * 1000;
/** Play refunds an unacknowledged purchase after 3 days; past this the gateway stops trying. */
export const ACK_GIVE_UP_MS = 70 * 3600 * 1000;

/**
 * Records an owed acknowledgement unless one is already recorded for that token (whose schedule and
 * attempt count then stay). A new record is due at once (`nextAt = now`): the caller attempts it.
 */
export function decideAddAck(existing: AckObligation | null, ack: NewAck, now: number): { next: AckObligation | null; result: AckObligation } {
  if (existing) return { next: null, result: existing };
  const ob: AckObligation = { ...ack, firstAt: now, attempts: 0, nextAt: now, v: 1 };
  return { next: ob, result: ob };
}

/** The outcome of one attempt on version `v`: `done` deletes the record, `retry` reschedules it. */
export type AckSettle = { done: true } | { done: false; nextAt: number };

/**
 * Applies an attempt's outcome only if the record is still the version that was attempted (compare and
 * delete / compare and set): a record written meanwhile is left alone. `next` is null when nothing is
 * written; `deleted` says the record goes.
 */
export function decideSettleAck(existing: AckObligation | null, v: number, outcome: AckSettle): { next: AckObligation | null; deleted: boolean } {
  if (!existing || existing.v !== v) return { next: null, deleted: false };
  if (outcome.done) return { next: null, deleted: true };
  return { next: { ...existing, attempts: existing.attempts + 1, nextAt: outcome.nextAt, v: existing.v + 1 }, deleted: false };
}

/** After `attempts` failures (1 or more): when to try next, or null to give up. */
export function nextAttempt(ob: Pick<AckObligation, "firstAt">, attempts: number, now: number, baseMs: number): number | null {
  if (now - ob.firstAt >= ACK_GIVE_UP_MS) return null;
  const wait = Math.min(ACK_RETRY_CAP_MS, baseMs * 2 ** Math.min(attempts - 1, 30));
  return Math.min(now + wait, ob.firstAt + ACK_GIVE_UP_MS);
}
