// The native adapter's Terminal View: events convert to the app's types, and a delivery the
// core queued before a close, a dispose, a forget or a Host's refusal never reaches the app.

type Listener = { onEvent(e: unknown): void };
type SnapListener = { onSnapshot(s: unknown): void };

const mockState: {
  lives: { host: string; l: Listener; closed: boolean; closes: number; calls: string[] }[];
  snap: SnapListener | null;
  inputs?: unknown[][];
} = { lives: [], snap: null };

jest.mock('ottiri-ffi', () => {
  const tags = (names: string[]) => Object.fromEntries(names.map((n) => [n, n]));
  const handle = {
    openLive(host: string, id: string, l: Listener) {
      if (id === 'bad') {
        throw new Error('not a Terminal id');
      }
      const v = { host, l, closed: false, closes: 0, calls: [] as string[] };
      mockState.lives.push(v);
      return {
        input(s: string, id?: string, epoch?: bigint) {
          (mockState.inputs ??= []).push([s, id, epoch]);
          v.calls.push(`input:${s}`);
          return true;
        },
        resize(c: number, r: number) {
          v.calls.push(`resize:${c}x${r}`);
        },
        close() {
          v.closed = true;
          v.closes += 1;
        },
      };
    },
    forget: async () => {},
    dispose() {},
  };
  return {
    AgentState: { Working: 0, NeedsYou: 1, Finished: 2, Ended: 3 },
    KeyProtection: { StrongBox: 0, Tee: 1, SecureEnclave: 2, Software: 3 },
    RosterRole: { Desktop: 0, Daemon: 1, Mobile: 2 },
    Speaker: { User: 0, Agent: 1 },
    StepKind: { Read: 0, Search: 1, Run: 2, Edit: 3, Write: 4, Web: 5, WebSearch: 6, Agent: 7, Wait: 8, Plan: 9, Question: 10, Other: 11 },
    UpdateSide: { App: 0, Daemon: 1 },
    ChatEvent_Tags: tags(['Reset', 'Append', 'Older', 'OlderFailed', 'State']),
    ChatItemView_Tags: tags(['User', 'Agent', 'ToolCall', 'ToolResult', 'CommandFailed', 'Compacted']),
    ChatState_Tags: tags(['Connecting', 'Live', 'Unsupported', 'Unavailable', 'Gone']),
    LiveEvent_Tags: tags(['State', 'Size', 'Output', 'Exit']),
    LiveState_Tags: tags(['Waiting', 'Live', 'Unsupported', 'Refused', 'Gone']),
    DeviceStatus_Tags: tags(['Unpaired', 'Paired', 'KeysUnavailable']),
    HostSession_Tags: tags(['Offline', 'Opening', 'Ready', 'NeedsUpdate', 'Refused', 'Failed']),
    Link_Tags: tags(['Idle', 'Connecting', 'Connected', 'Waiting', 'Removed', 'Stopped']),
    PresenceView_Tags: tags(['Online', 'NeverConnected', 'Closed', 'Unreachable', 'Unknown']),
    PushHostState_Tags: tags(['Unsupported', 'Off', 'Pending', 'Registered', 'Failed']),
    FfiError: { instanceOf: () => false },
    FfiError_Tags: {},
    RingHandle: {
      open(_dir: string, _pushDir: string, l: SnapListener) {
        mockState.snap = l;
        return handle;
      },
    },
    parseOffer: () => {
      throw new Error('unused');
    },
  };
});

jest.mock('../../modules/ottiri-vault/src', () => ({
  __esModule: true,
  default: { ensureInstalled: () => '/data' },
}));

import { createNativeRingClient, liveEvent } from '../ring/native';
import type { LiveEvent } from '../ring/types';

const liveState = { tag: 'State', inner: { state: { tag: 'Live' } } };

function hostView(key: string, session: unknown) {
  return {
    member: { signKey: key, name: key, role: 1, presence: { tag: 'Unknown' }, isMe: false },
    session,
    terminals: [],
    stale: false,
  };
}

function setup() {
  mockState.lives = [];
  const client = createNativeRingClient();
  client.subscribe(() => {});
  const got: LiveEvent[] = [];
  const t = client.openLive('a', 't1', (e) => got.push(e));
  return { client, got, t, v: mockState.lives[0] };
}

