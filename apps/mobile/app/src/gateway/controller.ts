// What keeps the Ring's access and this phone's notifications working (ADR-0010,
// services/push/ACCESS.md), framework-free and fed by snapshots. Nothing is sold here: access
// is set up on a computer. This phone only asks the Push Gateway what it has, and renews the
// Ring's routing pass. Every registration goes through one Registrar (registration.ts), the
// push sync's too (`registerDevice`), so two never race. A push sync that starts first carries
// this phone's proof for both; one that starts while the controller's own check is out
// registers once more with the destination.
//
// - This phone's own proof (`grant`), while connected: a phone without access gets a quiet
//   `402` for it. It is asked when this phone knows no entitlement of its own, when that one
//   ends within 24 h, and when it is a Hosted one and the Ring's pass is missing, limited,
//   12 h old or expires within 24 h. At most every 6 hours (every 5 minutes after a request
//   that got no proper answer, and while the link is limited for a Hosted entitlement; and
//   once the last one is 5 minutes old when the app returns to the foreground after a `402`).
//   `check` asks at once. A refusal that waiting does not fix (`roster_conflict`,
//   `not_a_member`, `platform_mismatch`) is spaced by the 6 hours, on a limited link too.
// - The Ring's pass: when this phone has no Hosted entitlement that credits this Ring but the
//   Ring holds a pass (a computer put it there), the phone renews it with the pass itself
//   (`hosted` proof): when the link is limited, the pass was issued 12 h ago or more, or it
//   expires within 24 h; at most every 5 minutes, backing off (up to 6 h) while renewals do
//   not move the expiry; the gateway's reset times are kept. A Hosted hold this phone
//   predicts (`hostedHold`) counts as a limited link, and while it lasts (in the foreground)
//   the renewal is retried on its own once those limits allow. Such a renewal never gives
//   this phone push.
import {
  DEFINITIVE,
  GatewayError,
  MEMBERSHIP,
  MEMBERSHIP_FINAL,
  NOT_SOON,
  type GatewayClient,
} from './gateway';
import { Registrar, type RegistrationResult } from './registration';
import type { OwnEntitlement, RingClient, Snapshot } from '../ring/types';
import { hostedHold } from '../ui/ringAccess';

export const REFRESH_EVERY_MS = 5 * 60_000;
/** The longest back-off between renewals that do not move the expiry. */
export const REFRESH_MAX_BACKOFF_MS = 6 * 3600_000;
/** How often this phone's own proof is asked again after a proper answer. */
export const GRANT_CHECK_EVERY_MS = 6 * 3600_000;
/** The longest a push sync holds the controller's own check back. */
export const OWN_HOLD_MS = 30_000;
const ISSUED_AGO_S = 12 * 3600;
const EXPIRES_WITHIN_S = 24 * 3600;

/** What a check the owner asked for came to; shown beside the Ring's access. */
export type Notice =
  | { kind: 'network' }
  | { kind: 'gateway' }
  /** The gateway asked to wait; nothing was sent. */
  | { kind: 'hold' }
  /** The gateway knows no access of this Ring. */
  | { kind: 'none' }
  /**
   * The gateway does not take this phone as a member of its Ring. `final`: asking again does
   * not change it (`roster_conflict`, `not_a_member`).
   */
  | { kind: 'membership'; final: boolean };

export interface GatewayState {
  /** A check the owner asked for is running. */
  checking: boolean;
  notice?: Notice;
}

export interface ControllerDeps {
  /** `null`: no usable gateway URL configured. */
  gateway: Pick<GatewayClient, 'register'> | null;
  ring: Pick<RingClient, 'putEntitlement' | 'gatewayRequest' | 'noteOwnEntitlement' | 'refreshRoster' | 'pushState'>;
  /** The phone's platform, for the gateway. */
  platform: 'ios' | 'android';
  /** Unix ms. */
  now?: () => number;
  /** In [0, 1): the back-off's jitter. */
  random?: () => number;
  /** Whether the app is in the foreground: a hold's retry runs only then (default: always). */
  active?: () => boolean;
}

