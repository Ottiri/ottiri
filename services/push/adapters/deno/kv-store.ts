// GatewayStore over Deno KV: get, decide (the shared pure functions), then an atomic commit that checks
// the versionstamp it read; on conflict, retry with a short jittered backoff.

import { claimOwner, decideOwner, decideRedeem, GONE_S, type GrantLine, type Owner, type OwnerOp, type OwnerResult, type RedeemResult, ringAccess, type RingAccess } from "../../core/access.ts";
import { type AckObligation, type AckSettle, decideAddAck, decideSettleAck, type NewAck } from "../../core/ack.ts";
import { type Claim, decideClaim, decideRelease } from "../../core/claim.ts";
import { GatewayError } from "../../core/errors.ts";
import { decideConsume, decideRefund, decideSettle, type QuotaDay } from "../../core/quota.ts";
import { type Checkpoint, type MembershipResult, type Pin, type SignerRole, verifyMembership } from "../../core/pin.ts";
import { decideAlias, decideRegister, decideStatus, type EntitlementRecord, type RegisterReq, type RegisterResult } from "../../core/record.ts";
import type { GatewayStore, NotificationMark, QuotaLimits, QuotaResult, RedeemReq, StatusUpdate } from "../../core/store.ts";

const MAX_TRIES = 64;
const QUOTA_TTL_MS = 48 * 3600 * 1000;

/** The queue message that wakes the acknowledgement scheduler (adapters/deno/main.ts listens). */
export const ACK_WAKE = { t: "acks" } as const;

export class KvStore implements GatewayStore {
  /**
   * `schedule`: on every owed-acknowledgement write, enqueue a wake-up for its `nextAt` (Deno KV queues
   * deliver it even after a restart). Off in tests that drive retries by traffic only.
   */
  constructor(
    private readonly kv: Deno.Kv,
    private readonly opts: { schedule?: boolean } = {},
  ) {}

  /** Owed acknowledgements: ["ack", hash] holds the record, ["ackdue", nextAt, hash] indexes it by due time. */
  private async wake(nextAt: number): Promise<void> {
    if (!this.opts.schedule) return;
    // The only clock read in this store: a queue delay is relative.
    await this.kv.enqueue(ACK_WAKE, { delay: Math.max(0, nextAt - Date.now()) });
  }

  async addAck(ack: NewAck, now: number): Promise<AckObligation> {
    for (let i = 0; i < MAX_TRIES; i++) {
      const cur = await this.kv.get<AckObligation>(["ack", ack.hash]);
      const { next, result } = decideAddAck(cur.value, ack, now);
      if (!next) return result;
      const res = await this.kv.atomic().check(cur).set(["ack", ack.hash], next).set(["ackdue", next.nextAt, ack.hash], true).commit();
      if (res.ok) {
        await this.wake(next.nextAt);
        return result;
      }
    }
    throw new GatewayError("storage_busy", "storage contention; retry");
  }

  async settleAck(hash: string, v: number, outcome: AckSettle): Promise<void> {
    for (let i = 0; i < MAX_TRIES; i++) {
      const cur = await this.kv.get<AckObligation>(["ack", hash]);
      const { next, deleted } = decideSettleAck(cur.value, v, outcome);
      if (!next && !deleted) return;
      const op = this.kv.atomic().check(cur).delete(["ackdue", cur.value!.nextAt, hash]);
      if (deleted) op.delete(["ack", hash]);
      else op.set(["ack", hash], next).set(["ackdue", next!.nextAt, hash], true);
      if ((await op.commit()).ok) {
        if (next) await this.wake(next.nextAt);
        return;
      }
    }
    throw new GatewayError("storage_busy", "storage contention; retry");
  }

  async dueAcks(now: number, limit: number): Promise<AckObligation[]> {
    const out: AckObligation[] = [];
    for await (const e of this.kv.list<true>({ start: ["ackdue"], end: ["ackdue", now + 1] }, { limit })) {
      const hash = e.key[2] as string;
      const ob = (await this.kv.get<AckObligation>(["ack", hash])).value;
      if (ob && ob.nextAt <= now) out.push(ob);
      else if (!ob || ob.nextAt !== e.key[1]) await this.kv.delete(e.key); // a stale index entry
    }
    return out;
  }

