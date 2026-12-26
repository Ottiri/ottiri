import { Stack, router } from 'expo-router';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import { AppState, Text, TextInput } from 'react-native';
import ChatScreen from '../app/terminal/[host]/[id]';
import RawScreen from '../app/terminal/[host]/[id]/raw';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import { lockGuardedClient } from '../security/lockedClient';
import { AppearanceProvider } from '../theme/AppearanceProvider';
import { ChatPreferencesProvider } from '../theme/ChatPreferencesProvider';
import { clearReplies, setDraft } from '../ui/replyStore';
import { hasPrintableInsertion } from '../ui/useNativeInsertion';
import { allFeatures, host, snap, terminal } from '../../test/fixtures';
import { webview } from '../../test/mocks/react-native-webview';
import type { Host } from '../ring/types';

// Run RN's actual onChange -> onChangeText handler and unmount cleanup, not its TextInput stub.
jest.unmock('react-native/Libraries/Components/TextInput/TextInput');

let mockLocked = false;
jest.mock('../security/AppLockProvider', () => ({
  useAppLock: () => ({ locked: mockLocked, isLocked: () => mockLocked }),
}));
const f = 'e28f52c6-13f7-4eb3-a49e-50867b60fe1c';
const g = '438ee641-6c39-4203-a6f1-df9e48dd3f58';
const hosts = (completionId = f, over: Partial<Host> = {}) => [host('h', { kind: 'online' }, { kind: 'ready' }, [terminal('t1', {
  agentStatus: 'finished', unread: false, completionAttention: { completionId, inputHandled: false },
})], { sessionEpoch: 7, features: { ...allFeatures, completionAttention: true }, ...over })];

function start(raw: boolean, terminalMode: 'direct' | 'compose' = 'compose') {
  if (raw) webview.reset();
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(snap(hosts()));
  const client = lockGuardedClient(fake, () => mockLocked);
  renderRouter({
    _layout: () => <AppearanceProvider><ChatPreferencesProvider><RingProvider client={client}><Stack /></RingProvider></ChatPreferencesProvider></AppearanceProvider>,
    'terminal/[host]/[id]': ChatScreen,
    'terminal/[host]/[id]/raw': RawScreen,
    other: () => <Text>Other</Text>,
  }, { initialUrl: `/terminal/key-h/t1${raw ? '/raw' : ''}` });
  if (raw && terminalMode === 'compose') fireEvent.press(screen.getByTestId('terminal-compose-mode'));
  act(() => {
    if (raw) fake.emitLive({ kind: 'state', state: { kind: 'live' } });
    else fake.emitChat('key-h', 't1', { kind: 'state', state: { kind: 'live' } });
  });
  return fake;
}
const onPress = (id: string): (() => void) => {
  let node: import('react-test-renderer').ReactTestInstance | null = screen.getByTestId(id);
  while (node && typeof node.props.onPress !== 'function') node = node.parent;
  return node!.props.onPress;
};
const acks = (fake: FakeRingClient) => fake.calls.filter((c) => c.startsWith('acknowledgeInput:'));
const field = (raw: boolean) => screen.getByTestId(raw ? 'terminal-compose' : 'chat-compose');
function nativeHost(raw: boolean): NonNullable<ReturnType<typeof TextInput.State.currentlyFocusedInput>> & { _nativeTag: number; blur: jest.Mock; focus: jest.Mock } {
  let node: import('react-test-renderer').ReactTestInstance | null = field(raw);
  while (node) {
    if (node.instance?.getNativeRef?.() === node.instance && node.instance?._nativeTag) return node.instance;
    node = node.parent;
  }
  throw new Error('RN TextInput did not bind its native ref');
}
function native(raw: boolean, text: string, eventCount: number) {
  fireEvent(field(raw), 'change', { nativeEvent: { text, eventCount, target: nativeHost(raw)._nativeTag } });
}
beforeEach(() => { mockLocked = false; clearReplies(); });