/** Whether the App lock is on, checked when a user action starts. */
export type LockCheck = () => boolean;

/** A push destination, for `registerDevice`. */
export interface PushDevice {
  /** The Ring the push sync runs for. */
  ringId: string;
  token: string;
  apnsEnv?: 'production' | 'development';
}

/** What `registerDevice` got for the push enrollment. */
export type DeviceRegistration =
  | { kind: 'ok'; ringId: string; signKey: string; blob: string; blobExpiresAtS: number }
  /** This phone has no entitlement of its own (the Ring's Hosted time gives it none). */
  | { kind: 'needs-access' }
  /** No gateway, or it is not set up for this. */
  | { kind: 'unavailable' }
  /** No proper answer, or a refusal that is not about the entitlement: tried again later. */
  | { kind: 'error' }
  /** The Ring changed meanwhile: nothing was kept. */
  | { kind: 'dropped' };

/** This phone's own entitlement while it still counts. */
export function activeOwn(s: Snapshot | null, nowMs: number): OwnEntitlement | undefined {
  const e = s?.ownEntitlement;
  return e && e.entitledUntil * 1000 > nowMs ? e : undefined;
}

export class GatewayController {
  private state: GatewayState = { checking: false };
  private listeners = new Set<(s: GatewayState) => void>();
  private snap: Snapshot | null = null;
  private readonly registrar: Registrar | null;
  /** The last renewal of the Ring's pass (or a registration that brought a fresh one). */
  private lastAttempt = -Infinity;
  /** No renewal before this (the back-off; a limited link ignores it). */
  private backoffUntil = -Infinity;
  private backoffSteps = 0;
  /** The gateway's own reset time: kept by every automatic registration. */
  private gatewayHoldUntil = -Infinity;
  private refreshing = false;
  /** How the last registration failed without a proper answer (what `check` then says). */
  private lastFailure: 'network' | 'gateway' | null = null;
  /** The last registration was for a Ring this phone left meanwhile. */
  private lastDropped = false;
  /** This phone's own proof: not asked again before this (Unix ms), and the Ring it was set for. */
  private ownAfter = -Infinity;
  private ownRing: string | null = null;
  private lastOwnAttempt = -Infinity;
  /** The gateway's last proper answer to the grant proof was "none", for this Ring. */
  private noGrant = false;
  /** The last own-proof registration got no proper answer: none before this, but for a new destination. */
  private ownRetryAt = -Infinity;
  /** A refusal that waiting does not fix: this phone's own proof is not sent before this. */
  private ownBlockedUntil = -Infinity;
  /** The push destination the last own-proof registration carried (a changed one may ask once). */
  private lastDeviceToken: string | null = null;
  /**
   * Whether a changed destination may still register during the current wait: one per wait,
   * given back only once a push sync finds no wait any more (never by another change).
   */
  private changedAllowance = true;
  /** The Ring's pass met a membership refusal: not renewed before this, for this Ring. */
  private passBlocked: { ringId: string; until: number } | null = null;
  /** The own check that is running, if any. */
  private ownRun: Promise<boolean> | null = null;
  /** Push syncs that may be about to register (`holdOwnCheck`), and until when that counts. */
  private ownHolds = 0;
  private ownHoldUntil = -Infinity;
  /**
   * This phone's Hosted entitlement credits another Ring (the gateway answered without a
   * pass): until this time the Ring's pass is renewed with the pass itself instead.
   */
  private noPass: { ringId: string; until: number } | null = null;
  /** The token the renewal back-off was set for: another one starts afresh. */
  private backoffToken: string | null = null;
  private disposed = false;
  /** The retry while a Hosted hold lasts. */
  private holdTimer: ReturnType<typeof setTimeout> | null = null;
  private readonly now: () => number;
  private readonly random: () => number;
  private readonly active: () => boolean;

