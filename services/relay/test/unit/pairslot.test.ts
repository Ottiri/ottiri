// The pairing pipe's Durable Objects as they are wired together (src/pairslot.ts): the slot asks the
// Relay's one ledger, with the configured caps. The rules themselves are in pair.test.ts.
import { expect, it, vi } from "vitest";
import { MemoryKv } from "../../src/kv.ts";
import type { PairCore, PairSock, Terms } from "../../src/pair.ts";

vi.mock("cloudflare:workers", () => ({
  DurableObject: class {
    constructor(
      readonly ctx: unknown,
      readonly env: unknown,
    ) {}
  },
}));
vi.stubGlobal("WebSocketRequestResponsePair", class {});
type Ledger = { reserve(slot: string, prefix: string, all: number, inPrefix: number): { ok: boolean }; commit(slot: string, gen: string, terms: Terms, inPrefix: number): string };
type Slot = { core(): Promise<PairCore<PairSock>> };
// Named by a variable: the types of the Workers runtime are not those of the tests.
const objects = "../../src/pairslot.ts";
const { PairLimits, PairSlot } = (await import(objects)) as Record<"PairLimits" | "PairSlot", new (ctx: unknown, env: unknown) => unknown>;

/** A Relay with these caps: its ledger object, and an object for each slot. */
function relay(all: number, prefix: number) {
  const ctx = () => {
    const sockets: PairSock[] = [];
    return { sockets, storage: { kv: new MemoryKv(), setAlarm: async () => {} }, getWebSockets: () => sockets, setWebSocketAutoResponse: () => {} };
  };
  const env: Record<string, unknown> = { PAIR_MAX_SLOTS: String(all), PAIR_MAX_SLOTS_PER_PREFIX: String(prefix) };
  const ledger = new PairLimits(ctx(), env) as Ledger;
  env.PAIR_LIMITS = { idFromName: (n: string) => n, get: () => ledger };
  return {
    ledger,
    /** Opens `slot` from `from`, as the Worker does with a reservation that the ledger had already. */
    async reopen(slot: string, from: string): Promise<boolean> {
      const state = ctx();
      const core = await (new PairSlot(state, env) as Slot).core();
      const accept = () => {
        let kept: unknown = null;
        const ws: PairSock = { readyState: 1, send: () => {}, close: () => {}, serializeAttachment: (v: unknown) => void (kept = v), deserializeAttachment: () => kept };
        state.sockets.push(ws);
        return ws;
      };
      return core.open({ slot, gen: "old", prefix: from, fresh: false }, { accept, refuse: () => expect.unreachable("neither busy nor expired") });
    },
  };
}

it("a slot that is opened again needs room like a new one: under the cap of its network, and under the Relay's", async () => {
  const cases = [
    { held: ["a"], from: "b", room: true },
    { held: ["a", "b", "c"], from: "a", room: true },
    { held: ["a", "a"], from: "a", room: false },
    { held: ["a", "b", "c", "d"], from: "e", room: false },
  ];
  for (const { held, from, room } of cases) {
    const r = relay(4, 2);
    held.forEach((p, i) => expect(r.ledger.reserve(`held ${i}`, p, 4, 2).ok).toBe(true));
    // Its two devices met and left: the ledger still knows it, the slot's own object forgot it.
    r.ledger.commit("again", "old", { prefix: from, countMs: 0, keepMs: 60_000 }, 2);
    expect(await r.reopen("again", from), `${from} beside ${held}`).toBe(room);
  }
});