it.each([
  ['', '你好', true], ['cat', 'dog', true], ['😀', '😁', true], ['abc', 'ac', false],
  ['same', 'same', false], ['', '\n\t', false], ['', ' ', true], ['かな', '仮名', true],
])('classifies actual native replacement %j -> %j', (before, after, expected) => {
  expect(hasPrintableInsertion(before as string, after as string)).toBe(expected);
});

for (const raw of [false, true]) describe(raw ? 'raw native composer' : 'Chat ReplyComposer', () => {
  it('acknowledges UNSENT insertion even after local reading, dedups f but allows next g; sends no draft', async () => {
    const fake = start(raw);
    expect(acks(fake)).toEqual([]);
    native(raw, '日本語 pasted 🦀', 1);
    expect(acks(fake)).toEqual([`acknowledgeInput:key-h:t1:${f}:7`]);
    native(raw, 'autocorrect 🦀', 2);
    expect(acks(fake)).toHaveLength(1);
    act(() => fake.emit(snap(hosts(g))));
    fireEvent(field(raw), 'change', { nativeEvent: { text: 'out-of-order native echo', eventCount: 2 } });
    expect(acks(fake)).toHaveLength(1);
    native(raw, 'replacement 🌍', 3);
    expect(acks(fake)).toEqual([`acknowledgeInput:key-h:t1:${f}:7`, `acknowledgeInput:key-h:t1:${g}:7`]);
    expect(fake.calls.filter((c) => c.startsWith('reply:') || c.startsWith('input:'))).toEqual([]);
    expect(field(raw).props.value).toBe('replacement 🌍');
    await act(async () => {});
  });

  it('ignores deletion/equal echo/selection and programmatic transitions; same-length native replacement counts', () => {
    const fake = start(raw);
    // onChangeText alone is the controlled/programmatic seam, not native insertion evidence.
    fireEvent.changeText(field(raw), 'cat');
    const obsolete = field(raw).props.onChange;
    if (!raw) act(() => setDraft('key-h', 't1', 'restored'));
    else fireEvent.changeText(field(raw), 'restored');
    act(() => obsolete({ nativeEvent: { text: 'old callback text', eventCount: 20 } }));
    fireEvent(field(raw), 'selectionChange', { nativeEvent: { selection: { start: 1, end: 2 } } });
    native(raw, 'restored', 1);
    native(raw, 'restore', 2);
    expect(acks(fake)).toEqual([]);
    native(raw, 'Restore', 3);
    expect(acks(fake)).toEqual([`acknowledgeInput:key-h:t1:${f}:7`]);
  });

  it('checks lock/AppState/route/session/list/capability synchronously, with no foreground/reconnect flush', async () => {
    const fake = start(raw);
    const callback = field(raw).props.onChange;
    const target = nativeHost(raw)._nativeTag;
    mockLocked = true;
    act(() => callback({ nativeEvent: { text: 'locked', eventCount: 1, target } }));
    mockLocked = false;
    (AppState as { currentState: unknown }).currentState = 'background';
    act(() => callback({ nativeEvent: { text: 'background', eventCount: 2, target } }));
    (AppState as { currentState: unknown }).currentState = 'active';
    act(() => fake.emit(snap(hosts(f), { ringId: 'another-ring' })));
    act(() => callback({ nativeEvent: { text: 'old Ring', eventCount: 3, target } }));
    act(() => fake.emit(snap(hosts(f, { sessionEpoch: 8 }))));
    act(() => callback({ nativeEvent: { text: 'old epoch', eventCount: 4, target } }));
    act(() => fake.emit(snap(hosts(f, { features: { ...allFeatures, completionAttention: false } }))));
    native(raw, 'unsupported', 5);
    act(() => fake.emit(snap(hosts(f, { stale: true }))));
    native(raw, 'stale list', 6);
    act(() => fake.emit(snap(hosts())));
    expect(acks(fake)).toEqual([]);
    const blurred = field(raw).props.onChange;
    const blurredTarget = nativeHost(raw)._nativeTag;
    act(() => router.push('/other'));
    act(() => blurred({ nativeEvent: { text: 'blurred callback', eventCount: 7, target: blurredTarget } }));
    await act(async () => {});
    expect(acks(fake)).toEqual([]);
  });

  it('attention errors preserve typing/draft, never flush, and permit a later genuine insertion', async () => {
    const fake = start(raw);
    const ack = jest.spyOn(fake, 'acknowledgeInput').mockRejectedValue(new Error('offline'));
    native(raw, 'keep this draft', 1);
    await act(async () => {});
    expect(field(raw).props.value).toBe('keep this draft');
    act(() => fake.emit(snap(hosts())));
    await act(async () => {});
    expect(ack).toHaveBeenCalledTimes(1);
    native(raw, 'keep this draft too', 2);
    expect(ack).toHaveBeenCalledTimes(2);
    await act(async () => {});
    expect(field(raw).props.value).toBe('keep this draft too');
  });

  it('dedups pending requests and keeps newer-token dedup when an older attempt fails', async () => {
    const fake = start(raw);
    let rejectF!: (error: Error) => void;
    const ack = jest.spyOn(fake, 'acknowledgeInput')
      .mockImplementationOnce(() => new Promise<void>((_, reject) => { rejectF = reject; }))
      .mockResolvedValue(undefined);
    native(raw, 'first f', 1);
    native(raw, 'second f', 2);
    expect(ack).toHaveBeenCalledTimes(1);
    act(() => fake.emit(snap(hosts(g))));
    native(raw, 'first g', 3);
    expect(ack).toHaveBeenCalledTimes(2);
    await act(async () => { rejectF(new Error('old f failed')); });
    native(raw, 'second g', 4);
    expect(ack).toHaveBeenCalledTimes(2);
  });
});