  constructor(private readonly deps: ControllerDeps) {
    this.now = deps.now ?? Date.now;
    this.random = deps.random ?? Math.random;
    this.active = deps.active ?? (() => true);
    this.registrar = deps.gateway
      ? new Registrar({
          gateway: deps.gateway,
          ring: deps.ring,
          platform: deps.platform,
          now: this.now,
          held: () => this.now() < this.gatewayHoldUntil,
          refused: (e) => this.holdFor(e),
        })
      : null;
  }

  getState(): GatewayState {
    return this.state;
  }

  subscribe(cb: (s: GatewayState) => void): () => void {
    this.listeners.add(cb);
    return () => {
      this.listeners.delete(cb);
    };
  }

  private set(patch: Partial<GatewayState>) {
    if (this.disposed) {
      return;
    }
    this.state = { ...this.state, ...patch };
    this.listeners.forEach((cb) => cb(this.state));
  }

  /** What an earlier check could not find is there now: its notice goes. */
  private accessFound() {
    if (this.state.notice) {
      this.set({ notice: undefined });
    }
  }

  dispose() {
    this.clearHoldRetry();
    this.disposed = true;
    this.listeners.clear();
  }

  /**
   * A push sync starts and may register this phone's own proof with its destination
   * (`registerDevice`): until it is done (the returned function), the controller's automatic
   * check of that proof waits, so a sync that starts first makes the two one registration.
   * When the controller's check is already out, an entitled phone registers twice (see
   * `registerDevice`). A sync that never ends holds the check back for `OWN_HOLD_MS` at most.
   */
  holdOwnCheck(): () => void {
    this.ownHolds += 1;
    this.ownHoldUntil = this.now() + OWN_HOLD_MS;
    let released = false;
    return () => {
      if (released) {
        return;
      }
      released = true;
      this.ownHolds -= 1;
      // What the sync did not register is the controller's to ask now.
      if (this.ownHolds === 0 && !this.disposed && this.snap && this.active()) {
        void this.update(this.snap);
      }
    };
  }

  /** A new snapshot (while the app is in the foreground). */
  async update(s: Snapshot, foreground = false): Promise<void> {
    this.snap = s;
    await this.maybeOwn(false, foreground);
    await this.maybeRenewPass();
    this.armHoldRetry();
  }

  private clearHoldRetry() {
    if (this.holdTimer !== null) {
      clearTimeout(this.holdTimer);
      this.holdTimer = null;
    }
  }

  /**
   * While the latest snapshot is on a Hosted hold: one retry, when the 5-minute limit and the
   * gateway's own times allow it (never sooner than 5 minutes after the last attempt).
   * Cleared when the hold ends and on dispose; skipped in the background (the foreground
   * updates again).
   */
  private armHoldRetry() {
    this.clearHoldRetry();
    const s = this.snap;
    const now = this.now();
    if (this.disposed || !s || !hostedHold(s, now) || (!s.entitlement && !activeOwn(s, now))) {
      return;
    }
    const last = Math.max(this.lastAttempt, this.lastOwnAttempt);
    const at = Math.max(last + REFRESH_EVERY_MS, this.gatewayHoldUntil);
    this.holdTimer = setTimeout(
      () => {
        this.holdTimer = null;
        if (!this.disposed && this.snap && this.active()) {
          void this.update(this.snap);
        }
      },
      at > now ? at - now : REFRESH_EVERY_MS,
    );
  }

  /** The app came to the foreground: a refused own check is asked again now (see maybeOwn). */
  foreground(s: Snapshot): Promise<void> {
    return this.update(s, true);
  }

  private holdFor(err: unknown) {
    if (err instanceof GatewayError) {
      this.gatewayHoldUntil = Math.max(this.gatewayHoldUntil, (err.resetAt ?? 0) * 1000,
        err.retryAfterS === undefined ? 0 : this.now() + err.retryAfterS * 1000);
    }
  }

