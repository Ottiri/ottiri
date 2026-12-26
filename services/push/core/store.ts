// The Push Gateway's only state, behind a small interface that each adapter implements atomically.
// All decisions are pure functions (record.ts, pin.ts, quota.ts) that every backend runs inside its own
// atomic section: a Durable Object's input gate on Workers, a compare-and-set loop on Deno KV.
// Time is always passed in; no backend reads a clock.

import type { OwnerOp, OwnerResult, RedeemResult, RingAccess } from "./access.ts";
import type { AckObligation, AckSettle, NewAck } from "./ack.ts";
import type { Tier } from "./entitlement.ts";
import type { Checkpoint, MembershipResult, Pin, SignerRole } from "./pin.ts";
import type { EntitlementRecord, RegisterReq, RegisterResult } from "./record.ts";

export type AppStoreEnv = "Production" | "Sandbox";

/** The reconciled store status of a Subscription. Times are Unix milliseconds. */
export type EntitlementStatus = {
  tier: Tier;
  /** End of the entitled period (store expiry, or the end of the billing grace period). */
  subExpiresAt: number;
  revoked: boolean;
  /**
   * Whether the store will renew the subscription, read together with this status (so a response never
   * mixes an expiry and a renewal flag from different reads). Absent in records written before it existed.
   */
  autoRenew?: boolean;
  /**
   * The status's version: when the gateway read it from the store's server (request time), or the
   * signedDate of the App Store notification it came from. An older status never replaces a newer one.
   */
  verifiedAt: number;
  /**
   * The end of the paid period as the store reports it (ms), without billing grace: the identity of a
   * Hosted period. Absent while the store reports billing grace, and in a status that names no period.
   */
  periodEnd?: number;
};

export type PlayLineage = {
  /** b64u(SHA-256(token)) of the newest known token. */
  newest: string;
  /** That token, sealed with the blob keys (never plaintext), so the gateway can re-query it. */
  sealed: string;
  /** Its Play startTime in nanoseconds (decimal string), a fallback when no link decides. */
  startNs?: string;
  /** Token hash to its predecessor's hash (from linkedPurchaseToken), or null for a lineage root. */
  links: Record<string, string | null>;
};

/** The Play token a proof presented, with the links its lineage walk learned. */
export type PlaySource = {
  hash: string;
  sealed: string;
  startNs?: string;
  links: [string, string | null][];
};

export type StatusUpdate = EntitlementStatus & { play?: PlaySource };

/** Marks an App Store notification as applied, in the same atomic write as the status. */
export type NotificationMark = { uuid: string; expiresAt: number; now: number };

// Counters are keyed by ref and UTC day, so a delayed request for yesterday never touches today.
export type QuotaLimits = { deliveries: number; attempts: number };

export type QuotaResult = { ok: true } | { ok: false; reason: "quota" | "attempts" };

/** A Ring entering a code (access.ts decideRedeem). `notBefore`: the end of its configured Hosted grant (s). */
export type RedeemReq = { ringId: string; codeHash: string; notBefore: number | null };

export interface GatewayStore {
  /** What the Ring has from the grant book: ownership and its grants' end. A lookup by Ring id. Null when nothing. */
  ringAccess(ringId: string): Promise<RingAccess | null>;
  /** Gives the code's grant to the Ring (decideRedeem), atomically. Without `commit` it only says what would happen. */
  redeemCode(req: RedeemReq, now: number, commit: boolean): Promise<RedeemResult>;
  /**
   * Makes this Ring the owner Ring (claimOwner), atomically; false when the request came late. `at` is
   * the request's own time. Without `commit` it only says what would happen.
   */
  setOwner(ringId: string, at: number, commit: boolean): Promise<boolean>;
  /** One owner operation on the book (decideOwner), atomically. `now` in Unix seconds, as in redeemCode. */
  ownerOp(ringId: string, op: OwnerOp, now: number): Promise<OwnerResult>;
  getRecord(ref: string): Promise<EntitlementRecord | null>;
  /** One registration against the record of `ref` (decideRegister), atomically. */
  register(ref: string, req: RegisterReq, now: number): Promise<RegisterResult>;
  /**
   * Replaces the store status of an existing record unless the stored one is newer or the Play
   * source is obsolete. With `mark`, records the notification as applied in the same atomic write
   * (even when the status itself is dropped as stale). Returns the record, or null when there is none.
   */
  updateStatus(ref: string, update: StatusUpdate, mark?: NotificationMark): Promise<EntitlementRecord | null>;
  /** The Ring's stored pin, as it is (the caller applies an operator anchor with effectivePin). */
  getPin(ringId: string): Promise<Pin | null>;
  /**
   * Verifies the chain and the signer's membership with `role` against the Ring's pin and moves the pin forward
   * (pin.ts verifyMembership), in the Ring's own atomic section.
   */
  verifyMembership(ringId: string, signKey: string, role: SignerRole, tokens: string[], anchor: Checkpoint | null): Promise<MembershipResult>;
  /**
   * Records an owed Play acknowledgement for a token unless one is recorded already (decideAddAck), and
   * returns the stored record. Adapters with a scheduler arm it for the record's `nextAt`.
   */
  addAck(ack: NewAck, now: number): Promise<AckObligation>;
  /** Applies an attempt's outcome to version `v` of the token's record (decideSettleAck). */
  settleAck(hash: string, v: number, outcome: AckSettle): Promise<void>;
  /** Records due at `now` (nextAt <= now), at most `limit`, earliest first. */
  dueAcks(now: number, limit: number): Promise<AckObligation[]>;
  /** Root of the Play lineage a token hash belongs to, if known. */
  getAlias(tokenHash: string): Promise<string | null>;
  /** Sets the alias only if absent; returns the stored root (which may come from a concurrent writer). */
  setAlias(tokenHash: string, rootHash: string): Promise<string>;
  /**
   * Claims `key` for `owner` until `now + ttlMs` unless another owner holds an unexpired claim; returns
   * whether this call won. Used for notification processing and per-purchase reconcile leases.
   */
  claim(key: string, owner: string, now: number, ttlMs: number): Promise<boolean>;
  /** Drops the claim only if `owner` still holds it. */
  release(key: string, owner: string): Promise<void>;
  /** Counts one attempt and, if admitted, one delivery held under `attemptId` until settled or refunded. */
  consumeQuota(ref: string, day: string, limits: QuotaLimits, attemptId: string): Promise<QuotaResult>;
  /** Gives the delivery held under `attemptId` back. Applies at most once per attempt id. */
  refundQuota(ref: string, day: string, attemptId: string): Promise<boolean>;
  /** Marks the delivery held under `attemptId` as final (provider 2xx). */
  settleQuota(ref: string, day: string, attemptId: string): Promise<void>;
}
