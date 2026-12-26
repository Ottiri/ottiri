// The Push Gateway core: routing, registration, access, push, and App Store Server Notifications.
// Web-standard APIs only; adapters supply the store, the config and (in tests) the clock.

import { codeHash, MAX_GRANTS, type OwnerFailure, type RingAccess } from "./access.ts";
import { ACCESS_CONTEXT, type AccessRequest, parseAccessBody } from "./access-request.ts";
import { addressBucket } from "../../relay/src/pair.ts";
import { AppStoreApi, JwsError, verifyNotification, verifySignedTransaction } from "./appstore.ts";
import { type AckObligation, type NewAck, nextAttempt } from "./ack.ts";
import { ApnsSender, type SendResult } from "./apns.ts";
import { destinationHash, openBlob, openPlayToken, sealBlob, sealPlayToken } from "./blob.ts";
import { type Config, EXPIRED_REFRESH_WINDOW_MS, type Grant } from "./config.ts";
import { signEntitlement, type Tier, verifyEntitlement } from "./entitlement.ts";
import { GatewayError, errorResponse } from "./errors.ts";
import { FcmSender } from "./fcm.ts";
import { GoogleAuth } from "./google-oauth.ts";
import { claimsMembership, effectivePin, type MembershipResult, type Pin, pinLists, type SignerRole } from "./pin.ts";
import { commitLineage, mapPlayStatus, PlayApi, playAckProduct, resolveLineage } from "./play.ts";
import { nextUtcMidnight, utcDay } from "./quota.ts";
import {
  decideRegister,
  type EntitlementRecord,
  hostedUntil,
  isEntitled,
  notificationApplied,
  PHONE_GRANT,
  type Phone,
  playRelation,
  refKind,
  type RegisterReq,
  type RegisterResult,
  rfc3339Nanos,
  RING_GRANT,
  type StoreState,
} from "./record.ts";
import { type Envelope, MAX_REGISTER_BODY, parseRegisterBody, type RegisterEnvelope, verifyRegisterSignature, verifySignature, withinWindow } from "./request.ts";
import type { EntitlementStatus, GatewayStore, PlaySource, StatusUpdate } from "./store.ts";
import { b64u, concat, fromUtf8 } from "./b64.ts";

/** A routing pass (the `oet1` token the Hosted Relay checks) lasts at most this long (ADR-0010). */
export const TOKEN_LIFETIME_MS = 7 * 24 * 3600 * 1000;
export const BLOB_LIFETIME_MS = 30 * 24 * 3600 * 1000;
/** What `entitledUntil` says for a grant for life: a real date for clients that need a number. It moves on with every registration. */
export const LIFE_SHOWN_MS = 3650 * 24 * 3600 * 1000;
export const MAX_SEALED_PAYLOAD = 3072;
export const MAX_COLLAPSE_ID_BYTES = 64;
const MAX_BODY_BYTES = 64 * 1024;
const RECONCILE_LEASE_MS = 30_000;
const NOTIFICATION_DEDUPE_MS = 30 * 24 * 3600 * 1000;
const NOTIFICATION_PROCESSING_MS = 60_000;
/** One acknowledgement attempt per token at a time: longer than the OAuth and Play deadlines together. */
const ACK_LEASE_MS = 60_000;
/** Owed acknowledgements one scheduler run takes on. */
const ACK_BATCH = 25;
const newOwner = () => b64u(crypto.getRandomValues(new Uint8Array(12)));
const B64U_RE = /^[A-Za-z0-9_-]+$/;
const TIER_RANK: Record<Tier, number> = { push: 1, hosted: 2 };
const sec = (ms: number) => Math.floor(ms / 1000);

const OWNER_REFUSALS: Record<OwnerFailure, string> = {
  not_owner: "only the owner Ring manages grants",
  grant_unknown: "no such grant",
  grant_conflict: "the grant exists with other content, or is not in a state that allows this",
  too_many_grants: `the book holds ${MAX_GRANTS} grants; delete some first`,
};

/** What the grant book says about a Ring, or that it cannot be read now. */
type Book = RingAccess | null | "down";
const bookBusy = () => new GatewayError("storage_busy", "the list of grants cannot be read now; retry");

/** After this many seconds a client over GatewayOptions.limit may try again: the limit's period. */
export const RATE_PERIOD_S = 60;
/**
 * The routes under GatewayOptions.limit, and the count each one adds to. /v1/push is not among them:
 * every Ring's pushes reach it from the Relay, so they would share one address and one count. A push
 * without a blob that opens is refused before anything stored is read.
 */
const LIMITED: Record<string, string> = { "POST /v2/register": "ring", "POST /v2/access": "ring", "POST /v1/notify/appstore": "notify" };

/** What a registration found before the chain is looked at, and how it is applied once membership holds. */
type Plan = (pin: Pin) => Promise<Issue>;

/** What a registration may issue. */
type Issue = {
  /** This phone's own entitlement; absent for a `hosted` proof, which entitles no phone. */
  own?: { ref: string; tier: Tier; until: number; record: EntitlementRecord };
  /** The ref that gives this Ring Hosted time, and until when. */
  hosted: { ref: string; until: number } | null;
  subscription?: { expiresAt: number; autoRenew: boolean };
  ack?: NewAck;
};

export type GatewayOptions = {
  config: Config;
  store: GatewayStore;
  /** The clock; test entries read it from a request header. Defaults to Date.now(). */
  now?: (req: Request) => number;
  /** The clock outside a request (the acknowledgement scheduler). Defaults to Date.now(). */
  tick?: () => number;
  fetch?: typeof fetch;
  /**
   * Whether one more request may be answered under `key` (a count and the client's address, an IPv6
   * one by its /64). Asked before the body is read. Absent: no limit. The address is CF-Connecting-IP,
   * which only Cloudflare vouches for, so only the Workers adapter passes this.
   */
  limit?: (key: string) => Promise<boolean>;
  /**
   * TEST ONLY (the test entries set it; production entries never do): called before the issuance
   * boundary of a registration and before the send boundary of a push, so a test can commit a change
   * exactly there.
   */
  hold?: (req: Request, point: "issue" | "send") => Promise<void>;
};

