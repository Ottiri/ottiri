// App Store: StoreKit 2 JWS verification (x5c chain to a pinned Apple root) and the App Store Server
// API ("Get All Subscription Statuses"), which is the authoritative entitlement status.

import { b64decode, bytesEqual, fromB64u, fromUtf8, utf8 } from "./b64.ts";
import { type Certificate, DerError, ecdsaDerToRaw, parseCertificate } from "./der.ts";
import type { Tier } from "./entitlement.ts";
import { GatewayError } from "./errors.ts";
import { deadline, importEs256Pkcs8, signJwt, TimedCache } from "./jwt.ts";
import type { AppStoreEnv, EntitlementStatus } from "./store.ts";

export const OID_APPLE_LEAF = "1.2.840.113635.100.6.11.1";
export const OID_APPLE_INTERMEDIATE = "1.2.840.113635.100.6.2.1";

export type AppleConfig = {
  rootCerts: Uint8Array<ArrayBuffer>[];
  bundleId: string;
  environments: AppStoreEnv[];
  issuerId: string;
  keyId: string;
  privateKeyPem: string;
  apiBaseProd: string;
  apiBaseSandbox: string;
  productTiers: Record<string, Tier>;
};

export class JwsError extends Error {}

export async function verifyIssuedBy(child: Certificate, issuer: Certificate): Promise<boolean> {
  if (!bytesEqual(child.issuer, issuer.subject)) return false;
  const size = issuer.curve === "P-256" ? 32 : 48;
  const key = await crypto.subtle.importKey("spki", issuer.spki, { name: "ECDSA", namedCurve: issuer.curve }, false, ["verify"]);
  return crypto.subtle.verify({ name: "ECDSA", hash: child.sigAlg }, key, ecdsaDerToRaw(child.signature, size), child.tbs);
}

/**
 * Verifies an Apple-signed JWS (StoreKit transaction, renewal info, or App Store Server Notification)
 * and returns its payload. Chain: exactly leaf, intermediate, root; the root must equal a pinned root
 * byte for byte; each signature is checked by its issuer; Apple's marker OIDs must be present; validity
 * is checked at the payload's signedDate (as Apple's own library does), else at `nowMs`.
 */