  private async cas<T, R>(key: Deno.KvKey, decide: (cur: T | null) => { next: T | null; result: R }, expireIn?: number): Promise<R> {
    for (let i = 0; i < MAX_TRIES; i++) {
      const cur = await this.kv.get<T>(key);
      const { next, result } = decide(cur.value);
      if (next === null) return result;
      const res = await this.kv.atomic().check(cur).set(key, next, expireIn ? { expireIn } : undefined).commit();
      if (res.ok) return result;
      await new Promise((r) => setTimeout(r, Math.random() * Math.min(20, 1 + i)));
    }
    throw new GatewayError("storage_busy", "storage contention; retry");
  }

  // The grant book: ["book", "owner"], ["book", "id", id] and ["book", "ring", ringId, id] (both hold the
  // whole grant), ["book", "code", hash] to the id, ["book", "gone", id]. Every change also writes
  // ["book", "rev"] and checks the value it read first, so changes are decided one after the other.

  private async grants(prefix: Deno.KvKey): Promise<GrantLine[]> {
    const out: GrantLine[] = [];
    // One batch: one consistent snapshot. The book holds at most MAX_GRANTS grants.
    for await (const e of this.kv.list<GrantLine>({ prefix }, { batchSize: 1000 })) out.push(e.value);
    return out;
  }

  private async ownership(): Promise<Owner | null> {
    return (await this.kv.get<Owner>(["book", "owner"])).value;
  }

  private async owner(): Promise<string | null> {
    return (await this.ownership())?.ringId ?? null;
  }

  /** Runs `decide` until its writes are committed against the book it read. */
  private async changeBook<R>(decide: (op: Deno.AtomicOperation) => Promise<{ write: boolean; result: R }>): Promise<R> {
    const rev = ["book", "rev"];
    for (let i = 0; i < MAX_TRIES; i++) {
      const seen = await this.kv.get<number>(rev);
      const op = this.kv.atomic().check(seen).set(rev, (seen.value ?? 0) + 1);
      const { write, result } = await decide(op);
      if (!write || (await op.commit()).ok) return result;
      await new Promise((r) => setTimeout(r, Math.random() * Math.min(20, 1 + i)));
    }
    throw new GatewayError("storage_busy", "storage contention; retry");
  }

  private putGrant(op: Deno.AtomicOperation, g: GrantLine): void {
    op.set(["book", "id", g.id], g).set(["book", "code", g.codeHash], g.id);
    if (g.ringId !== undefined) op.set(["book", "ring", g.ringId, g.id], g);
  }

  async ringAccess(ringId: string): Promise<RingAccess | null> {
    const [owner, lines] = await Promise.all([this.owner(), this.grants(["book", "ring", ringId])]);
    return ringAccess(owner, ringId, lines);
  }

  redeemCode(req: RedeemReq, now: number, commit: boolean): Promise<RedeemResult> {
    return this.changeBook(async (op) => {
      const id = (await this.kv.get<string>(["book", "code", req.codeHash])).value;
      const line = id === null ? null : (await this.kv.get<GrantLine>(["book", "id", id])).value;
      const { change, result } = decideRedeem(await this.owner(), line, await this.grants(["book", "ring", req.ringId]), req.ringId, req.notBefore, now);
      for (const g of change.put) this.putGrant(op, g);
      return { write: commit && change.put.length > 0, result };
    });
  }

  setOwner(ringId: string, at: number, commit: boolean): Promise<boolean> {
    return this.changeBook(async (op) => {
      const r = claimOwner(await this.ownership(), ringId, at);
      if (r.ok && r.next) op.set(["book", "owner"], r.next);
      return { write: commit && r.ok && r.next !== null, result: r.ok };
    });
  }

