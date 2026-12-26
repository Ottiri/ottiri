// In-memory GatewayStore for unit tests and the in-process Node test target.
// JavaScript runs each method without interleaving between its read and its write, so it is atomic.
// The pin's verification awaits (signatures), so its write is the compare-and-set of pin.ts.

import { claimOwner, decideOwner, decideRedeem, GONE_S, type GrantLine, type Owner, type OwnerOp, type OwnerResult, type RedeemResult, ringAccess, type RingAccess } from "./access.ts";
import { type AckObligation, type AckSettle, decideAddAck, decideSettleAck, type NewAck } from "./ack.ts";
import { type Claim, decideClaim, decideRelease } from "./claim.ts";
import { type Checkpoint, type MembershipResult, type Pin, type SignerRole, samePin, verifyMembership } from "./pin.ts";
import { decideConsume, decideRefund, decideSettle, type QuotaDay } from "./quota.ts";
import { decideAlias, decideRegister, decideStatus, type EntitlementRecord, type RegisterReq, type RegisterResult } from "./record.ts";
import type { GatewayStore, NotificationMark, QuotaLimits, QuotaResult, RedeemReq, StatusUpdate } from "./store.ts";

export class MemoryStore implements GatewayStore {
  readonly records = new Map<string, EntitlementRecord>();
  readonly pins = new Map<string, Pin>();
  readonly aliases = new Map<string, string>();
  /** Keyed by `${ref}|${day}`. */
  readonly quotas = new Map<string, QuotaDay>();
  readonly claims = new Map<string, Claim>();
  /** Owed Play acknowledgements by token hash. No timer: the harness or the dev gateway calls runDueAcks. */
  readonly acks = new Map<string, AckObligation>();
  /** The grant book: the owner Ring, the grants by id, and the indexes by code hash and by Ring. */
  readonly book = { owner: null as Owner | null, grants: new Map<string, GrantLine>(), byCode: new Map<string, string>(), byRing: new Map<string, Set<string>>(), gone: new Map<string, number>() };
  /** Storage writes so far (tests count them). */
  writes = 0;

  private grantsOf(ringId: string): GrantLine[] {
    return [...(this.book.byRing.get(ringId) ?? [])].map((id) => this.book.grants.get(id)!);
  }

  private putGrants(put: GrantLine[]): void {
    for (const g of put) {
      this.put(this.book.grants, g.id, structuredClone(g));
      this.book.byCode.set(g.codeHash, g.id);
      if (g.ringId !== undefined) this.book.byRing.set(g.ringId, (this.book.byRing.get(g.ringId) ?? new Set()).add(g.id));
    }
  }

  async ringAccess(ringId: string): Promise<RingAccess | null> {
    return ringAccess(this.book.owner?.ringId ?? null, ringId, this.grantsOf(ringId));
  }

  async redeemCode(req: RedeemReq, now: number, commit: boolean): Promise<RedeemResult> {
    const line = this.book.grants.get(this.book.byCode.get(req.codeHash) ?? "") ?? null;
    const { change, result } = decideRedeem(this.book.owner?.ringId ?? null, line, this.grantsOf(req.ringId), req.ringId, req.notBefore, now);
    if (commit) this.putGrants(change.put);
    return result;
  }

  async setOwner(ringId: string, at: number, commit: boolean): Promise<boolean> {
    const r = claimOwner(this.book.owner, ringId, at);
    if (commit && r.ok && r.next) {
      this.book.owner = r.next;
      this.writes++;
    }
    return r.ok;
  }

  async ownerOp(ringId: string, op: OwnerOp, now: number): Promise<OwnerResult> {
    const gone = op.type === "create" && (this.book.gone.get(op.id) ?? -Infinity) > now - GONE_S;
    const { change, result } = decideOwner(this.book.owner?.ringId ?? null, ringId, [...this.book.grants.values()], gone, op, now);
    this.putGrants(change.put);
    for (const id of change.remove) {
      const g = this.book.grants.get(id)!;
      this.book.grants.delete(id);
      this.book.byCode.delete(g.codeHash);
      if (g.ringId !== undefined) this.book.byRing.get(g.ringId)!.delete(id);
      this.put(this.book.gone, id, now);
    }
    return structuredClone(result);
  }

