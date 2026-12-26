// The pin and the membership check, with the Relay's real Roster verifier: real keys, real
// signatures, real consent proofs. Nothing is mocked; the only fake is the cell that stores the pin.
import { describe, expect, it, vi } from "vitest";
import { Ed25519Cache } from "../../../relay/src/ed25519.ts";
import { type Checkpoint, claimsMembership, type Pin, type PinCell, samePin, verifyMembership } from "../../core/pin.ts";
import { type Signer, TestKey, TestRing, tokenHash } from "../ring.ts";

function cell(initial: Pin | null = null) {
  const c = {
    pin: initial,
    writes: 0,
    read: async () => (c.pin ? structuredClone(c.pin) : null),
    swap: async (expected: Pin | null, next: Pin) => {
      if (!samePin(c.pin, expected)) return false;
      c.pin = next;
      c.writes++;
      return true;
    },
  };
  return c satisfies PinCell;
}

/** A verifier that counts the signatures it checks. */
function counting() {
  const cache = new Ed25519Cache();
  const inner = cache.verify;
  const c = { cache, verified: 0 };
  cache.verify = async (k, m, s) => {
    c.verified++;
    return inner(k, m, s);
  };
  return c;
}

const check = (c: PinCell, ring: TestRing, by: Signer = ring.phone, tokens = ring.tokens, anchor: Checkpoint | null = null, cache?: Ed25519Cache) =>
  verifyMembership(c, ring.id, by.signKey, "mobile", tokens, anchor, cache);

