// Properties of the Relay's pure rules that fixed bugs left behind (see CONTRIBUTING.md).

import fc from "fast-check";
import { describe, expect, it } from "vitest";
import { type ConfigEnv, parseConfig } from "../../src/config.ts";
import { betterEntitlement, decidePut, type GatewayKeys, type StoredEntitlement } from "../../src/entitlement.ts";
import { MemoryKv } from "../../src/kv.ts";
import { consentWindow, MAX_CLOCK_SKEW_SECS } from "../../src/membership.ts";
import { addressBucket, addressPrefix, SlotLedger } from "../../src/pair.ts";
import { Keys } from "../helpers.ts";

const blank = fc.constantFrom(undefined, null, "", " ", "\t\n");

describe("configuration", () => {
  // Bug: a Relay without the gateway's keys serves every Ring. A deployment that lost the variable
  // opened the hosted Relay to everybody instead of stopping it.
  it("a Relay that is meant to be Hosted never starts without a key", async () => {
    const key = new Keys(1).signKey;
    const list = fc.oneof(blank, fc.array(fc.constantFrom("", " ", key), { maxLength: 4 }).map((a) => a.join(",")));
    await fc.assert(
      fc.asyncProperty(fc.oneof(blank, fc.constantFrom("1", " 1 ", "0", "true", "yes")), list, async (HOSTED, GATEWAY_PUBLIC_KEYS) => {
        const cfg = await parseConfig({ HOSTED, GATEWAY_PUBLIC_KEYS } as ConfigEnv).catch(() => null);
        const asked = !!HOSTED && HOSTED.trim() !== "";
        if (asked && cfg) expect(cfg.keys).not.toBeNull();
        // Nor does a value that is not understood pass as "not Hosted".
        if (asked && HOSTED.trim() !== "1") expect(cfg).toBeNull();
        if (asked && HOSTED.trim() === "1" && GATEWAY_PUBLIC_KEYS?.includes(key)) expect(cfg?.keys).toBeTruthy();
      }),
    );
  });
});

describe("the entitlement slot", () => {
  const keys = { k: {} } as unknown as GatewayKeys;
  const NOW = 1_767_225_600;
  const token = fc
    .record({ tier: fc.constantFrom("push" as const, "hosted" as const), left: fc.integer({ min: -3, max: 6 }) })
    .map(({ tier, left }): StoredEntitlement => ({ token: `${tier}${left}`, kid: "k", tier, expiresAt: NOW + left }));

  // Bug: the latest put won. A phone with an old or lesser token replaced the Ring's better one, and
  // the Ring lost the Hosted Relay although it had paid for it.
  it("ends with the best token that is still valid, in whatever order they arrive", () => {
    fc.assert(
      fc.property(fc.array(token, { minLength: 1, maxLength: 8 }), (puts) => {
        let slot: StoredEntitlement | undefined;
        for (const p of puts) if (decidePut(slot, p, NOW * 1000, keys) === "store") slot = p;
        const valid = puts.filter((p) => p.expiresAt! > NOW) as Required<StoredEntitlement>[];
        if (valid.length === 0) {
          expect(slot).toBeUndefined();
          return;
        }
        for (const p of valid) expect(betterEntitlement(p, slot as Required<StoredEntitlement>)).toBe(false);
        expect(slot!.expiresAt).toBeGreaterThan(NOW);
      }),
    );
  });
});

describe("clocks of two machines", () => {
  // Bug: a consent was compared with the approver's clock to the second. A machine whose clock was a
  // little ahead or behind could not join.
  it("a consent holds for clocks up to the allowed skew apart, and no further", () => {
    fc.assert(
      fc.property(fc.integer({ min: 1e9, max: 4e9 }), fc.integer({ min: 0, max: 600 }), fc.integer({ min: -1000, max: 1000 }), (now, used, skew) => {
        // The joiner gives the consent 600 s; `used` of them pass before the approver signs.
        const expiresAt = now + skew + 600 - used;
        const holds = consentWindow(now, expiresAt);
        if (Math.abs(skew) <= MAX_CLOCK_SKEW_SECS) expect(holds).toBe(true);
        if (expiresAt - now > 600 + MAX_CLOCK_SKEW_SECS || expiresAt + MAX_CLOCK_SKEW_SECS < now) expect(holds).toBe(false);
      }),
    );
  });
});

