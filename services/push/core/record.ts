// Entitlement records (ADR-0010): one per `ref`, and every decision on them. Pure; each store
// runs these inside its own atomic section (a Durable Object, a Deno KV compare-and-set, the memory
// store's synchronous section).
//
//   ios:<originalTransactionId>   an App Store purchase
//   play:<root>                   a Play purchase lineage
//   grant:ring:<ringId>           a Ring grant (GRANTS.rings)
//   grant:phone:<signKey>         a phone grant (GRANTS.phones)
//
// A record holds the purchase's store status (store refs), the phones registered on it and the
// Hosted periods it has credited. It holds no Ring binding: push belongs to the purchase.

import type { Platform } from "./blob.ts";
import type { Tier } from "./entitlement.ts";
import type { AppStoreEnv, EntitlementStatus, NotificationMark, PlayLineage, PlaySource, StatusUpdate } from "./store.ts";

/** Phones a store purchase holds at once: the silent fuse against a copied receipt, not a device limit. */
export const MAX_PHONES = 10;
/** Hosted periods kept per record. */
export const MAX_CREDITS = 8;

export const RING_GRANT = "grant:ring:";
export const PHONE_GRANT = "grant:phone:";

export type RefKind = "store" | "ring" | "phone";

export function refKind(ref: string): RefKind | null {
  if (ref.startsWith("ios:") || ref.startsWith("play:")) return "store";
  if (ref.startsWith(RING_GRANT)) return "ring";
  if (ref.startsWith(PHONE_GRANT)) return "phone";
  return null;
}

/** Which pin a membership snapshot is of: the pin's generation, and its head. */
export type PinRef = { seq: number; version: number; hash: string };

/** One phone's current destination. */
export type Phone = {
  /** destinationHash(platform, apnsEnv, deviceToken). */
  tokenHash: string;
  /** `at` of the registration that set it (Unix seconds, the phone's clock). */
  at: number;
};

/** One Hosted period, credited once to one Ring. Never rewritten. */
export type Credit = {
  /** The period's end as the store reports it (ms, without billing grace); a grant's end for a phone grant. */
  end: number;
  ringId: string;
};

/** The store's side of a purchase. */
export type StoreState = EntitlementStatus & {
  /** The store the purchase was made in; a proof registers phones of this platform only. */
  platform: Platform;
  /** Android: the newest known purchase token of the lineage and the links learned so far. */
  play?: PlayLineage;
  /** App Store notifications already applied: notificationUUID to expiry (ms). */
  notified?: Record<string, number>;
  /** iOS: which App Store Server API environment the purchase lives in. */
  storeEnv?: AppStoreEnv;
};

export type EntitlementRecord = {
  /** signKey to its current destination. */
  phones: Record<string, Phone>;
  /** Newest last. */
  credits: Credit[];
  /** The newest `at` among evicted phones: a new key at or before it is not added (a replay cannot bring an evicted phone back). */
  floor?: number;
  /** Ring grants: the newest pin the phones were pruned with (its generation orders it; version and hash name it). */
  pin?: PinRef;
  /** Store refs only. A grant's status is read from GRANTS on every use, never stored. */
  store?: StoreState;
};

export type RegisterReq = {
  kind: RefKind;
  ringId: string;
  signKey: string;
  /** Store refs: the status this request read, and the purchase's platform. */
  store?: { status: StatusUpdate; platform: Platform; storeEnv?: AppStoreEnv };
  /** Grant refs: the grant, from GRANTS. */
  grant?: { tier: Tier; expiresAt: number };
  /** Only when the request carries a deviceToken. Without one, no phone entry changes. */
  phone?: Phone;
  /**
   * Ring grants: the pin this request's membership was verified against, and the phones of its head.
   * Every other key is dropped from the record, but only by a snapshot that is not older than the
   * one the record was last pruned with (see `decideRegister`).
   */
  mobiles?: string[];
  pin?: PinRef;
  /**
   * `first`: a Hosted period not yet credited goes to this Ring. `same`: only when the newest credit
   * is already this Ring's (a renewal by routing pass). `none`: nothing is credited.
   */
  credit: "first" | "same" | "none";
};

export type RegisterResult =
  | {
      ok: true;
      record: EntitlementRecord;
      /** Whether this ref gives `ringId` Hosted time now (its current period is credited to it). */
      hosted: boolean;
    }
  /** The winning (newest) store status is not entitled; nothing was written. */
  | { ok: false; reason: "inactive"; record: EntitlementRecord | null }
  /** The Play token is older than the stored newest one: neither its status nor the token was written. */
  | { ok: false; reason: "obsolete"; record: EntitlementRecord }
  /** A newer registration of this key, or an eviction after this request was signed; nothing was written. */
  | { ok: false; reason: "superseded"; record: EntitlementRecord };