describe("membership by the Roster chain", () => {
  it("a phone of the head is accepted, and the head is pinned with its phones", async () => {
    const ring = new TestRing({ phones: 2 });
    const c = cell();
    const r = await check(c, ring);
    expect(r).toEqual({ ok: true, pin: { version: 3, hash: ring.headHash, mobiles: ring.phones.map((p) => p.signKey), desktops: [ring.desktop.signKey], seq: 1 } });
    expect(c.pin).toEqual(r.ok && r.pin);
    expect(await check(c, ring, ring.phones[1])).toMatchObject({ ok: true });
  });

  it("wrong role: a Desktop, a Daemon and a stranger are not phones of the Ring", async () => {
    const ring = new TestRing();
    for (const k of [ring.desktop, ring.daemon, new TestKey()]) {
      const c = cell();
      expect(await check(c, ring, k)).toEqual({ ok: false, code: "not_a_member" });
      expect(c.pin).toBeNull();
    }
  });

  it("a Desktop's request: only a Desktop of the newest version, on the same pin, which keeps the phones right", async () => {
    const ring = new TestRing({ phones: 2 });
    const c = cell();
    const as = (by: Signer, tokens = ring.tokens) => verifyMembership(c, ring.id, by.signKey, "desktop", tokens, null);
    for (const k of [ring.phone, ring.daemon, new TestKey()]) expect(await as(k)).toEqual({ ok: false, code: "not_a_member" });
    expect(c.pin).toBeNull();
    expect(await as(ring.desktop)).toMatchObject({ ok: true, pin: { version: 3, mobiles: ring.phones.map((p) => p.signKey), desktops: [ring.desktop.signKey] } });
    // A phone's request on the same chain writes nothing; the next Roster moves the pin for both.
    expect(await check(c, ring)).toMatchObject({ ok: true });
    expect(c.writes).toBe(1);
    const second = ring.enrollComputer();
    const old = [...ring.tokens];
    const gone = ring.phones[1]!;
    ring.remove(gone);
    expect(await as(second)).toMatchObject({ ok: true, pin: { version: 5, mobiles: [ring.phone.signKey], desktops: [ring.desktop.signKey, second.signKey], seq: 2 } });
    expect(await check(c, ring, gone)).toEqual({ ok: false, code: "not_a_member" });
    ring.remove(second);
    expect(await as(ring.desktop)).toMatchObject({ ok: true, pin: { version: 6, desktops: [ring.desktop.signKey], seq: 3 } });
    expect(await as(second)).toEqual({ ok: false, code: "not_a_member" });
    expect(await as(second, old)).toMatchObject({ ok: false, code: "roster_stale", pinned: { version: 6 } });
  });

  it("a chain of another Ring, and a chain whose genesis does not derive the Ring id", async () => {
    const ring = new TestRing();
    const other = new TestRing();
    expect(await verifyMembership(cell(), other.id, ring.phone.signKey, "mobile", ring.tokens, null)).toEqual({ ok: false, code: "ring_mismatch" });
    // An outsider cannot make a chain for a Ring id: the genesis derives the id from the founder's key.
    // Its own genesis, relabelled with the victim's Ring id and signed with its own key, is refused.
    const outsider = new TestKey();
    const stolen = new TestRing({ desktop: outsider });
    expect(await verifyMembership(cell(), ring.id, stolen.phone.signKey, "mobile", stolen.tokens, null)).toEqual({ ok: false, code: "ring_mismatch" });
  });

  it("a bad signature anywhere in a first chain is refused, and nothing is pinned", async () => {
    const ring = new TestRing({ phones: 3 });
    for (let i = 0; i < ring.tokens.length; i++) {
      const t = ring.tokens[i]!;
      const dot = t.lastIndexOf(".");
      // Another valid signature shape: the signature of the next (or previous) token.
      const donor = ring.tokens[(i + 1) % ring.tokens.length]!;
      const tokens = ring.tokens.map((x, j) => (j === i ? t.slice(0, dot) + donor.slice(donor.lastIndexOf(".")) : x));
      const c = cell();
      const r = await check(c, ring, ring.phone, tokens);
      expect(r, `version ${i + 1}`).toMatchObject({ ok: false, code: "roster_invalid" });
      expect(c.pin).toBeNull();
    }
  });

  it("gaps: a chain that skips a version, or does not start at the genesis", async () => {
    const ring = new TestRing({ phones: 3 });
    const skipped = [...ring.tokens.slice(0, 2), ...ring.tokens.slice(3)];
    expect(await check(cell(), ring, ring.phone, skipped)).toMatchObject({ ok: false, code: "roster_invalid" });
    expect(await check(cell(), ring, ring.phone, ring.tokens.slice(1))).toMatchObject({ ok: false, code: "roster_invalid", detail: "not_genesis" });
    expect(await check(cell(), ring, ring.phone, [])).toMatchObject({ ok: false, code: "roster_invalid" });
  });

  it("an unauthorized successor: signed by a stranger, by a Daemon, or an enrollment without the phone's consent", async () => {
    const ring = new TestRing();
    const stranger = new TestKey();
    const a = ring.fork();
    a.enroll(new TestKey(), stranger);
    expect(await check(cell(), a, a.phones[1])).toMatchObject({ ok: false, code: "roster_invalid" });
    const b = ring.fork();
    b.enroll(new TestKey(), b.daemon);
    expect(await check(cell(), b, b.phones[1])).toMatchObject({ ok: false, code: "roster_invalid" });
    // An Enroll whose consent proof is signed by someone else than the enrolled phone.
    const c = ring.fork();
    const victim = new TestKey();
    c.next(
      { type: "enroll", enrollmentId: "A".repeat(43), proofs: [] },
      c.desktop,
      (r) => {
        r.members.push({ name: "phone", role: "mobile", signKey: victim.signKey, noiseKey: victim.noiseKey, addedAt: r.issuedAt });
        r.membership.enrollments.push({ id: "A".repeat(43), kind: "mobile", members: [victim.signKey], enrolledAt: r.issuedAt });
      },
      [stranger],
    );
    expect(await check(cell(), c, victim)).toMatchObject({ ok: false, code: "roster_invalid" });
  });
});