it('Direct keys carry their completion observation and stale keys cannot handle a newer completion', () => {
  const fake = start(true, 'direct');
  act(() => webview.message({ t: 'ready' }));
  const native = () => screen.getByTestId('terminal-native-input').props;
  const before = native();
  const focus = (generation: string) => ({ nativeEvent: { generation, focused: true } });
  const key = (generation: string, text: string) => ({ nativeEvent: { generation, kind: 'text', text } });
  act(() => before.onTerminalFocus(focus(before.generation)));
  act(() => before.onTerminalInput(key(before.generation, 'y')));
  expect(fake.inputObservations).toEqual([{ completionId: f, sessionEpoch: 7 }]);

  act(() => fake.emit(snap(hosts(g))));
  const after = native();
  expect(after.generation).not.toBe(before.generation);
  act(() => before.onTerminalInput(key(before.generation, 'stale listener')));
  act(() => after.onTerminalFocus(focus(after.generation)));
  act(() => after.onTerminalInput(key(before.generation, 'stale event')));
  act(() => after.onTerminalInput(key(after.generation, 'n')));
  expect(fake.calls.filter((c) => c.startsWith('input:'))).toEqual(['input:y', 'input:n']);
  expect(fake.inputObservations).toEqual([
    { completionId: f, sessionEpoch: 7 },
    { completionId: g, sessionEpoch: 7 },
  ]);
  expect(acks(fake)).toEqual([]);
});

it('raw action callbacks carry f through useLiveTerminal instead of substituting latest g; stale epoch/background/blur do not input', () => {
  const fake = start(true);
  fireEvent.changeText(field(true), 'Send text');
  const send = onPress('terminal-send');
  act(() => fake.emit(snap(hosts(g))));
  act(() => send());
  expect(fake.inputObservations).toEqual([{ completionId: f, sessionEpoch: 7 }]);
  const key = onPress('key-up');
  (AppState as { currentState: unknown }).currentState = 'background';
  act(() => key());
  (AppState as { currentState: unknown }).currentState = 'active';
  act(() => fake.emit(snap(hosts(g, { sessionEpoch: 8 }))));
  act(() => key());
  expect(fake.inputObservations).toHaveLength(1);
  act(() => router.push('/other'));
  act(() => send());
  expect(fake.inputObservations).toHaveLength(1);
});