export function isEntitled(b: { revoked: boolean; subExpiresAt: number }, now: number): boolean {
  return !b.revoked && b.subExpiresAt > now;
}

function pickStatus(b: EntitlementStatus): EntitlementStatus {
  return {
    tier: b.tier,
    subExpiresAt: b.subExpiresAt,
    revoked: b.revoked,
    verifiedAt: b.verifiedAt,
    ...(b.autoRenew !== undefined ? { autoRenew: b.autoRenew } : {}),
    ...(b.periodEnd !== undefined ? { periodEnd: b.periodEnd } : {}),
  };
}

/** A stable rendering for comparing two records: keys sorted, absent fields left out. */
function stable(v: unknown): string {
  if (Array.isArray(v)) return `[${v.map(stable).join(",")}]`;
  if (v !== null && typeof v === "object") {
    const o = v as Record<string, unknown>;
    return `{${Object.keys(o).filter((k) => o[k] !== undefined).sort().map((k) => `${JSON.stringify(k)}:${stable(o[k])}`).join(",")}}`;
  }
  return JSON.stringify(v);
}

/**
 * Whether this ref gives `ringId` Hosted time, crediting the current period when `credit` allows it.
 * Returns the credits to store (the same array when nothing was added).
 */
function creditHosted(
  kind: RefKind,
  credits: Credit[],
  ringId: string,
  status: { tier: Tier; periodEnd?: number },
  credit: RegisterReq["credit"],
  now: number,
): { hosted: boolean; credits: Credit[] } {
  if (status.tier !== "hosted") return { hosted: false, credits };
  // A Ring grant names its Ring: nothing to credit.
  if (kind === "ring") return { hosted: true, credits };
  const newest = credits[credits.length - 1];
  // A phone grant credits the Ring it is first used in, until it ends. Another Ring needs another grant.
  if (kind === "phone" && newest) return { hosted: credits[0]!.ringId === ringId, credits };
  // No period (billing grace): the Ring of the newest credit keeps its access; nothing new is credited.
  if (status.periodEnd === undefined) return { hosted: newest?.ringId === ringId, credits };
  const known = credits.find((c) => c.end === status.periodEnd);
  if (known) return { hosted: known.ringId === ringId, credits };
  if (credit === "none" || (credit === "same" && newest?.ringId !== ringId)) return { hosted: false, credits };
  const next = [...credits, { end: status.periodEnd, ringId }];
  while (next.length > MAX_CREDITS) {
    // Only a period that has ended leaves the history: a period still running is never forgotten,
    // so it can never be credited twice.
    const i = next.findIndex((c) => c.end <= now);
    if (i < 0 || i === next.length - 1) return { hosted: false, credits };
    next.splice(i, 1);
  }
  return { hosted: true, credits: next };
}

/**
 * Whether a store record gives `ringId` Hosted time at `now`, and until when: entitled, Hosted, and
 * its current period credited to that Ring (in billing grace: the newest credit). Read-only; the
 * issuance boundary asks this of the stored record, not of what a request saw earlier.
 */
export function hostedUntil(record: EntitlementRecord | null, ringId: string, now: number): number | null {
  const st = record?.store;
  if (!record || !st || !isEntitled(st, now) || st.tier !== "hosted") return null;
  const credit = st.periodEnd === undefined ? record.credits[record.credits.length - 1] : record.credits.find((c) => c.end === st.periodEnd);
  return credit?.ringId === ringId ? st.subExpiresAt : null;
}

/**
 * One registration against a record, atomically:
 * - store refs: the status is the newer of the stored and the requested one (by verifiedAt); a Play
 *   token older than the stored newest is refused as `obsolete`; a winner that is not entitled writes
 *   nothing (`inactive`);
 * - the phone entry changes only when the request carries a destination and its `at` is newer than
 *   the stored one for that key; an older or conflicting one is `superseded`;
 * - a store ref holds at most MAX_PHONES keys: one more evicts the least recently registered;
 * - a Hosted period not yet credited is credited as `credit` says.
 * `next` is null when nothing has to be written: only when the request changes nothing at all.
 */
