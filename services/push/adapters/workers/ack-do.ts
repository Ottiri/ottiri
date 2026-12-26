// AckQueue: the owed Play acknowledgements (core/ack.ts) and their scheduler, in one Durable Object
// ("acks"). Each record is stored under "o:<token hash>". After every write the object sets its own
// alarm for the earliest `nextAt`; the alarm runs the gateway's runDueAcks with a store whose
// acknowledgement operations are this object's own methods (no RPC to itself), then arms the next one.
// This alarm only schedules: it never deletes state (GatewayState's alarm is the cleanup one).
// Within a method the only awaits are storage calls, so get, decide, put is atomic (input gate).

import { DurableObject } from "cloudflare:workers";
import { type AckObligation, type AckSettle, decideAddAck, decideSettleAck, type NewAck } from "../../core/ack.ts";
import { type Env, loadConfig } from "../../core/config.ts";
import { createGateway, type Gateway } from "../../core/gateway.ts";
import type { AccessBook } from "./access-do.ts";
import { DoStore } from "./do-store.ts";
import type { RingPin } from "./pin-do.ts";
import type { GatewayState } from "./state-do.ts";

type AckEnv = Record<string, unknown> & { STATE: DurableObjectNamespace<GatewayState>; PINS: DurableObjectNamespace<RingPin>; ACCESS: DurableObjectNamespace<AccessBook> };

/** A failed alarm (config error, say) tries again after this long. */
const ALARM_RETRY_MS = 60_000;

export class AckQueue extends DurableObject<AckEnv> {
  private gateway: Gateway | null = null;

  /** The object's storage; the test entry counts writes through it. */
  protected get kv(): DurableObjectStorage {
    return this.ctx.storage;
  }

  /** Always on in production; only the test entry's subclass can turn it off. */
  protected scheduling(): boolean {
    return true;
  }

  /**
   * Arms the alarm for the earliest due record, or clears it when none is left. After an alarm run, a
   * record still due (its attempt was skipped while another held its lease) waits `floorMs`.
   */
  private async arm(floorMs = 0): Promise<void> {
    if (!this.scheduling()) return;
    let earliest = Infinity;
    for (const ob of (await this.kv.list<AckObligation>({ prefix: "o:" })).values()) earliest = Math.min(earliest, ob.nextAt);
    if (earliest === Infinity) await this.kv.deleteAlarm();
    else await this.kv.setAlarm(Math.max(earliest, Date.now() + floorMs));
  }

  async addAck(ack: NewAck, now: number): Promise<AckObligation> {
    const { next, result } = decideAddAck((await this.kv.get<AckObligation>(`o:${ack.hash}`)) ?? null, ack, now);
    if (next) {
      await this.kv.put(`o:${ack.hash}`, next);
      await this.arm();
    }
    return result;
  }

  async settleAck(hash: string, v: number, outcome: AckSettle): Promise<void> {
    const { next, deleted } = decideSettleAck((await this.kv.get<AckObligation>(`o:${hash}`)) ?? null, v, outcome);
    if (deleted) await this.kv.delete(`o:${hash}`);
    else if (next) await this.kv.put(`o:${hash}`, next);
    if (deleted || next) await this.arm();
  }

  async dueAcks(now: number, limit: number): Promise<AckObligation[]> {
    return [...(await this.kv.list<AckObligation>({ prefix: "o:" })).values()]
      .filter((a) => a.nextAt <= now)
      .sort((a, b) => a.nextAt - b.nextAt)
      .slice(0, limit);
  }

  async alarm(): Promise<void> {
    try {
      if (!this.gateway) {
        const vars: Env = {};
        for (const [k, v] of Object.entries(this.env)) if (typeof v === "string") vars[k] = v;
        const self = { addAck: this.addAck.bind(this), settleAck: this.settleAck.bind(this), dueAcks: this.dueAcks.bind(this) };
        this.gateway = createGateway({ config: await loadConfig(vars), store: new DoStore(this.env.STATE, () => self, this.env.PINS, this.env.ACCESS) });
      }
      await this.gateway.runDueAcks(Date.now());
    } catch (e) {
      console.error("push gateway: acknowledgement alarm failed", e instanceof Error ? e.name : typeof e);
      if (this.scheduling()) await this.kv.setAlarm(Date.now() + ALARM_RETRY_MS);
      return;
    }
    await this.arm(1000);
  }
}
