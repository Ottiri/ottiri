// GatewayStore over Durable Object stubs: GatewayState (one instance per record), RingPin (one per Ring)
// and AccessBook (one for all).

import type { OwnerOp, OwnerResult, RedeemResult, RingAccess } from "../../core/access.ts";
import type { AckObligation, AckSettle, NewAck } from "../../core/ack.ts";
import type { Checkpoint, MembershipResult, Pin, SignerRole } from "../../core/pin.ts";
import type { EntitlementRecord, RegisterReq, RegisterResult } from "../../core/record.ts";
import type { GatewayStore, NotificationMark, QuotaLimits, QuotaResult, RedeemReq, StatusUpdate } from "../../core/store.ts";
import type { AccessBook } from "./access-do.ts";
import type { RingPin } from "./pin-do.ts";
import type { GatewayState } from "./state-do.ts";

/**
 * The owed-acknowledgement operations: the AckQueue object's stub, or the object itself inside its alarm.
 * A function, called per operation: a stub belongs to the request that made it.
 */
export type AckOps = () => Pick<GatewayStore, "addAck" | "settleAck" | "dueAcks">;

export class DoStore implements GatewayStore {
  constructor(
    private readonly ns: DurableObjectNamespace<GatewayState>,
    private readonly acks: AckOps,
    private readonly pins: DurableObjectNamespace<RingPin>,
    private readonly books: DurableObjectNamespace<AccessBook>,
  ) {}

  private book(): DurableObjectStub<AccessBook> {
    return this.books.get(this.books.idFromName("book"));
  }
  async ringAccess(ringId: string): Promise<RingAccess | null> {
    return (await this.book().access(ringId)) as RingAccess | null;
  }
  async redeemCode(req: RedeemReq, now: number, commit: boolean): Promise<RedeemResult> {
    return (await this.book().redeem(req, now, commit)) as RedeemResult;
  }
  async setOwner(ringId: string, at: number, commit: boolean): Promise<boolean> {
    return this.book().setOwner(ringId, at, commit);
  }
  async ownerOp(ringId: string, op: OwnerOp, now: number): Promise<OwnerResult> {
    return (await this.book().ownerOp(ringId, op, now)) as OwnerResult;
  }

  private stub(name: string): DurableObjectStub<GatewayState> {
    return this.ns.get(this.ns.idFromName(name));
  }

  async register(ref: string, req: RegisterReq, now: number): Promise<RegisterResult> {
    return (await this.stub(`e:${ref}`).register(req, now)) as RegisterResult;
  }
  async getRecord(ref: string): Promise<EntitlementRecord | null> {
    return (await this.stub(`e:${ref}`).getRecord()) as EntitlementRecord | null;
  }
  async updateStatus(ref: string, update: StatusUpdate, mark?: NotificationMark): Promise<EntitlementRecord | null> {
    return (await this.stub(`e:${ref}`).updateStatus(update, mark)) as EntitlementRecord | null;
  }
  /** One RingPin object per Ring id: the chain is verified and the pin is moved inside it. */
  private pin(ringId: string): DurableObjectStub<RingPin> {
    return this.pins.get(this.pins.idFromName(ringId));
  }
  async getPin(ringId: string): Promise<Pin | null> {
    return (await this.pin(ringId).get()) as Pin | null;
  }
  async verifyMembership(ringId: string, signKey: string, role: SignerRole, tokens: string[], anchor: Checkpoint | null): Promise<MembershipResult> {
    return (await this.pin(ringId).verify(ringId, signKey, role, tokens, anchor)) as MembershipResult;
  }
  async addAck(ack: NewAck, now: number): Promise<AckObligation> {
    return (await this.acks().addAck(ack, now)) as AckObligation;
  }
  async settleAck(hash: string, v: number, outcome: AckSettle): Promise<void> {
    await this.acks().settleAck(hash, v, outcome);
  }
  async dueAcks(now: number, limit: number): Promise<AckObligation[]> {
    return (await this.acks().dueAcks(now, limit)) as AckObligation[];
  }
  async getAlias(tokenHash: string): Promise<string | null> {
    return this.stub(`a:${tokenHash}`).getAlias();
  }
  async setAlias(tokenHash: string, rootHash: string): Promise<string> {
    return this.stub(`a:${tokenHash}`).setAlias(rootHash);
  }
  async claim(key: string, owner: string, now: number, ttlMs: number): Promise<boolean> {
    return this.stub(`c:${key}`).claim(owner, now, ttlMs);
  }
  async release(key: string, owner: string): Promise<void> {
    await this.stub(`c:${key}`).release(owner);
  }
  async consumeQuota(ref: string, day: string, limits: QuotaLimits, attemptId: string): Promise<QuotaResult> {
    return (await this.stub(`q:${ref}:${day}`).consumeQuota(day, limits, attemptId)) as QuotaResult;
  }
  async refundQuota(ref: string, day: string, attemptId: string): Promise<boolean> {
    return this.stub(`q:${ref}:${day}`).refundQuota(day, attemptId);
  }
  async settleQuota(ref: string, day: string, attemptId: string): Promise<void> {
    await this.stub(`q:${ref}:${day}`).settleQuota(day, attemptId);
  }
}