/** `ring`'s genesis with another Ring's id written into it: anybody who knows the id can make this. */
function claiming(ring: TestRing, victim: string): string {
  const [format, part, sig] = ring.tokens[0]!.split(".");
  const r = { ...JSON.parse(Buffer.from(part!, "base64url").toString()), ringId: victim };
  return [format, Buffer.from(JSON.stringify(r)).toString("base64url"), sig].join(".");
}

describe("what a chain says about itself", () => {
  it("a stranger learns nothing about a Ring it only knows the id of: the answer is the same with a pin and without", async () => {
    const [ring, eve] = [new TestRing(), new TestRing()];
    const pinned = cell();
    expect((await verifyMembership(pinned, ring.id, ring.phone.signKey, "mobile", ring.tokens, null)).ok).toBe(true);
    for (const [role, key] of [["desktop", eve.desktop], ["mobile", eve.phone]] as const) {
      const lies = [[claiming(eve, ring.id)], [claiming(eve, ring.id), ...eve.tokens.slice(1)], eve.tokens, ["oro1.a.b"]];
      for (const tokens of lies) {
        const [known, unknown] = [await verifyMembership(pinned, ring.id, key.signKey, role, tokens, null), await verifyMembership(cell(), ring.id, key.signKey, role, tokens, null)];
        expect(known.ok).toBe(false);
        expect(known).toEqual(unknown);
        expect(claimsMembership(ring.id, key.signKey, role, tokens)).toEqual(known);
      }
      // The real chain, or its public start, which does not list the stranger.
      for (const tokens of [ring.tokens, ring.tokens.slice(0, 1)]) {
        const known = await verifyMembership(pinned, ring.id, key.signKey, role, tokens, null);
        expect(known).toEqual({ ok: false, code: "not_a_member" });
        expect(claimsMembership(ring.id, key.signKey, role, tokens)).toEqual(known);
      }
    }
  });

  it("claims are read without any signature or curve check, and a true one passes", () => {
    const ring = new TestRing();
    const verify = vi.spyOn(crypto.subtle, "verify");
    expect(claimsMembership(ring.id, ring.phone.signKey, "mobile", ring.tokens)).toBeNull();
    expect(claimsMembership(ring.id, ring.desktop.signKey, "desktop", ring.tokens)).toBeNull();
    expect(claimsMembership(ring.id, ring.desktop.signKey, "mobile", ring.tokens)).toEqual({ ok: false, code: "not_a_member" });
    // One version: the first token is the last one too.
    const small = new TestRing({ phones: 0 });
    expect(claimsMembership(small.id, small.desktop.signKey, "desktop", small.tokens)).toBeNull();
    expect(claimsMembership(small.id, small.desktop.signKey, "desktop", [])).toMatchObject({ ok: false, code: "roster_invalid" });
    expect(verify).not.toHaveBeenCalled();
    verify.mockRestore();
  });
});

