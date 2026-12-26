// RingPin: one Durable Object per Ring id. It holds the Ring's pin (core/pin.ts) and verifies a
// registration's Roster chain against it. The chain rules run here, not in the Worker's request:
// a Durable Object is not bound to the CPU limit of a plain Worker request, and its storage calls
// are atomic. Verification awaits (signatures), so other requests can run between the read and the
// write: the write is a compare-and-set, and inside `swap` the only awaits are storage calls, which
// the input gate makes atomic. A lost race verifies again against the winner (core/pin.ts).

import { DurableObject } from "cloudflare:workers";
import { Ed25519Cache } from "../../../relay/src/ed25519.ts";
import { type Checkpoint, type MembershipResult, type Pin, type SignerRole, samePin, verifyMembership } from "../../core/pin.ts";

export class RingPin extends DurableObject {
  /** Key checks of this Ring's members, kept while the object is in memory. */
  private readonly keys = new Ed25519Cache(1024);

  /** The object's storage; the test entry counts writes through it. */
  protected get kv(): DurableObjectStorage {
    return this.ctx.storage;
  }

  async get(): Promise<Pin | null> {
    return (await this.kv.get<Pin>("pin")) ?? null;
  }

  async verify(ringId: string, signKey: string, role: SignerRole, tokens: string[], anchor: Checkpoint | null): Promise<MembershipResult> {
    return verifyMembership(
      {
        read: () => this.get(),
        swap: async (expected, next) => {
          if (!samePin((await this.kv.get<Pin>("pin")) ?? null, expected)) return false;
          await this.kv.put("pin", next);
          return true;
        },
      },
      ringId,
      signKey,
      role,
      tokens,
      anchor,
      this.keys,
    );
  }
}