export async function verifyAppleJws(jws: string, rootCerts: Uint8Array<ArrayBuffer>[], nowMs: number): Promise<Record<string, unknown>> {
  if (typeof jws !== "string") throw new JwsError("not a string");
  const parts = jws.split(".");
  if (parts.length !== 3) throw new JwsError("not a compact JWS");
  const [h, p, s] = parts as [string, string, string];
  let header: { alg?: unknown; x5c?: unknown };
  let payload: Record<string, unknown>;
  try {
    header = JSON.parse(fromUtf8(fromB64u(h)));
    payload = JSON.parse(fromUtf8(fromB64u(p)));
  } catch {
    throw new JwsError("bad encoding");
  }
  if (header.alg !== "ES256") throw new JwsError("alg must be ES256");
  if (!Array.isArray(header.x5c) || header.x5c.length !== 3 || !header.x5c.every((c) => typeof c === "string")) {
    throw new JwsError("x5c must hold exactly three certificates");
  }
  if (typeof payload !== "object" || payload === null) throw new JwsError("payload is not an object");
  let leaf: Certificate, intermediate: Certificate, root: Certificate;
  try {
    [leaf, intermediate, root] = (header.x5c as string[]).map((c) => parseCertificate(b64decode(c))) as [Certificate, Certificate, Certificate];
  } catch (e) {
    throw new JwsError(e instanceof DerError ? `certificate: ${e.message}` : "certificate: undecodable");
  }
  if (!rootCerts.some((r) => bytesEqual(r, root.der))) throw new JwsError("root is not a pinned Apple root");
  if (!intermediate.isCA) throw new JwsError("intermediate is not a CA");
  if (!leaf.extensionOids.includes(OID_APPLE_LEAF)) throw new JwsError("leaf lacks the Apple receipt-signing OID");
  if (!intermediate.extensionOids.includes(OID_APPLE_INTERMEDIATE)) throw new JwsError("intermediate lacks the Apple WWDR OID");
  const at = typeof payload.signedDate === "number" ? payload.signedDate : nowMs;
  for (const c of [leaf, intermediate, root]) {
    if (at < c.notBefore || at > c.notAfter) throw new JwsError("certificate not valid at signedDate");
  }
  if (!(await verifyIssuedBy(leaf, intermediate))) throw new JwsError("leaf not signed by intermediate");
  if (!(await verifyIssuedBy(intermediate, root))) throw new JwsError("intermediate not signed by root");
  if (leaf.curve !== "P-256") throw new JwsError("ES256 needs a P-256 leaf");
  let sig: Uint8Array<ArrayBuffer>;
  try {
    sig = fromB64u(s);
  } catch {
    throw new JwsError("bad signature encoding");
  }
  const leafKey = await crypto.subtle.importKey("spki", leaf.spki, { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
  const ok = sig.length === 64 && (await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, leafKey, sig, utf8(`${h}.${p}`)));
  if (!ok) throw new JwsError("bad JWS signature");
  return payload;
}

export type TransactionInfo = {
  originalTransactionId: string;
  productId: string;
  environment: AppStoreEnv;
  expiresDate?: number;
  revocationDate?: number;
  signedDate?: number;
};

function checkTransaction(payload: Record<string, unknown>, cfg: AppleConfig): TransactionInfo {
  if (payload.bundleId !== cfg.bundleId) throw new JwsError("bundleId mismatch");
  const env = payload.environment;
  if (env !== "Production" && env !== "Sandbox") throw new JwsError("unknown environment");
  if (!cfg.environments.includes(env)) throw new JwsError(`environment ${env} not accepted`);
  if (payload.type !== "Auto-Renewable Subscription") throw new JwsError("not an auto-renewable subscription");
  if (typeof payload.originalTransactionId !== "string" || !payload.originalTransactionId) throw new JwsError("no originalTransactionId");
  if (typeof payload.productId !== "string") throw new JwsError("no productId");
  return {
    originalTransactionId: payload.originalTransactionId,
    productId: payload.productId,
    environment: env,
    ...(typeof payload.expiresDate === "number" ? { expiresDate: payload.expiresDate } : {}),
    ...(typeof payload.revocationDate === "number" ? { revocationDate: payload.revocationDate } : {}),
    ...(typeof payload.signedDate === "number" ? { signedDate: payload.signedDate } : {}),
  };
}

/** A store proof from the Mobile: proves ownership of a purchase. Its own expiry is not trusted. */
export async function verifySignedTransaction(jws: string, cfg: AppleConfig, nowMs: number): Promise<TransactionInfo> {
  return checkTransaction(await verifyAppleJws(jws, cfg.rootCerts, nowMs), cfg);
}

export type AppleNotification = {
  notificationType: string;
  subtype?: string;
  /** Apple's id for this notification; retries and replays carry the same one. */
  notificationUUID?: string;
  /** When Apple signed the notification (ms): the event time, compared with the binding's status time. */
  signedDate?: number;
  transaction: TransactionInfo;
};

/** App Store Server Notifications v2: `{ signedPayload }`. Returns null for notifications without a transaction (e.g. TEST). */
export async function verifyNotification(signedPayload: string, cfg: AppleConfig, nowMs: number): Promise<AppleNotification | null> {
  const payload = await verifyAppleJws(signedPayload, cfg.rootCerts, nowMs);
  const data = payload.data as Record<string, unknown> | undefined;
  if (typeof payload.notificationType !== "string") throw new JwsError("no notificationType");
  if (!data || typeof data.signedTransactionInfo !== "string") return null;
  if (data.bundleId !== cfg.bundleId) throw new JwsError("bundleId mismatch");
  const transaction = checkTransaction(await verifyAppleJws(data.signedTransactionInfo, cfg.rootCerts, nowMs), cfg);
  return {
    notificationType: payload.notificationType,
    ...(typeof payload.subtype === "string" ? { subtype: payload.subtype } : {}),
    ...(typeof payload.notificationUUID === "string" ? { notificationUUID: payload.notificationUUID } : {}),
    ...(typeof payload.signedDate === "number" ? { signedDate: payload.signedDate } : {}),
    transaction,
  };
}

/** App Store Server API client with a cached provider JWT. */
export class AppStoreApi {
  private readonly token = new TimedCache<string>();
  private key: CryptoKey | null = null;

  constructor(
    private readonly cfg: AppleConfig,
    private readonly fetchFn: typeof fetch,
  ) {}

  private async jwt(now: number): Promise<string> {
    return this.token.get(now, async () => {
      this.key ??= await importEs256Pkcs8(this.cfg.privateKeyPem);
      const iat = Math.floor(now / 1000);
      const value = await signJwt(
        { alg: "ES256", kid: this.cfg.keyId, typ: "JWT" },
        { iss: this.cfg.issuerId, iat, exp: iat + 3600, aud: "appstoreconnect-v1", bid: this.cfg.bundleId },
        this.key,
      );
      return { value, ttlMs: 40 * 60 * 1000 };
    });
  }

  /**
   * Reconciles the authoritative status of `originalTransactionId`:
   * 1 active, 3 billing retry, 4 billing grace: entitled until expiresDate (or gracePeriodExpiresDate);
   * 2 expired, 5 revoked, unknown product, revocationDate set, or not found: not entitled.
   */
  async status(originalTransactionId: string, env: AppStoreEnv, now: number): Promise<EntitlementStatus> {
    const s = await this.read(originalTransactionId, env, now);
    return s.renewal === undefined ? s.status : { ...s.status, autoRenew: s.renewal?.autoRenewStatus === 1 };
  }

  /** The status, and the verified renewal info (undefined when the status is not the purchase's own). */
  private async read(originalTransactionId: string, env: AppStoreEnv, now: number): Promise<{ status: EntitlementStatus; renewal?: Record<string, unknown> | null }> {
    const base = env === "Production" ? this.cfg.apiBaseProd : this.cfg.apiBaseSandbox;
    let res: Response;
    try {
      res = await this.fetchFn(`${base}/inApps/v1/subscriptions/${encodeURIComponent(originalTransactionId)}`, {
        headers: { authorization: `Bearer ${await this.jwt(now)}` },
        signal: deadline(),
      });
    } catch {
      throw new GatewayError("provider_error", "App Store Server API unreachable");
    }
    const lapsed: EntitlementStatus = { tier: "push", subExpiresAt: 0, revoked: false, verifiedAt: now };
    if (res.status === 404) return { status: lapsed };
    if (res.status === 401) this.token.clear();
    if (!res.ok) throw new GatewayError("provider_error", `App Store Server API answered ${res.status}`);
    let body: { bundleId?: unknown; data?: { lastTransactions?: { originalTransactionId?: unknown; status?: unknown; signedTransactionInfo?: unknown; signedRenewalInfo?: unknown }[] }[] };
    try {
      body = await res.json();
    } catch {
      throw new GatewayError("provider_error", "App Store Server API sent malformed JSON");
    }
    const last = (body.data ?? []).flatMap((g) => g.lastTransactions ?? []).find((t) => t.originalTransactionId === originalTransactionId);
    if (!last || typeof last.signedTransactionInfo !== "string") return { status: lapsed };
    let tx: TransactionInfo;
    let renewal: Record<string, unknown> | null = null;
    try {
      tx = checkTransaction(await verifyAppleJws(last.signedTransactionInfo, this.cfg.rootCerts, now), this.cfg);
      if (typeof last.signedRenewalInfo === "string") renewal = await verifyAppleJws(last.signedRenewalInfo, this.cfg.rootCerts, now);
    } catch (e) {
      throw new GatewayError("provider_error", `App Store Server API response failed verification${e instanceof JwsError ? `: ${e.message}` : ""}`);
    }
    if (tx.originalTransactionId !== originalTransactionId) return { status: lapsed };
    const tier = this.cfg.productTiers[tx.productId];
    if (!tier) return { status: lapsed, renewal };
    const status = last.status;
    if (status === 5 || tx.revocationDate !== undefined) return { status: { tier, subExpiresAt: 0, revoked: true, verifiedAt: now }, renewal };
    const expires = tx.expiresDate ?? 0;
    const grace = typeof renewal?.gracePeriodExpiresDate === "number" ? renewal.gracePeriodExpiresDate : undefined;
    // The period's identity is its own end; in billing retry or grace no new period has started.
    if (status === 1) return { status: { tier, subExpiresAt: expires, revoked: false, verifiedAt: now, periodEnd: expires }, renewal };
    if (status === 3 || status === 4) return { status: { tier, subExpiresAt: Math.max(expires, grace ?? 0), revoked: false, verifiedAt: now }, renewal };
    return { status: { tier, subExpiresAt: Math.min(expires, now), revoked: false, verifiedAt: now }, renewal };
  }
}
