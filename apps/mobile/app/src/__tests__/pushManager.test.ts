import { FakeRingClient, fakeSummary } from '../ring/fake';
import { RingError, type PushEnrollment } from '../ring/types';
import type { DeviceRegistration, PushDevice } from '../gateway/controller';
import {
  EXPIRES_WITHIN_S,
  REFRESH_AFTER_MS,
  shouldRegister,
  syncPush,
  tokenDigest,
  type SyncDeps,
} from '../push/manager';
import { pushTexts } from '../push/texts';
import type { PushPermission, PushToken } from '../../modules/ottiri-push/src';

const NOW = 1_800_000_000_000;
const BLOB_EXPIRES = NOW / 1000 + 30 * 86400;
const androidToken: PushToken = { platform: 'android', token: 'fcm-token-1' };

function paired() {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  return fake;
}

const okBlob = (blob: string): DeviceRegistration => ({
  kind: 'ok',
  ringId: fakeSummary.ringId,
  signKey: 'me-key',
  blob,
  blobExpiresAtS: BLOB_EXPIRES,
});

/** The one registration path (the gateway controller's `registerDevice`), scripted. */
function registrar(answer?: (d: PushDevice) => Promise<DeviceRegistration>) {
  const reqs: PushDevice[] = [];
  const register = jest.fn(async (d: PushDevice) => {
    reqs.push(d);
    return answer ? answer(d) : okBlob('opb1.blob');
  });
  return { reqs, register };
}

function deps(over: Partial<SyncDeps> & { permission?: PushPermission; token?: PushToken | null } = {}): SyncDeps {
  const { permission = 'granted', token = androidToken, ...rest } = over;
  return {
    native: { permission: async () => permission, getToken: async () => token },
    client: paired(),
    register: registrar().register,
    texts: pushTexts('Ottiri'),
    now: () => NOW,
    isCurrent: () => true,
    ...rest,
  };
}

