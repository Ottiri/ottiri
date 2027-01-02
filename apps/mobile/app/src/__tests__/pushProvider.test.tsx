import { act, render } from '@testing-library/react-native';
import { AppState, Text, type AppStateStatus } from 'react-native';
import { PushProvider, usePush } from '../push/PushProvider';
import type { PushStatus } from '../push/manager';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Host, Notice, Snapshot } from '../ring/types';
import { GatewayProvider } from '../gateway/GatewayProvider';
import type { OttiriPushModule } from '../../modules/ottiri-push/src';
import { allFeatures, host, snap, terminal } from '../../test/fixtures';

let appState: ((s: AppStateStatus) => void)[] = [];

beforeEach(() => {
  appState = [];
  jest.spyOn(AppState, 'addEventListener').mockImplementation((_type, h) => {
    const f = h as (s: AppStateStatus) => void;
    appState.push(f);
    return { remove: () => (appState = appState.filter((x) => x !== f)) } as unknown as ReturnType<
      typeof AppState.addEventListener
    >;
  });
});

afterEach(() => jest.restoreAllMocks());

async function flush() {
  await act(async () => {
    for (let i = 0; i < 30; i += 1) {
      await Promise.resolve();
    }
  });
}

function nativeWith(over: Partial<OttiriPushModule> & { emitOnAsk: boolean; changedOnce?: boolean }) {
  const tokenListeners = new Set<() => void>();
  const state = { asks: 0, changed: over.changedOnce ?? false, token: 'same-token' as string | null };
  const native: OttiriPushModule = {
    pushDir: () => '/push',
    permission: async () => 'granted',
    requestPermission: async () => 'granted',
    getToken: async () => {
      state.asks += 1;
      if (over.emitOnAsk) {
        // Like APNs answering every ask, also with the same token again.
        queueMicrotask(() => tokenListeners.forEach((cb) => cb()));
      }
      return state.token ? { platform: 'ios', token: state.token, apnsEnv: 'development' } : null;
    },
    deleteToken: async () => undefined,
    takeTokenChanged: () => {
      const c = state.changed;
      state.changed = false;
      return c;
    },
    takeTap: () => null,
    keepNotices: () => {},
    clearDelivered: () => {},
    openSettings: () => {},
    addListener: ((event: string, cb: () => void) => {
      if (event === 'onToken') {
        tokenListeners.add(cb);
      }
      return { remove: () => tokenListeners.delete(cb) };
    }) as never,
  };
  return { native, state, emit: () => tokenListeners.forEach((cb) => cb()) };
}

const GRANT = {
  ref: 'grant:phone:me-key',
  tier: 'push',
  entitledUntil: 4_000_000_000,
  hosted: null,
};

/**
 * The real path: PushProvider → the gateway controller's `registerDevice` → the Rust
 * core's signature (the fake's) → `POST /v2/register`. `entitled: false`: the gateway knows no
 * entitlement of this phone.
 */
function setup(native: OttiriPushModule, o: { entitled?: boolean; snapshot?: Partial<Snapshot> } = {}) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(snap([], { ringId: fakeSummary.ringId, ...o.snapshot }));
  /** Every registration sent: its URL and the signed request. */
  const registers: string[] = [];
  const sent: { deviceToken?: string; apnsEnv?: string; ringId: string; proof: { type: string } }[] = [];
  const fetchImpl = jest.fn(async (url: string, init: { body: string }) => {
    registers.push(url);
    const req = JSON.parse((JSON.parse(init.body) as { request: string }).request) as (typeof sent)[number];
    sent.push(req);
    if (o.entitled === false || req.proof.type !== 'grant') {
      return { status: 402, text: async () => JSON.stringify({ error: { code: 'subscription_inactive', message: 'none' } }) };
    }
    return {
      status: 200,
      text: async () =>
        JSON.stringify({ ...GRANT, ...(req.deviceToken ? { pushBlob: `opb1.${sent.length}`, pushBlobExpiresAt: 4_000_000_000 } : {}) }),
    };
  });
  let status: PushStatus | null = null;
  function Probe() {
    status = usePush()?.status ?? null;
    return <Text>app</Text>;
  }
  render(
    <RingProvider client={fake}>
      <GatewayProvider
        fetchImpl={fetchImpl}
        config={{ gatewayUrl: 'https://gw.example', gatewayKeys: ['k'] }}
      >
        <PushProvider native={native} offered>
          <Probe />
        </PushProvider>
      </GatewayProvider>
    </RingProvider>,
  );
  return { fake, registers, sent, status: () => status };
}

async function settle() {
  for (let i = 0; i < 6; i += 1) {
    await flush();
  }
}

