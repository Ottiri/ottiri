import { afterAll, beforeAll } from "vitest";
import { importEntitlementPublicKey, verifyEntitlement, type Tier } from "../../core/entitlement.ts";
import { DAY, type Harness, newToken, startHarness } from "../harness.ts";
import type { Env } from "../../core/config.ts";
import type { AppStoreSub } from "../fakes/server.ts";
import { signJws, transactionPayload } from "../fakes/storekit.ts";
import { BUNDLE_ID, PUSH_PRODUCT } from "../harness.ts";
import type { Signer, TestRing } from "../ring.ts";

/** Starts one harness for the calling test file. */
export function useHarness(env?: Env): () => Harness {
  let h: Harness | undefined;
  beforeAll(async () => {
    h = await startHarness(env ? { env } : {});
  });
  afterAll(async () => {
    await h?.stop();
  });
  return () => h!;
}

type By = { by?: Signer; at?: number; rosters?: string[]; hold?: string };

export async function appleRegister(
  h: Harness,
  ring: TestRing,
  now: number,
  o: { sub?: Partial<AppStoreSub>; otid?: string; deviceToken?: string | null; platform?: "ios" | "android" } & By = {},
) {
  const { otid, signedTransaction } = await h.apple({ expiresDate: now + 30 * DAY, ...o.sub }, now, o.otid);
  const deviceToken = o.deviceToken === null ? undefined : (o.deviceToken ?? newToken());
  const r = await h.register({ ringId: ring, platform: o.platform ?? "ios", ...(deviceToken !== undefined ? { deviceToken } : {}), proof: { type: "appstore", signedTransaction } }, now, o);
  return { r, otid, signedTransaction, deviceToken: deviceToken as string };
}

export async function playRegister(h: Harness, ring: TestRing, token: string, now: number, deviceToken: string | null = newToken(), o: By = {}) {
  return h.register({ ringId: ring, platform: "android", ...(deviceToken !== null ? { deviceToken } : {}), proof: { type: "play", purchaseToken: token } }, now, o);
}

export async function grantRegister(h: Harness, ring: TestRing, now: number, o: { deviceToken?: string; platform?: "ios" | "android" } & By = {}) {
  return h.register({ ringId: ring, platform: o.platform ?? "ios", ...(o.deviceToken !== undefined ? { deviceToken: o.deviceToken } : {}), proof: { type: "grant" } }, now, o);
}

/** Renews the Ring's routing pass with the pass itself (`proof.type: "hosted"`). */
export async function renew(h: Harness, ring: TestRing, token: string, now: number, o: { platform?: "ios" | "android"; deviceToken?: string } & By = {}) {
  return h.register({ ringId: ring, platform: o.platform ?? "ios", ...(o.deviceToken !== undefined ? { deviceToken: o.deviceToken } : {}), proof: { type: "hosted", token } }, now, o);
}

export const sec = (ms: number) => Math.floor(ms / 1000);

export async function gatewayKeys(h: Harness): Promise<Record<string, CryptoKey>> {
  const r = await h.call("GET", "/v1/keys", undefined, Date.now());
  const out: Record<string, CryptoKey> = {};
  for (const k of r.json.keys as { kid: string; x: string }[]) {
    const { kid, key } = await importEntitlementPublicKey(k.x);
    if (kid !== k.kid) throw new Error("kid mismatch in /v1/keys");
    out[kid] = key;
  }
  return out;
}

export async function verifyAt(h: Harness, token: string, ring: TestRing | string, nowMs: number, tier?: Tier) {
  return verifyEntitlement(token, String(ring), nowMs, await gatewayKeys(h), tier ? { tier } : {});
}

export async function notify(
  h: Harness,
  otid: string,
  notificationType: string,
  now: number,
  o: { subtype?: string; expiresDate?: number; uuid?: string; signedDate?: number } = {},
) {
  const signedTransactionInfo = await signJws(
    h.chain,
    transactionPayload({ originalTransactionId: otid, productId: PUSH_PRODUCT, bundleId: BUNDLE_ID, expiresDate: o.expiresDate ?? now + DAY, signedDate: now }),
  );
  const signedPayload = await signJws(h.chain, {
    notificationType,
    ...(o.subtype ? { subtype: o.subtype } : {}),
    notificationUUID: o.uuid ?? crypto.randomUUID(),
    version: "2.0",
    signedDate: o.signedDate ?? now,
    data: { bundleId: BUNDLE_ID, environment: "Production", signedTransactionInfo },
  });
  return h.call("POST", "/v1/notify/appstore", { signedPayload }, now);
}

export const payload = (n = 64) => "A".repeat(n);