describe('syncPush', () => {
  it('(a) all triggers off: no gateway call; the core keeps registering false/false/false', async () => {
    const fake = paired();
    await fake.setPushTriggers({ needsYou: false, finished: false, asksAccess: false });
    const gw = registrar();
    const s = await syncPush(deps({ client: fake, register: gw.register }));
    expect(gw.register).not.toHaveBeenCalled();
    expect(s).toEqual({
      permission: 'granted',
      enrollment: 'off',
      triggers: { needsYou: false, finished: false, asksAccess: false },
    });
    expect(fake.pushCommits).toEqual([]);
  });

  it('(a2) only access requests on: push stays on and registers', async () => {
    const fake = paired();
    await fake.setPushTriggers({ needsYou: false, finished: false, asksAccess: true });
    const gw = registrar();
    const s = await syncPush(deps({ client: fake, register: gw.register }));
    expect(gw.register).toHaveBeenCalled();
    expect(s?.enrollment).toBe('active');
    expect(fake.pushCommits).toHaveLength(1);
  });

  it('(b) permission denied: push is cleared on this phone', async () => {
    const fake = paired();
    fake.pushEnrollment = { registeredAtMs: NOW, expiresAtS: NOW / 1000 + 86400 * 5, tokenDigest: 'x' };
    const gw = registrar();
    const s = await syncPush(deps({ client: fake, register: gw.register, permission: 'denied' }));
    expect(s?.enrollment).toBe('permission-off');
    expect(fake.calls).toContain('clearPushEnrollment');
    expect(fake.pushEnrollment).toBeUndefined();
    expect(gw.register).not.toHaveBeenCalled();
    // Never asked: off, nothing cleared, nothing asked.
    const f2 = paired();
    const s2 = await syncPush(deps({ client: f2, permission: 'undetermined' }));
    expect(s2?.enrollment).toBe('off');
    expect(f2.calls).not.toContain('clearPushEnrollment');
  });

  it('(c) no token: unavailable', async () => {
    const gw = registrar();
    const s = await syncPush(deps({ token: null, register: gw.register }));
    expect(s?.enrollment).toBe('unavailable');
    expect(gw.register).not.toHaveBeenCalled();
  });

  it('(d) no gateway controller: unavailable', async () => {
    const s = await syncPush(deps({ register: null }));
    expect(s?.enrollment).toBe('unavailable');
  });

  it('(e) the happy path: the destination for this Ring, then the commit with the blob, its own expiry and the texts', async () => {
    const fake = paired();
    const gw = registrar();
    const s = await syncPush(deps({ client: fake, register: gw.register }));
    expect(s).toEqual({ permission: 'granted', enrollment: 'active', triggers: { needsYou: true, finished: true, asksAccess: true } });
    // No proof here: which one entitles this phone is the controller's to know.
    expect(gw.reqs).toEqual([{ ringId: fakeSummary.ringId, token: 'fcm-token-1' }]);
    expect(fake.pushCommits).toHaveLength(1);
    const c = fake.pushCommits[0];
    expect(c).toMatchObject({
      ringId: fakeSummary.ringId,
      identity: 'me-key',
      revision: 1,
      blob: 'opb1.blob',
      expiresAtS: BLOB_EXPIRES,
      tokenDigest: tokenDigest(androidToken),
    });
    expect(c.texts).toEqual(pushTexts('Ottiri'));
    // iOS: apnsEnv goes along.
    const ios = registrar();
    await syncPush(deps({ register: ios.register, token: { platform: 'ios', token: 'abcd', apnsEnv: 'development' } }));
    expect(ios.reqs[0]).toEqual({ ringId: fakeSummary.ringId, token: 'abcd', apnsEnv: 'development' });
  });

  it('(f) what the registration said maps; an error keeps the registration there is', async () => {
    const says = (r: DeviceRegistration) => registrar(async () => r).register;
    // No entitlement of this phone (the Ring's Hosted time from another device included).
    expect((await syncPush(deps({ register: says({ kind: 'needs-access' }) })))?.enrollment).toBe('needs-access');
    expect((await syncPush(deps({ register: says({ kind: 'unavailable' }) })))?.enrollment).toBe('unavailable');
    expect((await syncPush(deps({ register: says({ kind: 'error' }) })))?.enrollment).toBe('error');
    const fake = paired();
    // An old but still valid registration, due for its daily refresh.
    fake.pushEnrollment = {
      registeredAtMs: NOW - REFRESH_AFTER_MS - 1,
      expiresAtS: NOW / 1000 + 3 * 86400,
      tokenDigest: tokenDigest(androidToken),
    };
    const s = await syncPush(deps({ client: fake, register: says({ kind: 'error' }) }));
    expect(s?.enrollment).toBe('active');
    expect(fake.calls).not.toContain('clearPushEnrollment');
    // A registration that throws is an error too: a sync never throws.
    const thrown = registrar(async () => Promise.reject(new Error('boom'))).register;
    expect((await syncPush(deps({ register: thrown })))?.enrollment).toBe('error');
  });

  it('an answer for another Ring or another identity is never committed', async () => {
    const fake = paired();
    const other = registrar(async () => ({ ...okBlob('opb1.other'), ringId: 'an0therRingIdAbCdEfGhIjKlMnOpQrStUvWxYz01' }));
    expect(await syncPush(deps({ client: fake, register: other.register }))).toBeNull();
    const stranger = registrar(async () => ({ ...okBlob('opb1.other'), signKey: 'other-key' }));
    expect(await syncPush(deps({ client: fake, register: stranger.register }))).toBeNull();
    // The Ring changed while the registration ran: the registrar dropped the answer.
    const dropped = registrar(async () => ({ kind: 'dropped' }));
    expect(await syncPush(deps({ client: fake, register: dropped.register }))).toBeNull();
    expect(fake.calls.filter((c) => c.startsWith('setPushEnrollment'))).toEqual([]);
  });

  it('(g) registers again on a new token, after 24 h, when expiring; never otherwise', () => {
    const digest = tokenDigest(androidToken);
    const e: PushEnrollment = { registeredAtMs: NOW - 1000, expiresAtS: NOW / 1000 + 5 * 86400, tokenDigest: digest };
    expect(shouldRegister(undefined, digest, NOW)).toBe(true);
    expect(shouldRegister(e, digest, NOW)).toBe(false);
    expect(shouldRegister(e, tokenDigest({ platform: 'android', token: 'other' }), NOW)).toBe(true);
    expect(shouldRegister({ ...e, registeredAtMs: NOW - REFRESH_AFTER_MS }, digest, NOW)).toBe(true);
    expect(shouldRegister({ ...e, registeredAtMs: NOW - REFRESH_AFTER_MS + 1 }, digest, NOW)).toBe(false);
    expect(shouldRegister({ ...e, expiresAtS: NOW / 1000 + EXPIRES_WITHIN_S - 1 }, digest, NOW)).toBe(true);
    expect(shouldRegister({ ...e, expiresAtS: NOW / 1000 + EXPIRES_WITHIN_S }, digest, NOW)).toBe(false);
    // A registration that is good: no gateway call, active.
  });

  it('a good registration is not asked again, unless forced (a new token)', async () => {
    const fake = paired();
    fake.pushEnrollment = { registeredAtMs: NOW - 1000, expiresAtS: NOW / 1000 + 5 * 86400, tokenDigest: tokenDigest(androidToken) };
    const gw = registrar();
    expect((await syncPush(deps({ client: fake, register: gw.register })))?.enrollment).toBe('active');
    expect(gw.register).not.toHaveBeenCalled();
    await syncPush(deps({ client: fake, register: gw.register, force: true }));
    expect(gw.register).toHaveBeenCalledTimes(1);
  });
});