it('Chat explicit Send retains f in replyStore; programmatic Edit/restoration is not an insertion', async () => {
  const fake = start(false);
  fake.sendReplyResult = { failure: { kind: 'host-offline' } };
  fireEvent.changeText(field(false), 'retry me');
  const send = onPress('chat-send');
  act(() => fake.emit(snap(hosts(g))));
  act(() => send());
  await act(async () => {});
  expect(fake.replyObservations).toEqual([f]);
  expect(acks(fake)).toEqual([]);
  fireEvent.press(screen.getByTestId(/^chat-pending-edit-/));
  expect(field(false).props.value).toBe('retry me');
  expect(acks(fake)).toEqual([]);
});

it('viewing is local and respects active AppState without a read/ack network action', () => {
  const fake = start(false);
  act(() => fake.emit(snap(hosts(f, { terminals: [terminal('t1', { agentStatus: 'finished', statusAtMs: 4, unread: true, completionAttention: { completionId: f, inputHandled: false } })] }))));
  expect(fake.calls).toContain(`markRead:key-h:t1:4:${f}`);
  expect(acks(fake)).toEqual([]);
  const before = fake.calls.filter((c) => c.startsWith('markRead:')).length;
  (AppState as { currentState: unknown }).currentState = 'inactive';
  act(() => fake.emit(snap(hosts(g, { terminals: [terminal('t1', { agentStatus: 'finished', unread: true, completionAttention: { completionId: g, inputHandled: false } })] }))));
  expect(fake.calls.filter((c) => c.startsWith('markRead:'))).toHaveLength(before);
});


for (const raw of [false, true]) it(`${raw ? 'raw' : 'Chat'} keeps the same focused RN input and native host across successful Send clear`, async () => {
  const fake = start(raw);
  const before = field(raw);
  const host = nativeHost(raw);
  const blurCalls = host.blur.mock.calls.length, focusCalls = host.focus.mock.calls.length;
  fireEvent(before, 'focus', { nativeEvent: { target: host._nativeTag } });
  expect(TextInput.State.currentlyFocusedInput() === host).toBe(true);
  native(raw, 'send without remount', 1);
  expect(field(raw).props.value).toBe('send without remount');
  if (raw) fireEvent(before, 'submitEditing');
  else fireEvent.press(screen.getByTestId('chat-send'));
  await act(async () => {});
  expect(field(raw).props.value).toBe('');
  expect(field(raw) === before).toBe(true);
  expect(nativeHost(raw) === host).toBe(true);
  expect(TextInput.State.currentlyFocusedInput() === host).toBe(true);
  expect(host.blur.mock.calls.length).toBe(blurCalls);
  expect(host.focus.mock.calls.length).toBe(focusCalls);
  expect(raw ? fake.inputObservations.length : fake.replyObservations.length).toBe(1);
});

it('Chat failure restoration and Edit update the existing focused RN host without refocusing', async () => {
  const fake = start(false);
  fake.sendReplyResult = { failure: { kind: 'host-offline' } };
  const before = field(false), host = nativeHost(false);
  const blurCalls = host.blur.mock.calls.length, focusCalls = host.focus.mock.calls.length;
  fireEvent(before, 'focus', { nativeEvent: { target: host._nativeTag } });
  native(false, 'retain this reply', 1);
  fireEvent.press(screen.getByTestId('chat-send'));
  await act(async () => {});
  expect(field(false).props.value).toBe('retain this reply');
  expect(field(false) === before).toBe(true);
  expect(nativeHost(false) === host).toBe(true);
  expect(host.blur.mock.calls.length).toBe(blurCalls);
  act(() => setDraft('key-h', 't1', ''));
  fireEvent.press(screen.getByTestId(/^chat-pending-edit-/));
  expect(field(false).props.value).toBe('retain this reply');
  expect(nativeHost(false) === host).toBe(true);
  expect(TextInput.State.currentlyFocusedInput() === host).toBe(true);
  expect(host.blur.mock.calls.length).toBe(blurCalls);
  expect(host.focus.mock.calls.length).toBe(focusCalls);
});


