// Memory target only (store hooks): an owed acknowledgement is never lost to a storage failure, and an
// attempt's lease is taken on the clock at that moment, not the batch's start.
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { hashToken } from "../../core/play.ts";
import { MemoryStore } from "../../core/store-memory.ts";
import type { GatewayStore } from "../../core/store.ts";
import { DAY, type Harness, newRing, startHarness, T0, targetFromEnv } from "../harness.ts";
import { playRegister } from "./helpers.ts";

const PENDING = "ACKNOWLEDGEMENT_STATE_PENDING";
const memory = targetFromEnv() === "memory";

describe.runIf(memory)("acknowledgement storage and leases", () => {
  let h: Harness;
  let store: MemoryStore;
  let addAckFails = false;
  beforeAll(async () => {
    h = await startHarness({
      target: "memory",
      wrapStore: (s: GatewayStore) => {
        store = s as MemoryStore;
        const add = store.addAck.bind(store);
        store.addAck = async (ack, now) => {
          if (addAckFails) throw new Error("storage down");
          return add(ack, now);
        };
        return store;
      },
    });
  });
  afterAll(async () => {
    await h.stop();
  });
  const acks = (token: string) => h.fakes.of("/play/").filter((r) => r.method === "POST" && r.path.endsWith(`/tokens/${token}:acknowledge`));

  it("cannot record the obligation and Play fails too: the registration fails retryably (503), nothing is lost", async () => {
    const token = h.playSub({ acknowledgementState: PENDING, expiresAt: T0 + 30 * DAY });
    h.fakes.playAck.set(token, { status: 503 });
    const ring = newRing();
    addAckFails = true;
    try {
      const r = await playRegister(h, ring, token, T0);
      expect(r.status).toBe(503);
      expect(r.json.error.code).toBe("storage_busy");
      expect(acks(token)).toHaveLength(1);
    } finally {
      addAckFails = false;
    }
    // Registering again once storage works records the obligation (Play still reports it pending).
    const again = await playRegister(h, ring, token, T0 + 1000);
    expect(again.status).toBe(200);
    expect(store.acks.get(await hashToken(token))).toBeDefined();
  });

  it("cannot record the obligation but Play acknowledges: the registration succeeds", async () => {
    const token = h.playSub({ acknowledgementState: PENDING, expiresAt: T0 + 30 * DAY });
    addAckFails = true;
    try {
      const r = await playRegister(h, newRing(), token, T0);
      expect(r.status).toBe(200);
    } finally {
      addAckFails = false;
    }
    expect(acks(token)).toHaveLength(1);
    expect((h.fakes.play.get(token) as { acknowledgementState?: string }).acknowledgementState).toBe("ACKNOWLEDGEMENT_STATE_ACKNOWLEDGED");
  });

  it("a later attempt in a batch takes its lease on the clock of that moment, not the batch's start", async () => {
    store.acks.clear(); // only this test's records
    const one = h.playSub({ acknowledgementState: PENDING, expiresAt: T0 + 30 * DAY });
    const two = h.playSub({ acknowledgementState: PENDING, expiresAt: T0 + 30 * DAY });
    for (const t of [one, two]) {
      h.fakes.playAck.set(t, { status: 503 });
      expect((await playRegister(h, newRing(), t, T0)).status).toBe(200);
      h.fakes.playAck.delete(t);
    }
    let clock = T0 + 10 * 60_000;
    const first = h.fakes.hold((r) => r.method === "POST" && r.path.endsWith(`/tokens/${one}:acknowledge`));
    const second = h.fakes.hold((r) => r.method === "POST" && r.path.endsWith(`/tokens/${two}:acknowledge`));
    const run = h.tickAcks(clock, () => clock);
    await first.reached;
    clock += 61_000; // the first attempt takes longer than a lease
    first.release();
    await second.reached;
    // The second attempt's lease was taken at the later time: nobody else can claim it now.
    expect(await store.claim(`ack:${await hashToken(two)}`, "intruder", clock, 60_000)).toBe(false);
    second.release();
    expect(await run).toBe(2);
    expect(store.acks.has(await hashToken(one))).toBe(false);
    expect(store.acks.has(await hashToken(two))).toBe(false);
  });
});
