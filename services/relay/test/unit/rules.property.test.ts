// Properties of the Relay's pure rules that fixed bugs left behind (see CONTRIBUTING.md).

import fc from "fast-check";
import { describe, expect, it } from "vitest";
import { type ConfigEnv, loadConfig } from "../../src/config.ts";
import { MemoryKv } from "../../src/kv.ts";
import { consentWindow } from "../../src/membership.ts";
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
      fc.asyncProperty(fc.oneof(blank, fc.constantFrom("1", " 1 ", "0", "11", "true", "false", "yes")), list, async (HOSTED, GATEWAY_PUBLIC_KEYS) => {
        const cfg = await loadConfig({ HOSTED, GATEWAY_PUBLIC_KEYS } as ConfigEnv).catch(() => null);
        const [asked, keys] = [HOSTED?.trim() || null, GATEWAY_PUBLIC_KEYS?.trim() || null];
        // Unset, as for a self-hoster: the keys alone decide. A value that is not understood stops it.
        const should = asked !== null && asked !== "1" ? "stops" : keys?.includes(key) ? "hosted" : asked || keys ? "stops" : "open";
        expect(cfg === null ? "stops" : cfg.keys ? "hosted" : "open").toBe(should);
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
        if (Math.abs(skew) <= 300) expect(holds).toBe(true);
        if (expiresAt - now > 900 || expiresAt - now < -300) expect(holds).toBe(false);
      }),
      // The last second that holds and the first that does not, at both ends.
      { examples: [[1e9, 0, 300], [1e9, 0, 301], [1e9, 600, -300], [1e9, 600, -301]] },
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

  type Step = { op: "open" | "abort" | "use" | "forget" | "move" | "wait"; slot: number; prefix: number; ms: number };
  const step: fc.Arbitrary<Step> = fc.record({
    op: fc.constantFrom("open", "open", "open", "abort", "use", "forget", "move", "wait"),
    slot: fc.nat(6),
    prefix: fc.nat(2),
    ms: fc.constantFrom(1000, 40_000),
  });

  // Bug: a slot was capped only when it was new. By opening it again after its tombstone, or by
  // moving it to another prefix, one network held more slots than its cap, up to all of the Relay's.
  it("a slot is refused when its prefix or the Relay is at its cap, whatever was opened before, and only then", () => {
    const [MAX_ALL, MAX_PREFIX] = [4, 2];
    const refused = { prefix: 0, relay: 0 };
    fc.assert(
      fc.property(fc.array(step, { minLength: 10, maxLength: 50 }), (steps) => {
        let [now, gens] = [1_767_225_600_000, 0];
        const ledger = new SlotLedger(new MemoryKv(), () => `g${gens++}`);
        /** The generation that each slot's object holds. It may forget one before the ledger does. */
        const held = new Map<string, string>();
        const outstanding = (prefix: string) => ({ prefix, countMs: 600_000, keepMs: 660_000 });
        for (const s of steps) {
          const [slot, prefix] = [`s${s.slot}`, `p${s.prefix}`];
          const [gen, known] = [held.get(slot), ledger.get(slot)];
          if ((s.op === "open" || s.op === "abort") && gen === undefined) {
            let r = ledger.reserve(slot, prefix, now, MAX_ALL, MAX_PREFIX);
            // A slot that the ledger knows is no new one: it keeps its generation and its first prefix.
            if (known && known.until > now) expect(r).toMatchObject({ ok: true, fresh: false, gen: known.gen, prefix: known.prefix });
            else if (r.ok) expect(r).toMatchObject({ fresh: true, prefix });
            if (s.op === "abort" && r.ok) {
              // Only the opener that made the reservation gives it back.
              const mine = ledger.get(slot);
              ledger.cancel(slot, "another");
              expect(ledger.get(slot)).toEqual(mine);
              ledger.cancel(slot, r.gen);
              expect(ledger.get(slot)).toEqual(r.fresh ? undefined : known);
            }
            if (s.op === "open" && r.ok) {
              if (!r.fresh) r = ledger.renew(slot, r.gen, prefix, now, MAX_ALL, MAX_PREFIX);
              if (r.ok) {
                ledger.commit(slot, r.gen, now, outstanding(r.prefix), MAX_PREFIX);
                held.set(slot, r.gen);
              }
            }
            if (!r.ok) {
              const { all, mine } = ledger.counts(now, prefix);
              expect(mine === MAX_PREFIX || all === MAX_ALL).toBe(true);
              refused[mine === MAX_PREFIX ? "prefix" : "relay"]++;
            }
          }
          // Two sockets met: the slot counts no more, but its tombstone stays for a while.
          if (s.op === "use" && gen !== undefined) expect(ledger.commit(slot, gen, now, { prefix, countMs: 0, keepMs: 60_000 }, MAX_PREFIX).prefix).toBe(prefix);
          if (s.op === "forget") held.delete(slot);
          if (s.op === "move" && gen !== undefined && known!.countUntil > now) {
            const room = ledger.counts(now, prefix).mine < MAX_PREFIX;
            expect(ledger.commit(slot, gen, now, outstanding(prefix), MAX_PREFIX).prefix).toBe(room ? prefix : known!.prefix);
          }
          if (s.op === "wait") now += s.ms;
          for (const p of ["p0", "p1", "p2"]) {
            const { all, mine } = ledger.counts(now, p);
            expect(mine).toBeLessThanOrEqual(MAX_PREFIX);
            expect(all).toBeLessThanOrEqual(MAX_ALL);
          }
        }
      }),
      { numRuns: 300 },
    );
    // Both caps were reached.
    expect(refused.prefix).toBeGreaterThan(0);
    expect(refused.relay).toBeGreaterThan(0);
  });
});