for (const raw of [false, true]) it(`${raw ? 'raw' : 'Chat'} preserves target/count fences across Send rebase and real RN callback ordering`, async () => {
  const fake = start(raw);
  const before = field(raw), host = nativeHost(raw);
  native(raw, 'first draft', 10);
  // This is RN's actual _onChange wrapper, which calls both app callbacks in order.
  const obsoleteNativeChange = before.props.onChange;
  fireEvent.press(screen.getByTestId(raw ? 'terminal-send' : 'chat-send'));
  await act(async () => {});
  expect(field(raw) === before).toBe(true);
  expect(field(raw).props.value).toBe('');
  act(() => fake.emit(snap(hosts(g))));
  const attempts = acks(fake).length;
  native(raw, 'duplicate pre-clear value', 10);
  expect(field(raw).props.value).toBe('');
  fireEvent(field(raw), 'change', { nativeEvent: { text: 'wrong native target', eventCount: 999, target: host._nativeTag + 1000 } });
  expect(field(raw).props.value).toBe('');
  act(() => obsoleteNativeChange({ nativeEvent: { text: 'old callback insertion', eventCount: 11, target: host._nativeTag } }));
  expect(field(raw).props.value).toBe('');
  native(raw, 'echo of old callback', 11);
  expect(field(raw).props.value).toBe('');
  expect(acks(fake)).toHaveLength(attempts);
  native(raw, 'genuine new insertion', 12);
  expect(acks(fake)).toHaveLength(attempts + 1);
  expect(acks(fake).at(-1)).toBe(`acknowledgeInput:key-h:t1:${g}:7`);
  expect(field(raw).props.value).toBe('genuine new insertion');
  expect(nativeHost(raw) === host).toBe(true);
});

for (const raw of [false, true]) it(`${raw ? 'raw' : 'Chat'} Send preserves deliberate blur and never forces focus`, async () => {
  start(raw);
  const before = field(raw), host = nativeHost(raw);
  fireEvent(before, 'focus', { nativeEvent: { target: host._nativeTag } });
  native(raw, 'send after deliberate blur', 1);
  fireEvent(before, 'blur', { nativeEvent: { target: host._nativeTag } });
  expect(TextInput.State.currentlyFocusedInput() === host).toBe(false);
  const focusCalls = host.focus.mock.calls.length;
  fireEvent.press(screen.getByTestId(raw ? 'terminal-send' : 'chat-send'));
  await act(async () => {});
  expect(field(raw) === before).toBe(true);
  expect(TextInput.State.currentlyFocusedInput() === host).toBe(false);
  expect(host.focus.mock.calls.length).toBe(focusCalls);
});

it('Chat Edit after unknown delivery preserves the already focused native input', async () => {
  const fake = start(false);
  fake.sendReplyResult = { failure: { kind: 'indeterminate', reason: 'unconfirmed' } };
  native(false, 'manually edit this reply', 1);
  fireEvent.press(screen.getByTestId('chat-send'));
  await act(async () => {});
  expect(field(false).props.value).toBe('');
  const before = field(false), host = nativeHost(false);
  fireEvent(before, 'focus', { nativeEvent: { target: host._nativeTag } });
  const blurCalls = host.blur.mock.calls.length, focusCalls = host.focus.mock.calls.length;
  fireEvent.press(screen.getByTestId(/^chat-pending-edit-/));
  expect(field(false).props.value).toBe('manually edit this reply');
  expect(field(false) === before).toBe(true);
  expect(nativeHost(false) === host).toBe(true);
  expect(TextInput.State.currentlyFocusedInput() === host).toBe(true);
  expect(host.blur.mock.calls.length).toBe(blurCalls);
  expect(host.focus.mock.calls.length).toBe(focusCalls);
});
