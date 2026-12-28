// Properties of the pin that fixed bugs left behind (see CONTRIBUTING.md). Real keys and signatures.

import fc from "fast-check";
import { expect, it } from "vitest";
import { type Pin, samePin, type SignerRole, verifyMembership } from "../../core/pin.ts";
import { type Signer, TestRing } from "../ring.ts";

/** Longer than the others, with a phone and a Computer that were removed. */
function grown(): TestRing {
  const ring = new TestRing({ phones: 2 });
  ring.enrollComputer();
  ring.remove(ring.phones[1]!);
  return ring;
}
const [victim, eve] = [grown(), new TestRing()];
const daemon = victim.daemon;

/** A token with another Ring id written into it: the signature no longer fits, but that costs a check. */
function claim(token: string, ringId: string): string {
  const [format, part, sig] = token.split(".");
  return [format, Buffer.from(JSON.stringify({ ...JSON.parse(Buffer.from(part!, "base64url").toString()), ringId })).toString("base64url"), sig].join(".");
}

// Bug: who knew only a Ring's id was told the version and hash of its newest Roster, by asking with any
// chain at all: the pin was compared before the chain's own claim.
it("the pinned head is told only to a chain that claims its signer for this Ring", async () => {
  const token = fc.oneof(
    fc.constantFrom(...victim.tokens, ...eve.tokens, ...eve.tokens.map((t) => claim(t, victim.id))),
    fc.constantFrom("", "oro1.a.b", "x"),
  );
  const chain = fc.oneof(fc.array(token, { maxLength: 7 }), fc.nat(victim.tokens.length).map((n) => victim.tokens.slice(0, n)), fc.constant(eve.tokens), fc.constant(eve.tokens.map((t) => claim(t, victim.id))));
  const signer: fc.Arbitrary<Signer> = fc.constantFrom<Signer>(eve.phone, eve.desktop, victim.phone, victim.desktop, daemon);
  await fc.assert(
    fc.asyncProperty(chain, signer, fc.constantFrom<SignerRole>("mobile", "desktop"), async (tokens, by, role) => {
      let pin: Pin | null = { version: victim.version, hash: victim.headHash, mobiles: [victim.phone.signKey], desktops: [victim.desktop.signKey], seq: 4 };
      const cell = {
        read: async () => pin,
        swap: async (expected: Pin | null, next: Pin) => {
          if (!samePin(pin, expected)) return false;
          pin = next;
          return true;
        },
      };
      const r = await verifyMembership(cell, victim.id, by.signKey, role, tokens, null);
      if (r.ok || !r.pinned) return;
      // What the chain says about itself: its first token is this Ring's, its last one lists the signer.
      const read = (t: string) => JSON.parse(Buffer.from(t.split(".")[1]!, "base64url").toString()) as { ringId: string; signedBy: string; members: { signKey: string; role: string }[] };
      const [first, last] = [read(tokens[0]!), read(tokens[tokens.length - 1]!)];
      expect(first).toMatchObject({ ringId: victim.id, signedBy: victim.desktop.signKey });
      expect(last.members).toContainEqual(expect.objectContaining({ signKey: by.signKey, role }));
    }),
    { numRuns: 300 },
  );
});
