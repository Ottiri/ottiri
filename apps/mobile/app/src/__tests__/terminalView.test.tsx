import { Stack, router } from 'expo-router';
import { act, fireEvent, renderRouter, screen, within } from 'expo-router/testing-library';
import { Linking, StyleSheet, Text, TextInput } from 'react-native';
import { AppearanceProvider } from '../theme/AppearanceProvider';
import { palettes } from '../theme/palette';
import { createOnShouldStartLoadWithRequest } from 'react-native-webview/lib/WebViewShared';
import { webview } from '../../test/mocks/react-native-webview';
import { keyboard } from '../../test/mocks/terminalKeyboard';
import TerminalViewScreen, { allowLoad } from '../app/terminal/[host]/[id]/raw';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Host, HostSession, LiveEvent, Terminal } from '../ring/types';
import { strings } from '../strings';
import type { HostMsg } from '../terminal/bridge';
import { KEY_BAR } from '../terminal/keys';
import { KEPT_MS, NOTICE_MS } from '../terminal/useLiveTerminal';
import { allFeatures, featuresWithout, host, snap, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const mobile = { version: '1', protocol: 1, capabilities: ['session.stream', 'term.mobile'] };
const PATH = '/terminal/key-h/t1/raw';

function start(hosts: Host[], path = PATH) {
  webview.reset();
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(snap(hosts));
  renderRouter(
    {
      _layout: () => (
        <AppearanceProvider><RingProvider client={fake}>
          <Stack />
        </RingProvider></AppearanceProvider>
      ),
      'terminal/[host]/[id]/raw': TerminalViewScreen,
      'terminal/[host]/[id]': () => <Text>chat view</Text>,
      other: () => <Text>other screen</Text>,
      inbox: () => <Text>inbox</Text>,
    },
    { initialUrl: path },
  );
  return fake;
}

const one = (t: Terminal = terminal('t1'), over: Partial<Host> = {}) => [
  host('h', online, ready, [t], { daemon: mobile, ...over }),
];

/** What the injected scripts handed to the page, in order. */
function toPage(): HostMsg[] {
  const got: HostMsg[] = [];
  const win = { ottiriRecv: (s: string) => got.push(JSON.parse(s) as HostMsg) };
  for (const s of webview.injected) {
    new Function('window', s)(win);
  }
  return got;
}

const page = (m: unknown) => act(() => webview.message(m));
const emit = (fake: FakeRingClient, e: LiveEvent) => act(() => fake.emitLive(e));
const liveState = (fake: FakeRingClient) => emit(fake, { kind: 'state', state: { kind: 'live' } });
const chooseCompose = () => fireEvent.press(screen.getByTestId('terminal-compose-mode'));
const inputs = (fake: FakeRingClient) => fake.calls.filter((c) => c.startsWith('input:'));
const nativeKeyboard = () => screen.getByTestId('terminal-native-input').props;
function reportDirectFocus(focused = true) {
  const { generation, onTerminalFocus } = nativeKeyboard();
  act(() => onTerminalFocus({ nativeEvent: { generation, focused } }));
}
function directInput(kind: string, text?: string) {
  const { generation, onTerminalInput } = nativeKeyboard();
  act(() => onTerminalInput({ nativeEvent: { generation, kind, text } }));
}

describe('Terminal View', () => {
  it('live custom names update the actual Stack header, retain context and clear without navigation', () => {
    const t = terminal('t1', { title: 'Automatic old', agentStatus: 'working' });
    const fake = start(one(t));
    const heading = (name: string) => {
      expect(screen.UNSAFE_getByType(Stack.Screen).props.options.title).toBe(name);
      expect(screen).toHavePathname('/terminal/key-h/t1/raw');
      expect(screen.getByTestId("terminal-header-place").props.children).toBe(`${strings.agentName.claude} · p · h`);
      expect(screen.getByTestId("terminal-header-status").props.children).toBe(strings.agent.working);
      expect(screen.getByLabelText(strings.terminalName.rowA11y(name, strings.agentName.claude, 'p', 'h', strings.agent.working))).toBeTruthy();
    };
    heading('Automatic old');
    act(() => fake.emit(snap(one({ ...t, customTitle: 'Release notes 📝' }))));
    heading('Release notes 📝');
    act(() => fake.emit(snap(one({ ...t, customTitle: 'Release notes 📝', title: 'Automatic latest' }))));
    heading('Release notes 📝');
    act(() => fake.emit(snap(one({ ...t, title: 'Automatic latest' }))));
    heading('Automatic latest');
    // An authoritative list can remove both fields, not just replace a nonempty name.
    act(() => fake.emit(snap(one({ ...t, customTitle: 'Retained name', title: undefined }))));
    heading('Retained name');
    act(() => fake.emit(snap(one({ ...t, title: undefined }))));
    heading(strings.terminal.title(strings.agentName.claude, 'p'));
    // Reconnect snapshots present the current value, with no local naming intent.
    act(() => fake.emit(snap(one({ ...t, customTitle: 'While away' }), { link: { kind: 'connecting', attempt: 1 } })));
    act(() => fake.emit(snap(one({ ...t, customTitle: 'While away' }))));
    heading('While away');
    expect(screen.queryByText('Rename Tab…')).toBeNull();
    expect(screen.queryByText('Use automatic name')).toBeNull();
  });

  it('opens the live Terminal while focused; leaving detaches', () => {
    const fake = start(one());
    expect(fake.calls).toContain('openLive:key-h:t1');
    expect(fake.liveOpen()).toBe(true);
    act(() => {
      require('expo-router').router.push('/other');
    });
    expect(fake.calls).toContain('closeLive');
    expect(fake.liveOpen()).toBe(false);
  });

  it('a finished turn while open is read, as in the Chat View', () => {
    const t = terminal('t1', { agentStatus: 'working', statusAtMs: 5 });
    const fake = start(one(t));
    expect(fake.calls.some((c) => c.startsWith('markRead:'))).toBe(false);
    act(() => fake.emit(snap(one({ ...t, agentStatus: 'finished', statusAtMs: 9, unread: true }))));
    expect(fake.calls).toContain('markRead:key-h:t1:9');
  });

  it('unmounting detaches', () => {
    const fake = start(one());
    act(() => {
      require('expo-router').router.replace('/inbox');
    });
    expect(fake.calls).toContain('closeLive');
    expect(fake.liveOpen()).toBe(false);
  });

  it('delivers events that came before the page was ready, in order', () => {
    const fake = start(one());
    emit(fake, { kind: 'size', cols: 100, rows: 30 });
    liveState(fake);
    emit(fake, { kind: 'output', b64: 'aGk=' });
    expect(webview.injected).toEqual([]);
    expect(screen.getByTestId('terminal-page-loading')).toBeTruthy();
    page({ t: 'ready' });
    expect(screen.queryByTestId('terminal-page-loading')).toBeNull();
    expect(toPage()).toEqual([
      { t: 'theme', background: palettes.light.code, foreground: palettes.light.text, cursor: palettes.light.accentText },
      { t: 'reset' },
      { t: 'size', cols: 100, rows: 30 },
      { t: 'out', b64: 'aGk=' },
    ]);
    // Later output goes straight through.
    emit(fake, { kind: 'output', b64: 'eA==' });
    expect(toPage().at(-1)).toEqual({ t: 'out', b64: 'eA==' });
  });

  it('splits large output into pieces', () => {
    const fake = start(one());
    page({ t: 'ready' });
    const big = 'A'.repeat(256 * 1024 + 8);
    emit(fake, { kind: 'output', b64: big });
    const outs = toPage().filter((m) => m.t === 'out');
    expect(outs.length).toBe(2);
    expect(outs.map((m) => (m.t === 'out' ? m.b64 : '')).join('')).toBe(big);
  });

  it('the page fit becomes resize; the page itself never sends input', () => {
    const fake = start(one());
    page({ t: 'ready' });
    liveState(fake);
    page({ t: 'fit', cols: 40, rows: 20 });
    expect(fake.calls).toContain('resize:40x20');
    page({ t: 'data', s: 'ls\r' });
    expect(fake.calls.some((c) => c.startsWith('input:'))).toBe(false);
  });

  it('defaults to Direct and sends only the focused native keyboard’s committed keys', () => {
    keyboard.focus.mockClear();
    const fake = start(one());
    expect(screen.queryByTestId('terminal-compose')).toBeNull();
    expect(screen.queryByTestId('terminal-send')).toBeNull();
    expect(nativeKeyboard().active).toBe(false);
    liveState(fake);
    expect(nativeKeyboard().active).toBe(false);
    page({ t: 'ready' });
    expect(nativeKeyboard().active).toBe(true);
    expect(keyboard.focus).not.toHaveBeenCalled();
    directInput('text', 'unfocused');
    expect(inputs(fake)).toEqual([]);

    page({ t: 'tap' });
    expect(keyboard.focus).toHaveBeenCalledTimes(1);
    reportDirectFocus();
    expect(toPage().at(-1)).toEqual({ t: 'typing', active: true });
    for (const text of ['y', ' ', '/', 'ä']) directInput('text', text);
    directInput('backspace');
    expect(inputs(fake)).toEqual(['input:y', 'input: ', 'input:/', 'input:ä', 'input:\x7f']);
    directInput('enter');
    expect(inputs(fake).at(-1)).toBe('input:\r');

    reportDirectFocus(false);
    directInput('text', 'blurred');
    expect(inputs(fake)).toHaveLength(6);
    expect(toPage().at(-1)).toEqual({ t: 'typing', active: false });
    fireEvent.press(screen.getByTestId('terminal-direct-focus'));
    expect(keyboard.focus).toHaveBeenCalledTimes(2);
    reportDirectFocus();
    directInput('text', 'n');
    fireEvent.press(screen.getByTestId('key-enter'));
    expect(inputs(fake).slice(-2)).toEqual(['input:n', 'input:\r']);
  });

  it.each([
    ['unknown kind', { kind: 'unknown', text: 'y' }],
    ['missing text', { kind: 'text' }],
    ['non-string text', { kind: 'text', text: 123 }],
    ['empty text', { kind: 'text', text: '' }],
    ['control text', { kind: 'text', text: 'x\x1b[A' }],
    ['a text event containing Enter', { kind: 'text', text: '\r' }],
    ['multiline paste', { kind: 'paste', text: 'first\nsecond' }],
  ] as const)('drops %s from the native keyboard without sending input', (_name, payload) => {
    const fake = start(one());
    page({ t: 'ready' });
    expect(nativeKeyboard().active).toBe(false);
    liveState(fake);
    reportDirectFocus();
    const { generation, onTerminalInput } = nativeKeyboard();
    act(() => onTerminalInput({ nativeEvent: { generation, ...payload } }));
    expect(inputs(fake)).toEqual([]);
  });

  it('rejects native keyboard callbacks after route blur and waits for the replacement page on return', () => {
    const fake = start(one());
    page({ t: 'ready' });
    liveState(fake);
    reportDirectFocus();
    const old = nativeKeyboard();
    const delayedInput = { nativeEvent: { generation: old.generation, kind: 'text', text: 'stale' } };
    act(() => router.push('/other'));
    act(() => old.onTerminalInput(delayedInput));
    expect(inputs(fake)).toEqual([]);

    act(() => router.back());
    liveState(fake);
    expect(nativeKeyboard().active).toBe(false);
    page({ t: 'ready' });
    const current = nativeKeyboard();
    expect(current.active).toBe(true);
    expect(current.generation).not.toBe(old.generation);
    act(() => current.onTerminalFocus({ nativeEvent: { generation: old.generation, focused: true } }));
    directInput('text', 'not focused');
    act(() => current.onTerminalInput(delayedInput));
    expect(inputs(fake)).toEqual([]);

    reportDirectFocus();
    directInput('text', 'new');
    expect(inputs(fake)).toEqual(['input:new']);
  });

  it.each([
    ['a long outage', { kind: 'state', state: { kind: 'waiting' } }],
    ['exit', { kind: 'exit', code: 0 }],
  ] as const)('invalidates Direct input on %s and waits for fresh layout before enabling it again', (_name, event) => {
    jest.useFakeTimers();
    const fake = start(one());
    page({ t: 'ready' });
    liveState(fake);
    reportDirectFocus();
    directInput('text', 'before');
    const old = nativeKeyboard();
    const delayedEnter = { nativeEvent: { generation: old.generation, kind: 'enter' } };

    emit(fake, event);
    act(() => jest.advanceTimersByTime(KEPT_MS));
    expect(nativeKeyboard().active).toBe(false);
    act(() => old.onTerminalInput(delayedEnter));
    liveState(fake);
    expect(nativeKeyboard().active).toBe(false);
    expect(toPage()).toContainEqual({ t: 'measure', request: 1 });
    page({ t: 'fit', cols: 40, rows: 24 });
    expect(nativeKeyboard().active).toBe(false);
    page({ t: 'fit', cols: 40, rows: 24, request: 1 });
    const current = nativeKeyboard();
    expect(current.active).toBe(true);
    expect(current.generation).not.toBe(old.generation);
    reportDirectFocus();
    act(() => current.onTerminalInput(delayedEnter));
    expect(inputs(fake)).toEqual(['input:before']);
    directInput('text', 'after');
    expect(inputs(fake)).toEqual(['input:before', 'input:after']);
    jest.useRealTimers();
  });

  // The phone's core keeps what comes in then, and says what became of it.
  it('a short outage leaves the keyboard open and says what happens to the typing', () => {
    const fake = start(one());
    page({ t: 'ready' });
    liveState(fake);
    reportDirectFocus();
    const { generation } = nativeKeyboard();
    const at = (session: HostSession, sessionEpoch: number) =>
      act(() => fake.emit(snap([{ ...one()[0], session, sessionEpoch }])));
    const before = one()[0].sessionEpoch ?? 0;
    at({ kind: 'opening' }, before);
    directInput('text', 'a');
    emit(fake, { kind: 'state', state: { kind: 'waiting' } });
    emit(fake, { kind: 'typing', state: { kind: 'kept' } });
    expect(screen.getByTestId('terminal-banner').props.children).toBe(strings.terminalView.typingKept);
    directInput('enter');
    at({ kind: 'ready' }, before + 1);
    directInput('text', 'b');
    liveState(fake);
    emit(fake, { kind: 'typing', state: { kind: 'sent' } });
    directInput('text', 'c');
    expect(inputs(fake)).toEqual(['input:a', 'input:\r', 'input:b', 'input:c']);
    expect(nativeKeyboard()).toMatchObject({ active: true, generation });
    expect(screen.queryByTestId('terminal-banner')).toBeNull();

    emit(fake, { kind: 'typing', state: { kind: 'lost', why: 'asks', part: false } });
    expect(screen.getByTestId('terminal-typing-lost').props.children).toBe(strings.terminalView.typingLost('asks', false));
    directInput('text', 'd');
    expect(screen.queryByTestId('terminal-typing-lost')).toBeNull();
  });

  it('revokes an IME submission before blurring Compose without discarding the draft', () => {
    const fake = start(one());
    page({ t: 'ready' });
    liveState(fake);
    chooseCompose();
    fireEvent.changeText(screen.getByTestId('terminal-compose'), 'not yet');
    const submit = screen.getByTestId('terminal-compose').props.onSubmitEditing;
    act(() => { chooseCompose(); submit({ nativeEvent: { text: 'not yet' } }); });
    expect(inputs(fake)).toEqual([]);
    chooseCompose();
    expect(screen.getByTestId('terminal-compose').props.value).toBe('not yet');
    fireEvent.changeText(screen.getByTestId('terminal-compose'), 'a\nb');
    fireEvent.press(screen.getByTestId('terminal-send'));
    expect(inputs(fake)).toEqual([]);
  });

  it('keeps focus but never attributes a captured key to the next completion', () => {
    const hosts = (completionId: string) => one(terminal('t1', {
      completionAttention: { completionId, inputHandled: false },
    }), { features: { ...allFeatures, completionAttention: true } });
    const fake = start(hosts('f'));
    page({ t: 'ready' });
    liveState(fake);
    reportDirectFocus();
    const old = nativeKeyboard();
    act(() => fake.emit(snap(hosts('g'))));
    const current = nativeKeyboard();
    expect(current.generation).not.toBe(old.generation);
    const queued = { nativeEvent: { generation: old.generation, kind: 'text', text: 'y' } };
    act(() => { old.onTerminalInput(queued); current.onTerminalInput(queued); });
    expect(inputs(fake)).toEqual([]);
    directInput('text', 'n');
    expect(fake.inputObservations).toEqual([{ completionId: 'g', sessionEpoch: 1 }]);
    expect(screen.getByTestId('key-keyboard').props.accessibilityLabel).toBe(strings.keyBar.keyboardHide);
    fireEvent.press(screen.getByTestId('key-keyboard'));
    directInput('text', 'gone');
    expect(inputs(fake)).toEqual(['input:n']);
  });

  it('refreshes responder state after a delayed blur from a previous completion', () => {
    const fake = start(one());
    page({ t: 'ready' });
    liveState(fake);
    reportDirectFocus();
    const { generation } = nativeKeyboard();
    act(() => fake.emit(snap(one(terminal('t1', {
      completionAttention: { completionId: 'new', inputHandled: false },
    }), { features: { ...allFeatures, completionAttention: true } }))));
    const fresh = nativeKeyboard();
    expect(fresh.generation).not.toBe(generation);
    act(() => fresh.onTerminalFocus({ nativeEvent: { generation, focused: false } }));
    reportDirectFocus(false);
    expect(screen.getByTestId('key-keyboard').props.accessibilityLabel).toBe(strings.keyBar.keyboardShow);
    expect(toPage().at(-1)).toEqual({ t: 'typing', active: false });
    directInput('text', 'x');
    expect(inputs(fake)).toEqual([]);
  });

  it('the compose field sends its text and Enter on submit, and empties', () => {
    const fake = start(one());
    chooseCompose();
    page({ t: 'ready' });
    liveState(fake);
    const input = screen.getByTestId('terminal-compose');
    fireEvent.changeText(input, 'ls -la');
    // Typing alone sends nothing.
    expect(fake.calls.some((c) => c.startsWith('input:'))).toBe(false);
    fireEvent(screen.getByTestId('terminal-compose'), 'submitEditing');
    expect(fake.calls.at(-1)).toBe('input:ls -la\r');
    expect(screen.getByTestId('terminal-compose').props.value).toBe('');
    fireEvent.changeText(screen.getByTestId('terminal-compose'), 'yes');
    fireEvent.press(screen.getByTestId('terminal-send'));
    expect(fake.calls.at(-1)).toBe('input:yes\r');
  });

  it('queues a draft once if IME submit and Send both fire for it', () => {
    const fake = start(one());
    chooseCompose();
    liveState(fake);
    const edit = (text: string) => fireEvent.changeText(screen.getByTestId('terminal-compose'), text);
    edit('echo test');
    const ime = screen.getByTestId('terminal-compose').props.onSubmitEditing;
    fireEvent.press(screen.getByTestId('terminal-send'));
    act(() => { ime(); });
    fireEvent(screen.getByTestId('terminal-compose'), 'submitEditing', { nativeEvent: { text: 'echo test' } });
    edit('echo test'); // Intentional identical text is a new draft.
    act(() => { ime(); });
    expect(screen.getByTestId('terminal-compose').props.value).toBe('echo test');
    fireEvent.press(screen.getByTestId('terminal-send'));
    expect(fake.calls.filter(c => c.startsWith('input:'))).toEqual(['input:echo test\r', 'input:echo test\r']);
  });

  it('sends the final IME edit before paint and ignores a pending press for that draft', () => {
    const fake = start(one());
    chooseCompose();
    liveState(fake);
    const input = screen.getByTestId('terminal-compose');
    const commit = input.props.onChangeText;
    const ime = input.props.onSubmitEditing;
    act(() => { commit('Grüße'); ime({ nativeEvent: { text: 'Grüße' } }); });
    fireEvent.changeText(screen.getByTestId('terminal-compose'), 'next');
    fireEvent(screen.getByTestId('terminal-send'), 'pressIn');
    fireEvent(screen.getByTestId('terminal-compose'), 'submitEditing', { nativeEvent: { text: 'next' } });
    fireEvent.press(screen.getByTestId('terminal-send'));
    expect(fake.calls.filter(c => c.startsWith('input:'))).toEqual(['input:Grüße\r', 'input:next\r']);
  });

  it('coalesces overlapping empty Send and IME events but allows a later Enter', () => {
    const fake = start(one());
    chooseCompose();
    liveState(fake);
    const ime = () => fireEvent(screen.getByTestId('terminal-compose'), 'submitEditing', { nativeEvent: { text: '' } });
    jest.useFakeTimers();
    try {
      fireEvent.press(screen.getByTestId('terminal-send'));
      ime();
      expect(fake.calls.filter(c => c.startsWith('input:'))).toEqual(['input:\r']);
      act(() => jest.advanceTimersByTime(32));
      ime();
      expect(fake.calls.filter(c => c.startsWith('input:'))).toEqual(['input:\r', 'input:\r']);
    } finally { jest.useRealTimers(); }
  });

  it('an empty submit sends just Enter', () => {
    const fake = start(one());
    chooseCompose();
    liveState(fake);
    fireEvent.press(screen.getByTestId('terminal-send'));
    expect(fake.calls.at(-1)).toBe('input:\r');
  });

  it('a send that does not go out keeps the text', () => {
    const fake = start(one());
    chooseCompose();
    fake.liveAttached = false;
    const input = screen.getByTestId('terminal-compose');
    fireEvent.changeText(input, 'keep me');
    fireEvent.press(screen.getByTestId('terminal-send'));
    expect(screen.getByTestId('terminal-compose').props.value).toBe('keep me');
    expect(screen.getByTestId('terminal-not-connected')).toBeTruthy();
  });

  it('the key bar sends keys, arrows by the page’s cursor mode', () => {
    const fake = start(one());
    page({ t: 'ready' });
    liveState(fake);
    fireEvent.press(screen.getByTestId('key-ctrlC'));
    expect(fake.calls).toContain('input:\x03');
    fireEvent.press(screen.getByTestId('key-up'));
    expect(fake.calls).toContain('input:\x1b[A');
    page({ t: 'modes', appCursor: true });
    fireEvent.press(screen.getByTestId('key-up'));
    expect(fake.calls).toContain('input:\x1bOA');
    fireEvent.press(screen.getByTestId('key-shiftTab'));
    expect(fake.calls.at(-1)).toBe('input:\x1b[Z');
    // Malformed or unknown page messages do nothing.
    const n = fake.calls.length;
    page('{nope');
    page({ t: 'fit', cols: 'x' });
    page({ t: 'other' });
    expect(fake.calls.length).toBe(n);
  });

  it('keeps the prompt clear and changes only the display when browsing a wide grid', () => {
    const fake = start(one());
    page({ t: 'ready' });
    page({ t: 'fit', cols: 40, rows: 20 });
    emit(fake, { kind: 'size', cols: 100, rows: 30 });
    liveState(fake);
    const calls = fake.calls.length;
    expect(screen.queryByTestId('terminal-display-panel')).toBeNull();
    page({ t: 'history', older: true, newer: false, alternate: false });
    fireEvent.press(screen.getByTestId('terminal-display'));
    expect(screen.getByText(/100 columns × 30 rows/)).toBeTruthy();
    fireEvent.press(screen.getByTestId('terminal-display-size-19'));
    expect(toPage().at(-1)).toEqual({ t: 'display', fontSize: 19, fitWidth: false });
    fireEvent.press(screen.getByTestId('terminal-display-older'));
    expect(toPage().at(-1)).toEqual({ t: 'history', action: 'older' });
    page({ t: 'history', older: false, newer: true, alternate: false });
    fireEvent.press(screen.getByTestId('terminal-display-live'));
    expect(toPage().at(-1)).toEqual({ t: 'history', action: 'live' });
    expect(fake.calls.slice(calls)).toEqual([]);
  });

  it('the key bar stays one scrolling row and fades at the edge while keys are hidden', () => {
    start(one());
    const keys = screen.getByTestId('key-bar-keys');
    expect(keys.props.horizontal).toBe(true);
    expect(StyleSheet.flatten(keys.props.contentContainerStyle).flexWrap).toBeUndefined();
    for (const k of KEY_BAR) {
      expect(within(keys).getByTestId(`key-${k}`)).toBeTruthy();
    }
    expect(screen.queryByTestId('key-bar-more')).toBeNull();
    act(() => {
      fireEvent(keys, 'layout', { nativeEvent: { layout: { x: 0, y: 0, width: 330, height: 52 } } });
      fireEvent(keys, 'contentSizeChange', 1040, 52);
    });
    expect(screen.getByTestId('key-bar-more', { includeHiddenElements: true })).toBeTruthy();
    act(() => fireEvent.scroll(keys, { nativeEvent: { contentOffset: { x: 710, y: 0 } } }));
    expect(screen.queryByTestId('key-bar-more', { includeHiddenElements: true })).toBeNull();
  });

  it('banners: waiting, refused, gone, ended (typing off)', () => {
    const fake = start(one());
    chooseCompose();
    expect(screen.getByTestId('terminal-banner').props.children).toBe(strings.terminalView.waiting);
    // Waiting for the Terminal's own stream on a ready Host: no ring.
    expect(screen.queryByTestId('terminal-banner-connecting', { includeHiddenElements: true })).toBeNull();
    liveState(fake);
    expect(screen.queryByTestId('terminal-banner')).toBeNull();
    emit(fake, { kind: 'state', state: { kind: 'refused', reason: 'no' } });
    expect(screen.getByTestId('terminal-banner').props.children).toBe(strings.terminalView.refused('no'));
    emit(fake, { kind: 'state', state: { kind: 'gone' } });
    expect(screen.getByTestId('terminal-banner').props.children).toBe(strings.terminalView.gone);
    liveState(fake);
    page({ t: 'ready' });
    emit(fake, { kind: 'exit', code: 3 });
    expect(screen.getByTestId('terminal-banner').props.children).toBe(strings.terminalView.ended(3));
    const n = fake.calls.length;
    fireEvent.press(screen.getByTestId('key-enter'));
    fireEvent.press(screen.getByTestId('terminal-send'));
    expect(fake.calls.length).toBe(n);
  });

  it('a fresh attach after an exit turns typing back on', () => {
    const fake = start(one());
    page({ t: 'ready' });
    liveState(fake);
    emit(fake, { kind: 'exit', code: 0 });
    emit(fake, { kind: 'state', state: { kind: 'waiting' } });
    emit(fake, { kind: 'size', cols: 80, rows: 24 });
    liveState(fake);
    emit(fake, { kind: 'output', b64: 'aGk=' });
    expect(screen.queryByTestId('terminal-banner')).toBeNull();
    expect(toPage()).toContainEqual({ t: 'measure', request: 1 });
    fireEvent.press(screen.getByTestId('key-enter'));
    expect(fake.calls.filter(c => c.startsWith('input:'))).toEqual([]);
    page({ t: 'fit', cols: 40, rows: 20, request: 1 });
    fireEvent.press(screen.getByTestId('key-enter'));
    expect(fake.calls.slice(-2)).toEqual(['resize:40x20', 'input:\r']);
    // An attach to an exited Terminal: Live, the replay, then Exit: typing stays off.
    emit(fake, { kind: 'exit', code: 4 });
    expect(screen.getByTestId('terminal-banner').props.children).toBe(strings.terminalView.ended(4));
    const n = fake.calls.length;
    fireEvent.press(screen.getByTestId('key-enter'));
    expect(fake.calls.length).toBe(n);
  });

  it('a key while not attached says so', () => {
    jest.useFakeTimers();
    try {
      const fake = start(one());
      fake.liveAttached = false;
      fireEvent.press(screen.getByTestId('key-esc'));
      expect(screen.getByTestId('terminal-not-connected').props.children).toBe(strings.terminalView.notConnected);
      act(() => jest.advanceTimersByTime(NOTICE_MS + 10));
      expect(screen.queryByTestId('terminal-not-connected')).toBeNull();
    } finally {
      jest.useRealTimers();
    }
  });

  it('an ottiri without the Terminal View says to update and never opens', () => {
    const fake = start(one(terminal('t1'), { features: featuresWithout('terminalView') }));
    expect(screen.getByTestId('terminal-unsupported').props.children).toBe(strings.terminalView.unsupported);
    expect(fake.calls.some((c) => c.startsWith('openLive:'))).toBe(false);
    expect(screen.queryByTestId('terminal-webview')).toBeNull();
  });

  it('a Host that needs an update shows the notice instead of connecting', () => {
    const session = { kind: 'needs-update' as const, update: 'daemon' as const, ours: { min: 1, max: 1 }, theirs: { min: 0, max: 0 }, daemonVersion: '0.9.0' };
    start([host('h', online, session, [terminal('t1')], { stale: true, daemon: undefined, features: undefined })]);
    expect(screen.getByTestId('host-notice-title').props.children).toBe(strings.host.updateDaemon);
    expect(screen.getByTestId('host-notice-detail').props.children).toBe(strings.host.updateDaemonDetail('h'));
    expect(screen.getByTestId('host-notice-version').props.children).toBe(strings.host.versionDetail('0.9.0'));
    expect(screen.queryByTestId('terminal-banner')).toBeNull();
    expect(screen.queryByText(strings.terminalView.waiting)).toBeNull();
  });

  it('the header leads to the Chat View, which takes its place', () => {
    start(one(), '/inbox');
    act(() => router.push('/terminal/key-h/t1/raw'));
    const button = screen.getByTestId('terminal-to-chat');
    expect(button.props.accessibilityRole).toBe('button');
    fireEvent.press(button);
    expect(screen).toHavePathname('/terminal/key-h/t1');
    act(() => router.back());
    expect(screen).toHavePathname('/inbox');
  });

  it('the header has the Terminal actions', () => {
    start(one());
    expect(screen.getByTestId('terminal-actions').props.accessibilityLabel).toBe(strings.terminalActions.openA11y);
  });

  it('no Chat button for an agent without a Chat View', () => {
    start(one(terminal('t1', { agent: 'cursor' })));
    expect(screen.queryByTestId('terminal-to-chat')).toBeNull();
  });

  it('a tap on the terminal and the keyboard button focus the compose field', () => {
    start(one());
    chooseCompose();
    page({ t: 'ready' });
    // The jest TextInput's native methods are mocks.
    const input = screen.UNSAFE_getByType(TextInput).instance as { focus: jest.Mock; blur: jest.Mock };
    expect(input.focus).not.toHaveBeenCalled();
    page({ t: 'tap' });
    expect(input.focus).toHaveBeenCalledTimes(1);
    fireEvent.press(screen.getByTestId('key-keyboard'));
    expect(input.focus).toHaveBeenCalledTimes(2);
  });

  it('labels the terminal and the keys for accessibility', () => {
    start(one());
    expect(screen.getByTestId('terminal-webview')).toBeTruthy();
    expect(webview.props?.accessibilityLabel).toBe(strings.terminalView.a11y);
    expect(screen.getByTestId('key-esc').props.accessibilityLabel).toBe('Escape');
    expect(screen.getByTestId('key-tab').props.accessibilityLabel).toBe('Tab');
    expect(screen.getByTestId('key-5').props.accessibilityLabel).toBe('5');
  });
});

describe('Terminal View navigation', () => {
  it('locks the WebView down', () => {
    start(one());
    const p = webview.props!;
    expect(p.originWhitelist).toEqual(['*']);
    expect(p.setSupportMultipleWindows).toBe(false);
    expect(p.javaScriptCanOpenWindowsAutomatically).toBe(false);
    expect(p.allowFileAccess).toBe(false);
    expect(p.allowUniversalAccessFromFileURLs).toBe(false);
    expect(p.incognito).toBe(true);
    expect(p.onOpenWindow).toBeUndefined();
  });

  it('plain URLs and OSC 8 link targets never reach Linking.openURL', async () => {
    const open = jest.spyOn(Linking, 'openURL').mockResolvedValue(true);
    const can = jest.spyOn(Linking, 'canOpenURL').mockResolvedValue(true);
    try {
      const decided: boolean[] = [];
      const handler = createOnShouldStartLoadWithRequest(
        (should: boolean) => decided.push(should),
        ['*'],
        allowLoad as never,
      );
      for (const url of ['https://example.com', 'http://x/', 'mailto:a@b', 'file:///etc/passwd', 'intent://x', 'data:text/html,x']) {
        handler({ nativeEvent: { url, lockIdentifier: 1 } } as never);
      }
      handler({ nativeEvent: { url: 'about:blank', lockIdentifier: 2 } } as never);
      await Promise.resolve();
      expect(open).not.toHaveBeenCalled();
      expect(can).not.toHaveBeenCalled();
      expect(decided).toEqual([false, false, false, false, false, false, true]);
    } finally {
      open.mockRestore();
      can.mockRestore();
    }
  });
  it('a text size change rebuilds the key bar but keeps the terminal page', () => {
    const rn = require('react-native');
    const dims = jest.spyOn(rn, 'useWindowDimensions');
    dims.mockReturnValue({ width: 390, height: 844, scale: 3, fontScale: 1 });
    try {
      const fake = start(one());
      chooseCompose();
      liveState(fake);
      const keys = screen.getByTestId('key-bar-keys');
      const send = screen.getByTestId('terminal-send');
      const field = screen.getByTestId('terminal-compose');
      const web = screen.getByTestId('terminal-webview');
      dims.mockReturnValue({ width: 390, height: 844, scale: 3, fontScale: 1.6 });
      act(() => fake.emit(snap(one())));
      expect(screen.getByTestId('key-bar-keys')).not.toBe(keys);
      expect(screen.getByTestId('terminal-send')).not.toBe(send);
      // The field keeps its focus and text.
      expect(screen.getByTestId('terminal-compose')).toBe(field);
      expect(screen.getByTestId('terminal-webview')).toBe(web);
      expect(fake.calls.filter((c) => c.startsWith('openLive'))).toHaveLength(1);
    } finally {
      dims.mockRestore();
    }
  });
});
