// Properties of the grant book that fixed bugs left behind (see CONTRIBUTING.md).

import fc from "fast-check";
import { describe, expect, it } from "vitest";
import { type BookChange, claimOwner, codeHash, DAY_S, decideOwner, decideRedeem, type GrantLine, type Owner, randomCode, ringAccess } from "../../core/access.ts";

const OWNER = "owner";
const RING = "ring";
const T = 1_767_225_600;

describe("the owner code", () => {
  // Bug: a request that was signed earlier and arrived later took the ownership back from the Ring
  // that had it by then.
  it("in every order of arrival, no Ring takes the ownership with an older request", () => {
    const claim = fc.record({ ring: fc.constantFrom("a", "b", "c"), at: fc.integer({ min: T, max: T + 5 }) });
    fc.assert(
      fc.property(fc.array(claim, { minLength: 1, maxLength: 12 }), (claims) => {
        let owner: Owner | null = null;
        for (const c of claims) {
          const before: Owner | null = owner;
          const r = claimOwner(before, c.ring, c.at);
          if (r.ok && r.next) owner = r.next;
          if (before && c.at <= before.at) expect(owner).toEqual(before);
          // Who is told yes is the owner.
          expect(r.ok).toBe(owner!.ringId === c.ring && (owner!.at === c.at || before?.ringId === c.ring));
        }
        expect(owner!.at).toBe(Math.max(...claims.map((c) => c.at)));
      }),
    );
  });
});

describe("the time of a Ring's grants", () => {
  type Step = { op: "limited" | "life" | "revokeLife" | "wait"; days: number };
  const step: fc.Arbitrary<Step> = fc.record({ op: fc.constantFrom("limited", "limited", "life", "revokeLife", "wait"), days: fc.integer({ min: 1, max: 40 }) });

  // Bug: a grant that waited for its turn ran out while its Ring had access for life. When that was
  // revoked, the Ring had lost time that it had been given.
  it("access for life uses up no time of the grants that wait", () => {
    fc.assert(
      fc.property(fc.array(step, { minLength: 4, maxLength: 25 }), (steps) => {
        const book = new Map<string, GrantLine>();
        const apply = (c: BookChange) => c.put.forEach((g) => book.set(g.id, g));
        const lines = () => [...book.values()];
        const mine = () => lines().filter((g) => g.ringId === RING);
        let [now, n] = [T, 0];
        let life: string | null = null;
        /** The model: what is left of the grant that runs, and of all that wait, in seconds. */
        let [running, waiting] = [0, [] as number[]];
        const redeem = (length: number | null): string => {
          const [id, code] = [`g${n++}`, randomCode()];
          apply(decideOwner(OWNER, OWNER, lines(), false, { type: "create", id, label: "x", length, code }, now).change);
          const line = lines().find((g) => g.codeHash === codeHash(code))!;
          const r = decideRedeem(OWNER, line, mine(), RING, null, now);
          expect(r.result).toEqual({ ok: true });
          apply(r.change);
          return id;
        };
        for (const s of steps) {
          if (s.op === "limited" && life === null) {
            redeem(s.days * DAY_S);
            if (running === 0) running = s.days * DAY_S;
            else waiting.push(s.days * DAY_S);
          } else if (s.op === "life" && life === null) life = redeem(null);
          else if (s.op === "revokeLife" && life !== null) {
            apply(decideOwner(OWNER, OWNER, lines(), false, { type: "revoke", id: life }, now).change);
            life = null;
            if (running === 0) running = waiting.shift() ?? 0;
          } else if (s.op === "wait") {
            let left = s.days * DAY_S;
            now += left;
            // The grant whose time has begun goes on; the next begins only when there is no life grant.
            for (;;) {
              const used = Math.min(running, left);
              running -= used;
              left -= used;
              if (running > 0 || life !== null || waiting.length === 0) break;
              running = waiting.shift()!;
            }
          }
          const access = ringAccess(OWNER, RING, mine());
          if (life !== null) expect(access).toEqual({ owner: false, endsAt: null });
          else expect(Math.max(0, (access?.endsAt ?? now) - now)).toBe(running + waiting.reduce((a, b) => a + b, 0));
        }
      }),
      { numRuns: 300 },
    );
  });
});