  private noteFailure({ code }: GatewayError) {
    this.lastFailure = code === 'network' ? 'network' : DEFINITIVE.includes(code) ? this.lastFailure : 'gateway';
  }

  /**
   * The next back-off step for renewing `e`: exponential from 5 minutes, at most 6 h, with
   * jitter, and never past `e`'s expiry while it has not come (a renewal is due then).
   */
  private backOff(e: { token: string; expiresAt: number }) {
    this.backoffSteps += 1;
    this.backoffToken = e.token;
    const base = Math.min(REFRESH_MAX_BACKOFF_MS, REFRESH_EVERY_MS * 2 ** this.backoffSteps);
    const until = this.now() + base * (0.5 + 0.5 * this.random());
    const expiry = e.expiresAt * 1000;
    this.backoffUntil = expiry > this.now() ? Math.min(until, expiry) : until;
  }

  private resetBackoff() {
    this.backoffSteps = 0;
    this.backoffUntil = -Infinity;
    this.backoffToken = null;
  }

  /** Whether the Ring's pass needs renewing: missing, on a limited link, old or ending. */
  private passDue(s: Snapshot, now: number): boolean {
    const e = s.entitlement;
    const nowS = Math.floor(now / 1000);
    return !e || this.limited(s, now) || nowS - e.issuedAt >= ISSUED_AGO_S || e.expiresAt - nowS <= EXPIRES_WITHIN_S;
  }

  /** A limited link, or a Hosted hold this phone predicts. */
  private limited(s: Snapshot, now: number): boolean {
    return (s.link.kind === 'connected' && s.link.limited) || hostedHold(s, now);
  }

  /** This phone's Hosted entitlement credits another Ring than `ringId`, as last answered. */
  private creditedElsewhere(ringId: string, now: number): boolean {
    return this.noPass?.ringId === ringId && now < this.noPass.until;
  }

  /** Whether this phone's own proof is one for Hosted (what the gateway said). */
  private ownsHosted(s: Snapshot, now: number): boolean {
    return activeOwn(s, now)?.tier === 'hosted';
  }

  /** The Ring this registrar's answers were scheduled for changed: its timings start afresh. */
  private forRing(ringId: string) {
    if (this.ownRing !== ringId) {
      this.ownRing = ringId;
      this.ownAfter = -Infinity;
      this.lastOwnAttempt = -Infinity;
      this.noGrant = false;
      this.ownRetryAt = -Infinity;
      this.ownBlockedUntil = -Infinity;
      this.lastDeviceToken = null;
      this.changedAllowance = true;
    }
  }

  /**
   * Registers with this phone's own proof when it is due (see the top of this file).
   * `forced` skips the conditions and the spacing (`check`). `foreground`: the app just came
   * to the foreground, so a check the gateway refused for want of an entitlement (`402` for
   * the grant proof) is asked again once it is 5 minutes old: a grant given meanwhile shows
   * without a restart. Resolves with whether this phone then has an entitlement of its own.
   */
  private async maybeOwn(forced = false, foreground = false): Promise<boolean> {
    const s = this.snap;
    if (!this.registrar || !s?.ringId || this.disposed || (!forced && s.link.kind !== 'connected')) {
      return false;
    }
    if (this.ownRun) {
      // A check the owner asked for waits for the running one and takes its answer, when it is
      // for this Ring.
      const ring = this.ownRing;
      return forced && ring === s.ringId ? this.ownRun : false;
    }
    const now = this.now();
    // A push sync is deciding whether it registers this very proof: after it.
    if (!forced && this.ownHolds > 0 && now < this.ownHoldUntil) {
      return false;
    }
    const ringId = s.ringId;
    this.forRing(ringId);
    const own = activeOwn(s, now);
    const hostedDue =
      !!s.relayHosted && this.ownsHosted(s, now) && !this.creditedElsewhere(ringId, now) && this.passDue(s, now);
    // A reset time the gateway gave holds for everything, `check` included.
    if (now < this.gatewayHoldUntil) {
      return !!own;
    }
    if (!forced) {
      const due = !own || own.entitledUntil - Math.floor(now / 1000) <= EXPIRES_WITHIN_S || hostedDue;
      // A limited link recovers fast for a Hosted entitlement; the gateway's own times always hold.
      const soon = (hostedDue && this.limited(s, now)) || (foreground && this.noGrant && !own);
      const after = soon ? Math.min(this.ownAfter, this.lastOwnAttempt + REFRESH_EVERY_MS) : this.ownAfter;
      if (!due || now < after || now < this.ownBlockedUntil) {
        return !!own;
      }
    }
    const run = this.registerOwn(ringId).then((r) => r.kind === 'ok');
    this.ownRun = run;
    try {
      return await run;
    } finally {
      this.ownRun = null;
      // The Ring changed while this ran: its own check was skipped, so it runs now.
      const latest = this.snap?.ringId;
      if (!this.disposed && latest && latest !== ringId) {
        void this.maybeOwn();
      }
    }
  }