export function decideRegister(existing: EntitlementRecord | null, req: RegisterReq, now: number): { next: EntitlementRecord | null; result: RegisterResult } {
  const base: EntitlementRecord = existing ?? { phones: {}, credits: [] };
  let store: StoreState | undefined;
  let status: { tier: Tier; periodEnd?: number };
  if (req.kind === "store") {
    const st = base.store;
    const r = req.store!;
    if (st && r.status.play && playRelation(st.play, r.status.play) === "older") return { next: null, result: { ok: false, reason: "obsolete", record: base } };
    const { play: src, ...requested } = r.status;
    const winner = !st || requested.verifiedAt >= st.verifiedAt ? requested : pickStatus(st);
    if (!isEntitled(winner, now)) return { next: null, result: { ok: false, reason: "inactive", record: existing } };
    const play = src ? applyPlay(st?.play, src) : st?.play;
    const storeEnv = r.storeEnv ?? st?.storeEnv;
    store = {
      platform: r.platform,
      ...winner,
      ...(play ? { play } : {}),
      ...(st?.notified ? { notified: st.notified } : {}),
      ...(storeEnv !== undefined ? { storeEnv } : {}),
    };
    status = winner;
  } else {
    status = { tier: req.grant!.tier, periodEnd: req.grant!.expiresAt };
  }

  let phones = base.phones;
  let floor = base.floor;
  if (req.phone) {
    const cur = phones[req.signKey];
    if (cur) {
      if (req.phone.at < cur.at || (req.phone.at === cur.at && req.phone.tokenHash !== cur.tokenHash)) {
        return { next: null, result: { ok: false, reason: "superseded", record: base } };
      }
    } else if (req.phone.at <= (floor ?? 0)) {
      return { next: null, result: { ok: false, reason: "superseded", record: base } };
    }
    phones = req.kind === "phone" ? { [req.signKey]: req.phone } : { ...phones, [req.signKey]: req.phone };
    if (req.kind === "store") {
      while (Object.keys(phones).length > MAX_PHONES) {
        // The least recently registered goes, by `at` (then by key, so every order of arrival ends the same).
        const [gone] = Object.entries(phones).sort(([ka, a], [kb, b]) => a.at - b.at || (ka < kb ? -1 : 1))[0]!;
        // A new key that is itself the oldest gets no place: nobody is evicted for it.
        if (gone === req.signKey) return { next: null, result: { ok: false, reason: "superseded", record: base } };
        floor = Math.max(floor ?? 0, phones[gone]!.at);
        const { [gone]: _evicted, ...rest } = phones;
        phones = rest;
      }
    }
  }
  // Pruning is ordered by the pin's identity, not by its version alone. The generation (`seq`) grows
  // with every write of the Ring's pin, so of two snapshots the one with the higher generation is the
  // later pin, also when an operator recovery replaced a wrong branch at the same version. A snapshot
  // prunes, and becomes the record's pin, only if it is a later pin than the stored one or the very
  // same pin. An earlier pin (a delayed request, also one verified on the wrong branch before a
  // recovery) never prunes and never changes the stored identity. Its own phone entry is still
  // written: push checks the phone against the current pin's `mobiles`.
  let pin = base.pin;
  if (req.kind === "ring" && req.mobiles && req.pin) {
    const same = !!pin && req.pin.seq === pin.seq && req.pin.version === pin.version && req.pin.hash === pin.hash;
    if (!pin || req.pin.seq > pin.seq || same) {
      const members = new Set(req.mobiles);
      if (Object.keys(phones).some((k) => !members.has(k))) phones = Object.fromEntries(Object.entries(phones).filter(([k]) => members.has(k)));
      if (Object.keys(phones).length > 0) pin = req.pin;
    }
  }

  const credited = creditHosted(req.kind, base.credits, req.ringId, status, req.credit, now);
  const next: EntitlementRecord = {
    phones,
    credits: credited.credits,
    ...(floor !== undefined ? { floor } : {}),
    ...(pin !== undefined ? { pin } : {}),
    ...(store ? { store } : {}),
  };
  // A grant that registers no destination and credits nothing has nothing to keep.
  if (!existing && !store && Object.keys(phones).length === 0 && credited.credits.length === 0) {
    return { next: null, result: { ok: true, record: next, hosted: credited.hosted } };
  }
  // Ordering is authoritative: everything a request is accepted with is stored, its `at` and its
  // status version included, so nothing older can win afterwards. Only a request that changes
  // nothing at all (the exact request again) is not written.
  if (existing && stable(existing) === stable(next)) return { next: null, result: { ok: true, record: existing, hosted: credited.hosted } };
  return { next, result: { ok: true, record: next, hosted: credited.hosted } };
}

