// Google Play Billing: subscriptionsv2.get, entitlement mapping and purchase-token lineage.

import { b64u, sha256, utf8 } from "./b64.ts";
import type { Tier } from "./entitlement.ts";
import { GatewayError } from "./errors.ts";
import type { GoogleAuth } from "./google-oauth.ts";
import { deadline } from "./jwt.ts";
import type { EntitlementStatus, GatewayStore } from "./store.ts";

export type PlayConfig = { packageName: string; apiBase: string; productTiers: Record<string, Tier> };

export type PlaySubscription = {
  subscriptionState?: string;
  linkedPurchaseToken?: string;
  /** RFC 3339; a newer token of a lineage starts later. */
  startTime?: string;
  /** ACKNOWLEDGEMENT_STATE_PENDING until someone acknowledges the purchase (Play refunds it after 3 days). */
  acknowledgementState?: string;
  /** Present only on a purchase made with a licence tester account: never entitled (ADR-0010). */
  testPurchase?: unknown;
  lineItems?: { productId?: string; expiryTime?: string; autoRenewingPlan?: { autoRenewEnabled?: boolean } }[];
};

export const ACK_PENDING = "ACKNOWLEDGEMENT_STATE_PENDING";

/**
 * The outcome of an acknowledge call: `done` (acknowledged, or a definitive refusal such as an unknown
 * token, which no retry fixes) or `retry` (a transient failure: network, OAuth, 401, 408, 409, 429, 5xx;
 * Play answers 409 for a concurrent update of the same purchase).
 */
export type AckOutcome = "done" | "retry";

export const MAX_LINEAGE_HOPS = 20;

/** States in which Play still grants access. CANCELED keeps access until the item's own expiry. */
const ENTITLED_STATES = new Set(["SUBSCRIPTION_STATE_ACTIVE", "SUBSCRIPTION_STATE_IN_GRACE_PERIOD", "SUBSCRIPTION_STATE_CANCELED"]);

const TIER_RANK: Record<Tier, number> = { push: 1, hosted: 2 };

export class PlayApi {
  constructor(
    private readonly cfg: PlayConfig,
    private readonly auth: GoogleAuth,
    private readonly fetchFn: typeof fetch,
  ) {}

  /** Returns null when Play no longer knows the token (404/410). */
  async get(purchaseToken: string, now: number): Promise<PlaySubscription | null> {
    const url = `${this.cfg.apiBase}/androidpublisher/v3/applications/${encodeURIComponent(this.cfg.packageName)}/purchases/subscriptionsv2/tokens/${encodeURIComponent(purchaseToken)}`;
    let res: Response;
    try {
      res = await this.fetchFn(url, { headers: { authorization: `Bearer ${await this.auth.token(now)}` }, signal: deadline() });
    } catch {
      throw new GatewayError("provider_error", "Play Developer API unreachable");
    }
    if (res.status === 404 || res.status === 410) return null;
    if (res.status === 401) this.auth.clear();
    if (!res.ok) throw new GatewayError("provider_error", `Play Developer API answered ${res.status}`);
    try {
      return (await res.json()) as PlaySubscription;
    } catch {
      throw new GatewayError("provider_error", "Play Developer API sent malformed JSON");
    }
  }

  /** purchases.subscriptions.acknowledge (Play Billing has no v2 equivalent). Never throws. */
  async acknowledge(productId: string, purchaseToken: string, now: number): Promise<AckOutcome> {
    const url = `${this.cfg.apiBase}/androidpublisher/v3/applications/${encodeURIComponent(this.cfg.packageName)}/purchases/subscriptions/${encodeURIComponent(productId)}/tokens/${encodeURIComponent(purchaseToken)}:acknowledge`;
    let res: Response;
    try {
      res = await this.fetchFn(url, {
        method: "POST",
        headers: { authorization: `Bearer ${await this.auth.token(now)}`, "content-type": "application/json" },
        body: "{}",
        signal: deadline(),
      });
    } catch {
      return "retry";
    }
    await res.body?.cancel().catch(() => {});
    if (res.ok) return "done";
    if (res.status === 401) this.auth.clear();
    if (res.status === 401 || res.status === 408 || res.status === 409 || res.status === 429 || res.status >= 500) return "retry";
    return "done";
  }
}

type BestItem = { tier: Tier; expiry: number; productId: string; autoRenew: boolean };

