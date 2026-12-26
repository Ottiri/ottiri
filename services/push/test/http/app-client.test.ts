// Run the Mobile gateway client against the real gateway on every target, injecting fetch.
// Its request and response shapes, and the error codes it maps, are the gateway's. In the app
// the Rust core builds and signs the body; here test/ring.ts does, with a real Roster chain and a real
// signature. The clock is the harness's x-test-now header, added by the fetch.
import { readFileSync } from "node:fs";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import {
  DEFINITIVE,
  GatewayClient,
  GatewayError,
  MEMBERSHIP,
  MEMBERSHIP_FINAL,
  NOT_SOON,
  type FetchLike,
  type SignedRegistration,
} from "../../../../apps/mobile/app/src/gateway/gateway.ts";
import { codeHash, randomCode } from "../../core/access.ts";
import { ERROR_CODES } from "../../core/errors.ts";
import { DAY, type Harness, HOSTED_PRODUCT, newRing, newToken, startHarness, T0 } from "../harness.ts";
import { registerBody, type Signer, TestKey, TestRing } from "../ring.ts";
import { grantRegister, sec, verifyAt } from "./helpers.ts";

const MIN = 60_000;
const FAR = sec(T0 + 3650 * DAY);
const GRANTED = new TestRing();
const OWNER_CODE = randomCode();

let h: Harness;
beforeAll(async () => {
  h = await startHarness({ env: { OWNER_CODE_HASH: codeHash(OWNER_CODE), GRANTS: JSON.stringify({ rings: { [GRANTED.id]: { tier: "hosted", expiresAt: FAR } } }) } });
});
afterAll(async () => {
  await h?.stop();
});

function client(now: number): GatewayClient {
  const f: FetchLike = (url, init) => fetch(url, { ...init, headers: { ...init.headers, "x-test-now": String(now) } });
  return new GatewayClient(f, h.url);
}

/** What the Rust core hands the client: the signed body. */
function signed(ring: TestRing, now: number, fields: { platform?: string; deviceToken?: string; proof: unknown }, o: { by?: Signer; rosters?: string[] } = {}): SignedRegistration {
  return registerBody({ ringId: ring, platform: fields.platform ?? "ios", at: sec(now), ...(fields.deviceToken !== undefined ? { deviceToken: fields.deviceToken } : {}), proof: fields.proof }, o.by ?? ring.phone, o.rosters ?? ring.tokens);
}

async function refused(p: Promise<unknown>): Promise<GatewayError> {
  const e = await p.then(
    () => null,
    (x: unknown) => x,
  );
  expect(e).toBeInstanceOf(GatewayError);
  return e as GatewayError;
}