const MAX_LINKS = 128;
const MAX_WALK = 128;

function mergeLinks(links: Record<string, string | null>, add: [string, string | null][]): Record<string, string | null> {
  let out = links;
  for (const [h, l] of add) {
    if (Object.keys(out).length >= MAX_LINKS) break;
    if (!Object.prototype.hasOwnProperty.call(out, h)) {
      if (out === links) out = { ...links };
      out[h] = l;
    }
  }
  return out;
}

/** True when `older` is reached from `newer` by following predecessor links. */
function isAncestor(links: Record<string, string | null>, older: string, newer: string): boolean {
  let cur = links[newer] ?? null;
  for (let i = 0; i < MAX_WALK && cur !== null; i++) {
    if (cur === older) return true;
    cur = links[cur] ?? null;
  }
  return false;
}

/**
 * How a presented Play token relates to the stored newest one. Known links decide; when they do not,
 * a strictly later startTime (full nanosecond precision) counts as newer; ties or missing times do not.
 */
export function playRelation(stored: PlayLineage | undefined, src: PlaySource): "same" | "older" | "newer" {
  if (!stored) return "newer";
  if (src.hash === stored.newest) return "same";
  const links = mergeLinks(stored.links, src.links);
  if (isAncestor(links, src.hash, stored.newest)) return "older";
  if (isAncestor(links, stored.newest, src.hash)) return "newer";
  if (src.startNs !== undefined && stored.startNs !== undefined && BigInt(src.startNs) > BigInt(stored.startNs)) return "newer";
  return "older";
}

function applyPlay(stored: PlayLineage | undefined, src: PlaySource): PlayLineage {
  const links = mergeLinks(stored?.links ?? {}, src.links);
  // The same token again keeps its stored sealed copy (a new seal of it differs in every byte).
  if (stored && stored.newest === src.hash) return links === stored.links ? stored : { ...stored, links };
  return { newest: src.hash, sealed: src.sealed, ...(src.startNs !== undefined ? { startNs: src.startNs } : {}), links };
}

/**
 * A status update of a store record. A status older than the stored one, or from an obsolete Play
 * token, is dropped as a whole (status and token together). `mark` records an applied notification
 * regardless. Phones and credits never change here. `next` is null when nothing has to be written.
 */
export function decideStatus(existing: EntitlementRecord | null, update: StatusUpdate, mark?: NotificationMark): { next: EntitlementRecord | null; record: EntitlementRecord | null } {
  const st = existing?.store;
  if (!existing || !st) return { next: null, record: null };
  let next: StoreState = st;
  const obsolete = update.play !== undefined && playRelation(st.play, update.play) === "older";
  if (!obsolete && update.verifiedAt >= st.verifiedAt) {
    const play = update.play ? applyPlay(st.play, update.play) : st.play;
    const { play: _p, autoRenew: _a, periodEnd: _e, tier: _t, subExpiresAt: _s, revoked: _r, verifiedAt: _v, ...rest } = st;
    const { play: _src, ...status } = update;
    // The renewal flag and the period belong to this status: kept only if the update carries them.
    next = { ...rest, ...pickStatus(status), ...(play ? { play } : {}) };
  }
  if (mark) {
    const notified: Record<string, number> = {};
    for (const [u, exp] of Object.entries(st.notified ?? {})) if (exp > mark.now) notified[u] = exp;
    notified[mark.uuid] = mark.expiresAt;
    next = { ...next, notified };
  }
  if (next === st) return { next: null, record: existing };
  const record = { ...existing, store: next };
  return { next: record, record };
}

export function notificationApplied(b: StoreState, uuid: string, now: number): boolean {
  return (b.notified?.[uuid] ?? 0) > now;
}

/** RFC 3339 to nanoseconds since the epoch (decimal string), keeping every fractional digit. */
export function rfc3339Nanos(s: string | undefined): string | undefined {
  if (!s) return undefined;
  const m = s.match(/^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})(?:\.(\d{1,9}))?(Z|[+-]\d{2}:\d{2})$/);
  if (!m) return undefined;
  const ms = Date.parse(`${m[1]}${m[3]}`);
  if (!Number.isFinite(ms)) return undefined;
  return (BigInt(ms) * 1_000_000n + BigInt((m[2] ?? "").padEnd(9, "0") || "0")).toString();
}

/** Play lineage aliases are set only if absent and never change. */
export function decideAlias(existing: string | null, root: string): { next: string | null; root: string } {
  return existing !== null ? { next: null, root: existing } : { next: root, root };
}