describe("pairing limits", () => {
  const v4 = fc.tuple(...([0, 1, 2, 3].map(() => fc.nat(255)) as [fc.Arbitrary<number>, fc.Arbitrary<number>, fc.Arbitrary<number>, fc.Arbitrary<number>]));

  // Bug: an IPv4 address written as IPv6 was another client, so one client had two allowances. All
  // mapped addresses also share one /64, so strangers used up each other's.
  it("an IPv4 address counts the same however it is written", () => {
    fc.assert(
      fc.property(v4, fc.constantFrom("::ffff:", "::FFFF:", "0:0:0:0:0:ffff:"), fc.boolean(), ([a, b, c, d], mapped, hex) => {
        const plain = `${a}.${b}.${c}.${d}`;
        const tail = hex ? `${((a << 8) | b).toString(16)}:${((c << 8) | d).toString(16)}` : plain;
        expect(addressBucket(mapped + tail)).toBe(plain);
        expect(addressPrefix(`[${mapped}${tail}]`)).toBe(addressPrefix(plain));
      }),
    );
  });

  type Step = { op: "open" | "use" | "forget" | "move" | "wait"; slot: number; prefix: number; ms: number };
  const step: fc.Arbitrary<Step> = fc.record({
    op: fc.constantFrom("open", "open", "open", "use", "forget", "move", "wait"),
    slot: fc.nat(6),
    prefix: fc.nat(1),
    ms: fc.constantFrom(1000, 40_000),
  });

  // Bug: a slot was capped only when it was new. By opening it again after its tombstone, or by
  // moving it to another prefix, one network held more slots than its cap, up to all of the Relay's.
  it("no sequence of opens brings one prefix, or the Relay, over its cap", () => {
    const [MAX_ALL, MAX_PREFIX] = [4, 2];
    fc.assert(
      fc.property(fc.array(step, { minLength: 10, maxLength: 50 }), (steps) => {
        let [now, gens] = [1_767_225_600_000, 0];
        const ledger = new SlotLedger(new MemoryKv(), () => `g${gens++}`);
        /** The generation that each slot's object holds. It may forget one before the ledger does. */
        const held = new Map<string, string>();
        const outstanding = (prefix: string) => ({ prefix, countMs: 600_000, keepMs: 660_000 });
        for (const s of steps) {
          const [slot, prefix] = [`s${s.slot}`, `p${s.prefix}`];
          const gen = held.get(slot);
          if (s.op === "open" && gen === undefined) {
            let r = ledger.reserve(slot, prefix, now, MAX_ALL, MAX_PREFIX);
            if (r.ok && !r.fresh) r = ledger.renew(slot, r.gen, prefix, now, MAX_ALL, MAX_PREFIX);
            if (r.ok) {
              ledger.commit(slot, r.gen, now, outstanding(r.prefix), MAX_PREFIX);
              held.set(slot, r.gen);
            }
          }
          // Two sockets met: the slot counts no more, but its tombstone stays for a while.
          if (s.op === "use" && gen !== undefined) ledger.commit(slot, gen, now, { prefix, countMs: 0, keepMs: 60_000 }, MAX_PREFIX);
          if (s.op === "forget") held.delete(slot);
          if (s.op === "move" && gen !== undefined && ledger.get(slot)!.countUntil > now) ledger.commit(slot, gen, now, outstanding(prefix), MAX_PREFIX);
          if (s.op === "wait") now += s.ms;
          for (const p of ["p0", "p1"]) {
            const { all, mine } = ledger.counts(now, p);
            expect(mine).toBeLessThanOrEqual(MAX_PREFIX);
            expect(all).toBeLessThanOrEqual(MAX_ALL);
          }
        }
      }),
      { numRuns: 300 },
    );
  });
});