describe('superseded syncs', () => {
  it('a response that arrives after Forget and pairing again writes nothing', async () => {
    const fake = paired();
    let release!: () => void;
    const gw = registrar(
      () =>
        new Promise((resolve) => {
          release = () =>
            resolve(okBlob('opb1.old'));
        }),
    );
    let epoch = 0;
    const mine = epoch;
    const p = syncPush(deps({ client: fake, register: gw.register, isCurrent: () => epoch === mine }));
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    // Forget and pair again while the gateway answers.
    await fake.forget();
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    epoch += 1;
    release();
    expect(await p).toBeNull();
    expect(fake.pushCommits).toEqual([]);
  });

  it('even when the app does not notice, the core refuses the stale commit', async () => {
    const fake = paired();
    let release!: () => void;
    const gw = registrar(
      () =>
        new Promise((resolve) => {
          release = () =>
            resolve(okBlob('opb1.old'));
        }),
    );
    const p = syncPush(deps({ client: fake, register: gw.register }));
    for (let i = 0; i < 5; i++) await Promise.resolve();
    await fake.forget();
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    release();
    expect(await p).toBeNull();
    expect(fake.calls).toContain('setPushEnrollment:opb1.old');
    expect(fake.pushCommits).toEqual([]);
  });

  it('reversed token-refresh completion: the older answer loses', async () => {
    const fake = paired();
    const releases: ((blob: string) => void)[] = [];
    const gw = registrar(
      () =>
        new Promise((resolve) => {
          releases.push((blob) => resolve(okBlob(blob)));
        }),
    );
    const older = syncPush(deps({ client: fake, register: gw.register, token: { platform: 'android', token: 'old' } }));
    const newer = syncPush(deps({ client: fake, register: gw.register, token: { platform: 'android', token: 'new' } }));
    for (let i = 0; i < 5; i++) await Promise.resolve();
    expect(releases).toHaveLength(2);
    releases[1]('opb1.new');
    expect((await newer)?.enrollment).toBe('active');
    releases[0]('opb1.old');
    expect(await older).toBeNull();
    expect(fake.pushCommits.map((c) => c.blob)).toEqual(['opb1.new']);
    expect(fake.pushEnrollment?.tokenDigest).toBe(tokenDigest({ platform: 'android', token: 'new' }));
  });

  it('a stale refusal is no error', async () => {
    const fake = paired();
    fake.setPushEnrollment = async () => {
      throw new RingError({ kind: 'stale', reason: 'enrollment' });
    };
    expect(await syncPush(deps({ client: fake }))).toBeNull();
  });
});
