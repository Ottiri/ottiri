// Properties of a Ring's Relay object that fixed bugs left behind (see CONTRIBUTING.md).

import fc from "fast-check";
import { expect, it } from "vitest";
import type { Keys } from "../helpers.ts";
import { QUOTA_WRITE_EVERY } from "../../src/core.ts";
import { type FakeSock, PAIR_DEFAULTS, ring3, World } from "../ring-world.ts";

type Step = { op: "send" | "close" | "wake" | "wakeByClose"; who: number; n: number };
const step: fc.Arbitrary<Step> = fc.record({ op: fc.constantFrom("send", "send", "close", "wake", "wakeByClose"), who: fc.nat(2), n: fc.constantFrom(1, 2, 3, QUOTA_WRITE_EVERY + 6) });

// Bug: the frames of a socket were counted again, or not at all, when the object slept in between or
// when the socket's close was what woke it. A Ring then ran out of its daily quota too early. A wake
// may forget fewer than QUOTA_WRITE_EVERY frames of closed sockets, and nothing else may.
it("no frame counts twice against the day's quota, and a wake forgets only a few", async () => {
  await fc.assert(
    fc.asyncProperty(fc.array(step, { minLength: 1, maxLength: 14 }), async (steps) => {
      const { desktop, daemon, mobile, c } = ring3();
      const w = new World(c.ringId, { ...PAIR_DEFAULTS, origin: null, keys: null, authTimeoutMs: 3000, quota: 1_000_000 });
      const members: Keys[] = [desktop, daemon, mobile];
      const socks: (FakeSock | null)[] = [await w.login(c, desktop), null, null];
      let count = 0;
      for (const s of steps) {
        let sent = 0;
        const ws = (socks[s.who] ??= await w.login(c, members[s.who]!, false));
        if (s.op === "send") {
          for (let i = 0; i < s.n; i++) await w.send(ws, { t: "env", to: members[(s.who + 1) % 3]!.signKey, payload: "aGk" });
          sent = s.n;
        }
        if (s.op === "wake" || s.op === "wakeByClose") w.fresh();
        if (s.op === "close" || s.op === "wakeByClose") {
          ws.readyState = 3;
          w.core.closed(ws);
          // The runtime can report one end twice.
          w.core.closed(ws);
          socks[s.who] = null;
        }
        const q = w.core.quota();
        const now = q.base + q.open;
        expect(now).toBeLessThanOrEqual(count + sent);
        if (s.op === "send" || s.op === "close") expect(now).toBe(count + sent);
        expect(now).toBeGreaterThan(count + sent - QUOTA_WRITE_EVERY);
        count = now;
      }
    }),
    { numRuns: 40 },
  );
});
