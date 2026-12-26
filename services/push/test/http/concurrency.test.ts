// Concurrency on every target (memory, workerd, Deno): requests that race for one pin, one period,
// one record. Barriers on the provider fakes hold a request at a known point.
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { DAY, type Harness, HOSTED_PRODUCT, newRing, newToken, PUSH_PRODUCT, startHarness, T0 } from "../harness.ts";
import { TestRing } from "../ring.ts";
import { appleRegister, grantRegister, notify, payload, sec } from "./helpers.ts";

const HOUR = 3600_000;
const MIN = 60_000;
const GRANTED = new TestRing({ phones: 2 });

let h: Harness;
beforeAll(async () => {
  h = await startHarness({ env: { GRANTS: JSON.stringify({ rings: { [GRANTED.id]: { tier: "push", expiresAt: sec(T0 + 3650 * DAY) } } }) } });
});
afterAll(async () => {
  await h?.stop();
});

describe("concurrent registrations", () => {
  it("two first registrations of one Ring: both succeed on one pin", async () => {
    const ring = new TestRing({ phones: 4 });
    const sub = { expiresDate: T0 + 30 * DAY };
    const { otid } = await h.apple(sub, T0);
    const res = await Promise.all(ring.phones.map((by) => appleRegister(h, ring, T0, { sub, otid, by })));
    expect(res.map((x) => x.r.status)).toEqual([200, 200, 200, 200]);
    for (const x of res) expect((await h.push({ blob: x.r.json.pushBlob, sealedPayload: payload() }, T0)).status).toBe(200);
    // The pin is the head: an older chain is stale for everyone afterwards.
    expect((await appleRegister(h, ring, T0 + MIN, { sub, otid, rosters: ring.tokens.slice(0, 3) })).r.json.error.code).toBe("roster_stale");
  });

  it("two branches of one Ring at once: exactly one is followed", async () => {
    const ring = newRing();
    const fork = ring.fork();
    const [a, b] = [ring.enroll(), fork.enroll()];
    const sub = { expiresDate: T0 + 30 * DAY };
    const { otid } = await h.apple(sub, T0);
    const res = await Promise.all([appleRegister(h, ring, T0, { sub, otid, by: a }), appleRegister(h, fork, T0, { sub, otid, by: b })]);
    expect(res.map((x) => x.r.status).sort()).toEqual([200, 409]);
    expect(res.find((x) => x.r.status === 409)!.r.json.error.code).toBe("roster_conflict");
  });

  it("two Rings ask for one period at once: exactly one is credited, both get push", async () => {
    const rings = Array.from({ length: 6 }, () => newRing());
    const sub = { expiresDate: T0 + 30 * DAY, productId: HOSTED_PRODUCT };
    const { otid } = await h.apple(sub, T0);
    const res = await Promise.all(rings.map((ring) => appleRegister(h, ring, T0, { sub, otid })));
    expect(res.map((x) => x.r.status)).toEqual(Array(6).fill(200));
    const credited = res.filter((x) => x.r.json.hosted !== null);
    expect(credited).toHaveLength(1);
    const winner = rings[res.indexOf(credited[0]!)]!;
    expect(credited[0]!.r.json.hosted.ringId).toBe(winner.id);
    // Asked again, one after the other: the same Ring, nobody else.
    const again = [];
    for (const ring of rings) again.push((await appleRegister(h, ring, T0 + MIN, { sub, otid })).r.json.hosted?.ringId ?? null);
    expect(again.filter((x) => x !== null)).toEqual([winner.id]);
  });

  it("more than 10 keys at once on one purchase: 10 hold a destination, and only their blobs push", async () => {
    const ring = new TestRing({ phones: 14 });
    const sub = { expiresDate: T0 + 30 * DAY };
    const { otid } = await h.apple(sub, T0);
    // Distinct `at`s inside the window, so "least recently registered" is defined.
    const res = await Promise.all(ring.phones.map((by, i) => appleRegister(h, ring, T0, { sub, otid, by, at: sec(T0) - 14 + i })));
    // A registration that lost its place to a later one before it was answered is told so.
    for (const x of res) expect([200, 409]).toContain(x.r.status);
    const pushes = await Promise.all(res.filter((x) => x.r.status === 200).map((x) => h.push({ blob: x.r.json.pushBlob, sealedPayload: payload() }, T0 + 1000)));
    const sent = pushes.filter((p) => p.status === 200).length;
    // The daily quota of the test harness is 5 per ref: count who is authorized, not who was delivered.
    const refused = pushes.filter((p) => p.status === 403);
    expect(refused.every((p) => p.json.error.code === "phone_not_registered")).toBe(true);
    expect(pushes.length - refused.length).toBe(10);
    expect(sent).toBe(5);
    // The four oldest are the ones without a place.
    const out = res.map((x, i) => (x.r.status === 200 && pushes[res.filter((y, j) => j < i && y.r.status === 200).length]!.status !== 403 ? null : i)).filter((i) => i !== null);
    expect(out).toEqual([0, 1, 2, 3]);
  });
});

