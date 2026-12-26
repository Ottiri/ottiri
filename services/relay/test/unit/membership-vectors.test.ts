// Decisions are generated at the public Rust signed-token/chain seam, not TS mocks.
import { expect, test } from "vitest";
import { fromChain } from "../../src/chain.ts";
import { parseRosters } from "../../src/roster.ts";
import { vectors } from "../helpers.ts";
const fixture = vectors("membership.json") as { cases: { name: string; tokens: string[]; accepted: boolean }[] };
for (const c of fixture.cases) test(`canonical Rust membership vector: ${c.name}`, async () => {
  const parsed = await parseRosters(c.tokens);
  expect(parsed.ok && fromChain(parsed.value).ok).toBe(c.accepted);
});