  /**
   * One registration with this phone's own proof, and what it means for the spacing: 6 h
   * after a proper answer, 5 minutes after anything else.
   */
  private async registerOwn(ringId: string, device?: PushDevice): Promise<RegistrationResult> {
    const registrar = this.registrar;
    if (!registrar) {
      return { kind: 'refused', error: new GatewayError('not_configured', 'no gateway') };
    }
    this.forRing(ringId);
    const now = this.now();
    this.lastOwnAttempt = now;
    this.ownAfter = now + GRANT_CHECK_EVERY_MS;
    if (device) {
      this.lastDeviceToken = device.token;
    }
    const r = await registrar.register({
      ringId,
      proof: { type: 'grant' },
      ...(device ? { device: { token: device.token, ...(device.apnsEnv ? { apnsEnv: device.apnsEnv } : {}) } } : {}),
    });
    this.lastDropped ||= r.kind === 'dropped';
    if (this.ownRing !== ringId) {
      return r;
    }
    this.ownRetryAt = -Infinity;
    if (r.kind === 'ok') {
      this.noGrant = false;
      this.ownBlockedUntil = -Infinity;
      const own = r.response.own;
      if (own?.tier === 'hosted' && !r.response.hosted) {
        this.noPass = { ringId, until: now + GRANT_CHECK_EVERY_MS };
      } else if (this.noPass?.ringId === ringId) {
        this.noPass = null;
      }
      if (r.response.hosted) {
        // A fresh pass: no renewal for a while.
        this.lastAttempt = this.now();
      }
      this.accessFound();
      return r;
    }
    if (r.kind === 'held') {
      // Nothing was sent: due again as soon as the gateway's wait is over.
      this.ownAfter = this.gatewayHoldUntil;
      return r;
    }
    if (r.kind === 'refused') {
      const code = r.error.code;
      this.noteFailure(r.error);
      if (code === 'subscription_inactive') {
        // The usual answer for a Ring without access: nothing is shown.
        this.noGrant = true;
        return r;
      }
      if (NOT_SOON.includes(code)) {
        // Waiting a few minutes fixes none of these: shown (membership), and not asked again
        // before the long spacing, on a limited link or for a push sync either.
        this.ownBlockedUntil = now + GRANT_CHECK_EVERY_MS;
        if (MEMBERSHIP.includes(code)) {
          this.set({ notice: { kind: 'membership', final: MEMBERSHIP_FINAL.includes(code) } });
        }
        return r;
      }
      if (DEFINITIVE.includes(code)) {
        return r;
      }
    } else if (r.kind === 'unsigned' && r.failure.kind === 'stale') {
      // This phone is not a Mobile of its own Roster: the same message, the same spacing.
      this.ownBlockedUntil = now + GRANT_CHECK_EVERY_MS;
      this.set({ notice: { kind: 'membership', final: true } });
      return r;
    }
    // No proper answer (an outage, `registration_superseded`, …): asked again sooner.
    this.ownAfter = now + REFRESH_EVERY_MS;
    this.ownRetryAt = now + REFRESH_EVERY_MS;
    return r;
  }

