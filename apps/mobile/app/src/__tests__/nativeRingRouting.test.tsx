// A join that finishes in the core (not through the Pairing screen's own call) reaches the app
// as a snapshot: the app connects and shows the Inbox.
import { Slot } from 'expo-router';
import { act, renderRouter, screen, waitFor } from 'expo-router/testing-library';
import { AppState, Text } from 'react-native';
import { RingProvider, StatusRouter, useRing } from '../ring/context';
import { createNativeRingClient } from '../ring/native';

type NativeSnapshot = { link: { tag: string }; members: unknown[]; hosts: unknown[]; rosterVersion: bigint };
const mockNative = {
  listener: null as null | { onSnapshot(s: NativeSnapshot): void },
  paired: false,
  connect: jest.fn(async () => {}),
};
const mockSnapshot: NativeSnapshot = { link: { tag: 'Idle' }, members: [], hosts: [], rosterVersion: 0n };

jest.mock('ottiri-ffi', () => {
  const tags = (names: string[]) => Object.fromEntries(names.map((n) => [n, n]));
  return {
    AgentState: { Working: 0, NeedsYou: 1, Finished: 2, Ended: 3 },
    KeyProtection: { StrongBox: 0, Tee: 1, SecureEnclave: 2, Software: 3 },
    RosterRole: { Desktop: 0, Daemon: 1, Mobile: 2 },
    StepKind: { Read: 0, Search: 1, Run: 2, Edit: 3, Write: 4, Web: 5, WebSearch: 6, Agent: 7, Wait: 8, Plan: 9, Question: 10, Other: 11 },
    DeviceStatus_Tags: tags(['Unpaired', 'Paired', 'KeysUnavailable']),
    PresenceView_Tags: tags(['Online', 'NeverConnected', 'Closed', 'Unreachable', 'Unknown']),
    Link_Tags: tags(['Idle', 'Connecting', 'Connected', 'Waiting', 'Removed', 'Stopped']),
    RingHandle: {
      open(_dir: string, _push: string, listener: typeof mockNative.listener) {
        mockNative.listener = listener;
        return {
          status: () => mockNative.paired ? {
            tag: 'Paired', inner: { protection: 1, ring: {
              ringId: 'paired-ring', relayUrl: 'wss://relay.invalid', rosterVersion: 1n,
              me: { signKey: 'mobile-key', name: 'phone', role: 2, presence: { tag: 'Unknown' }, isMe: true },
            } },
          } : { tag: 'Unpaired' },
          snapshot: () => mockSnapshot,
          connect: mockNative.connect,
          setForeground() {},
          dispose() {},
        };
      },
    },
  };
});
jest.mock('../../modules/ottiri-vault/src', () => ({
  __esModule: true, default: { ensureInstalled: () => '/data' },
}));

function Inbox() {
  const { status } = useRing();
  return <Text>{status.kind === 'paired' ? status.ring.ringId : 'not paired'}</Text>;
}

function start() {
  const client = createNativeRingClient();
  renderRouter({
    _layout: () => <RingProvider client={client}><StatusRouter /><Slot /></RingProvider>,
    pair: () => <Text>unpaired screen</Text>,
    inbox: Inbox,
  }, { initialUrl: '/pair' });
  expect(screen).toHavePathname('/pair');
}

beforeEach(() => {
  mockNative.listener = null;
  mockNative.paired = false;
  mockNative.connect.mockClear();
  (AppState as { currentState: string }).currentState = 'active';
});

it('a join saved by the core connects once and opens the Inbox', async () => {
  start();
  expect(mockNative.connect).not.toHaveBeenCalled();
  await act(async () => {
    mockNative.paired = true;
    mockNative.listener!.onSnapshot({ ...mockSnapshot, rosterVersion: 1n });
  });
  await waitFor(() => expect(screen).toHavePathname('/inbox'));
  expect(screen.getByText('paired-ring')).toBeTruthy();
  expect(mockNative.connect).toHaveBeenCalledTimes(1);
  // Later snapshots start no other connection.
  await act(async () => { mockNative.listener!.onSnapshot({ ...mockSnapshot, rosterVersion: 1n }); });
  expect(mockNative.connect).toHaveBeenCalledTimes(1);
});

it('a snapshot of an unpaired phone connects nothing and stays on Pair', async () => {
  start();
  await act(async () => { mockNative.listener!.onSnapshot(mockSnapshot); });
  expect(mockNative.connect).not.toHaveBeenCalled();
  expect(screen).toHavePathname('/pair');
  expect(screen.getByText('unpaired screen')).toBeTruthy();
});