/** The entitling line item: the highest recognised tier whose own expiryTime is in the future. */
function bestLineItem(sub: PlaySubscription, productTiers: Record<string, Tier>, now: number): BestItem | null {
  if (!sub.subscriptionState || !ENTITLED_STATES.has(sub.subscriptionState)) return null;
  // A test purchase costs nothing: it entitles nobody, on registration and on every reconcile.
  if (sub.testPurchase !== undefined && sub.testPurchase !== null) return null;
  let best: BestItem | null = null;
  for (const item of sub.lineItems ?? []) {
    const tier = item.productId !== undefined ? productTiers[item.productId] : undefined;
    const expiry = item.expiryTime !== undefined ? Date.parse(item.expiryTime) : NaN;
    if (!tier || !Number.isFinite(expiry) || expiry <= now) continue;
    if (!best || TIER_RANK[tier] > TIER_RANK[best.tier] || (tier === best.tier && expiry > best.expiry)) {
      best = { tier, expiry, productId: item.productId!, autoRenew: item.autoRenewingPlan?.autoRenewEnabled === true };
    }
  }
  return best;
}

/**
 * The highest recognised tier among line items whose own expiryTime is in the future; its expiry comes
 * from that same item, never from another one. Not entitled outside ACTIVE, IN_GRACE_PERIOD, CANCELED.
 */
export function mapPlayStatus(sub: PlaySubscription, productTiers: Record<string, Tier>, now: number): EntitlementStatus {
  const best = bestLineItem(sub, productTiers, now);
  if (!best) return { tier: "push", subExpiresAt: 0, revoked: false, verifiedAt: now };
  // In billing grace Play reports the grace end as the item's expiry: access continues, no new period.
  const grace = sub.subscriptionState === "SUBSCRIPTION_STATE_IN_GRACE_PERIOD";
  return { tier: best.tier, subExpiresAt: best.expiry, revoked: false, verifiedAt: now, autoRenew: best.autoRenew, ...(grace ? {} : { periodEnd: best.expiry }) };
}

/**
 * The subscription id to acknowledge, when Play says the purchase still awaits acknowledgement and a
 * line item entitles (a pending payment cannot be acknowledged); otherwise null.
 */
export function playAckProduct(sub: PlaySubscription, productTiers: Record<string, Tier>, now: number): string | null {
  if (sub.acknowledgementState !== ACK_PENDING) return null;
  return bestLineItem(sub, productTiers, now)?.productId ?? null;
}

export async function hashToken(token: string): Promise<string> {
  return b64u(await sha256(utf8(token)));
}

/**
 * Finds the root of the token's lineage. Walks linkedPurchaseToken through Play, stopping at the first
 * token already known (its root wins). More than MAX_LINEAGE_HOPS unknown predecessors: refuse (fail closed).
 * A predecessor Play no longer knows (dropped 60 days after expiry) becomes the root at that hop.
 * This only reads: `commitLineage` writes the aliases, once the registration is otherwise accepted.
 */
export type Lineage = {
  /** The root as far as the walk knows; a concurrent first registration may still set another. */
  root: string;
  /** Token hash to predecessor hash for the presented token and every predecessor walked. */
  links: [string, string | null][];
  /** The hashes that have no alias yet, newest first. */
  unknown: string[];
};

export async function resolveLineage(token: string, sub: PlaySubscription, api: PlayApi, store: Pick<GatewayStore, "getAlias">, now: number): Promise<Lineage> {
  const h = await hashToken(token);
  const links: [string, string | null][] = [[h, sub.linkedPurchaseToken ? await hashToken(sub.linkedPurchaseToken) : null]];
  const known = await store.getAlias(h);
  if (known) return { root: known, links, unknown: [] };
  const chain = [h];
  let cur = sub;
  let root: string;
  let hops = 0;
  for (;;) {
    const linked = cur.linkedPurchaseToken;
    if (!linked) {
      root = chain[chain.length - 1]!;
      break;
    }
    const lh = await hashToken(linked);
    const k = await store.getAlias(lh);
    if (k) {
      root = k;
      break;
    }
    if (++hops > MAX_LINEAGE_HOPS) {
      throw new GatewayError("lineage_unresolved", `purchase-token lineage has more than ${MAX_LINEAGE_HOPS} unknown predecessors`);
    }
    chain.push(lh);
    const prev = await api.get(linked, now);
    if (!prev) {
      root = lh;
      break;
    }
    links.push([lh, prev.linkedPurchaseToken ? await hashToken(prev.linkedPurchaseToken) : null]);
    cur = prev;
  }
  return { root, links, unknown: chain };
}

/** Writes the aliases oldest first, set only if absent; a root stored by a concurrent writer is adopted. */
export async function commitLineage(l: Lineage, store: Pick<GatewayStore, "setAlias">): Promise<string> {
  let root = l.root;
  for (const x of [...l.unknown].reverse()) root = await store.setAlias(x, root);
  return root;
}