  async getRecord(ref: string): Promise<EntitlementRecord | null> {
    const b = this.records.get(ref);
    return b ? structuredClone(b) : null;
  }

  async register(ref: string, req: RegisterReq, now: number): Promise<RegisterResult> {
    const { next, result } = decideRegister(this.records.get(ref) ?? null, req, now);
    if (next) this.put(this.records, ref, structuredClone(next));
    return structuredClone(result);
  }

  async updateStatus(ref: string, update: StatusUpdate, mark?: NotificationMark): Promise<EntitlementRecord | null> {
    const { next, record } = decideStatus(this.records.get(ref) ?? null, update, mark);
    if (next) this.put(this.records, ref, structuredClone(next));
    return record ? structuredClone(record) : null;
  }

  async getPin(ringId: string): Promise<Pin | null> {
    const p = this.pins.get(ringId);
    return p ? structuredClone(p) : null;
  }

  verifyMembership(ringId: string, signKey: string, role: SignerRole, tokens: string[], anchor: Checkpoint | null): Promise<MembershipResult> {
    return verifyMembership(
      {
        read: () => this.getPin(ringId),
        swap: async (expected, next) => {
          if (!samePin(this.pins.get(ringId) ?? null, expected)) return false;
          this.put(this.pins, ringId, structuredClone(next));
          return true;
        },
      },
      ringId,
      signKey,
      role,
      tokens,
      anchor,
    );
  }

  private put<V>(m: Map<string, V>, k: string, v: V): void {
    m.set(k, v);
    this.writes++;
  }

  async addAck(ack: NewAck, now: number): Promise<AckObligation> {
    const { next, result } = decideAddAck(this.acks.get(ack.hash) ?? null, ack, now);
    if (next) this.put(this.acks, ack.hash, next);
    return structuredClone(result);
  }

  async settleAck(hash: string, v: number, outcome: AckSettle): Promise<void> {
    const { next, deleted } = decideSettleAck(this.acks.get(hash) ?? null, v, outcome);
    if (deleted) {
      this.acks.delete(hash);
      this.writes++;
    } else if (next) this.put(this.acks, hash, next);
  }

  async dueAcks(now: number, limit: number): Promise<AckObligation[]> {
    return [...this.acks.values()]
      .filter((a) => a.nextAt <= now)
      .sort((a, b) => a.nextAt - b.nextAt)
      .slice(0, limit)
      .map((a) => structuredClone(a));
  }

  async getAlias(tokenHash: string): Promise<string | null> {
    return this.aliases.get(tokenHash) ?? null;
  }

  async setAlias(tokenHash: string, rootHash: string): Promise<string> {
    const { next, root } = decideAlias(this.aliases.get(tokenHash) ?? null, rootHash);
    if (next !== null) this.put(this.aliases, tokenHash, next);
    return root;
  }

  async claim(key: string, owner: string, now: number, ttlMs: number): Promise<boolean> {
    const { next, won } = decideClaim(this.claims.get(key) ?? null, owner, now, ttlMs);
    if (next !== null) this.put(this.claims, key, next);
    return won;
  }

  async release(key: string, owner: string): Promise<void> {
    if (decideRelease(this.claims.get(key) ?? null, owner)) {
      this.claims.delete(key);
      this.writes++;
    }
  }

  async consumeQuota(ref: string, day: string, limits: QuotaLimits, attemptId: string): Promise<QuotaResult> {
    const { next, result } = decideConsume(this.quotas.get(`${ref}|${day}`) ?? null, day, limits, attemptId);
    if (next) this.put(this.quotas, `${ref}|${day}`, next);
    return result;
  }

  async refundQuota(ref: string, day: string, attemptId: string): Promise<boolean> {
    const { next, refunded } = decideRefund(this.quotas.get(`${ref}|${day}`) ?? null, day, attemptId);
    if (next) this.put(this.quotas, `${ref}|${day}`, next);
    return refunded;
  }

  async settleQuota(ref: string, day: string, attemptId: string): Promise<void> {
    const next = decideSettle(this.quotas.get(`${ref}|${day}`) ?? null, day, attemptId);
    if (next) this.put(this.quotas, `${ref}|${day}`, next);
  }
}
