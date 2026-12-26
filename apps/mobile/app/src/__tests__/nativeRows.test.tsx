// The two Agent access rows the device passes did not reach, built from the core's own
// records (the generated UniFFI types, converted by the native adapter as the app does):
// the left-in-input notice in the Chat View and a Ring removal request on the Agent access
// screen (read-only, Decline only, and its three outcomes once answered).
jest.mock('../../modules/ottiri-ffi/src/generated/ottiri_ffi-ffi', () => ({
  __esModule: true,
  default: new Proxy({}, { get: () => () => { throw new Error('native'); } }),
}));
jest.mock('ottiri-ffi', () => jest.requireActual('../../modules/ottiri-ffi/src/generated/ottiri_ffi'));
jest.mock('../../modules/ottiri-vault/src', () => ({ __esModule: true, default: { ensureInstalled: () => '/data' } }));
jest.mock('../../modules/ottiri-push/src', () => ({ __esModule: true, default: null }));
jest.mock('../security/AppLockProvider', () => ({
  useAppLock: () => ({ locked: false, isLocked: () => false }),
}));
jest.mock('expo-local-authentication', () => ({
  SecurityLevel: { NONE: 0, SECRET: 1, BIOMETRIC_WEAK: 2, BIOMETRIC_STRONG: 3 },
  hasHardwareAsync: jest.fn(),
  getEnrolledLevelAsync: jest.fn(),
  authenticateAsync: jest.fn(),
}));

import { Stack } from 'expo-router';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import * as LocalAuthentication from 'expo-local-authentication';
import { Text } from 'react-native';
import {
  ChatEvent as FfiChatEvent,
  ChatSenderView,
  OutcomeStateView,
  RequestStateView,
  RequestedRightView,
  type RightsView,
} from '../../modules/ottiri-ffi/src/generated/ottiri_ffi';
import AccessRoute from '../app/terminal/[host]/[id]/access';
import TerminalScreen from '../app/terminal/[host]/[id]';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import { chatEvent, rights } from '../ring/native';
import type { Host } from '../ring/types';
import { strings } from '../strings';
import { AppearanceProvider } from '../theme/AppearanceProvider';
import { ChatPreferencesProvider } from '../theme/ChatPreferencesProvider';
import { clearReplies } from '../ui/replyStore';
import { host, snap, terminal } from '../../test/fixtures';

const a = strings.access;
const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const streaming = { version: '1', protocol: 1, capabilities: ['session.stream'] };

afterEach(() => clearReplies());

function start(hosts: Host[], initialUrl: string) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(snap(hosts));
  renderRouter(
    {
      _layout: () => (
        <AppearanceProvider>
          <ChatPreferencesProvider>
            <RingProvider client={fake}>
              <Stack />
            </RingProvider>
          </ChatPreferencesProvider>
        </AppearanceProvider>
      ),
      'terminal/[host]/[id]': TerminalScreen,
      'terminal/[host]/[id]/access': AccessRoute,
      'terminal/[host]/[id]/raw': () => <Text>terminal view</Text>,
      inbox: () => <Text>inbox</Text>,
    },
    { initialUrl },
  );
  return fake;
}

const bee = new ChatSenderView.Terminal({ terminal: { terminal: 'B' }, name: 'Bee', agent: 'claude', hostName: 'laptop' });

function send(fake: FakeRingClient, reply: string, leftInInput: boolean) {
  const e = chatEvent(new FfiChatEvent.AgentSend({ reply, from: bee, leftInInput }));
  act(() => fake.emitChat('key-h', 't1', e!));
}

describe('the left-in-input notice from the core', () => {
  it('shows for an agent message left in the input box, clears with the next event for it, and a dismissal reaches the core', () => {
    const fake = start(
      [host('h', online, ready, [terminal('t1'), terminal('B', { customTitle: 'Bee' })], { daemon: streaming })],
      '/terminal/key-h/t1',
    );
    act(() => fake.emitChat('key-h', 't1', { kind: 'state', state: { kind: 'live' } }));
    send(fake, 'r1', true);
    expect(screen.getByTestId('chat-left-in-input')).toBeTruthy();
    expect(screen.getByText(strings.chat.leftInInput.title)).toBeTruthy();
    expect(screen.getByText(strings.chat.leftInInput.body)).toBeTruthy();
    send(fake, 'r1', false);
    expect(screen.queryByTestId('chat-left-in-input')).toBeNull();
    send(fake, 'r2', true);
    fireEvent.press(screen.getByTestId('chat-left-in-input-dismiss'));
    expect(screen.queryByTestId('chat-left-in-input')).toBeNull();
    expect(fake.calls.filter((c) => c.startsWith('dismissLeftInInput:'))).toHaveLength(1);
  });
});

describe('a Ring removal request from the core', () => {
  const removal = (device: string) => new RequestedRightView.RingRemove({ device, expiresAtMs: 9_000_000_000_000n });
  const answered = (id: string, state: OutcomeStateView | undefined, code?: string) => ({
    id,
    right: removal('tablet'),
    state: RequestStateView.Given,
    atMs: 1n,
    answeredAtMs: 2n,
    outcome: state === undefined ? undefined : { state, code },
  });
  const view: RightsView = {
    links: [],
    inbound: [],
    control: true,
    requests: [{ id: 'q8', right: removal('old-laptop'), reason: 'sold it', atMs: 5n }],
    answered: [
      answered('a1', OutcomeStateView.Removed),
      answered('a2', OutcomeStateView.Failed, 'unknown_member'),
      answered('a3', OutcomeStateView.Uncertain),
      answered('a4', undefined),
    ],
  };

  function open() {
    const t = terminal('A', { customTitle: 'Holder', rights: rights(view) });
    return start(
      [host('h', online, ready, [t, terminal('B', { customTitle: 'Bee' })], { sessionEpoch: 1, rightsRevision: 3, listRevision: 7 })],
      '/terminal/key-h/A/access',
    );
  }

  it('is read-only: its text and what to do instead, no Give access, and Decline sends without a confirmation', async () => {
    const fake = open();
    expect(screen.getByText(a.request.ringRemove('Holder', 'old-laptop'))).toBeTruthy();
    expect(screen.getByText(a.request.ringRemoveAnswer)).toBeTruthy();
    expect(screen.getByText(a.request.reason('sold it'))).toBeTruthy();
    expect(screen.queryByTestId('access-request-grant-q8')).toBeNull();
    expect(screen.queryByTestId('access-request-pick-q8')).toBeNull();
    expect(screen.queryByTestId('access-request-answer-q8')).toBeNull();
    await act(async () => {
      fireEvent.press(screen.getByTestId('access-request-decline-q8'));
    });
    await act(async () => {
      for (let i = 0; i < 8; i += 1) await Promise.resolve();
    });
    expect(fake.rightsChanges.map((c) => ({ holder: c.holderId, change: c.change }))).toEqual([
      { holder: 'A', change: { op: 'decline', request: 'q8' } },
    ]);
    expect(LocalAuthentication.authenticateAsync).not.toHaveBeenCalled();
  });

  it('answered, it shows the outcome the computer reported', () => {
    open();
    expect(screen.getByTestId('access-answered-outcome-a1').props.children).toBe('Removed from the Ring');
    expect(screen.getByTestId('access-answered-outcome-a2').props.children).toBe('The device wasn’t removed.');
    expect(screen.getByTestId('access-answered-outcome-a3').props.children).toBe(
      'Couldn’t confirm the removal. Check Your devices.',
    );
    // Given, not yet carried out at the computer: no outcome yet.
    expect(screen.queryByTestId('access-answered-outcome-a4')).toBeNull();
  });
});
