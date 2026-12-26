// GatewayState: one Durable Object class, sharded by name ("e:"+ref, "a:"+tokenHash,
// "q:"+ref+":"+day, "c:"+claimKey), so each instance holds exactly one record. Day counters and
// claims schedule an alarm that deletes them later (real time; cleanup only, never a decision). Within a method the only awaits are storage
// calls, and the input gate holds every other event until they finish, so get, decide, put is atomic.

import { DurableObject } from "cloudflare:workers";
import { type Claim, decideClaim, decideRelease } from "../../core/claim.ts";
import { decideConsume, decideRefund, decideSettle, type QuotaDay } from "../../core/quota.ts";
import { decideAlias, decideRegister, decideStatus, type EntitlementRecord, type RegisterReq, type RegisterResult } from "../../core/record.ts";
import type { NotificationMark, QuotaLimits, QuotaResult, StatusUpdate } from "../../core/store.ts";

const COUNTER_CLEANUP_MS = 48 * 3600 * 1000;

export class GatewayState extends DurableObject {
  /** The object's storage; the test entry counts writes through it. */
  protected get kv(): DurableObjectStorage {
    return this.ctx.storage;
  }

  private async cleanupAfter(ms: number): Promise<void> {
    if ((await this.kv.getAlarm()) === null) await this.kv.setAlarm(Date.now() + ms);
  }

  async alarm(): Promise<void> {
    await this.kv.deleteAll();
  }

  async claim(owner: string, now: number, ttlMs: number): Promise<boolean> {
    const { next, won } = decideClaim((await this.kv.get<Claim>("c")) ?? null, owner, now, ttlMs);
    if (next !== null) {
      await this.kv.put("c", next);
      await this.kv.setAlarm(Date.now() + ttlMs + 60_000);
    }
    return won;
  }

  async release(owner: string): Promise<void> {
    if (decideRelease((await this.kv.get<Claim>("c")) ?? null, owner)) await this.kv.delete("c");
  }

  async register(req: RegisterReq, now: number): Promise<RegisterResult> {
    const { next, result } = decideRegister((await this.kv.get<EntitlementRecord>("e")) ?? null, req, now);
    if (next) await this.kv.put("e", next);
    return result;
  }

  async getRecord(): Promise<EntitlementRecord | null> {
    return (await this.kv.get<EntitlementRecord>("e")) ?? null;
  }

  async updateStatus(update: StatusUpdate, mark?: NotificationMark): Promise<EntitlementRecord | null> {
    const { next, record } = decideStatus((await this.kv.get<EntitlementRecord>("e")) ?? null, update, mark);
    if (next) await this.kv.put("e", next);
    return record;
  }

  async getAlias(): Promise<string | null> {
    return (await this.kv.get<string>("a")) ?? null;
  }

  async setAlias(root: string): Promise<string> {
    const d = decideAlias((await this.kv.get<string>("a")) ?? null, root);
    if (d.next !== null) await this.kv.put("a", d.next);
    return d.root;
  }

  async consumeQuota(day: string, limits: QuotaLimits, attemptId: string): Promise<QuotaResult> {
    const { next, result } = decideConsume((await this.kv.get<QuotaDay>("q")) ?? null, day, limits, attemptId);
    if (next) {
      await this.kv.put("q", next);
      await this.cleanupAfter(COUNTER_CLEANUP_MS);
    }
    return result;
  }

  async refundQuota(day: string, attemptId: string): Promise<boolean> {
    const { next, refunded } = decideRefund((await this.kv.get<QuotaDay>("q")) ?? null, day, attemptId);
    if (next) await this.kv.put("q", next);
    return refunded;
  }

  async settleQuota(day: string, attemptId: string): Promise<void> {
    const next = decideSettle((await this.kv.get<QuotaDay>("q")) ?? null, day, attemptId);
    if (next) await this.kv.put("q", next);
  }
}