  /**
   * Renews the Ring's routing pass with the pass itself, when this phone has no Hosted
   * entitlement that does it (see the top of this file). It never gives this phone push.
   */
  private async maybeRenewPass(forced = false): Promise<'renewed' | 'membership' | 'failed' | 'skipped'> {
    const s = this.snap;
    const registrar = this.registrar;
    if (!registrar || !s?.ringId || (!forced && s.link.kind !== 'connected') || this.refreshing || this.disposed) {
      return 'skipped';
    }
    const e = s.entitlement;
    const now = this.now();
    const ringId = s.ringId;
    // Another pass (renewed elsewhere, put by another device): the back-off was for the old.
    if (this.backoffToken !== null && e?.token !== this.backoffToken) {
      this.resetBackoff();
    }
    if (!e || !s.relayHosted || (!forced && !this.passDue(s, now))) {
      return 'skipped';
    }
    // This phone's own Hosted entitlement renews the pass with its own registration.
    if (this.ownsHosted(s, now) && !this.creditedElsewhere(ringId, now)) {
      return 'skipped';
    }
    const limited = this.limited(s, now);
    // `check` (`forced`) asks now, whatever the spacing, the back-off or an earlier membership
    // refusal say: the owner may know that it was repaired. Otherwise: not before the long
    // spacing after a membership refusal; a limited link recovers fast (no back-off). The
    // gateway's own reset time always holds, for `check` too.
    if (now < this.gatewayHoldUntil) {
      return 'skipped';
    }
    if (
      !forced &&
      ((this.passBlocked?.ringId === ringId && now < this.passBlocked.until) ||
        now - this.lastAttempt < REFRESH_EVERY_MS ||
        (!limited && now < this.backoffUntil))
    ) {
      return 'skipped';
    }
    this.lastAttempt = now;
    this.refreshing = true;
    try {
      const r = await registrar.register({ ringId, proof: { type: 'hosted', token: e.token } });
      this.lastDropped ||= r.kind === 'dropped';
      if (r.kind === 'held') {
        return 'skipped';
      }
      if (r.kind === 'refused') {
        this.noteFailure(r.error);
      }
      // A membership refusal is shown and spaced as for this phone's own proof: no retry
      // every five minutes on a limited link.
      const refusedMember = r.kind === 'refused' && MEMBERSHIP.includes(r.error.code);
      const notMember = r.kind === 'unsigned' && r.failure.kind === 'stale';
      if (refusedMember || notMember) {
        this.passBlocked = { ringId, until: now + GRANT_CHECK_EVERY_MS };
        this.set({
          notice: { kind: 'membership', final: notMember || (r.kind === 'refused' && MEMBERSHIP_FINAL.includes(r.error.code)) },
        });
      } else if (this.passBlocked?.ringId === ringId) {
        this.passBlocked = null;
      }
      const renewed = r.kind === 'ok' ? r.response.hosted : null;
      if (renewed) {
        this.accessFound();
      }
      if (renewed && renewed.expiresAt > e.expiresAt) {
        this.resetBackoff();
      } else if (r.kind !== 'dropped') {
        this.backOff(e);
      }
      return renewed ? 'renewed' : refusedMember || notMember ? 'membership' : 'failed';
    } finally {
      this.refreshing = false;
    }
  }