describe('native Terminal View', () => {
  it('converts every event', () => {
    expect(liveEvent({ tag: 'Size', inner: { cols: 80, rows: 24 } } as never)).toEqual({
      kind: 'size',
      cols: 80,
      rows: 24,
    });
    expect(liveEvent({ tag: 'Output', inner: { b64: 'aGk=' } } as never)).toEqual({ kind: 'output', b64: 'aGk=' });
    expect(liveEvent({ tag: 'Exit', inner: { code: 2 } } as never)).toEqual({ kind: 'exit', code: 2 });
    expect(liveEvent({ tag: 'State', inner: { state: { tag: 'Refused', inner: { reason: 'no' } } } } as never)).toEqual({
      kind: 'state',
      state: { kind: 'refused', reason: 'no' },
    });
    expect(liveEvent({ tag: 'State', inner: { state: { tag: 'Waiting' } } } as never)).toEqual({
      kind: 'state',
      state: { kind: 'waiting' },
    });
  });

  it('delivers while open; input and a clamped resize pass through', () => {
    const { got, t, v } = setup();
    v.l.onEvent(liveState);
    expect(got).toEqual([{ kind: 'state', state: { kind: 'live' } }]);
    mockState.inputs = [];
    expect(t.input('x', 'observed-f', 7)).toBe(true);
    expect(mockState.inputs).toEqual([['x', 'observed-f', 7n]]);
    t.resize(5000, 0.5);
    expect(v.calls).toEqual(['input:x', 'resize:1000x2']);
  });

  it('close revokes: nothing queued before reaches the app, input is off', () => {
    const { got, t, v } = setup();
    t.close();
    t.close();
    v.l.onEvent(liveState);
    expect(got).toEqual([]);
    expect(v.closed).toBe(true);
    expect(t.input('x')).toBe(false);
  });

  it('a Host refusing this phone, forget and dispose revoke', async () => {
    let s = setup();
    mockState.snap?.onSnapshot({
      link: { tag: 'Connected', inner: { limited: false } },
      members: [],
      hosts: [hostView('a', { tag: 'Refused', inner: { reason: 'no' } })],
      rosterVersion: BigInt(1),
    });
    s.v.l.onEvent(liveState);
    expect(s.got).toEqual([]);
    s = setup();
    await s.client.forget();
    s.v.l.onEvent(liveState);
    expect(s.got).toEqual([]);
    s = setup();
    s.client.dispose();
    s.v.l.onEvent(liveState);
    expect(s.got).toEqual([]);
  });

  it('opening another view revokes the one before; closing the old handle leaves the new one', () => {
    const { client, got: gotA, t: a, v: va } = setup();
    const gotB: LiveEvent[] = [];
    const b = client.openLive('a', 't2', (e) => gotB.push(e));
    const vb = mockState.lives[1];
    // A's listener, saved by the core before the switch, is called later: nothing.
    va.l.onEvent(liveState);
    expect(gotA).toEqual([]);
    expect(a.input('x')).toBe(false);
    // Closing A's handle now never touches B.
    a.close();
    vb.l.onEvent(liveState);
    expect(gotB).toEqual([{ kind: 'state', state: { kind: 'live' } }]);
    expect(b.input('y')).toBe(true);
    // B is still revoked by a dispose (its token is the current one).
    client.dispose();
    vb.l.onEvent(liveState);
    expect(gotB).toHaveLength(1);
  });

  it('a replacement that fails to open never leaves the view before attached', async () => {
    const { client, got, t: a, v: va } = setup();
    const gotB: LiveEvent[] = [];
    const b = client.openLive('a', 'bad', (e) => gotB.push(e));
    expect(mockState.lives).toHaveLength(1);
    // A's listener is revoked (the app moved on), but A's native view is still open
    // until its own close, which closes it exactly once.
    va.l.onEvent(liveState);
    expect(got).toEqual([]);
    expect(va.closed).toBe(false);
    a.close();
    a.close();
    expect(va.closes).toBe(1);
    b.close();
    await Promise.resolve();
    expect(gotB).toEqual([]);
  });

  it('a revoked view (dispose) is still closed natively once', () => {
    const { client, t, v } = setup();
    client.dispose();
    t.close();
    t.close();
    expect(v.closes).toBe(1);
  });
});