  ownerOp(ringId: string, o: OwnerOp, now: number): Promise<OwnerResult> {
    return this.changeBook(async (op) => {
      const owner = await this.owner();
      const lines = owner === ringId ? await this.grants(["book", "id"]) : [];
      const goneAt = o.type === "create" ? (await this.kv.get<number>(["book", "gone", o.id])).value : null;
      const { change, result } = decideOwner(owner, ringId, lines, goneAt !== null && goneAt > now - GONE_S, o, now);
      for (const g of change.put) this.putGrant(op, g);
      for (const id of change.remove) {
        const g = lines.find((x) => x.id === id)!;
        op.delete(["book", "id", id]).delete(["book", "code", g.codeHash]).set(["book", "gone", id], now, { expireIn: 2 * GONE_S * 1000 });
        if (g.ringId !== undefined) op.delete(["book", "ring", g.ringId, id]);
      }
      return { write: change.put.length + change.remove.length > 0, result };
    });
  }

  register(ref: string, req: RegisterReq, now: number): Promise<RegisterResult> {
    return this.cas<EntitlementRecord, RegisterResult>(["e", ref], (cur) => decideRegister(cur, req, now));
  }
  async getRecord(ref: string): Promise<EntitlementRecord | null> {
    return (await this.kv.get<EntitlementRecord>(["e", ref])).value;
  }
  updateStatus(ref: string, update: StatusUpdate, mark?: NotificationMark): Promise<EntitlementRecord | null> {
    return this.cas<EntitlementRecord, EntitlementRecord | null>(["e", ref], (cur) => {
      const d = decideStatus(cur, update, mark);
      return { next: d.next, result: d.record };
    });
  }
  async getPin(ringId: string): Promise<Pin | null> {
    return (await this.kv.get<Pin>(["pin", ringId])).value;
  }
  /** The pin's compare-and-set is the versionstamp of the read the verification started from. */
  verifyMembership(ringId: string, signKey: string, role: SignerRole, tokens: string[], anchor: Checkpoint | null): Promise<MembershipResult> {
    let seen: Deno.KvEntryMaybe<Pin> | null = null;
    return verifyMembership(
      {
        read: async () => (seen = await this.kv.get<Pin>(["pin", ringId])).value,
        swap: async (_expected, next) => (await this.kv.atomic().check(seen!).set(["pin", ringId], next).commit()).ok,
      },
      ringId,
      signKey,
      role,
      tokens,
      anchor,
    );
  }
  async getAlias(tokenHash: string): Promise<string | null> {
    return (await this.kv.get<string>(["a", tokenHash])).value;
  }
  setAlias(tokenHash: string, rootHash: string): Promise<string> {
    return this.cas<string, string>(["a", tokenHash], (cur) => {
      const d = decideAlias(cur, rootHash);
      return { next: d.next, result: d.root };
    });
  }
  claim(key: string, owner: string, now: number, ttlMs: number): Promise<boolean> {
    return this.cas<Claim, boolean>(["c", key], (cur) => {
      const d = decideClaim(cur, owner, now, ttlMs);
      return { next: d.next, result: d.won };
    }, ttlMs + 60_000);
  }
  async release(key: string, owner: string): Promise<void> {
    // Delete only if this owner still holds it, checked atomically against the versionstamp read.
    for (let i = 0; i < 16; i++) {
      const cur = await this.kv.get<Claim>(["c", key]);
      if (!decideRelease(cur.value, owner)) return;
      if ((await this.kv.atomic().check(cur).delete(["c", key]).commit()).ok) return;
    }
  }
  consumeQuota(ref: string, day: string, limits: QuotaLimits, attemptId: string): Promise<QuotaResult> {
    return this.cas<QuotaDay, QuotaResult>(["q", ref, day], (cur) => decideConsume(cur, day, limits, attemptId), QUOTA_TTL_MS);
  }
  refundQuota(ref: string, day: string, attemptId: string): Promise<boolean> {
    return this.cas<QuotaDay, boolean>(
      ["q", ref, day],
      (cur) => {
        const d = decideRefund(cur, day, attemptId);
        return { next: d.next, result: d.refunded };
      },
      QUOTA_TTL_MS,
    );
  }
  async settleQuota(ref: string, day: string, attemptId: string): Promise<void> {
    await this.cas<QuotaDay, void>(["q", ref, day], (cur) => ({ next: decideSettle(cur, day, attemptId), result: undefined }), QUOTA_TTL_MS);
  }
}