describe('PushProvider', () => {
  // What was seen elsewhere goes here too, as soon as the phone hears it; what an old list says,
  // or a computer that does not tell notices, removes nothing.
  it('of a computer’s notifications only those stay that it still lists as not seen', async () => {
    const keepNotices = jest.fn();
    const n = nativeWith({ emitOnAsk: false });
    const { fake } = setup({ ...n.native, keepNotices });
    const notice = (id: string, seen: boolean): Notice => ({ id, kind: 'finished', atMs: 1, seen, title: 'Import', below: [] });
    const show = async (list: Notice[], over: Partial<Host> = {}) => {
      const h = host('h', { kind: 'online', since: 1 }, { kind: 'ready' }, [terminal('t', { notices: list })], { features: { ...allFeatures, notices: true }, pushThread: 'of-h', syncedAtMs: 1, ...over });
      await act(async () => fake.emit(snap([h], { ringId: fakeSummary.ringId })));
    };
    // The session is there before its first list.
    await show([], { syncedAtMs: undefined });
    expect(keepNotices).not.toHaveBeenCalled();
    await show([notice('a', false), notice('b', true)]);
    expect(keepNotices.mock.calls).toEqual([['of-h', ['a']]]);
    await show([notice('a', true)], { stale: true });
    await show([notice('a', true)], { features: allFeatures });
    expect(keepNotices).toHaveBeenCalledTimes(1);
    await show([notice('a', true)]);
    expect(keepNotices).toHaveBeenLastCalledWith('of-h', []);
  });

  it('a platform that reports the same token on every ask syncs once (no feedback loop)', async () => {
    const n = nativeWith({ emitOnAsk: true });
    const { fake, registers } = setup(n.native);
    await settle();
    // One registration for the controller and the push sync together: never two.
    expect(registers).toEqual(['https://gw.example/v2/register']);
    expect(fake.pushCommits).toHaveLength(1);
    const asks = n.state.asks;
    await settle();
    expect(n.state.asks).toBe(asks);
    // The mount, the gateway controller's arrival and this phone's entitlement each ask
    // for the token once at most; then nothing more.
    expect(asks).toBeLessThanOrEqual(3);
  });

  it('a token that really changed: exactly one forced sync', async () => {
    const n = nativeWith({ emitOnAsk: false });
    const { fake, registers } = setup(n.native);
    await settle();
    expect(registers).toHaveLength(1);
    n.state.token = 'new-token';
    n.state.changed = true;
    await act(async () => {
      n.emit();
      n.emit();
    });
    await settle();
    expect(registers).toHaveLength(2);
    expect(fake.pushCommits).toHaveLength(2);
    await settle();
    expect(registers).toHaveLength(2);
  });

  it('a first token that comes after getToken gave up: one forced sync then', async () => {
    // The native contract: getToken resolved without a token (its timeout); the token that
    // comes later sets the changed flag and emits onToken (nobody waits for it any more).
    const n = nativeWith({ emitOnAsk: false });
    n.state.token = null;
    const { fake, sent } = setup(n.native);
    await settle();
    // No destination yet: only the controller's own check went out, without one.
    expect(sent.filter((r) => r.deviceToken !== undefined)).toEqual([]);
    expect(fake.pushCommits).toHaveLength(0);
    n.state.token = 'late-token';
    n.state.changed = true;
    await act(async () => {
      n.emit();
    });
    await settle();
    expect(sent.filter((r) => r.deviceToken !== undefined)).toHaveLength(1);
    expect(fake.pushCommits).toHaveLength(1);
  });

  it('APNs failed, then works: the next sync (back in front) gets the token and registers', async () => {
    const n = nativeWith({ emitOnAsk: false });
    n.state.token = null;
    const { sent } = setup(n.native);
    const withToken = () => sent.filter((r) => r.deviceToken !== undefined);
    await settle();
    expect(withToken()).toEqual([]);
    const asks = n.state.asks;
    // The failure was reported without a token: no event, nothing loops.
    await settle();
    expect(n.state.asks).toBe(asks);
    n.state.token = 'now-works';
    await act(async () => {
      appState.forEach((f) => f('active'));
    });
    await settle();
    expect(withToken()).toHaveLength(1);
  });

  it("Hosted from another device, no entitlement of this phone: needs access of its own, and the pass is never the push proof", async () => {
    const n = nativeWith({ emitOnAsk: false });
    const { fake, sent, status } = setup(n.native, {
      entitled: false,
      snapshot: {
        relayHosted: true,
        entitlement: {
          token: 'oet1.ring',
          tier: 'hosted',
          purchaseRef: 'grant:ring:other',
          issuedAt: Math.floor(Date.now() / 1000) - 60,
          expiresAt: 4_000_000_000,
          hostedUntil: 4_000_000_000,
          verified: true,
          expired: false,
        },
      },
    });
    await settle();
    expect(status()?.enrollment).toBe('needs-access');
    expect(fake.pushCommits).toEqual([]);
    // Asked once for both (the controller's check and the push sync), with the grant proof.
    expect(sent.map((r) => r.proof.type)).toEqual(['grant']);
    // Back in front: the gateway is not asked again on every sync.
    await act(async () => {
      appState.forEach((f) => f('active'));
    });
    await settle();
    expect(sent.filter((r) => r.proof.type === 'grant')).toHaveLength(1);
    expect(sent.some((r) => r.proof.type === 'hosted' && r.deviceToken !== undefined)).toBe(false);
  });

  it('an entitlement that appears (a code entered on the computer) starts a sync that registers', async () => {
    const n = nativeWith({ emitOnAsk: false });
    const { fake, sent, status } = setup(n.native, { entitled: false });
    await settle();
    expect(status()?.enrollment).toBe('needs-access');
    const before = sent.length;
    // The core kept an entitlement of this phone: the snapshot shows it.
    await act(async () => {
      await fake.noteOwnEntitlement(fakeSummary.ringId, 'me-key', {
        ref: 'grant:phone:me-key',
        tier: 'push',
        entitledUntil: 4_000_000_000,
            });
    });
    await settle();
    expect(sent.length).toBe(before + 1);
    expect(sent.at(-1)).toMatchObject({ deviceToken: 'same-token', proof: { type: 'grant' } });
  });
});
