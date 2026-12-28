// Properties of the whole gateway that fixed bugs left behind (see CONTRIBUTING.md): in process, on the
// memory store, with a clock of the test's own.

import fc from "fast-check";
import { afterAll, beforeAll, expect, it } from "vitest";
import { codeHash, displayCode, randomCode } from "../../core/access.ts";
import { loadConfig } from "../../core/config.ts";
import { createGateway, type Gateway } from "../../core/gateway.ts";
import { REQUEST_WINDOW_MS } from "../../core/request.ts";
import { MemoryStore } from "../../core/store-memory.ts";
import type { GatewayStore } from "../../core/store.ts";
import { DAY, type Harness, newRing, startHarness, T0 } from "../harness.ts";
import { accessBody, registerBody, type Signer, type TestRing } from "../ring.ts";

const sec = (ms: number) => Math.floor(ms / 1000);
const id = (n: number) => Buffer.from(new Uint8Array(16).fill(n)).toString("base64url");
const [OWNER_CODE, USED, FREE] = [randomCode(), randomCode(), randomCode()];
const [owner, configured, pushOnly, member, poor, eve] = [newRing(), newRing(), newRing(), newRing(), newRing(), newRing()];

let h: Harness; // Only its settings are used here.
let gateway: Gateway;
let clock = T0;
let down = false;
/** The names of the store's methods that were called. */
let calls: string[] = [];

beforeAll(async () => {
  h = await startHarness({
    target: "memory",
    env: {
      OWNER_CODE_HASH: codeHash(OWNER_CODE),
      GRANTS: JSON.stringify({ rings: { [configured.id]: { tier: "hosted", expiresAt: sec(T0 + 20 * DAY) }, [pushOnly.id]: { tier: "push", expiresAt: sec(T0 + 20 * DAY) } }, phones: {} }),
    },
  });
  const book = ["ringAccess", "redeemCode", "setOwner", "ownerOp"];
  const store = new Proxy(new MemoryStore() as GatewayStore, {
    get(t, name) {
      const f = Reflect.get(t, name, t) as unknown;
      if (typeof f !== "function") return f;
      return (...a: unknown[]) => {
        calls.push(String(name));
        return down && book.includes(String(name)) ? Promise.reject(new Error("down")) : (f.apply(t, a) as unknown);
      };
    },
  });
  gateway = createGateway({ config: await loadConfig(h.env), store, now: () => clock });
  for (const [ring, op] of [
    [owner, { type: "redeem", code: OWNER_CODE }],
    [owner, { type: "create", id: id(1), label: "used", length: 30 * 86400, code: displayCode(USED) }],
    [owner, { type: "create", id: id(2), label: "free", length: 86400, code: displayCode(FREE) }],
    [member, { type: "redeem", code: USED }],
  ] as const) {
    expect(await ask(ring, op)).toBe("200");
  }
});
afterAll(async () => {
  await h?.stop();
});

/** Status and error code. */
async function send(path: string, body: BodyInit): Promise<string> {
  const r = await gateway.fetch(new Request(`http://gateway${path}`, { method: "POST", body, duplex: "half" } as RequestInit));
  const { error } = (await r.json()) as { error?: { code: string } };
  return error ? `${r.status} ${error.code}` : String(r.status);
}
const accessText = (ring: TestRing, op: unknown, by: Signer = ring.desktop, rosters = ring.tokens, at = T0) => JSON.stringify(accessBody({ ringId: ring, at: sec(at), op }, by, rosters));
const ask = (ring: TestRing, op: unknown) => send("/v2/access", accessText(ring, op));
const registerText = (ring: TestRing, by: Signer = ring.phone, rosters = ring.tokens, at = T0) => JSON.stringify(registerBody({ ringId: ring, platform: "ios", at: sec(at), proof: { type: "grant" } }, by, rosters));

const rings = fc.constantFrom(owner, configured, pushOnly, member, poor);
/** Operations that can be sent twice with the same answer. */
const ops = fc.constantFrom({ type: "pass" }, { type: "list" }, { type: "redeem", code: USED }, { type: "redeem", code: displayCode(randomCode()) }, { type: "delete", id: id(9) }, { type: "set", id: id(2), label: "free" });

// Bug: while the grant book could not be read, the gateway answered as if it were empty. Rings with
// access were told that they had none, and the owner that it was not the owner.
it("without the grant book, every answer is the usual one or a request to try again", async () => {
  await fc.assert(
    fc.asyncProperty(rings, fc.oneof(ops, fc.constant("register")), async (ring, op) => {
      const request = () => (op === "register" ? send("/v2/register", registerText(ring)) : ask(ring, op));
      down = true;
      const without = await request().finally(() => (down = false));
      const usual = await request();
      expect([usual, "503 storage_busy"]).toContain(without);
      // A grant in the settings needs no book.
      if (ring === configured && (op === "register" || (op as { type: string }).type === "pass")) expect(without).toBe("200");
    }),
    { numRuns: 60 },
  );
});

// Bug: a stranger who knew a Ring's id could tell from the answer whether that Ring had access, and made
// the gateway read its storage for every such request.
it("a chain that does not claim its signer gets one answer for every Ring, and nothing stored is read", async () => {
  const chain = fc.constantFrom(eve.tokens, [...eve.tokens].reverse(), eve.tokens.slice(0, 1), ["oro1.a.b"]);
  await fc.assert(
    fc.asyncProperty(chain, fc.oneof(ops, fc.constantFrom({ type: "redeem", code: OWNER_CODE }, { type: "redeem", code: FREE }), fc.constant("register")), async (rosters, op) => {
      const answers = new Set<string>();
      for (const victim of [owner, configured, pushOnly, member, poor]) {
        calls = [];
        answers.add(op === "register" ? await send("/v2/register", registerText(victim, eve.phone, rosters)) : await send("/v2/access", accessText(victim, op, eve.desktop, rosters)));
        expect(calls).toEqual([]);
      }
      expect(answers.size).toBe(1);
      expect([...answers][0]).not.toBe("200");
    }),
    { numRuns: 40 },
  );
});

// Bug: the time of a request was read before its body. A body that took its time was judged by a clock
// that had moved on, so a request could be accepted after its window had closed.
it("a request is judged by the time at which its body has arrived", async () => {
  const minutes = fc.integer({ min: -15, max: 15 });
  await fc.assert(
    fc.asyncProperty(minutes, fc.integer({ min: 0, max: 15 }), fc.boolean(), async (start, takes, register) => {
      const text = new TextEncoder().encode(register ? registerText(configured) : accessText(configured, { type: "pass" }));
      clock = T0 + start * 60_000;
      const half = Math.floor(text.length / 2);
      let part = 0;
      const slow = new ReadableStream<Uint8Array>(
        {
          pull(c) {
            if (part++ === 0) return c.enqueue(text.slice(0, half));
            clock = T0 + (start + takes) * 60_000;
            c.enqueue(text.slice(half));
            c.close();
          },
        },
        { highWaterMark: 0 },
      );
      const answer = await send(register ? "/v2/register" : "/v2/access", slow).finally(() => (clock = T0));
      expect(answer === "200").toBe(Math.abs(start + takes) * 60_000 <= REQUEST_WINDOW_MS);
    }),
    { numRuns: 60 },
  );
});
