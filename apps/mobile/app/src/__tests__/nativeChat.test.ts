// The native adapter's chat tokens: a delivery the core queued before a forget, a dispose
// or a Host's refusal never reaches the app. The generated bindings are replaced by a stub.

type Listener = { onChat(e: unknown): void };
type SnapListener = { onSnapshot(s: unknown): void };

const mockState: { chats: { host: string; l: Listener; closed: boolean }[]; snap: SnapListener | null } = {
  chats: [],
  snap: null,
};

jest.mock('ottiri-ffi', () => {
  const tags = (names: string[]) => Object.fromEntries(names.map((n) => [n, n]));
  const handle = {
    openChat(host: string, _id: string, l: Listener) {
      const c = { host, l, closed: false };
      mockState.chats.push(c);
      return {
        loadOlder() {},
        close() {
          c.closed = true;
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

import { createNativeRingClient } from '../ring/native';
import type { ChatEvent } from '../ring/types';

const live = { tag: 'State', inner: { state: { tag: 'Live' } } };

function hostView(key: string, session: unknown) {
  return {
    member: { signKey: key, name: key, role: 1, presence: { tag: 'Unknown' }, isMe: false },
    session,
    terminals: [],
    stale: false,
  };
}

function ffiSnap(hosts: unknown[], link: unknown = { tag: 'Connected', inner: { limited: false } }) {
  return { link, members: [], hosts, rosterVersion: BigInt(1) };
}

function setup() {
  mockState.chats = [];
  const client = createNativeRingClient();
  client.subscribe(() => {});
  const got: Record<string, ChatEvent[]> = { a: [], b: [] };
  client.openChat('a', 't1', (e) => got.a.push(e));
  client.openChat('b', 't2', (e) => got.b.push(e));
  const [ca, cb] = mockState.chats;
  return { client, got, ca, cb };
}

describe('native chat tokens', () => {
  it('delivers while open', () => {
    const { got, ca } = setup();
    ca.l.onChat(live);
    expect(got.a).toEqual([{ kind: 'state', state: { kind: 'live' } }]);
  });

  it('a Host refusing this phone revokes its conversations only', () => {
    const { got, ca, cb } = setup();
    mockState.snap?.onSnapshot(
      ffiSnap([hostView('a', { tag: 'Refused', inner: { reason: 'no' } }), hostView('b', { tag: 'Ready' })]),
    );
    // Queued before the refusal, delivered after it.
    ca.l.onChat(live);
    cb.l.onChat(live);
    expect(got.a).toEqual([]);
    expect(got.b).toHaveLength(1);
  });

  it('this phone leaving the Ring revokes every conversation', () => {
    const { got, ca, cb } = setup();
    mockState.snap?.onSnapshot(ffiSnap([], { tag: 'Removed', inner: { error: 'removed' } }));
    ca.l.onChat(live);
    cb.l.onChat(live);
    expect(got).toEqual({ a: [], b: [] });
  });

  it('forget revokes every conversation before the core forgets', async () => {
    const { client, got, ca, cb } = setup();
    const p = client.forget();
    ca.l.onChat(live);
    cb.l.onChat(live);
    await p;
    expect(got).toEqual({ a: [], b: [] });
  });

  it('dispose and close revoke', () => {
    const { client, got, ca, cb } = setup();
    client.dispose();
    ca.l.onChat(live);
    cb.l.onChat(live);
    expect(got).toEqual({ a: [], b: [] });
  });

  it('closing a conversation revokes it and closes its native handle once', () => {
    mockState.chats = [];
    const client = createNativeRingClient();
    client.subscribe(() => {});
    const got: ChatEvent[] = [];
    const other: ChatEvent[] = [];
    const sub = client.openChat('a', 't1', (e) => got.push(e));
    client.openChat('b', 't2', (e) => other.push(e));
    const [ca, cb] = mockState.chats;
    expect(() => sub.close()).not.toThrow();
    expect(() => sub.close()).not.toThrow();
    expect(ca.closed).toBe(true);
    ca.l.onChat(live);
    cb.l.onChat(live);
    expect(got).toEqual([]);
    expect(other).toHaveLength(1);
  });
});

describe('native Terminal names', () => {
  it('maps optional custom title separately across set, automatic update, clear and reconnect snapshots', () => {
    const client = createNativeRingClient();
    const got: import('../ring/types').Snapshot[] = [];
    client.subscribe((s) => got.push(s));
    const publish = (title?: string, customTitle?: string) => {
      mockState.snap?.onSnapshot(ffiSnap([{
        ...hostView('a', { tag: 'Ready' }),
        terminals: [{ id: 't1', agent: 'claude', cwd: '/p', title, customTitle, unread: false, createdAtMs: BigInt(0) }],
      }]));
      return got.at(-1)?.hosts[0].terminals[0];
    };
    expect(publish('Automatic', 'Shared')).toMatchObject({ title: 'Automatic', customTitle: 'Shared' });
    expect(publish('Latest', 'Shared')).toMatchObject({ title: 'Latest', customTitle: 'Shared' });
    expect(publish('Latest')).toMatchObject({ title: 'Latest', customTitle: undefined });
    mockState.snap?.onSnapshot(ffiSnap([], { tag: 'Connecting', inner: { attempt: BigInt(1) } }));
    expect(publish(undefined, 'Reconnected')).toMatchObject({ title: undefined, customTitle: 'Reconnected' });
    expect(publish()).toMatchObject({ title: undefined, customTitle: undefined });
    client.dispose();
  });
});


it('forwards optional completion records and negotiated feature provenance through native snapshots', () => {
  const client = createNativeRingClient();
  const got: import('../ring/types').Snapshot[] = [];
  client.subscribe((s) => got.push(s));
  const completionAttention = { completionId: 'observed-f', inputHandled: true };
  mockState.snap?.onSnapshot(ffiSnap([{
    ...hostView('a', { tag: 'Offline' }), stale: true,
    features: { completionAttention: true },
    terminals: [{ id: 't1', agent: 'claude', cwd: '/p', createdAtMs: 0n, unread: false, completionAttention }],
  }]));
  expect(got.at(-1)?.hosts[0]).toMatchObject({ features: { completionAttention: true }, stale: true,
    terminals: [{ completionAttention }] });
  client.dispose();
});

it('brings what a step does, a no, and a failed command, and an older core says none of it', () => {
  const { got, ca } = setup();
  const entry = (id: string, tag: string, inner: object) => ({ id, atMs: BigInt(5), item: { tag, inner } });
  const call = { name: 'Edit', summary: 'a', truncated: false };
  const result = { text: '', error: false, truncated: false };
  ca.l.onChat({
    tag: 'Append',
    inner: {
      entries: [
        entry('1', 'ToolCall', { ...call, step: { kind: 6, target: 'tides', about: 'Look it up', added: 1, removed: 0 } }),
        entry('2', 'ToolCall', call),
        entry('3', 'ToolResult', { ...result, declined: true }),
        entry('4', 'ToolResult', result),
        entry('5', 'CommandFailed', { command: 'npm test' }),
        entry('6', 'Compacted', { summary: 'What was done', truncated: false }),
      ],
    },
  });
  const [e] = got.a;
  const items = e.kind === 'append' ? e.entries.map((x) => x.item) : [];
  expect(items[0]).toMatchObject({ kind: 'tool-call', step: { kind: 'web-search', target: 'tides', about: 'Look it up', added: 1, removed: 0 } });
  expect(items[1]).not.toHaveProperty('step');
  expect(items[2]).toMatchObject({ kind: 'tool-result', declined: true });
  expect(items[3]).not.toHaveProperty('declined');
  expect(items[4]).toEqual({ kind: 'command-failed', command: 'npm test' });
  expect(items[5]).toEqual({ kind: 'compacted', summary: 'What was done', truncated: false });
});