  /**
   * The push sync's registration (the one path, so it never races the controller's): this
   * phone's own proof with the push destination. The Ring's Hosted time alone gives no push.
   * Never throws.
   */
  async registerDevice(device: PushDevice): Promise<DeviceRegistration> {
    if (!this.registrar) {
      return { kind: 'unavailable' };
    }
    if (this.disposed) {
      return { kind: 'dropped' };
    }
    // The controller's own check of this proof is already out (it cannot be given the
    // destination any more): its answer first. A phone without an entitlement is then not
    // asked twice; an entitled one is registered a second time, now with the destination.
    // That one extra registration in this timing is accepted; the two are still serialized.
    if (this.ownRun && this.ownRing === device.ringId) {
      await this.ownRun.catch(() => false);
    }
    const now = this.now();
    this.forRing(device.ringId);
    // No entitlement known and the gateway said so not long ago: not asked on every sync.
    const known = this.snap?.ringId === device.ringId && !!activeOwn(this.snap, now);
    if (!known && this.noGrant && now < this.ownAfter) {
      return { kind: 'needs-access' };
    }
    // The limits of every automatic registration hold for a push sync too. The gateway's own
    // reset time always holds. The retry spacing after a request without a proper answer and
    // the long spacing after a refusal that waiting does not fix hold as well, except for a
    // destination that really changed (a new device token), which may register once per wait.
    if (now < this.gatewayHoldUntil) {
      return { kind: 'error' };
    }
    const waiting = now < this.ownRetryAt || now < this.ownBlockedUntil;
    if (!waiting) {
      this.changedAllowance = true;
    } else if (device.token === this.lastDeviceToken || !this.changedAllowance) {
      return { kind: 'error' };
    } else {
      // The one exception of this wait: alternating destinations do not earn another.
      this.changedAllowance = false;
    }
    const result = await this.registerOwn(device.ringId, device);
    switch (result.kind) {
      case 'dropped':
        return { kind: 'dropped' };
      case 'unsigned':
      case 'held':
        return { kind: 'error' };
      case 'refused':
        if (DEFINITIVE.includes(result.error.code)) {
          return { kind: 'needs-access' };
        }
        return { kind: result.error.code === 'not_configured' ? 'unavailable' : 'error' };
      case 'ok': {
        const { pushBlob, pushBlobExpiresAt } = result.response;
        if (!pushBlob || pushBlobExpiresAt === undefined) {
          return { kind: 'error' };
        }
        return { kind: 'ok', ringId: result.ringId, signKey: result.signKey, blob: pushBlob, blobExpiresAtS: pushBlobExpiresAt };
      }
    }
  }

  /**
   * Asks the gateway now, because the owner asked (a code was just entered on the computer).
   * Skips this app's own spacing, never a reset time the gateway gave. Nothing while `locked()`.
   */
  async check(locked: LockCheck = () => false): Promise<void> {
    if (this.state.checking || locked()) {
      return;
    }
    this.set({ checking: true, notice: undefined });
    try {
      if (!this.registrar) {
        this.set({ notice: { kind: 'gateway' } });
        return;
      }
      const held = () => this.now() < this.gatewayHoldUntil;
      if (held()) {
        this.set({ notice: { kind: 'hold' } });
        return;
      }
      this.lastFailure = null;
      this.lastDropped = false;
      const entitled = await this.maybeOwn(true);
      if (!entitled && held()) {
        // The answer to this very request set a hold: no renewal of the pass follows it.
        this.set({ notice: { kind: 'hold' } });
        return;
      }
      // Access of the Ring from elsewhere: its pass is renewed now, also after a membership
      // refusal that was repaired since.
      const pass = entitled ? 'skipped' : await this.maybeRenewPass(true);
      if (entitled || pass === 'renewed' || this.lastDropped) {
        // It worked, or the answer was for a Ring this phone left meanwhile.
        this.set({ notice: undefined });
      } else if (pass !== 'membership' && this.state.notice?.kind !== 'membership') {
        // A membership refusal, of either proof, stays shown.
        this.set({ notice: held() ? { kind: 'hold' } : { kind: this.lastFailure ?? 'none' } });
      }
    } finally {
      this.set({ checking: false });
    }
  }
}