describe("the pin", () => {
  it("an unchanged pin is not written, and the versions below it are not verified again", async () => {
    const ring = new TestRing({ phones: 4 });
    const c = cell();
    const v = counting();
    expect((await check(c, ring, ring.phone, ring.tokens, null, v.cache)).ok).toBe(true);
    expect(c.writes).toBe(1);
    const first = v.verified;
    // Genesis: 1 + 2 consents; each of 4 Enrolls: 1 + 1 consent.
    expect(first).toBe(3 + 4 * 2);
    expect((await check(c, ring, ring.phones[2], ring.tokens, null, v.cache)).ok).toBe(true);
    expect(c.writes).toBe(1);
    expect(v.verified).toBe(first);
    // One version more: only its own signatures are verified, and the pin moves.
    const added = ring.enroll();
    expect(await check(c, ring, added, ring.tokens, null, v.cache)).toMatchObject({ ok: true, pin: { version: 6, hash: ring.headHash } });
    expect(v.verified).toBe(first + 2);
    expect(c.writes).toBe(2);
  });

  it("a substituted prefix before the pin is refused, although nothing below the pin is verified by signature", async () => {
    const ring = new TestRing({ phones: 3 });
    const c = cell();
    expect((await check(c, ring)).ok).toBe(true);
    const pinned = structuredClone(c.pin);
    // Version 2 again, validly signed by the same Desktop, enrolling an intruder instead.
    const fork = Object.assign(ring.fork(), { tokens: ring.tokens.slice(0, 1) });
    fork.head = JSON.parse(Buffer.from(ring.tokens[0]!.split(".")[1]!, "base64url").toString());
    const intruder = fork.enroll();
    const swapped = [ring.tokens[0]!, fork.tokens[1]!, ...ring.tokens.slice(2)];
    expect(await check(c, ring, ring.phone, swapped)).toMatchObject({ ok: false, code: "roster_invalid", detail: "prev_mismatch" });
    // The same with new versions after the pin, which would otherwise be verified against the forged history.
    ring.enroll();
    expect(await check(c, ring, ring.phone, [ring.tokens[0]!, fork.tokens[1]!, ...ring.tokens.slice(2)])).toMatchObject({ ok: false, code: "roster_invalid" });
    expect(c.pin).toEqual(pinned);
    expect(await check(cell(), fork, intruder)).toMatchObject({ ok: true });
  });

  it("the pinned version must be in the chain: omitted, replaced, or the chain ends before it", async () => {
    const ring = new TestRing({ phones: 4 });
    const c = cell();
    expect((await check(c, ring)).ok).toBe(true);
    const pinned = { version: 5, hash: ring.headHash };
    ring.enroll();
    // Omitted: the versions around the pin without the pinned one.
    const omitted = [...ring.tokens.slice(0, 4), ...ring.tokens.slice(5)];
    expect(await check(c, ring, ring.phone, omitted)).toEqual({ ok: false, code: "roster_conflict", pinned });
    // Rollback: an older head of the same chain.
    expect(await check(c, ring, ring.phone, ring.tokens.slice(0, 3))).toEqual({ ok: false, code: "roster_stale", pinned });
    expect(c.pin).toMatchObject(pinned);
    expect(c.writes).toBe(1);
  });

  it("same version with another hash, and a longer conflicting fork: the longest chain never wins", async () => {
    const ring = new TestRing();
    const fork = ring.fork();
    const mine = ring.enroll();
    const c = cell();
    expect((await check(c, ring, mine)).ok).toBe(true);
    const pinned = { version: 3, hash: ring.headHash };
    // The fork has the same length: version 3 with another hash.
    const theirs = fork.enroll();
    expect(await check(c, fork, theirs)).toEqual({ ok: false, code: "roster_conflict", pinned });
    // The fork grows far past the pin; every version of it is validly signed.
    for (let i = 0; i < 5; i++) fork.enroll();
    expect(await check(c, fork, theirs)).toEqual({ ok: false, code: "roster_conflict", pinned });
    expect(c.pin).toMatchObject(pinned);
  });

  it("a removed phone: accepted until the gateway sees the removal, refused after", async () => {
    const ring = new TestRing({ phones: 2 });
    const [stays, leaves] = ring.phones as [Signer, Signer];
    const c = cell();
    expect((await check(c, ring, leaves)).ok).toBe(true);
    const old = [...ring.tokens];
    ring.remove(leaves);
    // Before the pin has the removal: the old chain is still the newest the gateway knows.
    expect((await check(c, ring, leaves, old)).ok).toBe(true);
    // With the current chain it is no member, and that refusal does not move the pin.
    expect(await check(c, ring, leaves)).toEqual({ ok: false, code: "not_a_member" });
    expect(c.pin!.version).toBe(3);
    // A phone that stayed registers: the pin has the removal.
    expect(await check(c, ring, stays)).toMatchObject({ ok: true, pin: { version: 4, mobiles: [stays.signKey] } });
    expect(await check(c, ring, leaves, old)).toMatchObject({ ok: false, code: "roster_stale" });
    expect(await check(c, ring, leaves)).toEqual({ ok: false, code: "not_a_member" });
  });

  it("a removed computer: it cannot extend the chain past its removal; before the pin has the removal its fork is the known limit", async () => {
    const build = () => {
      const ring = new TestRing();
      const before = ring.fork();
      // The phone (who may change the Roster) removes the Computer.
      ring.remove(ring.desktop, ring.phone);
      return { ring, before };
    };
    // Past its removal: the Desktop signs a successor of the real head.
    const a = build();
    const past = a.ring.fork();
    past.enroll(new TestKey(), past.desktop);
    expect(await check(cell(), past, past.phones[1])).toMatchObject({ ok: false, code: "roster_invalid" });
    // After the pin has the removal: the removed Desktop's fork from before it is a conflict.
    const c = cell();
    expect((await check(c, a.ring)).ok).toBe(true);
    const accomplice = a.before.enroll(new TestKey(), a.before.desktop);
    expect(await check(c, a.before, accomplice)).toMatchObject({ ok: false, code: "roster_conflict" });
    // Before the pin has the removal (known limit): the fork is valid on its own, is pinned, and
    // the real Ring then conflicts until the operator sets an anchor.
    const b = build();
    const d = cell();
    expect((await check(d, b.before)).ok).toBe(true);
    const friend = b.before.enroll(new TestKey(), b.before.desktop);
    expect((await check(d, b.before, friend)).ok).toBe(true);
    expect(await check(d, b.ring)).toMatchObject({ ok: false, code: "roster_conflict" });
    const anchor = { version: b.ring.version, hash: b.ring.headHash };
    expect(await check(d, b.before, friend, b.before.tokens, anchor)).toMatchObject({ ok: false, code: "roster_conflict" });
    expect(await check(d, b.ring, b.ring.phone, b.ring.tokens, anchor)).toMatchObject({ ok: true, pin: { hash: anchor.hash, mobiles: [b.ring.phone.signKey] } });
    // The fork cannot come back by growing, with the anchor or after it is taken out again.
    b.before.enroll(new TestKey(), b.before.desktop);
    expect(await check(d, b.before, friend, b.before.tokens, anchor)).toMatchObject({ ok: false, code: "roster_conflict" });
    expect(await check(d, b.before, friend)).toMatchObject({ ok: false, code: "roster_conflict" });
    expect(await check(d, b.ring)).toMatchObject({ ok: true });
  });

  /** A Ring whose pin (version 4) has a phone's removal; `old` is the chain before it, `fork` the removed phone's branch from there. */
  async function removedPhone() {
    const ring = new TestRing({ phones: 2 });
    const [stays, leaves] = ring.phones as [Signer, Signer];
    const old = [...ring.tokens];
    const ancestor = { version: ring.version, hash: ring.headHash };
    const fork = ring.fork();
    ring.remove(leaves);
    const c = cell();
    expect((await check(c, ring, stays)).ok).toBe(true);
    const pinned = { version: ring.version, hash: ring.headHash };
    return { ring, stays, leaves, old, ancestor, fork, c, pinned };
  }

  it("an ancestor anchor does nothing: the removed phone's fork to the pin's version, arriving before any current phone, is a conflict", async () => {
    const { ring, stays, leaves, ancestor, fork, c, pinned } = await removedPhone();
    // The operator anchors an ancestor of the pin. Nobody has registered under it yet. The removed phone
    // (who may change the Roster) submits a fully signed fork from that ancestor, as long as the pin.
    const friend = fork.enroll(new TestKey(), leaves);
    expect(fork.version).toBe(pinned.version);
    for (const by of [leaves, friend]) expect(await check(c, fork, by, fork.tokens, ancestor)).toEqual({ ok: false, code: "roster_conflict", pinned });
    expect(c.pin).toEqual({ ...pinned, mobiles: [stays.signKey], desktops: [ring.desktop.signKey], seq: 1 });
    expect(c.writes).toBe(1);
    // The real Ring is untouched by the anchor, before and after.
    expect(await check(c, ring, stays, ring.tokens, ancestor)).toEqual({ ok: true, pin: { ...pinned, mobiles: [stays.signKey], desktops: [ring.desktop.signKey], seq: 1 } });
    expect(c.writes).toBe(1);
  });

  it("an ancestor anchor does nothing: the old chain is stale, and a fork extended beyond the pin's version is a conflict", async () => {
    const { ring, leaves, old, ancestor, fork, c, pinned, stays } = await removedPhone();
    expect(await check(c, fork, leaves, old, ancestor)).toEqual({ ok: false, code: "roster_stale", pinned });
    const friend = fork.enroll(new TestKey(), leaves);
    for (let i = 0; i < 4; i++) fork.enroll(new TestKey(), leaves);
    expect(fork.version).toBeGreaterThan(pinned.version);
    expect(await check(c, fork, friend, fork.tokens, ancestor)).toEqual({ ok: false, code: "roster_conflict", pinned });
    // An anchor on the fork itself, below the pin, is no better.
    expect(await check(c, fork, friend, fork.tokens, { version: ancestor.version, hash: ancestor.hash })).toMatchObject({ ok: false, code: "roster_conflict" });
    expect(c.pin).toEqual({ ...pinned, mobiles: [stays.signKey], desktops: [ring.desktop.signKey], seq: 1 });
  });

  /** The wrong branch is pinned: a removed Desktop's fork at version 5; the real head is version 3. */
  async function wrongPin() {
    const real = new TestRing();
    const fork = real.fork();
    real.remove(real.desktop, real.phone);
    const intruder = fork.enroll(new TestKey(), fork.desktop);
    fork.enroll(new TestKey(), fork.desktop);
    fork.enroll(new TestKey(), fork.desktop);
    const c = cell();
    expect((await check(c, fork, intruder)).ok).toBe(true);
    expect(c.pin!.version).toBe(5);
    return { real, fork, intruder, c };
  }

  it("recovery: the real Ring reaches the wrong pin's version, then an anchor at that version replaces the pin", async () => {
    const { real, fork, intruder, c } = await wrongPin();
    // An anchor on the real head while it is below the wrong pin does nothing.
    const low = { version: real.version, hash: real.headHash };
    expect(await check(c, real, real.phone, real.tokens, low)).toMatchObject({ ok: false, code: "roster_stale", pinned: { version: 5, hash: fork.headHash } });
    real.enroll(new TestKey(), real.phone);
    real.enroll(new TestKey(), real.phone);
    expect(await check(c, real, real.phone, real.tokens, low)).toMatchObject({ ok: false, code: "roster_conflict", pinned: { version: 5, hash: fork.headHash } });
    expect(c.pin!.hash).toBe(fork.headHash);
    // The operator names the real branch at the pin's version.
    const at = { version: 5, hash: real.headHash };
    // The same version as the wrong pin, and a later generation: the generation is what orders the two.
    expect(c.pin!.seq).toBe(1);
    expect(await check(c, real, real.phone, real.tokens, at)).toMatchObject({ ok: true, pin: { version: 5, hash: real.headHash, seq: 2 } });
    expect(c.pin!.mobiles).not.toContain(intruder.signKey);
    // The fork does not contain the anchor, however long it grows; and with the anchor taken out it conflicts with the pin.
    fork.enroll(new TestKey(), fork.desktop);
    expect(await check(c, fork, intruder, fork.tokens, at)).toMatchObject({ ok: false, code: "roster_conflict" });
    expect(await check(c, fork, intruder)).toMatchObject({ ok: false, code: "roster_conflict" });
    expect(c.pin!.hash).toBe(real.headHash);
  });

  it("recovery: an anchor above the wrong pin's version; the removed member cannot use it", async () => {
    const { real, fork, intruder, c } = await wrongPin();
    for (let i = 0; i < 4; i++) real.enroll(new TestKey(), real.phone);
    const above = { version: 7, hash: real.headHash };
    expect(real.version).toBe(7);
    // The removed Desktop's branch does not contain the anchor, at its length or grown past it.
    expect(await check(c, fork, intruder, fork.tokens, above)).toMatchObject({ ok: false, code: "roster_stale", pinned: above });
    fork.enroll(new TestKey(), fork.desktop);
    fork.enroll(new TestKey(), fork.desktop);
    expect(await check(c, fork, intruder, fork.tokens, above)).toMatchObject({ ok: false, code: "roster_conflict", pinned: above });
    // It cannot extend the real branch past its removal either: its successor of the anchored head is refused.
    const past = real.fork();
    const friend = past.enroll(new TestKey(), past.desktop);
    expect(await check(c, past, friend, past.tokens, above)).toMatchObject({ ok: false, code: "roster_invalid" });
    expect(c.pin!.version).toBe(5);
    // The real Ring recovers, and moves on under the ordinary rules.
    expect(await check(c, real, real.phone, real.tokens, above)).toMatchObject({ ok: true, pin: { version: 7, hash: real.headHash } });
    const next = real.enroll(new TestKey(), real.phone);
    expect(await check(c, real, next, real.tokens, above)).toMatchObject({ ok: true, pin: { version: 8 } });
    // The anchor is now below the pin and does nothing; the fork (version 7) is stale, and longer it conflicts.
    expect(await check(c, fork, intruder, fork.tokens, above)).toMatchObject({ ok: false, code: "roster_stale" });
    fork.enroll(new TestKey(), fork.desktop);
    expect(await check(c, fork, intruder, fork.tokens, above)).toMatchObject({ ok: false, code: "roster_conflict", pinned: { version: 8, hash: real.headHash } });
  });

  it("versions after the pin are verified in full: a forged or unsigned successor is refused", async () => {
    const ring = new TestRing();
    const c = cell();
    expect((await check(c, ring)).ok).toBe(true);
    const stranger = new TestKey();
    const forged = ring.fork();
    forged.enroll(stranger, stranger);
    expect(await check(c, forged, stranger)).toMatchObject({ ok: false, code: "roster_invalid" });
    const real = ring.fork();
    const phone = real.enroll();
    const t = real.tokens[real.tokens.length - 1]!;
    const unsigned = [...ring.tokens, t.slice(0, t.lastIndexOf(".") + 1) + ring.tokens[0]!.slice(ring.tokens[0]!.lastIndexOf(".") + 1)];
    expect(await check(c, real, phone, unsigned)).toEqual({ ok: false, code: "roster_invalid", detail: "bad_signature" });
    expect(c.pin!.version).toBe(2);
    expect(tokenHash(ring.tokens[1]!)).toBe(c.pin!.hash);
  });

  it("two first registrations at once pin once; two branches at once: exactly one is pinned", async () => {
    const ring = new TestRing({ phones: 2 });
    const c = cell();
    const both = await Promise.all(ring.phones.map((p) => check(c, ring, p)));
    expect(both.map((r) => r.ok)).toEqual([true, true]);
    expect(c.writes).toBe(1);
    // Two valid branches from the same pinned head, verified concurrently.
    const fork = ring.fork();
    const a = ring.enroll();
    const b = fork.enroll();
    const race = await Promise.all([check(c, ring, a), check(c, fork, b)]);
    expect(race.filter((r) => r.ok)).toHaveLength(1);
    expect(race.find((r) => !r.ok)).toMatchObject({ code: "roster_conflict" });
    expect(c.writes).toBe(2);
    expect([ring.headHash, fork.headHash]).toContain(c.pin!.hash);
  });
});
