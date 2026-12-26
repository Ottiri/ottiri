// The gateway acknowledges a verified Play purchase itself. A transient failure leaves
// an obligation per token that later traffic and the scheduler retry (ack-scheduler.test.ts runs the
// adapters' own schedulers; here they are off, and the memory target's tickAcks stands in for one).
import { describe, expect, it } from "vitest";
import { DAY, type Harness, HOSTED_PRODUCT, newRing, newToken, PUSH_PRODUCT, T0, targetFromEnv } from "../harness.ts";
import { payload, playRegister, renew, useHarness } from "./helpers.ts";

const H = useHarness();
const PENDING = "ACKNOWLEDGEMENT_STATE_PENDING";

const acks = (h: Harness, token: string) => h.fakes.of("/play/").filter((r) => r.method === "POST" && r.path.endsWith(`/tokens/${token}:acknowledge`));
const state = (h: Harness, token: string) => (h.fakes.play.get(token) as { acknowledgementState?: string }).acknowledgementState;

describe("Play acknowledgement", () => {
  it("a store-proof registration acknowledges a pending purchase once, for its subscription id", async () => {
    const h = H();
    const token = h.playSub({ acknowledgementState: PENDING, productId: HOSTED_PRODUCT });
    const ring = newRing();
    const r = await playRegister(h, ring, token, T0);
    expect(r.status).toBe(200);
    const sent = acks(h, token);
    expect(sent).toHaveLength(1);
    expect(sent[0]!.path).toContain(`/purchases/subscriptions/${HOSTED_PRODUCT}/tokens/`);
    expect(sent[0]!.headers.authorization).toMatch(/^Bearer ya29\.fake-/);
    expect(state(h, token)).toBe("ACKNOWLEDGEMENT_STATE_ACKNOWLEDGED");
    // Acknowledged: later registrations call nothing more.
    expect((await playRegister(h, ring, token, T0 + DAY)).status).toBe(200);
    expect((await playRegister(h, ring, token, T0 + 2 * DAY)).status).toBe(200);
    expect(acks(h, token)).toHaveLength(1);
  });

  it("an already acknowledged purchase, or one still pending payment, is not acknowledged", async () => {
    const h = H();
    const done = h.playSub({ acknowledgementState: "ACKNOWLEDGEMENT_STATE_ACKNOWLEDGED" });
    expect((await playRegister(h, newRing(), done, T0)).status).toBe(200);
    expect(acks(h, done)).toHaveLength(0);
    const unpaid = h.playSub({ acknowledgementState: PENDING, subscriptionState: "SUBSCRIPTION_STATE_PENDING" });
    expect((await playRegister(h, newRing(), unpaid, T0)).status).toBe(402);
    expect(acks(h, unpaid)).toHaveLength(0);
  });

  it("a transient failure does not fail the registration; the next registration retries until Play has it", async () => {
    const h = H();
    const ring = newRing();
    const token = h.playSub({ acknowledgementState: PENDING, expiresAt: T0 + 60 * DAY });
    h.fakes.playAck.set(token, { status: 503 });
    const r = await playRegister(h, ring, token, T0);
    expect(r.status).toBe(200);
    expect(acks(h, token)).toHaveLength(1);
    expect(state(h, token)).toBe(PENDING);
    // Still failing: the next registration succeeds and tries again.
    const again = await playRegister(h, ring, token, T0 + DAY);
    expect(again.status).toBe(200);
    expect(acks(h, token)).toHaveLength(2);
    // Play recovers: the next registration acknowledges, and the one after calls nothing.
    h.fakes.playAck.delete(token);
    expect((await playRegister(h, ring, token, T0 + 2 * DAY)).status).toBe(200);
    expect(acks(h, token)).toHaveLength(3);
    expect(state(h, token)).toBe("ACKNOWLEDGEMENT_STATE_ACKNOWLEDGED");
    expect((await playRegister(h, ring, token, T0 + 3 * DAY)).status).toBe(200);
    expect(acks(h, token)).toHaveLength(3);
  });

  it("a push records an owed acknowledgement its reconcile finds, for the scheduler, and still delivers", async () => {
    const h = H();
    const token = h.playSub({ acknowledgementState: PENDING, expiresAt: T0 + 60 * DAY, productId: PUSH_PRODUCT });
    h.fakes.playAck.set(token, { status: 500 });
    const reg = await playRegister(h, newRing(), token, T0, newToken());
    expect(reg.status).toBe(200);
    expect(acks(h, token)).toHaveLength(1);
    h.fakes.playAck.delete(token);
    // A day later the push reconciles (stale status) and finds the purchase still unacknowledged.
    expect((await h.push({ blob: reg.json.pushBlob, sealedPayload: payload() }, T0 + DAY + 1000)).status).toBe(200);
    expect(acks(h, token)).toHaveLength(1);
    if (h.target === "memory") {
      expect(await h.tickAcks(T0 + DAY + 2000)).toBe(1);
      expect(acks(h, token)).toHaveLength(2);
      expect(state(h, token)).toBe("ACKNOWLEDGEMENT_STATE_ACKNOWLEDGED");
      expect(await h.tickAcks(T0 + 10 * DAY)).toBe(0);
    }
  });

  it("concurrent attempts for one token are serialized: a held acknowledge is not duplicated", async () => {
    const h = H();
    const ring = newRing();
    const other = ring.enroll();
    const token = h.playSub({ acknowledgementState: PENDING, expiresAt: T0 + 60 * DAY });
    const held = h.fakes.hold((r) => r.method === "POST" && r.path.endsWith(`/tokens/${token}:acknowledge`));
    const first = playRegister(h, ring, token, T0);
    await held.reached;
    // A second phone's registration also finds it owed, but the first holds the token's lease: it skips.
    const second = await playRegister(h, ring, token, T0 + 1000, undefined, { by: other });
    expect(second.status).toBe(200);
    expect(acks(h, token)).toHaveLength(1);
    held.release();
    expect((await first).status).toBe(200);
    expect(acks(h, token)).toHaveLength(1);
    expect(state(h, token)).toBe("ACKNOWLEDGEMENT_STATE_ACKNOWLEDGED");
    if (h.target === "memory") expect(await h.tickAcks(T0 + 10 * DAY)).toBe(0);
  });

  it.runIf(targetFromEnv() === "memory")("409 concurrentUpdate is retried by the scheduler, without a new store reconcile", async () => {
    const h = H();
    const token = h.playSub({ acknowledgementState: PENDING, expiresAt: T0 + 60 * DAY });
    h.fakes.playAck.set(token, { status: 409, body: { error: { code: 409, status: "ABORTED", message: "concurrentUpdate" } } });
    expect((await playRegister(h, newRing(), token, T0)).status).toBe(200);
    const gets = () => h.fakes.of("/play/").filter((r) => r.method === "GET" && r.path.endsWith(`/tokens/${token}`)).length;
    const before = gets();
    expect(acks(h, token)).toHaveLength(1);
    // Not due before its backoff (ACK_RETRY_BASE_MS, 1 min by default).
    expect(await h.tickAcks(T0 + 30_000)).toBe(0);
    h.fakes.playAck.delete(token);
    expect(await h.tickAcks(T0 + 60_000)).toBe(1);
    expect(acks(h, token)).toHaveLength(2);
    expect(state(h, token)).toBe("ACKNOWLEDGEMENT_STATE_ACKNOWLEDGED");
    expect(gets()).toBe(before);
    expect(await h.tickAcks(T0 + DAY)).toBe(0);
  });

  it.runIf(targetFromEnv() === "memory")("the scheduler backs off and gives up after 70 hours", async () => {
    const h = H();
    const token = h.playSub({ acknowledgementState: PENDING, expiresAt: T0 + 60 * DAY });
    h.fakes.playAck.set(token, { status: 503 });
    expect((await playRegister(h, newRing(), token, T0)).status).toBe(200);
    let t = T0;
    let runs = 0;
    // Step through time a minute at a time for 71 hours, counting the attempts the scheduler makes.
    while (t < T0 + 71 * 3600 * 1000) {
      t += 60_000;
      runs += await h.tickAcks(t);
    }
    expect(runs).toBe(acks(h, token).length - 1);
    expect(runs).toBeGreaterThan(10);
    expect(runs).toBeLessThan(25);
    expect(await h.tickAcks(T0 + 80 * 3600 * 1000)).toBe(0);
  }, 120_000);

  it("a routing-pass renewal finds the stored token still unacknowledged and tries it at once", async () => {
    const h = H();
    const ring = newRing();
    const token = h.playSub({ acknowledgementState: PENDING, productId: HOSTED_PRODUCT, expiresAt: T0 + 60 * DAY });
    h.fakes.playAck.set(token, { status: 503 });
    const r = await playRegister(h, ring, token, T0);
    expect(r.status).toBe(200);
    expect(acks(h, token)).toHaveLength(1);
    h.fakes.playAck.delete(token);
    // Another phone of the Ring renews the pass: no purchase token in the request, the stored one is used.
    expect((await renew(h, ring, r.json.hosted.token, T0 + DAY, { platform: "android", by: ring.enroll() })).status).toBe(200);
    expect(acks(h, token)).toHaveLength(2);
    expect(state(h, token)).toBe("ACKNOWLEDGEMENT_STATE_ACKNOWLEDGED");
  });

  it("a network failure is retried; a definitive refusal is not", async () => {
    const h = H();
    const ring = newRing();
    const token = h.playSub({ acknowledgementState: PENDING, expiresAt: T0 + 60 * DAY });
    h.fakes.playAck.set(token, { status: 0, destroy: true });
    const r = await playRegister(h, ring, token, T0);
    expect(r.status).toBe(200);
    // At least one attempt (a runtime's HTTP client may itself retry a reset pooled connection).
    const first = acks(h, token).length;
    expect(first).toBeGreaterThanOrEqual(1);
    // A 400 (say, Play already has it from the app): done, nothing recorded; Play's own state decides later.
    h.fakes.playAck.set(token, { status: 400, body: { error: { code: 400 } } });
    expect((await playRegister(h, ring, token, T0 + DAY)).status).toBe(200);
    expect(acks(h, token)).toHaveLength(first + 1);
    (h.fakes.play.get(token) as { acknowledgementState?: string }).acknowledgementState = "ACKNOWLEDGEMENT_STATE_ACKNOWLEDGED";
    expect((await playRegister(h, ring, token, T0 + 2 * DAY)).status).toBe(200);
    expect(acks(h, token)).toHaveLength(first + 1);
  });
});
