// One registration at the Push Gateway (ADR-0010), framework-free: the Rust core
// signs the request for this phone's Ring, the gateway answers, and what it answered is kept
// where it belongs: this phone's own entitlement in the core, the Ring's routing pass on the
// Relay. The push blob goes back to the caller (the push enrollment).
//
// Every registration of the app runs through one Registrar, one at a time: the gateway
// controller's and the push sync's never race, and each is signed with a later `at` than the
// one before it.
//
// - The registration is for the Ring the caller names. The core refuses to sign for another
//   one, and an answer that arrives after a Forget or a new pairing is dropped: nothing of it
//   is kept, put or returned.
// - `roster_stale` (the gateway holds a newer Roster than this phone): the core reads the
//   Roster from the Relay, and the registration is signed and sent once more. No other
//   refusal is retried here.
import { GatewayError, type RegisterProof, type RegisterResponse, type SignedRegistration } from './gateway';
import { RingError, type PutOutcome, type RingClient, type RingFailure } from '../ring/types';

export interface RegistrationRequest {
  ringId: string;
  proof: RegisterProof;
  /** The push destination; absent: no push blob comes back and no phone entry changes. */
  device?: { token: string; apnsEnv?: 'production' | 'development' };
}

export type RegistrationResult =
  | {
      kind: 'ok';
      ringId: string;
      /** The key that signed it: this phone's identity. */
      signKey: string;
      response: RegisterResponse;
      /** What became of the Ring's routing pass; absent: the answer had none. */
      put?: PutOutcome | null;
    }
  /** The Ring or the identity changed (Forget, a new pairing): nothing was kept. */
  | { kind: 'dropped' }
  /** The gateway refused, could not be reached, or answered something unreadable. */
  | { kind: 'refused'; error: GatewayError }
  /** The gateway asked to wait while this one was in the queue: nothing was sent. */
  | { kind: 'held' }
  /** The core did not sign (the keys cannot be used, this phone is not a Mobile of its Roster). */
  | { kind: 'unsigned'; failure: RingFailure };

export interface RegistrarDeps {
  gateway: { register(body: SignedRegistration): Promise<RegisterResponse> };
  ring: Pick<RingClient, 'gatewayRequest' | 'noteOwnEntitlement' | 'putEntitlement' | 'refreshRoster' | 'pushState'>;
  platform: 'ios' | 'android';
  /** Unix ms. */
  now: () => number;
  /** Whether the gateway asked to wait: looked at when a registration's turn comes. */
  held?: () => boolean;
  /** Every refusal, also one for a Ring this phone left: its wait is the gateway's, not the Ring's. */
  refused?: (error: GatewayError) => void;
}

/** Whether a core failure says "not this Ring any more" (the registration is void). */
function ringGone(f: RingFailure): boolean {
  return f.kind === 'not-paired' || (f.kind === 'stale' && f.reason === 'ring-changed');
}

export class Registrar {
  private tail: Promise<unknown> = Promise.resolve();

  constructor(private readonly deps: RegistrarDeps) {}

  /** Registers once (twice after `roster_stale`). Never throws. */
  register(req: RegistrationRequest): Promise<RegistrationResult> {
    const run = this.tail.then(
      () => this.run(req),
      () => this.run(req),
    );
    this.tail = run.catch(() => undefined);
    return run;
  }

  private async run(req: RegistrationRequest): Promise<RegistrationResult> {
    if (this.deps.held?.()) {
      return { kind: 'held' };
    }
    try {
      return await this.attempt(req, true);
    } catch (e) {
      return { kind: 'refused', error: new GatewayError('internal', String(e)) };
    }
  }

  /** Whether `signed` is still for this phone's Ring and identity. */
  private current(signed: { ringId: string; signKey: string }): boolean {
    const st = this.deps.ring.pushState();
    return st.ringId === signed.ringId && st.identity === signed.signKey;
  }

  private async attempt(req: RegistrationRequest, first: boolean): Promise<RegistrationResult> {
    const { ring, gateway, platform } = this.deps;
    let signed;
    try {
      signed = await ring.gatewayRequest({
        ringId: req.ringId,
        platform,
        ...(req.device
          ? {
              deviceToken: req.device.token,
              ...(platform === 'ios' && req.device.apnsEnv ? { apnsEnv: req.device.apnsEnv } : {}),
            }
          : {}),
        atS: Math.floor(this.deps.now() / 1000),
        proof: req.proof,
      });
    } catch (e) {
      const failure: RingFailure = e instanceof RingError ? e.failure : { kind: 'internal', message: String(e) };
      return ringGone(failure) ? { kind: 'dropped' } : { kind: 'unsigned', failure };
    }
    // The core signs only for its own Ring; a result for another one is never sent.
    if (signed.ringId !== req.ringId) {
      return { kind: 'dropped' };
    }
    let response: RegisterResponse;
    try {
      response = await gateway.register({
        request: signed.request,
        signKey: signed.signKey,
        sig: signed.sig,
        rosters: signed.rosters,
      });
    } catch (e) {
      const error = e instanceof GatewayError ? e : new GatewayError('internal', String(e));
      this.deps.refused?.(error);
      if (!this.current(signed)) {
        return { kind: 'dropped' };
      }
      if (error.code === 'roster_stale' && first) {
        try {
          await ring.refreshRoster();
        } catch {
          return { kind: 'refused', error };
        }
        return this.attempt(req, false);
      }
      if (error.code === 'subscription_inactive' && req.proof.type !== 'hosted') {
        // The gateway knows no entitlement of this phone: what the core kept is over.
        try {
          await ring.noteOwnEntitlement(signed.ringId, signed.signKey, null);
        } catch (ne) {
          if (ne instanceof RingError && ringGone(ne.failure)) {
            return { kind: 'dropped' };
          }
        }
      }
      return { kind: 'refused', error };
    }
    // The answer is for the Ring and the identity that asked: dropped when they moved on.
    if (!this.current(signed)) {
      return { kind: 'dropped' };
    }
    const pass = response.hosted && response.hosted.ringId === signed.ringId ? response.hosted : null;
    if (response.own) {
      try {
        await ring.noteOwnEntitlement(signed.ringId, signed.signKey, {
          ref: response.own.ref,
          tier: response.own.tier,
          entitledUntil: response.own.entitledUntil,
          ...(response.own.lifetime ? { lifetime: true } : {}),
        });
      } catch (e) {
        if (e instanceof RingError && ringGone(e.failure)) {
          return { kind: 'dropped' };
        }
        // Not written (storage): the next registration writes it.
      }
    }
    let put: PutOutcome | null | undefined;
    if (pass) {
      try {
        put = await ring.putEntitlement(pass.token);
      } catch {
        put = null;
      }
    }
    if (!this.current(signed)) {
      return { kind: 'dropped' };
    }
    return {
      kind: 'ok',
      ringId: signed.ringId,
      signKey: signed.signKey,
      response: { ...response, hosted: pass },
      ...(pass ? { put } : {}),
    };
  }
}