describe("push against a change in flight", () => {
  it("push vs eviction: a push that is reconciling when its phone is evicted is refused and sends nothing", async () => {
    const ring = new TestRing({ phones: 11 });
    const sub = { expiresDate: T0 + 90 * DAY };
    const first = await appleRegister(h, ring, T0, { sub, by: ring.phones[0]! });
    for (let i = 1; i < 10; i++) expect((await appleRegister(h, ring, T0 + i * 1000, { sub, otid: first.otid, by: ring.phones[i]! })).r.status).toBe(200);
    const at = T0 + 25 * HOUR; // stale: the push will ask the App Store first
    const barrier = h.fakes.hold((r) => r.path.endsWith(`/inApps/v1/subscriptions/${first.otid}`));
    const pushing = h.push({ blob: first.r.json.pushBlob, sealedPayload: payload() }, at);
    await barrier.reached;
    // The 11th key registers and evicts the least recently registered: the first phone.
    const eleventh = appleRegister(h, ring, at, { sub, otid: first.otid, by: ring.phones[10]! });
    barrier.release();
    expect((await eleventh).r.status).toBe(200);
    const p = await pushing;
    // Whichever finished first: after the eviction the old blob never sends again.
    if (p.status !== 200) expect(p.json.error.code).toBe("phone_not_registered");
    const after = await h.push({ blob: first.r.json.pushBlob, sealedPayload: payload() }, at + 1000);
    expect([after.status, after.json.error.code]).toEqual([403, "phone_not_registered"]);
    expect(h.fakes.of(`/apns/3/device/${first.deviceToken}`).length).toBe(p.status === 200 ? 1 : 0);
  });

  it("push vs eviction, ordered: the eviction lands while the push waits for the store, and the push sends nothing", async () => {
    const ring = new TestRing({ phones: 11 });
    const sub = { expiresDate: T0 + 90 * DAY };
    const first = await appleRegister(h, ring, T0, { sub, by: ring.phones[0]! });
    for (let i = 1; i < 10; i++) await appleRegister(h, ring, T0 + i * 1000, { sub, otid: first.otid, by: ring.phones[i]! });
    const at = T0 + 25 * HOUR;
    // The registration reads the store first (the first matching request), then the push's reconcile is held.
    expect((await appleRegister(h, ring, at - 1000, { sub, otid: first.otid, by: ring.phones[1]!, deviceToken: null })).r.status).toBe(200);
    h.fakes.appstore.set(first.otid, { status: 1, productId: PUSH_PRODUCT, expiresDate: T0 + 90 * DAY });
    const blob = first.r.json.pushBlob as string;
    // A fresh status would skip the reconcile: use a gateway clock a day later for the push only.
    const later = at + 25 * HOUR;
    const barrier = h.fakes.hold((r) => r.path.endsWith(`/inApps/v1/subscriptions/${first.otid}`));
    const pushing = h.push({ blob, sealedPayload: payload() }, later);
    await barrier.reached;
    const held = h.fakes.hold((r) => r.path.endsWith(`/inApps/v1/subscriptions/${first.otid}`));
    const eleventh = appleRegister(h, ring, later, { sub, otid: first.otid, by: ring.phones[10]! });
    await held.reached;
    held.release();
    expect((await eleventh).r.status).toBe(200);
    barrier.release();
    const p = await pushing;
    expect([p.status, p.json.error.code]).toEqual([403, "phone_not_registered"]);
    expect(h.fakes.of(`/apns/3/device/${first.deviceToken}`)).toHaveLength(0);
  });

  it("push vs removal, after the final check: a send already at the provider completes (the documented in-flight send), every later one is refused", async () => {
    const [stays, leaves] = GRANTED.phones as [(typeof GRANTED.phones)[0], (typeof GRANTED.phones)[0]];
    const deviceToken = newToken();
    const a = await grantRegister(h, GRANTED, T0, { deviceToken, by: leaves });
    expect(a.status).toBe(200);
    // The send is held at APNs: a push already past its last check completes (one in-flight send).
    const barrier = h.fakes.hold((r) => r.path === `/apns/3/device/${deviceToken}`);
    const pushing = h.push({ blob: a.json.pushBlob, sealedPayload: payload() }, T0 + 1000);
    await barrier.reached;
    GRANTED.remove(leaves);
    expect((await grantRegister(h, GRANTED, T0 + 2000, { deviceToken: newToken(), by: stays })).status).toBe(200);
    barrier.release();
    expect((await pushing).status).toBe(200);
    // Every later push of the removed phone is refused; concurrent ones too, and none reaches APNs.
    const later = await Promise.all(Array.from({ length: 5 }, () => h.push({ blob: a.json.pushBlob, sealedPayload: payload() }, T0 + 3000)));
    expect(later.map((p) => p.status)).toEqual(Array(5).fill(403));
    expect(h.fakes.of(`/apns/3/device/${deviceToken}`)).toHaveLength(1);
  });

  it("push vs removal, before the final check: the pin learns of the removal between the push's first authorization and its last, and nothing is sent", async () => {
    // Its own gateway: 1 delivery and 2 attempts a day, so the refund and the charge both show.
    const ring = new TestRing({ phones: 2 });
    const [stays, leaves] = ring.phones as [(typeof ring.phones)[0], (typeof ring.phones)[0]];
    const g = await startHarness({ env: { QUOTA_PER_REF_DAY: "1", ATTEMPTS_PER_REF_DAY: "2", GRANTS: JSON.stringify({ rings: { [ring.id]: { tier: "push", expiresAt: sec(T0 + 3650 * DAY) } } }) } });
    try {
      const gone = newToken();
      const a = await grantRegister(g, ring, T0, { deviceToken: gone, by: leaves });
      const b = await grantRegister(g, ring, T0, { deviceToken: newToken(), by: stays });
      expect([a.status, b.status]).toEqual([200, 200]);
      // The push passed its first authorization and holds a delivery; it waits right before its final reads.
      const barrier = g.holdAt("removal");
      const pushing = g.push({ blob: a.json.pushBlob, sealedPayload: payload() }, T0 + 1000, { hold: "removal" });
      await barrier.reached;
      ring.remove(leaves);
      // A current phone registers with a purchase of its own. That does not touch the grant's record:
      // only the pin learns of the removal, so only the final pin read can refuse the push.
      expect((await appleRegister(g, ring, T0 + 2000, { by: stays })).r.status).toBe(200);
      barrier.release();
      const p = await pushing;
      expect([p.status, p.json.error?.code]).toEqual([403, "not_a_member"]);
      expect(g.fakes.of(`/apns/3/device/${gone}`)).toHaveLength(0);
      // The delivery was refunded: with a quota of 1 the other phone's push still goes out.
      expect((await g.push({ blob: b.json.pushBlob, sealedPayload: payload() }, T0 + 3000)).status).toBe(200);
      // The attempt stayed charged: this is the third attempt of 2, not the second delivery of 1.
      const third = await g.push({ blob: b.json.pushBlob, sealedPayload: payload() }, T0 + 4000);
      expect([third.status, third.json.error?.code]).toEqual([429, "attempts_exceeded"]);
    } finally {
      await g.stop();
    }
  });

  it("push vs refund: a refund that lands while a push reconciles wins, and the delivery is refunded", async () => {
    const ring = newRing();
    const sub = { expiresDate: T0 + 90 * DAY };
    const a = await appleRegister(h, ring, T0, { sub });
    const at = T0 + 25 * HOUR;
    const barrier = h.fakes.hold((r) => r.path.endsWith(`/inApps/v1/subscriptions/${a.otid}`));
    const pushing = h.push({ blob: a.r.json.pushBlob, sealedPayload: payload() }, at);
    await barrier.reached; // the push's reconcile reads "active" from Apple
    expect((await notify(h, a.otid, "REFUND", at + 20_000, { expiresDate: sub.expiresDate, signedDate: at + 10_000 })).status).toBe(200);
    barrier.release();
    const p = await pushing;
    expect([p.status, p.json.error.code]).toEqual([402, "subscription_inactive"]);
    expect(h.fakes.of(`/apns/3/device/${a.deviceToken}`)).toHaveLength(0);
  });

  it("registration vs refund: nothing is issued for a purchase refunded while the registration was in flight", async () => {
    const ring = newRing();
    const sub = { expiresDate: T0 + 30 * DAY, productId: HOSTED_PRODUCT };
    const a = await appleRegister(h, ring, T0, { sub });
    const barrier = h.fakes.hold((r) => r.path.endsWith(`/inApps/v1/subscriptions/${a.otid}`));
    const registering = appleRegister(h, ring, T0 + 10_000, { sub, otid: a.otid });
    await barrier.reached;
    expect((await notify(h, a.otid, "REFUND", T0 + 20_000, { expiresDate: sub.expiresDate })).status).toBe(200);
    barrier.release();
    const r = (await registering).r;
    expect(r.status).toBe(402);
    expect(r.json.pushBlob).toBeUndefined();
    expect(r.json.hosted).toBeUndefined();
  });
});