describe("the app's gateway client", () => {
  it("a grant registration with a device token: the phone's entitlement, the blob with its own expiry, the Ring's pass", async () => {
    const r = await client(T0).register(signed(GRANTED, T0, { deviceToken: newToken(), proof: { type: "grant" } }));
    expect(r.own).toEqual({ ref: `grant:ring:${GRANTED.id}`, tier: "hosted", entitledUntil: FAR });
    expect(r.pushBlob).toMatch(/^opb1\./);
    expect(r.pushBlobExpiresAt).toBe(sec(T0 + 30 * DAY));
    expect(r.hosted).toEqual({ ringId: GRANTED.id, token: expect.stringMatching(/^oet1\./), expiresAt: sec(T0 + 7 * DAY) });
    expect(await verifyAt(h, r.hosted!.token, GRANTED, T0, "hosted")).toMatchObject({ ok: true });
    // The blob the client returned is the one the gateway pushes with.
    expect((await h.push({ blob: r.pushBlob, sealedPayload: "abc" }, T0)).status).toBe(200);
  });

  it("a Ring whose computer entered a code for life: the phone gets the pass, and no end", async () => {
    const ring = newRing();
    expect((await h.access(ring, { type: "redeem", code: OWNER_CODE }, T0)).status).toBe(200);
    const r = await client(T0).register(signed(ring, T0, { proof: { type: "grant" } }));
    expect(r.own).toMatchObject({ tier: "hosted", lifetime: true, entitledUntil: FAR });
    expect(r.hosted).toMatchObject({ ringId: ring.id, expiresAt: sec(T0 + 7 * DAY) });
  });

  it("without a device token: no blob, the same entitlement and pass", async () => {
    const r = await client(T0 + MIN).register(signed(GRANTED, T0 + MIN, { platform: "android", proof: { type: "grant" } }));
    expect(r.own).toEqual({ ref: `grant:ring:${GRANTED.id}`, tier: "hosted", entitledUntil: FAR });
    expect(r.pushBlob).toBeUndefined();
    expect(r.pushBlobExpiresAt).toBeUndefined();
    expect(r.hosted).toMatchObject({ ringId: GRANTED.id, expiresAt: sec(T0 + MIN + 7 * DAY) });
  });

  it("a store proof: the phone's own dates, and a Push purchase has no pass (hosted: null)", async () => {
    const ring = newRing();
    const hosted = await client(T0).register(signed(ring, T0, { platform: "android", proof: { type: "play", purchaseToken: h.playSub({ productId: HOSTED_PRODUCT, expiresAt: T0 + 30 * DAY }) } }));
    expect(hosted.own).toMatchObject({ ref: expect.stringMatching(/^play:/), tier: "hosted", entitledUntil: sec(T0 + 30 * DAY) });
    expect(hosted.hosted).toMatchObject({ ringId: ring.id });
    const push = await client(T0).register(signed(newRing(), T0, { platform: "android", deviceToken: newToken(), proof: { type: "play", purchaseToken: h.playSub({ expiresAt: T0 + 20 * DAY }) } }));
    expect(push.own).toMatchObject({ tier: "push", entitledUntil: sec(T0 + 20 * DAY) });
    expect(push.hosted).toBeNull();
    expect(push.pushBlobExpiresAt).toBe(sec(T0 + 20 * DAY));
  });

  it("a hosted renewal: any phone of the Ring renews the pass and learns nothing about itself", async () => {
    const first = await client(T0 + 2 * MIN).register(signed(GRANTED, T0 + 2 * MIN, { proof: { type: "grant" } }));
    const friend = GRANTED.enroll();
    const later = T0 + 6 * DAY;
    const r = await client(later).register(signed(GRANTED, later, { platform: "android", deviceToken: newToken(), proof: { type: "hosted", token: first.hosted!.token } }, { by: friend }));
    expect(r.own).toBeUndefined();
    expect(r.pushBlob).toBeUndefined();
    expect(r.hosted).toEqual({ ringId: GRANTED.id, token: expect.stringMatching(/^oet1\./), expiresAt: sec(later + 7 * DAY) });
    expect(await verifyAt(h, r.hosted!.token, GRANTED, later + 6 * DAY, "hosted")).toMatchObject({ ok: true });
    // A pass of another Ring.
    const other = await refused(client(later).register(signed(newRing(), later, { proof: { type: "hosted", token: first.hosted!.token } })));
    expect([other.code, other.status]).toEqual(["ring_mismatch", 403]);
  });

  it("refused: no entitlement is 402 subscription_inactive, which the app treats as definitive", async () => {
    const e = await refused(client(T0).register(signed(newRing(), T0, { deviceToken: newToken(), proof: { type: "grant" } })));
    expect([e.code, e.status]).toEqual(["subscription_inactive", 402]);
    expect(DEFINITIVE).toContain(e.code);
    const lapsed = h.playSub({ subscriptionState: "SUBSCRIPTION_STATE_EXPIRED", expiresAt: T0 - DAY });
    const inactive = await refused(client(T0).register(signed(newRing(), T0, { platform: "android", proof: { type: "play", purchaseToken: lapsed } })));
    expect([inactive.code, inactive.status]).toEqual(["subscription_inactive", 402]);
    const unknown = await refused(client(T0).register(signed(newRing(), T0, { platform: "android", proof: { type: "play", purchaseToken: "never-issued" } })));
    expect([unknown.code, unknown.status]).toEqual(["proof_invalid", 401]);
    expect(DEFINITIVE).toContain(unknown.code);
  });

  it("roster_stale: the code and status reach the app; the gateway's `pinned` detail is in the body but the client does not carry it", async () => {
    const ring = GRANTED;
    const old = [...ring.tokens];
    const added = ring.enroll();
    const now = T0 + 7 * DAY;
    await client(now).register(signed(ring, now, { proof: { type: "grant" } }, { by: added }));
    const e = await refused(client(now).register(signed(ring, now, { proof: { type: "grant" } }, { rosters: old })));
    expect([e.code, e.status]).toEqual(["roster_stale", 409]);
    expect(e.message).toMatch(/newer Roster/);
    // Not a membership refusal in the app's sense: sending the current chain fixes it.
    expect(MEMBERSHIP).not.toContain(e.code);
    // The same request raw: the gateway does send which head it holds.
    const raw = await grantRegister(h, ring, now, { rosters: old });
    expect(raw.json.error).toMatchObject({ code: "roster_stale", pinned: { version: ring.version, hash: ring.headHash } });
    // GatewayError carries `resetAt` only: the client drops `pinned`.
    expect(Object.keys(e)).not.toContain("pinned");
  });

  it("membership refusals map to the app's groups; clock, signature and platform refusals keep their codes; no gateway is `network`", async () => {
    const ring = GRANTED;
    const now = T0 + 8 * DAY;
    const stranger = await refused(client(now).register(signed(ring, now, { proof: { type: "grant" } }, { by: new TestKey() })));
    expect([stranger.code, stranger.status]).toEqual(["not_a_member", 403]);
    expect(MEMBERSHIP_FINAL).toContain(stranger.code);
    const fork = ring.fork();
    ring.enroll();
    await client(now).register(signed(ring, now, { proof: { type: "grant" } }));
    const theirs = fork.enroll();
    const conflict = await refused(client(now).register(signed(fork, now, { proof: { type: "grant" } }, { by: theirs })));
    expect([conflict.code, conflict.status]).toEqual(["roster_conflict", 409]);
    expect(MEMBERSHIP_FINAL).toContain(conflict.code);
    // A chain that does not start at its genesis, for a Ring the gateway has no pin of.
    const fresh = newRing();
    const broken = await refused(client(now).register(signed(fresh, now, { platform: "android", proof: { type: "play", purchaseToken: h.playSub({ expiresAt: now + DAY }) } }, { rosters: fresh.tokens.slice(1) })));
    expect([broken.code, broken.status]).toEqual(["roster_invalid", 400]);
    expect(MEMBERSHIP).toContain(broken.code);
    const mismatch = await refused(client(now).register(signed(ring, now, { platform: "ios", proof: { type: "play", purchaseToken: "t" } })));
    expect([mismatch.code, mismatch.status]).toEqual(["platform_mismatch", 403]);
    expect(NOT_SOON).toContain(mismatch.code);
    const late = await refused(client(now).register(signed(ring, now - DAY, { proof: { type: "grant" } })));
    expect([late.code, late.status]).toEqual(["request_expired", 401]);
    const tampered = signed(ring, now, { proof: { type: "grant" } });
    const forged = await refused(client(now).register({ ...tampered, signKey: new TestKey().signKey }));
    expect([forged.code, forged.status]).toEqual(["signature_invalid", 401]);
    const c = new GatewayClient((url, init) => fetch(url, init), "http://127.0.0.1:9", 2_000);
    expect((await refused(c.register(tampered))).code).toBe("network");
  });

  it("the app's list of codes is the gateway's: every code a registration can answer with is known to the app", () => {
    const source = readFileSync(new URL("../../../../apps/mobile/app/src/gateway/gateway.ts", import.meta.url), "utf8");
    const union = source.slice(source.indexOf("export type GatewayErrorCode ="), source.indexOf("| (string & {})"));
    const app = [...union.matchAll(/\| '([a-z_]+)'/g)].map((m) => m[1]!);
    expect(app.length).toBeGreaterThan(20);
    // Only the client's own two are not the gateway's.
    expect(app.filter((c) => !ERROR_CODES.includes(c as never)).sort()).toEqual(["bad_response", "network"]);
    // What the app does not list are codes of /v1/push and /v1/notify/appstore, which a phone never calls,
    // and those of /v2/access, which is for Desktops.
    const access = ["already_lifetime", "code_unknown", "code_used", "grant_conflict", "grant_unknown", "no_access", "not_owner", "owner_changed", "too_many_grants"];
    expect(ERROR_CODES.filter((c) => !app.includes(c)).sort()).toEqual(["blob_expired", "blob_invalid", "device_gone", "notification_in_progress", "phone_not_registered", ...access].sort());
    for (const c of [...DEFINITIVE, ...MEMBERSHIP, ...NOT_SOON]) expect(ERROR_CODES).toContain(c);
  });
});