export type Gateway = {
  fetch(req: Request): Promise<Response>;
  /**
   * The acknowledgement scheduler's step: retries the owed Play acknowledgements due at `now`. Each
   * attempt reads `tick` (default: the gateway's own clock) again for its lease and its next retry.
   * Returns how many it took on.
   */
  runDueAcks(now: number, tick?: () => number): Promise<number>;
};

export function createGateway(opts: GatewayOptions): Gateway {
  const cfg = opts.config;
  const store = opts.store;
  const fetchFn: typeof fetch = opts.fetch ?? ((input, init) => fetch(input, init));
  const clock = opts.now ?? (() => Date.now());
  const plainTick = opts.tick ?? (() => Date.now());

  const appleApi = cfg.apple ? new AppStoreApi(cfg.apple, fetchFn) : null;
  const apns = cfg.apns ? new ApnsSender(cfg.apns, fetchFn) : null;
  const play = cfg.play
    ? new PlayApi(cfg.play, new GoogleAuth(cfg.play.serviceAccount, "https://www.googleapis.com/auth/androidpublisher", fetchFn), fetchFn)
    : null;
  const fcm = cfg.fcm
    ? new FcmSender(cfg.fcm, new GoogleAuth(cfg.fcm.serviceAccount, "https://www.googleapis.com/auth/firebase.messaging", fetchFn), fetchFn)
    : null;

  function need<T>(v: T | null, what: string): T {
    if (!v) throw new GatewayError("not_configured", `${what} is not configured on this gateway`);
    return v;
  }

  /** A grant that has not ended, or undefined. Read from the configuration on every use. */
  const active = (g: Grant | undefined, now: number): Grant | undefined => (g && g.expiresAt > now ? g : undefined);

  const better = (a: Grant, b: Grant) => TIER_RANK[a.tier] > TIER_RANK[b.tier] || (a.tier === b.tier && a.expiresAt > b.expiresAt);
  /**
   * The Ring's grant at `now`: the better active one of GRANTS and the grant book (hosted over push,
   * then the later end). `book` is what the store said last; every use reads it again, so a revoked
   * grant ends everything but a pass already issued. When the book cannot be read, a configured grant
   * counts alone, and without one the answer is storage_busy, never that there is no grant.
   */
  function ringGrant(ringId: string, book: Book, now: number): Grant | undefined {
    const configured = active(cfg.grants.rings.get(ringId), now);
    if (book === "down") {
      if (!configured) throw bookBusy();
      return configured;
    }
    const own = active(book ? { tier: "hosted", expiresAt: book.endsAt === null ? Infinity : book.endsAt * 1000 } : undefined, now);
    return configured && own ? (better(own, configured) ? own : configured) : (own ?? configured);
  }

  async function readBook(ringId: string): Promise<Book> {
    try {
      return await store.ringAccess(ringId);
    } catch (e) {
      console.error("push gateway: the grant book cannot be read", e instanceof Error ? e.name : typeof e);
      return "down";
    }
  }

  /** A change of the book: a storage failure is storage_busy, so that the client sends it again. */
  async function changeBook<T>(change: Promise<T>): Promise<T> {
    try {
      return await change;
    } catch (e) {
      if (e instanceof GatewayError) throw e;
      console.error("push gateway: the grant book cannot be changed", e instanceof Error ? e.name : typeof e);
      throw bookBusy();
    }
  }

  /** Reads the authoritative store status of a purchase. */
  async function reconcile(ref: string, b: StoreState, now: number): Promise<StatusUpdate> {
    return (await reconcileDetail(ref, b, now)).status;
  }

  /** `reconcile`, plus, on Android, the stored newest token's acknowledgement when Play says it is owed. */
  async function reconcileDetail(ref: string, b: StoreState, now: number): Promise<{ status: StatusUpdate; ack?: NewAck }> {
    if (ref.startsWith("ios:")) {
      return { status: await need(appleApi, "App Store").status(ref.slice(4), b.storeEnv ?? "Production", now) };
    }
    const lapsed: EntitlementStatus = { tier: b.tier, subExpiresAt: 0, revoked: false, verifiedAt: now };
    const token = b.play ? await openPlayToken(cfg.sealKeys, b.play.sealed) : null;
    if (!token) return { status: lapsed };
    const sub = await need(play, "Google Play").get(token, now);
    if (!sub) return { status: lapsed };
    const productId = playAckProduct(sub, cfg.productTiers, now);
    return {
      status: mapPlayStatus(sub, cfg.productTiers, now),
      ...(productId !== null ? { ack: { hash: b.play!.newest, ref, sealed: b.play!.sealed, productId } } : {}),
    };
  }

  /**
   * One acknowledgement attempt for an owed token, serialized per token by a lease:
   * a concurrent attempt for the same token is skipped and leaves the record to the holder. The outcome
   * applies only to the record version attempted. A failure is rescheduled with backoff (ack.ts), until
   * ACK_GIVE_UP_MS. The clock is read when the lease is taken, for the call, and again for the next
   * retry, so a lease is never taken already expired. Never throws.
   */
  async function attemptAck(ob: AckObligation, tick: () => number): Promise<void> {
    if (!play) return;
    const lease = `ack:${ob.hash}`;
    const owner = newOwner();
    try {
      if (!(await store.claim(lease, owner, tick(), ACK_LEASE_MS))) return;
    } catch {
      return;
    }
    try {
      const token = await openPlayToken(cfg.sealKeys, ob.sealed);
      const outcome = token ? await play.acknowledge(ob.productId, token, tick()) : "done";
      if (outcome === "done") {
        await store.settleAck(ob.hash, ob.v, { done: true });
      } else {
        const at = nextAttempt(ob, ob.attempts + 1, tick(), cfg.ackRetryBaseMs);
        await store.settleAck(ob.hash, ob.v, at === null ? { done: true } : { done: false, nextAt: at });
      }
    } catch {
      // Storage failed: the record stays due, and the scheduler or Play's own state brings it back.
    } finally {
      await store.release(lease, owner).catch(() => {});
    }
  }

  /**
   * Records that Play reports `ack` unacknowledged (the record is kept per token, so a replacement token
   * never drops an older one) and tries it at once. Once the record is stored, a failed attempt never
   * fails the request: the scheduler retries it. If the record cannot be stored, only a successful
   * acknowledgement lets the request succeed; otherwise it fails with 503 storage_busy, so that the
   * app does not finish the purchase and registers it again.
   */
  async function owe(ack: NewAck, tick: () => number): Promise<void> {
    let ob: AckObligation;
    try {
      ob = await store.addAck(ack, tick());
    } catch {
      const token = await openPlayToken(cfg.sealKeys, ack.sealed);
      const outcome = token && play ? await play.acknowledge(ack.productId, token, tick()) : "done";
      if (outcome === "done") return;
      throw new GatewayError("storage_busy", "the purchase could not be acknowledged, nor its acknowledgement recorded; retry");
    }
    await attemptAck(ob, tick);
  }

  async function runDueAcks(now: number, tick: () => number = plainTick): Promise<number> {
    const due = await store.dueAcks(now, ACK_BATCH);
    for (const ob of due) await attemptAck(ob, tick);
    return due.length;
  }

  const inactive = (message = "the store reports no active Subscription for this purchase") => new GatewayError("subscription_inactive", message);
  const notCredited = () => new GatewayError("ring_not_credited", "this entitlement gives this Ring no Hosted time now");

  function membershipError(m: Extract<MembershipResult, { ok: false }>, role: SignerRole = "mobile"): GatewayError {
    const pinned = m.pinned ? { pinned: m.pinned } : {};
    switch (m.code) {
      case "roster_invalid":
        return new GatewayError("roster_invalid", `the Roster chain was refused: ${m.detail ?? "invalid"}`);
      case "roster_stale":
        return new GatewayError("roster_stale", "the gateway has seen a newer Roster of this Ring; send the current chain", pinned);
      case "roster_conflict":
        return new GatewayError("roster_conflict", "this chain does not contain the Roster version the gateway holds for this Ring", pinned);
      case "ring_mismatch":
        return new GatewayError("ring_mismatch", "the Roster chain belongs to another Ring");
      case "not_a_member":
        return new GatewayError("not_a_member", `signKey is not a ${role === "mobile" ? "phone" : "Desktop"} of this Ring's current Roster`);
      case "busy":
        return new GatewayError("storage_busy", "storage contention; retry");
    }
  }

  /** The record a registration was applied to, or the refusal it ended in. */
  function accepted(r: RegisterResult): Extract<RegisterResult, { ok: true }> {
    if (r.ok) return r;
    if (r.reason === "superseded") {
      return fail(new GatewayError("registration_superseded", "a newer registration of this phone is stored; register again with a current `at`"));
    }
    // A newer stored status (an App Store refund notification, say) is not entitled.
    return fail(inactive("the Subscription is not active"));
  }
  function fail(e: GatewayError): never {
    throw e;
  }

  /**
   * Keeps a status a refused request read from the store, for a purchase the gateway already holds:
   * the write a refused registration makes. Status ordering holds whatever the stored state is. A
   * refund read now must be stored even when the record is already expired or revoked, or a slower
   * request that read "active" earlier would write afterwards and win. The store drops it if it is
   * older than what it has. A purchase the gateway has never seen still creates nothing.
   */
  async function keepStatus(ref: string, status: StatusUpdate): Promise<void> {
    await store.updateStatus(ref, status);
  }

  function storeReq(e: RegisterEnvelope, s: NonNullable<RegisterReq["store"]>, phone: Phone | undefined, credit: RegisterReq["credit"]): RegisterReq {
    return { kind: "store", ringId: e.request.ringId, signKey: e.signKey, store: s, ...(phone ? { phone } : {}), credit };
  }

  function storeIssue(ref: string, r: RegisterResult): Issue {
    const ok = accepted(r);
    const st = ok.record.store!;
    return {
      own: { ref, tier: st.tier, until: st.subExpiresAt, record: ok.record },
      hosted: ok.hosted ? { ref, until: st.subExpiresAt } : null,
      // Both from the one stored status that won, never mixed with this request's own read.
      subscription: { expiresAt: sec(st.subExpiresAt), autoRenew: st.autoRenew ?? false },
    };
  }

  /**
   * A grant: GRANTS must list this phone's key, or GRANTS or the grant book this Ring. With both, the better active one is the
   * phone's entitlement: hosted over push, then the later end.
   */
  async function planGrant(e: RegisterEnvelope, now: number, phone: Phone | undefined): Promise<Plan> {
    const { ringId } = e.request;
    // Before the book: only a chain that claims this phone is told whether the Ring has a grant.
    const lie = claimsMembership(ringId, e.signKey, "mobile", e.rosters);
    if (lie) throw membershipError(lie);
    const own = active(cfg.grants.phones.get(e.signKey), now);
    const book = await readBook(ringId);
    // Without the book, a configured grant of the phone or of the Ring is enough.
    const ring = book === "down" && own ? active(cfg.grants.rings.get(ringId), now) : ringGrant(ringId, book, now);
    if (!ring && !own) throw inactive("no grant lists this Ring or this phone");
    return async (pin) => {
      const byPhone = !!own && (!ring || better(own, ring));
      const grant = byPhone ? own! : ring!;
      const ref = byPhone ? PHONE_GRANT + e.signKey : RING_GRANT + ringId;
      const ringHosted = ring?.tier === "hosted";
      const r = accepted(
        await store.register(
          ref,
          {
            kind: byPhone ? "phone" : "ring",
            ringId,
            signKey: e.signKey,
            grant,
            ...(phone ? { phone } : {}),
            mobiles: pin.mobiles,
            pin: { seq: pin.seq, version: pin.version, hash: pin.hash },
            // A phone grant's Hosted time is not spent on a Ring that has its own Hosted grant.
            credit: byPhone && ringHosted ? "none" : "first",
          },
          now,
        ),
      );
      const hosted = r.hosted ? { ref, until: grant.expiresAt } : ringHosted ? { ref: RING_GRANT + ringId, until: ring!.expiresAt } : null;
      return { own: { ref, tier: grant.tier, until: grant.expiresAt, record: r.record }, hosted };
    };
  }

  async function planAppStore(e: RegisterEnvelope, signedTransaction: string, now: number, phone: Phone | undefined): Promise<Plan> {
    if (e.request.platform !== "ios") throw new GatewayError("platform_mismatch", "an App Store purchase registers iOS phones only");
    const apple = need(cfg.apple ?? null, "App Store");
    const api = need(appleApi, "App Store");
    let tx;
    try {
      tx = await verifySignedTransaction(signedTransaction, apple, now);
    } catch (err) {
      if (err instanceof JwsError) throw new GatewayError("proof_invalid", `App Store proof refused: ${err.message}`);
      throw err;
    }
    const ref = `ios:${tx.originalTransactionId}`;
    const status = await api.status(tx.originalTransactionId, tx.environment, now);
    if (!isEntitled(status, now)) {
      await keepStatus(ref, status);
      throw inactive();
    }
    return async () => storeIssue(ref, await store.register(ref, storeReq(e, { status, platform: "ios", storeEnv: tx.environment }, phone, "first"), now));
  }

  async function planPlay(e: RegisterEnvelope, presented: string, now: number, phone: Phone | undefined): Promise<Plan> {
    if (e.request.platform !== "android") throw new GatewayError("platform_mismatch", "a Play purchase registers Android phones only");
    const api = need(play, "Google Play");
    const sub = await api.get(presented, now);
    if (!sub) throw new GatewayError("proof_invalid", "Google Play does not know this purchase token");
    const status: EntitlementStatus = mapPlayStatus(sub, cfg.productTiers, now);
    // Reads only: the aliases are written once the registration is otherwise accepted.
    const lineage = await resolveLineage(presented, sub, api, store, now);
    const startNs = rfc3339Nanos(sub.startTime);
    const source: PlaySource = {
      hash: lineage.links[0]![0],
      sealed: await sealPlayToken(cfg.sealKeys, presented),
      ...(startNs !== undefined ? { startNs } : {}),
      links: lineage.links,
    };
    const seen = `play:${lineage.root}`;
    const existing = (await store.getRecord(seen))?.store;
    // An older token of the lineage: neither its status nor the token is used; the stored newest token is.
    let obsolete = !!existing && playRelation(existing.play, source) === "older";
    let newest = obsolete ? await reconcileDetail(seen, existing!, now) : undefined;
    if (newest ? !isEntitled(newest.status, now) : !isEntitled(status, now)) {
      await keepStatus(seen, newest ? newest.status : { ...status, play: source });
      throw inactive();
    }
    return async () => {
      const ref = `play:${await commitLineage(lineage, store)}`;
      const reg = (st: StatusUpdate) => store.register(ref, storeReq(e, { status: st, platform: "android" }, phone, "first"), now);
      let r = await reg(newest ? newest.status : { ...status, play: source });
      if (!r.ok && r.reason === "obsolete") {
        // A newer token of the lineage was stored meanwhile.
        obsolete = true;
        newest = await reconcileDetail(ref, r.record.store!, now);
        r = await reg(newest.status);
      }
      // The presented token, when Play says it awaits acknowledgement (its own state, not the newest's).
      const product = obsolete ? null : playAckProduct(sub, cfg.productTiers, now);
      const ack: NewAck | undefined = obsolete ? newest?.ack : product !== null ? { hash: source.hash, ref, sealed: source.sealed, productId: product } : undefined;
      return { ...storeIssue(ref, r), ...(ack ? { ack } : {}) };
    };
  }

  /**
   * `proof.type: "hosted"`: the Ring's routing pass renews itself. Any phone of the Ring may present the
   * Ring's current or recently expired pass. The gateway reconciles the entitlement the pass names and
   * issues a new pass only for the Ring that entitlement credits. It entitles no phone: no push blob,
   * no phone entry, and never a credit for another Ring.
   */
  async function planHosted(e: RegisterEnvelope, token: string, now: number, tick: () => number): Promise<Plan> {
    const { ringId } = e.request;
    const v = await verifyEntitlement(token, ringId, now, cfg.verifyKeys, { ignoreExpiry: true });
    if (!v.ok) {
      if (v.code === "ring_mismatch") throw new GatewayError("ring_mismatch", "the routing pass belongs to another Ring");
      throw new GatewayError("proof_invalid", `routing pass refused: ${v.code}`);
    }
    // A fresh clock reading: a slow request must not stretch the window.
    if (tick() >= v.claims.expiresAt * 1000 + EXPIRED_REFRESH_WINDOW_MS) {
      throw new GatewayError("proof_invalid", "routing pass refused: expired more than 30 days ago; register with the phone's own entitlement");
    }
    if (v.claims.tier !== "hosted") throw new GatewayError("proof_invalid", "routing pass refused: wrong_tier");
    const ref = v.claims.purchaseRef;
    const kind = refKind(ref);
    if (kind === "ring" || kind === "phone") {
      const key = ref.slice(kind === "ring" ? RING_GRANT.length : PHONE_GRANT.length);
      const g = kind === "ring" ? ringGrant(key, await readBook(key), now) : active(cfg.grants.phones.get(key), now);
      if (!g || g.tier !== "hosted") throw inactive("the grant has ended");
      if (kind === "ring" ? key !== ringId : (await store.getRecord(ref))?.credits[0]?.ringId !== ringId) throw notCredited();
      return async () => ({ hosted: { ref, until: g.expiresAt } });
    }
    if (kind !== "store") throw new GatewayError("proof_invalid", "routing pass refused: malformed");
    const rec = await store.getRecord(ref);
    if (!rec?.store) throw inactive();
    const fresh = await reconcileDetail(ref, rec.store, now);
    if (!isEntitled(fresh.status, now)) {
      await keepStatus(ref, fresh.status);
      throw inactive();
    }
    if (fresh.status.tier !== "hosted") {
      await keepStatus(ref, fresh.status);
      throw inactive("the Subscription has no Hosted time");
    }
    const req = storeReq(e, { status: fresh.status, platform: rec.store.platform }, undefined, "same");
    // Read-only first: a Ring this purchase does not credit is refused before any chain work.
    if (!accepted(decideRegister(rec, req, now).result).hosted) {
      await keepStatus(ref, fresh.status);
      throw notCredited();
    }
    return async () => {
      const r = accepted(await store.register(ref, req, now));
      if (!r.hosted) throw notCredited();
      return { hosted: { ref, until: r.record.store!.subExpiresAt }, ...(fresh.ack ? { ack: fresh.ack } : {}) };
    };
  }

  /**
   * POST /v2/register. The checks run cheapest first, and a request without entitlement fails before
   * any chain work and writes nothing: (1) `at`, (2) the signature, (3) the entitlement that needs no
   * chain (GRANTS, the grant book, or the store's answer), (4) membership against the Ring's pin, (5) the record.
   * `now` is read after the body arrived; `tick` reads the clock again where a later decision needs it.
   */
  async function register(req: Request, e: RegisterEnvelope, now: number, tick: () => number): Promise<Response> {
    const q = e.request;
    const expired = () => new GatewayError("request_expired", "request.at is not within 5 minutes of the gateway's clock");
    if (!withinWindow(q.at, now)) throw expired();
    if (!(await verifyRegisterSignature(e))) throw new GatewayError("signature_invalid", "the request is not signed by signKey");

    const apnsEnv = q.platform === "ios" ? (q.apnsEnv ?? "production") : undefined;
    // A destination only for a proof that entitles this phone; a routing pass does not.
    const phone: Phone | undefined =
      q.deviceToken !== undefined && q.proof.type !== "hosted" ? { tokenHash: await destinationHash(q.platform, apnsEnv, q.deviceToken), at: q.at } : undefined;

    let plan: Plan;
    switch (q.proof.type) {
      case "grant":
        plan = await planGrant(e, now, phone);
        break;
      case "appstore":
        plan = await planAppStore(e, q.proof.signedTransaction, now, phone);
        break;
      case "play":
        plan = await planPlay(e, q.proof.purchaseToken, now, phone);
        break;
      case "hosted":
        plan = await planHosted(e, q.proof.token, now, tick);
        break;
    }

    const anchor = cfg.anchors.get(q.ringId) ?? null;
    const m = await store.verifyMembership(q.ringId, e.signKey, "mobile", e.rosters, anchor);
    if (!m.ok) throw membershipError(m);

    const issue = await plan(m.pin);
    if (issue.ack) await owe(issue.ack, tick);

    if (opts.hold) await opts.hold(req, "issue");
    // The issuance boundary. The time is read now, after the store and provider calls, and everything
    // that is issued comes from what is stored now, not from what this request saw earlier: a refund,
    // a downgrade, a shorter entitlement, a newer destination, an eviction or a removal that was
    // committed meanwhile wins. Nothing is signed before these reads.
    // The stored state first, the clock after it: nothing that ends while these reads run is issued.
    const pinNow = effectivePin(await store.getPin(q.ringId), anchor);
    const ownRecord = issue.own ? await store.getRecord(issue.own.ref) : null;
    const hostedRef = issue.hosted?.ref;
    const hostedKind = hostedRef !== undefined ? refKind(hostedRef) : null;
    const hostedRecord = hostedRef === undefined || hostedKind === "ring" ? null : hostedRef === issue.own?.ref ? ownRecord : await store.getRecord(hostedRef);
    const byRing = hostedKind === "ring" || (issue.own && refKind(issue.own.ref) === "ring");
    const book = byRing ? await readBook(q.ringId) : null;
    const issued = tick();
    /** The Ring's grant as it is now, not as the plan saw it. */
    const ringNow = byRing ? ringGrant(q.ringId, book, issued) : undefined;
    if (!withinWindow(q.at, issued)) throw expired();
    if (!pinNow || !pinLists(pinNow, "mobile", e.signKey)) throw membershipError({ ok: false, code: "not_a_member" });

    /** The phone's own entitlement as stored now (store refs) or as configured now (grants). */
    let own: { ref: string; tier: Tier; until: number; record: EntitlementRecord | null; subscription?: { expiresAt: number; autoRenew: boolean } } | null = null;
    if (issue.own) {
      const ref = issue.own.ref;
      if (refKind(ref) === "store") {
        const st = ownRecord?.store;
        if (!st || !isEntitled(st, issued)) throw inactive("the Subscription is not active");
        own = { ref, tier: st.tier, until: st.subExpiresAt, record: ownRecord, subscription: { expiresAt: sec(st.subExpiresAt), autoRenew: st.autoRenew ?? false } };
      } else if (refKind(ref) === "ring") {
        if (!ringNow) throw inactive("the grant has ended");
        own = { ref, tier: ringNow.tier, until: ringNow.expiresAt, record: ownRecord };
      } else {
        if (issue.own.until <= issued) throw inactive("the grant has ended");
        own = { ref, tier: issue.own.tier, until: issue.own.until, record: ownRecord };
      }
    }
    /** Until when the ref that was to give this Ring Hosted time still does, by the stored state. */
    let hostedEnd: number | null = null;
    if (issue.hosted) {
      if (hostedKind === "store") {
        if (!own && (!hostedRecord?.store || !isEntitled(hostedRecord.store, issued))) throw inactive("the Subscription is not active");
        hostedEnd = hostedUntil(hostedRecord, q.ringId, issued);
      } else if (hostedKind === "phone") {
        hostedEnd = hostedRecord?.credits[0]?.ringId === q.ringId && issue.hosted.until > issued ? issue.hosted.until : null;
      } else {
        hostedEnd = ringNow?.tier === "hosted" ? ringNow.expiresAt : null;
      }
    }
    if (!own && hostedKind === "ring" && hostedEnd === null) throw inactive("the grant has ended");
    if (!own && hostedEnd === null) throw notCredited();
    if (phone && own && own.record?.phones[e.signKey]?.tokenHash !== phone.tokenHash) accepted({ ok: false, reason: "superseded", record: own.record ?? { phones: {}, credits: [] } });

    const passExpiresAt = hostedEnd !== null ? sec(Math.min(hostedEnd, issued + TOKEN_LIFETIME_MS)) : 0;
    const hosted =
      hostedEnd !== null && passExpiresAt > sec(issued)
        ? {
            ringId: q.ringId,
            token: await signEntitlement(cfg.signer, { ringId: q.ringId, tier: "hosted", purchaseRef: issue.hosted!.ref, issuedAt: sec(issued), expiresAt: passExpiresAt }),
            expiresAt: passExpiresAt,
          }
        : null;
    if (!own) {
      if (!hosted) throw notCredited();
      return Response.json({ hosted });
    }
    const blobExpiresAt = sec(Math.min(own.until, issued + BLOB_LIFETIME_MS));
    const pushBlob =
      phone && q.deviceToken !== undefined
        ? await sealBlob(cfg.sealKeys, {
            ref: own.ref,
            signKey: e.signKey,
            tokenHash: phone.tokenHash,
            deviceToken: q.deviceToken,
            platform: q.platform,
            ...(apnsEnv ? { apnsEnv } : {}),
            expiresAt: blobExpiresAt,
          })
        : undefined;
    return Response.json({
      ref: own.ref,
      tier: own.tier,
      entitledUntil: sec(own.until === Infinity ? issued + LIFE_SHOWN_MS : own.until),
      ...(own.until === Infinity ? { lifetime: true } : {}),
      ...(pushBlob !== undefined ? { pushBlob, pushBlobExpiresAt: blobExpiresAt } : {}),
      hosted,
      ...(own.subscription ? { subscription: own.subscription } : {}),
    });
  }

  /**
   * POST /v2/access (ACCESS.md). The order is that of `register`: the window, the signature, what the
   * chain says about itself, then what needs no verified chain (a Ring without access, a Ring that is
   * not the owner, a code nobody can enter), so that a request with nothing to win costs no chain work
   * and writes nothing; then membership, the change, and the issuance boundary.
   */
  async function access(req: Request, e: Envelope<AccessRequest>, now: number, tick: () => number): Promise<Response> {
    const { ringId, at, op } = e.request;
    const inWindow = (t: number) => {
      if (!withinWindow(at, t)) throw new GatewayError("request_expired", "request.at is not within 5 minutes of the gateway's clock");
    };
    inWindow(now);
    if (!(await verifySignature(ACCESS_CONTEXT, e))) throw new GatewayError("signature_invalid", "the request is not signed by signKey");
    const noAccess = () => new GatewayError("no_access", "this Ring has no access, or it has ended");
    const codeUnknown = () => new GatewayError("code_unknown", "no such access code");

    // Who only knows the Ring's id learns nothing about it: no stored state is read for a chain that
    // does not even claim this Desktop.
    const lie = claimsMembership(ringId, e.signKey, "desktop", e.rosters);
    if (lie) throw membershipError(lie, "desktop");
    const hostedGrant = (book: Book, t: number): Grant => {
      const g = ringGrant(ringId, book, t);
      if (g?.tier === "hosted") return g;
      throw book === "down" ? bookBusy() : noAccess();
    };

    const before = await readBook(ringId);
    /** Enters the code, or with `commit: false` only finds out whether it could be entered. */
    let redeem: ((commit: boolean) => Promise<void>) | null = null;
    switch (op.type) {
      case "pass":
        hostedGrant(before, now);
        break;
      case "redeem": {
        if (op.code === null) throw codeUnknown();
        const hash = codeHash(op.code);
        redeem = async (commit) => {
          if (hash === cfg.ownerCodeHash) {
            if (await changeBook(store.setOwner(ringId, at, commit))) return;
            throw new GatewayError("owner_changed", "another Ring became the owner after this request was signed; enter the code again");
          }
          const t = tick();
          const configured = active(cfg.grants.rings.get(ringId), t);
          const r = await changeBook(store.redeemCode({ ringId, codeHash: hash, notBefore: configured?.tier === "hosted" ? sec(configured.expiresAt) : null }, sec(t), commit));
          if (r.ok) return;
          if (r.code === "code_unknown") throw codeUnknown();
          if (r.code === "code_used") throw new GatewayError("code_used", "another Ring has used this access code");
          throw new GatewayError("already_lifetime", "this Ring already has access for life; the code is not used");
        };
        await redeem(false);
        break;
      }
      default:
        if (before === "down") throw bookBusy();
        if (!before?.owner) throw new GatewayError("not_owner", "only the owner Ring manages grants");
    }

    const anchor = cfg.anchors.get(ringId) ?? null;
    const m = await store.verifyMembership(ringId, e.signKey, "desktop", e.rosters, anchor);
    if (!m.ok) throw membershipError(m, "desktop");
    if (redeem) {
      inWindow(tick());
      await redeem(true);
    }

    if (opts.hold) await opts.hold(req, "issue");
    // The issuance boundary, as in `register`: the stored state first, the clock after it. A Desktop
    // removed meanwhile gets no pass and changes no grant; access that ended or was revoked gives no pass.
    const pinNow = effectivePin(await store.getPin(ringId), anchor);
    const book = await readBook(ringId);
    const issued = tick();
    inWindow(issued);
    if (!pinNow || !pinLists(pinNow, "desktop", e.signKey)) throw membershipError({ ok: false, code: "not_a_member" }, "desktop");

    if (op.type !== "pass" && op.type !== "redeem") {
      // The owner code must never be a grant's code too: the Ring that entered it would become the owner.
      if (op.type === "create" && codeHash(op.code) === cfg.ownerCodeHash) throw new GatewayError("grant_conflict", OWNER_REFUSALS.grant_conflict);
      const r = await changeBook(store.ownerOp(ringId, op, sec(issued)));
      if (!r.ok) throw new GatewayError(r.code, OWNER_REFUSALS[r.code]);
      return Response.json({ grants: r.grants });
    }
    const grant = hostedGrant(book, issued);
    const expiresAt = sec(Math.min(grant.expiresAt, issued + TOKEN_LIFETIME_MS));
    const token = await signEntitlement(cfg.signer, { ringId, tier: "hosted", purchaseRef: RING_GRANT + ringId, issuedAt: sec(issued), expiresAt });
    return Response.json({
      access: { owner: book !== "down" && book !== null && book.owner, endsAt: grant.expiresAt === Infinity ? null : sec(grant.expiresAt) },
      pass: { ringId, token, expiresAt },
    });
  }

  async function push(req: Request, body: Record<string, unknown>, now: number, tick: () => number): Promise<Response> {
    const { blob, sealedPayload, collapseId } = body;
    if (typeof blob !== "string") throw new GatewayError("bad_request", "blob is missing");
    if (typeof sealedPayload !== "string" || !B64U_RE.test(sealedPayload)) throw new GatewayError("bad_request", "sealedPayload must be base64url");
    if (sealedPayload.length > MAX_SEALED_PAYLOAD) throw new GatewayError("payload_too_large", `sealedPayload exceeds ${MAX_SEALED_PAYLOAD} characters`);
    if (collapseId !== undefined && (typeof collapseId !== "string" || collapseId === "" || new TextEncoder().encode(collapseId).length > MAX_COLLAPSE_ID_BYTES)) {
      throw new GatewayError("bad_request", `collapseId must be 1 to ${MAX_COLLAPSE_ID_BYTES} bytes`);
    }
    const claims = await openBlob(cfg.sealKeys, blob);
    const kind = claims ? refKind(claims.ref) : null;
    if (!claims || !kind) throw new GatewayError("blob_invalid", "the push blob does not open");
    const ref = claims.ref;

    /**
     * Whether this blob may push: the phone's entry still names this destination; a grant is still in
     * GRANTS or the grant book (read on every push) and, for a Ring grant, the phone is still in the Ring's pinned
     * Roster; a purchase is entitled; the blob has not expired. Everything stored is read first and
     * the clock after it, so nothing that ends while the reads run still passes. Returns whether a
     * purchase's status is too old to trust (never at the `final` check).
     */
    const authorize = async (clock: () => number, final: boolean): Promise<boolean> => {
      const rec = await store.getRecord(ref);
      const key = kind === "store" ? "" : ref.slice(kind === "ring" ? RING_GRANT.length : PHONE_GRANT.length);
      const pin = kind === "ring" ? effectivePin(await store.getPin(key), cfg.anchors.get(key) ?? null) : null;
      const book = kind === "ring" ? await readBook(key) : null;
      const at = clock();
      if (at >= claims.expiresAt * 1000) throw new GatewayError("blob_expired", "the push blob has expired; register again");
      if (!rec || rec.phones[claims.signKey]?.tokenHash !== claims.tokenHash) {
        throw new GatewayError("phone_not_registered", "this blob is not the phone's current registration; register again");
      }
      if (kind === "store") {
        const st = rec.store;
        if (!st || st.platform !== claims.platform) throw inactive("the Subscription is not active");
        const stale = at - st.verifiedAt >= cfg.reconcileIntervalMs;
        // A fresh status is authoritative enough to refuse early; a stale one is reconciled first.
        if ((final || !stale) && !isEntitled(st, at)) throw inactive("the Subscription is not active");
        return stale;
      }
      if (!(kind === "ring" ? ringGrant(key, book, at) : active(cfg.grants.phones.get(key), at))) throw inactive("the grant has ended");
      if (kind === "phone" && key !== claims.signKey) throw new GatewayError("blob_invalid", "the push blob does not open");
      if (kind === "ring" && (!pin || !pinLists(pin, "mobile", claims.signKey))) throw membershipError({ ok: false, code: "not_a_member" });
      return false;
    };
    const stale = await authorize(() => now, false);

    // The attempt is charged before any external call (store reconcile or provider send).
    const day = utcDay(now);
    const attemptId = b64u(crypto.getRandomValues(new Uint8Array(12)));
    const q = await store.consumeQuota(ref, day, { deliveries: cfg.quotaPerRefDay, attempts: cfg.attemptsPerRefDay }, attemptId);
    if (!q.ok) {
      const resetAt = Math.floor(nextUtcMidnight(now) / 1000);
      if (q.reason === "attempts") throw new GatewayError("attempts_exceeded", "this entitlement's daily push attempt budget is used up", { resetAt });
      throw new GatewayError("quota_exceeded", "this entitlement's daily push quota is used up", { resetAt });
    }
    let refunded = false;
    const refund = async () => {
      if (refunded) return;
      refunded = true;
      await store.refundQuota(ref, day, attemptId);
    };
    let result: SendResult;
    try {
      if (stale) await reconcileForPush(ref, now, tick);
      if (opts.hold) await opts.hold(req, "send");
      // The send boundary: the record and the pin are read again, and the clock after them. A reconcile
      // may have taken long enough for the blob or the entitlement to end, and the phone may have been
      // replaced, evicted or removed meanwhile. A refusal here refunds the delivery (below).
      await authorize(tick, true);
      const msg = { deviceToken: claims.deviceToken, sealedPayload, ...(collapseId !== undefined ? { collapseId: collapseId as string } : {}) };
      result =
        claims.platform === "ios"
          ? await need(apns, "APNs").send(msg, claims.apnsEnv ?? "production", now)
          : await need(fcm, "FCM").send(msg, now);
    } catch (e) {
      await refund();
      throw e;
    }
    if (result.ok) {
      await store.settleQuota(ref, day, attemptId);
      return Response.json({ delivered: true });
    }
    await refund();
    if (result.kind === "device_gone") throw new GatewayError("device_gone", `the device is no longer registered (${result.detail}); register again`);
    throw new GatewayError("provider_error", result.detail);
  }

  async function notifyAppStore(body: Record<string, unknown>, now: number, tick: () => number): Promise<Response> {
    const apple = need(cfg.apple ?? null, "App Store");
    if (typeof body.signedPayload !== "string") throw new GatewayError("bad_request", "signedPayload is missing");
    let n;
    try {
      n = await verifyNotification(body.signedPayload, apple, now);
    } catch (e) {
      if (e instanceof JwsError) throw new GatewayError("proof_invalid", `notification refused: ${e.message}`);
      throw e;
    }
    if (!n) return Response.json({ ok: true });
    const ref = `ios:${n.transaction.originalTransactionId}`;
    const uuid = n.notificationUUID;
    const done = (b: StoreState) => uuid !== undefined && notificationApplied(b, uuid, now);
    let b = (await store.getRecord(ref))?.store;
    if (!b) return Response.json({ ok: true });
    if (done(b)) return Response.json({ ok: true, duplicate: true });
    // A processing claim (short, recoverable once expired) is separate from the completed marker, which
    // is written in the same atomic store write as the status. Only a completed one is acknowledged.
    const processing = uuid !== undefined ? `assn:${uuid}` : null;
    const owner = newOwner();
    if (processing && !(await store.claim(processing, owner, tick(), NOTIFICATION_PROCESSING_MS))) {
      throw new GatewayError("notification_in_progress", "this notification is being processed; retry later");
    }
    try {
      b = (await store.getRecord(ref))?.store;
      if (!b) return Response.json({ ok: true });
      if (done(b)) return Response.json({ ok: true, duplicate: true });
      const type = n.notificationType;
      // The event's own time is the status version, so an older event never replaces a newer status.
      const eventAt = n.signedDate ?? now;
      // Applied directly only when it concerns the current (or a newer) period; otherwise ask Apple.
      const current = n.transaction.expiresDate !== undefined && n.transaction.expiresDate >= b.subExpiresAt;
      let update: StatusUpdate;
      if ((type === "REFUND" || type === "REVOKE") && current) {
        update = { tier: b.tier, subExpiresAt: b.subExpiresAt, revoked: true, verifiedAt: eventAt };
      } else if ((type === "EXPIRED" || type === "GRACE_PERIOD_EXPIRED" || (type === "DID_FAIL_TO_RENEW" && n.subtype !== "GRACE_PERIOD")) && current) {
        update = { tier: b.tier, subExpiresAt: Math.min(b.subExpiresAt, eventAt), revoked: false, verifiedAt: eventAt };
      } else {
        update = await reconcile(ref, b, now);
      }
      await store.updateStatus(ref, update, uuid !== undefined ? { uuid, expiresAt: now + NOTIFICATION_DEDUPE_MS, now } : undefined);
      return Response.json({ ok: true });
    } finally {
      if (processing) await store.release(processing, owner);
    }
  }

  /**
   * Single-flight reconcile for a push whose store status is stale. The lease has an owner token, is taken at
   * acquisition time and outlives the bounded store call. After acquiring, the binding is read again and
   * the store is not called if another request already refreshed it. A request that cannot get the lease
   * and still sees a stale binding does not send on it: 503 reconcile_pending (its delivery is refunded).
   */
  async function reconcileForPush(ref: string, now: number, tick: () => number): Promise<void> {
    const lease = `reconcile:${ref}`;
    const owner = newOwner();
    const isStale = (b: StoreState | undefined) => !!b && tick() - b.verifiedAt >= cfg.reconcileIntervalMs;
    if (await store.claim(lease, owner, tick(), RECONCILE_LEASE_MS)) {
      try {
        const fresh = (await store.getRecord(ref))?.store;
        if (fresh && isStale(fresh)) {
          const d = await reconcileDetail(ref, fresh, now);
          await store.updateStatus(ref, d.status);
          // Recorded only: the scheduler acknowledges it, off the push's path.
          if (d.ack) await store.addAck(d.ack, now).catch(() => {});
        }
      } finally {
        await store.release(lease, owner);
      }
      return;
    }
    if (isStale((await store.getRecord(ref))?.store)) {
      throw new GatewayError("reconcile_pending", "the Subscription status is being refreshed; retry shortly");
    }
  }

  /** Refuses a client that asks too often. A limit that cannot be asked stops nobody. */
  async function admit(req: Request, route: string): Promise<void> {
    const count = LIMITED[route];
    if (!opts.limit || count === undefined) return;
    const ok = await opts.limit(`${count}:${addressBucket(req.headers.get("cf-connecting-ip"))}`).catch(() => true);
    if (!ok) throw new GatewayError("rate_limited", "too many requests from this address; retry later", { retryAfter: RATE_PERIOD_S });
  }

  /** Reads at most `max` bytes from the stream, cancelling it past the limit (no Content-Length needed). */
  async function readBody(req: Request, max: number): Promise<Uint8Array<ArrayBuffer>> {
    const tooLarge = () => new GatewayError("payload_too_large", `request body exceeds ${max} bytes`);
    if (Number(req.headers.get("content-length") ?? "0") > max) throw tooLarge();
    const chunks: Uint8Array[] = [];
    let total = 0;
    if (req.body) {
      const reader = req.body.getReader();
      // The whole body must arrive within bodyTimeoutMs, so a slow sender cannot hold a request open.
      let timer: ReturnType<typeof setTimeout> | undefined;
      const late = new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new GatewayError("request_timeout", "the request body did not arrive in time")), cfg.bodyTimeoutMs);
      });
      try {
        for (;;) {
          let r: ReadableStreamReadResult<Uint8Array>;
          try {
            r = await Promise.race([reader.read(), late]);
          } catch (e) {
            await reader.cancel().catch(() => {});
            throw e;
          }
          const { done, value } = r;
          if (done) break;
          total += value.byteLength;
          if (total > max) {
            await reader.cancel().catch(() => {});
            throw tooLarge();
          }
          chunks.push(value);
        }
      } finally {
        if (timer !== undefined) clearTimeout(timer);
        late.catch(() => {});
      }
    }
    return concat(...chunks);
  }

  async function readJson(req: Request): Promise<Record<string, unknown>> {
    const bytes = await readBody(req, MAX_BODY_BYTES);
    let v: unknown;
    try {
      v = JSON.parse(fromUtf8(bytes));
    } catch {
      throw new GatewayError("bad_request", "body is not JSON");
    }
    if (typeof v !== "object" || v === null || Array.isArray(v)) throw new GatewayError("bad_request", "body must be a JSON object");
    return v as Record<string, unknown>;
  }

  return {
    runDueAcks,
    async fetch(req: Request): Promise<Response> {
      try {
        const url = new URL(req.url);
        // Lease and claim times are taken when acquired, not at request entry. A POST's `now` is read
        // once its body has arrived.
        const tick = () => clock(req);
        const route = `${req.method} ${url.pathname}`;
        await admit(req, route);
        switch (route) {
          case "GET /healthz":
            return new Response("ok");
          case "GET /v1/keys":
            return Response.json({ keys: cfg.publicKeys.map((k) => ({ kid: k.kid, alg: "Ed25519", x: k.x })) });
          case "POST /v2/register": {
            // Strict JSON, read from the bytes by the Relay's reader, not by JSON.parse.
            const body = await readBody(req, MAX_REGISTER_BODY);
            return await register(req, parseRegisterBody(body), tick(), tick);
          }
          case "POST /v2/access": {
            const body = await readBody(req, MAX_REGISTER_BODY);
            return await access(req, parseAccessBody(body), tick(), tick);
          }
          case "POST /v1/push": {
            const body = await readJson(req);
            return await push(req, body, tick(), tick);
          }
          case "POST /v1/notify/appstore": {
            const body = await readJson(req);
            return await notifyAppStore(body, tick(), tick);
          }
          default:
            throw new GatewayError("not_found", "no such endpoint");
        }
      } catch (e) {
        if (e instanceof GatewayError) return errorResponse(e);
        // Only the error class is logged: messages of transport errors can carry tokens.
        console.error("push gateway: unexpected error", e instanceof Error ? e.name : typeof e);
        return errorResponse(new GatewayError("internal", "internal error"));
      }
    },
  };
}
