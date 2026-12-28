import { ChatPreferencesProvider } from '../theme/ChatPreferencesProvider';
import { appearanceFiles as fs } from '../../test/mocks/appearanceFileSystem';
import { Stack, router } from 'expo-router';
import { act, fireEvent, renderRouter, screen, within } from 'expo-router/testing-library';
import { FlatList, StyleSheet, Text } from 'react-native';
import { AppearanceProvider } from '../theme/AppearanceProvider';
import { palettes } from '../theme/palette';
import TerminalScreen from '../app/terminal/[host]/[id]';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { ChatEvent, Host, ReplyRefusal, RingFailure, Terminal } from '../ring/types';
import { strings } from '../strings';
import { clearReplies } from '../ui/replyStore';
import { STOP_WAIT_MS } from '../ui/useStopAgent';
import { agent, call, entry, result, step, user } from '../../test/chat';
import { featuresWithout, host, snap, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const streaming = { version: '1', protocol: 1, capabilities: ['session.stream'] };
/** An Ottiri with the Chat View but without the Terminal View. */
const chatOnly = { daemon: streaming, features: featuresWithout('terminalView') };

function start(hosts: Host[], path = '/terminal/key-h/t1') {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(snap(hosts));
  renderRouter(
    {
      _layout: () => (
        <AppearanceProvider><ChatPreferencesProvider><RingProvider client={fake}>
          <Stack />
        </RingProvider></ChatPreferencesProvider></AppearanceProvider>
      ),
      'terminal/[host]/[id]': TerminalScreen,
      'terminal/[host]/[id]/raw': () => <Text>terminal view</Text>,
      other: () => <Text>other screen</Text>,
      inbox: () => <Text>inbox</Text>,
    },
    { initialUrl: path },
  );
  return fake;
}

const one = (t: Terminal, over: Partial<Host> = {}) => [host('h', online, ready, [t], { ...chatOnly, ...over })];

function emit(fake: FakeRingClient, e: ChatEvent) {
  act(() => fake.emitChat('key-h', 't1', e));
}

const live = (fake: FakeRingClient) => emit(fake, { kind: 'state', state: { kind: 'live' } });

describe('Chat View', () => {
  it('live custom names update the actual Stack header, retain context and clear without navigation', () => {
    const t = terminal('t1', { title: 'Automatic old', agentStatus: 'working' });
    const fake = start(one(t));
    const heading = (name: string) => {
      expect(screen.UNSAFE_getByType(Stack.Screen).props.options.title).toBe(name);
      expect(screen).toHavePathname('/terminal/key-h/t1');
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

  it('renders a Claude conversation: user, agent and tool rows', () => {
    const fake = start(one(terminal('t1', { agentStatus: 'working' })));
    expect(fake.calls).toContain('openChat:key-h:t1');
    expect(screen.getByTestId('chat-loading').props.children).toBe(strings.chat.loading);
    // The Terminal View is one header button away.
    expect(screen.getByTestId('chat-to-terminal')).toBeTruthy();
    live(fake);
    emit(fake, {
      kind: 'reset',
      session: 's',
      hasOlder: false,
      entries: [
        user('fix the build', 'u1'),
        call('c1', 'Bash', 'npm test', 'k1', '{"command":"npm test"}'),
        result('c1', '3 passed', false, 'r1'),
        agent('Done. **All** tests pass.', 'a1'),
      ],
    });
    expect(screen.getByTestId('chat-user-u1').props.accessibilityLabel).toBe(strings.chat.a11y.user('fix the build'));
    expect(screen.getByTestId('chat-agent-a1')).toBeTruthy();
    expect(screen.getByText('tests pass.', { exact: false })).toBeTruthy();
    expect(screen.getByTestId('chat-tool-k1').props.accessibilityLabel).toBe(
      'Bash npm test',
    );
    expect(screen.getByTestId('chat-start').props.children).toBe(strings.chat.start);
    // Expanding the chip shows input and output.
    expect(screen.queryByTestId('chat-tool-detail-k1')).toBeNull();
    fireEvent.press(screen.getByTestId('chat-tool-k1'));
    expect(within(screen.getByTestId('chat-tool-detail-k1')).getByText('npm test')).toBeTruthy();
    expect(screen.getByText('3 passed')).toBeTruthy();
  });

  it('renders a Codex conversation', () => {
    const fake = start(one(terminal('t1', { agent: 'codex' })));
    live(fake);
    emit(fake, { kind: 'reset', session: 's', hasOlder: false, entries: [user('list files', 'u'), agent('Here.', 'a')] });
    expect(screen.getByTestId('chat-user-u')).toBeTruthy();
    expect(screen.getByTestId('chat-agent-a').props.accessibilityLabel).toBe(
      strings.chat.a11y.agent(strings.agentName.codex, 'Here.'),
    );
  });

  it('shows appends live; a running call; loads older at the end', () => {
    const fake = start(one(terminal('t1', { agentStatus: 'working' })));
    live(fake);
    emit(fake, { kind: 'reset', session: 's', hasOlder: true, entries: [user('hi', 'u')] });
    expect(screen.queryByTestId('chat-start')).toBeNull();
    emit(fake, { kind: 'append', entries: [call('c9', 'Read', 'src/a.rs', 'k9')] });
    expect(screen.getByTestId('chat-tool-state-k9').props.children).toBe(strings.chat.steps.running);
    fireEvent(screen.getByTestId('chat-list'), 'onEndReached');
    expect(fake.calls.filter((c) => c === 'loadOlder:key-h:t1')).toHaveLength(1);
    expect(screen.getByTestId('chat-loading-older').props.children).toBe(strings.chat.loadingOlder);
    // Once more while one is on its way: nothing.
    fireEvent(screen.getByTestId('chat-list'), 'onEndReached');
    expect(fake.calls.filter((c) => c === 'loadOlder:key-h:t1')).toHaveLength(1);
    emit(fake, { kind: 'older', entries: [agent('earlier', 'old')], hasOlder: false });
    expect(screen.getByTestId('chat-agent-old')).toBeTruthy();
    expect(screen.getByTestId('chat-start')).toBeTruthy();
  });

  it('says when there is nothing yet, or no session', () => {
    const fake = start(one(terminal('t1')));
    live(fake);
    emit(fake, { kind: 'reset', hasOlder: false, entries: [] });
    expect(screen.getByTestId('chat-no-session').props.children).toBe(strings.chat.noSession);
    emit(fake, { kind: 'reset', session: 's', hasOlder: false, entries: [] });
    expect(screen.getByTestId('chat-empty').props.children).toBe(strings.chat.empty);
  });

  it('an older Daemon gets the fallback and is never subscribed', () => {
    const fake = start(one(terminal('t1'), { features: featuresWithout('chatView', 'terminalView') }));
    expect(screen.getByTestId('terminal-fallback-text').props.children).toBe(strings.chat.fallbackDaemon('h'));
    expect(fake.calls.some((c) => c.startsWith('openChat:'))).toBe(false);
    // Its Ottiri has no Terminal View either: offered, it says what to update.
    expect(screen.getByTestId('terminal-fallback-open')).toBeTruthy();
  });

  it.each(['light', 'dark'] as const)('%s header action text retains its color, font and unrestricted natural size', (mode) => {
    fs.data.set('document/appearance.json', JSON.stringify({ appearance: mode }));
    start(one(terminal('t1')));
    const button = screen.getByTestId('chat-to-terminal');
    const text = within(button).getByText(strings.chat.toTerminal);
    expect(text.props.children).toBe(strings.chat.toTerminal);
    expect(StyleSheet.flatten(text.props.style)).toEqual({ color: palettes[mode].accent, fontFamily: 'Inter', fontSize: 16 });
    expect(text.props.allowFontScaling).not.toBe(false);
    expect(text.props.maxFontSizeMultiplier).toBeUndefined();
    expect(text.props.numberOfLines).toBeUndefined();
  });

  it.each(['light', 'dark'] as const)('%s Terminal header action centers content in its touch target and replaces the UUID-bound route', (mode) => {
    fs.data.set('document/appearance.json', JSON.stringify({ appearance: mode }));
    start(one(terminal('t1')), '/inbox');
    act(() => router.push('/terminal/key-h/t1'));
    const button = screen.getByTestId('chat-to-terminal');
    expect(button.props.accessibilityRole).toBe('button');
    expect(StyleSheet.flatten(button.props.style)).toMatchObject({
      minHeight: 48, paddingHorizontal: 8, justifyContent: 'center', alignItems: 'center',
    });
    fireEvent.press(button);
    expect(screen).toHavePathname('/terminal/key-h/t1/raw');
    act(() => router.back());
    expect(screen).toHavePathname('/inbox');
  });

  it('an ottiri without session streams but with the Terminal View shows the Terminal View', () => {
    const fake = start(one(terminal('t1'), { features: featuresWithout('chatView') }));
    expect(screen).toHavePathname('/terminal/key-h/t1/raw');
    expect(fake.calls.some((c) => c.startsWith('openChat:'))).toBe(false);
  });

  it('an agent without a Chat View shows the Terminal View', () => {
    start(one(terminal('t1', { agent: 'cursor' }), { features: featuresWithout() }));
    expect(screen).toHavePathname('/terminal/key-h/t1/raw');
  });

  it('the core finding the Daemon too old shows the fallback too', () => {
    const fake = start(one(terminal('t1'), { daemon: undefined, features: undefined }));
    emit(fake, { kind: 'state', state: { kind: 'unsupported' } });
    expect(screen.getByTestId('terminal-fallback-text').props.children).toBe(strings.chat.fallbackDaemon('h'));
  });

  it.each([
    ['app', () => strings.host.updateApp, () => strings.host.updateAppDetail],
    ['daemon', () => strings.host.updateDaemon, () => strings.host.updateDaemonDetail('h')],
  ] as const)('a Host whose %s needs an update shows the notice, never a loading state', (update, title, detail) => {
    const session = { kind: 'needs-update' as const, update, ours: { min: 1, max: 1 }, theirs: { min: 2, max: 2 }, daemonVersion: '2.0.0' };
    start([host('h', online, session, [terminal('t1')], { stale: true, daemon: undefined, features: undefined })]);
    expect(screen.getByTestId('host-notice-title').props.children).toBe(title());
    expect(screen.getByTestId('host-notice-detail').props.children).toBe(detail());
    expect(screen.getByTestId('host-notice-version').props.children).toBe(strings.host.versionDetail('2.0.0'));
    expect(screen.queryByTestId('chat-loading')).toBeNull();
    expect(screen.queryByTestId('chat-banner')).toBeNull();
    expect(screen.queryByText(strings.chat.connecting)).toBeNull();
  });

  it('a Ready Host shows no notice', () => {
    start(one(terminal('t1')));
    expect(screen.queryByTestId('host-notice')).toBeNull();
  });

  it('other agents get their fallback', () => {
    const fake = start(one(terminal('t1', { agent: 'cursor' })));
    expect(screen.getByTestId('terminal-fallback-text').props.children).toBe(
      strings.chat.fallbackAgent(strings.agentName.cursor),
    );
    expect(fake.calls.some((c) => c.startsWith('openChat:'))).toBe(false);
  });

  it('offline keeps the entries under a banner', () => {
    const t = terminal('t1');
    const fake = start(one(t));
    live(fake);
    emit(fake, { kind: 'reset', session: 's', hasOlder: false, entries: [user('hi', 'u')] });
    act(() =>
      fake.emit(
        snap([host('h', { kind: 'closed', reason: 'quit' }, { kind: 'offline' }, [t], { daemon: streaming, stale: true })]),
      ),
    );
    emit(fake, { kind: 'state', state: { kind: 'connecting' } });
    expect(screen.getByTestId('chat-banner').props.children).toBe(strings.chat.offline('h'));
    // The turning ring only while the Host is being connected.
    expect(screen.queryByTestId('chat-banner-connecting', { includeHiddenElements: true })).toBeNull();
    expect(screen.getByTestId('chat-user-u')).toBeTruthy();
    act(() => fake.emit(snap([host('h', online, { kind: 'opening' }, [t], { daemon: streaming, stale: true })])));
    expect(screen.getByTestId('chat-banner').props.children).toBe(strings.chat.connecting);
    expect(screen.getByTestId('chat-banner-connecting', { includeHiddenElements: true })).toBeTruthy();
    act(() => fake.emit(snap([host('h', online, { kind: 'ready' }, [t], { daemon: streaming })])));
    expect(screen.queryByTestId('chat-banner-connecting', { includeHiddenElements: true })).toBeNull();
  });

  it('a closed Terminal says so and keeps what it showed', () => {
    const fake = start(one(terminal('t1')));
    live(fake);
    emit(fake, { kind: 'reset', session: 's', hasOlder: false, entries: [user('hi', 'u')] });
    act(() => fake.emit(snap([host('h', online, ready, [], { daemon: streaming })])));
    emit(fake, { kind: 'state', state: { kind: 'gone' } });
    expect(screen.getByTestId('chat-banner').props.children).toBe(strings.chat.gone);
    expect(screen.getByTestId('chat-user-u')).toBeTruthy();
  });

  it('unavailable', () => {
    const fake = start(one(terminal('t1')));
    emit(fake, { kind: 'state', state: { kind: 'unavailable', reason: 'x' } });
    expect(screen.getByTestId('chat-unavailable').props.children).toBe(strings.chat.unavailable);
  });

  it('shortened and long messages', () => {
    const fake = start(one(terminal('t1')));
    live(fake);
    const long = Array.from({ length: 60 }, (_, i) => `line ${i}`).join('\n');
    emit(fake, {
      kind: 'reset',
      session: 's',
      hasOlder: false,
      entries: [entry({ kind: 'agent', text: long, truncated: true }, 'a')],
    });
    expect(screen.getByTestId('chat-truncated-a').props.children).toBe(strings.chat.truncated);
    expect(screen.queryByText('line 59', { exact: false })).toBeNull();
    fireEvent.press(screen.getByTestId('chat-more-a'));
    expect(screen.getByText('line 59', { exact: false })).toBeTruthy();
    expect(screen.getByText(strings.chat.showLess)).toBeTruthy();
  });

  it('a finished turn while open is read', () => {
    const t = terminal('t1', { agentStatus: 'working', statusAtMs: 5 });
    const fake = start(one(t));
    expect(fake.calls.some((c) => c.startsWith('markRead:'))).toBe(false);
    act(() =>
      fake.emit(
        snap([host('h', online, ready, [{ ...t, agentStatus: 'finished', statusAtMs: 9, unread: true }], { daemon: streaming })]),
      ),
    );
    expect(fake.calls).toContain('markRead:key-h:t1:9');
  });

  it('follows only while focused, and closes on unmount', () => {
    const fake = start(one(terminal('t1')));
    expect(fake.openChats('key-h', 't1')).toBe(1);
    live(fake);
    emit(fake, { kind: 'reset', session: 's', hasOlder: false, entries: [user('hi', 'u')] });
    act(() => router.push('/other'));
    expect(fake.calls).toContain('closeChat:key-h:t1');
    expect(fake.openChats('key-h', 't1')).toBe(0);
    act(() => router.back());
    expect(fake.calls.filter((c) => c === 'openChat:key-h:t1')).toHaveLength(2);
    expect(fake.openChats('key-h', 't1')).toBe(1);
    // Kept while away.
    expect(screen.getByTestId('chat-user-u')).toBeTruthy();
    act(() => router.replace('/inbox'));
    expect(fake.openChats('key-h', 't1')).toBe(0);
  });

  it('an empty first page with older history keeps loading older', () => {
    const fake = start(one(terminal('t1')));
    live(fake);
    emit(fake, { kind: 'reset', session: 's', hasOlder: true, entries: [] });
    expect(screen.queryByTestId('chat-empty')).toBeNull();
    expect(fake.calls.filter((c) => c === 'loadOlder:key-h:t1')).toHaveLength(1);
    expect(screen.getByTestId('chat-loading-older')).toBeTruthy();
    // Still nothing, still older: asks again.
    emit(fake, { kind: 'older', entries: [], hasOlder: true });
    expect(fake.calls.filter((c) => c === 'loadOlder:key-h:t1')).toHaveLength(2);
    emit(fake, { kind: 'older', entries: [user('found it', 'u')], hasOlder: false });
    expect(screen.getByTestId('chat-user-u')).toBeTruthy();
    expect(screen.getByTestId('chat-start')).toBeTruthy();
    expect(fake.calls.filter((c) => c === 'loadOlder:key-h:t1')).toHaveLength(2);
  });

  it('a Host refusing this phone closes the conversation and hides it', () => {
    const t = terminal('t1');
    const fake = start(one(t));
    live(fake);
    emit(fake, { kind: 'reset', session: 's', hasOlder: false, entries: [user('secret', 'u')] });
    expect(screen.getByTestId('chat-user-u')).toBeTruthy();
    act(() =>
      fake.emit(snap([host('h', online, { kind: 'refused', reason: 'no' }, [t], { daemon: streaming })])),
    );
    expect(fake.calls).toContain('closeChat:key-h:t1');
    expect(screen.queryByTestId('chat-user-u')).toBeNull();
    expect(screen.getByTestId('chat-banner').props.children).toBe('h denied this phone access to its agents.');
    expect(screen.getByTestId('chat-unavailable').props.children).toBe(strings.chat.unavailable);
  });

  it('a failed older page stops the asking until the user retries', () => {
    const fake = start(one(terminal('t1')));
    const asks = () => fake.calls.filter((c) => c === 'loadOlder:key-h:t1').length;
    live(fake);
    emit(fake, { kind: 'reset', session: 's', hasOlder: true, entries: [] });
    expect(asks()).toBe(1);
    // Refused again and again (or no progress): no loop.
    for (let k = 0; k < 5; k++) {
      emit(fake, { kind: 'older-failed' });
      emit(fake, { kind: 'state', state: { kind: 'live' } });
    }
    expect(asks()).toBe(1);
    expect(screen.getByTestId('chat-older-failed')).toBeTruthy();
    expect(screen.getByText(strings.chat.olderFailed)).toBeTruthy();
    // The user retries.
    fireEvent.press(screen.getByTestId('chat-older-failed'));
    expect(asks()).toBe(2);
    expect(screen.getByTestId('chat-loading-older')).toBeTruthy();
    emit(fake, { kind: 'older', entries: [], hasOlder: true });
    // Progress (an empty page that moved the cursor): it continues by itself.
    expect(asks()).toBe(3);
    emit(fake, { kind: 'older', entries: [user('at last', 'u')], hasOlder: false });
    expect(screen.getByTestId('chat-user-u')).toBeTruthy();
  });

  it('scrolling to the top after a failure does not ask again', () => {
    const fake = start(one(terminal('t1')));
    const asks = () => fake.calls.filter((c) => c === 'loadOlder:key-h:t1').length;
    live(fake);
    emit(fake, { kind: 'reset', session: 's', hasOlder: true, entries: [user('hi', 'u')] });
    fireEvent(screen.getByTestId('chat-list'), 'onEndReached');
    expect(asks()).toBe(1);
    emit(fake, { kind: 'older-failed' });
    fireEvent(screen.getByTestId('chat-list'), 'onEndReached');
    fireEvent(screen.getByTestId('chat-list'), 'onEndReached');
    expect(asks()).toBe(1);
  });

  describe('Permission Prompt card', () => {
    const prompt = { id: 9, text: 'Bash command\nls -la /tmp\nDo you want to proceed?', options: ['Yes', 'No'] };
    const all = { daemon: streaming, features: { ...chatOnly.features, terminalView: true }, sessionEpoch: 5 };

    it('shows the buttons for a needs-you Terminal with a prompt; a tap answers it', async () => {
      const fake = start(one(terminal('t1', { agentStatus: 'needs-you', prompt }), all));
      live(fake);
      emit(fake, { kind: 'reset', session: 's', hasOlder: false, entries: [user('go', 'u')] });
      expect(screen.getByTestId('prompt-card')).toBeTruthy();
      expect(screen.getByTestId('prompt-text').props.children).toBe(prompt.text);
      fireEvent.press(screen.getByTestId('prompt-option-1'));
      await act(async () => {});
      expect(fake.calls).toContain('answerPrompt:key-h:t1:9:1:5');
    });

    it('disappears when the list drops the prompt (answered at the computer)', () => {
      const fake = start(one(terminal('t1', { agentStatus: 'needs-you', prompt }), all));
      expect(screen.getByTestId('prompt-card')).toBeTruthy();
      act(() => fake.emit(snap(one(terminal('t1', { agentStatus: 'working' }), all))));
      expect(screen.queryByTestId('prompt-card')).toBeNull();
      expect(screen.queryByTestId('prompt-card-waiting')).toBeNull();
    });

    it('a prompting Terminal closed (gone from a ready Host\'s list): no controls', () => {
      const fake = start(one(terminal('t1', { agentStatus: 'needs-you', prompt }), all));
      expect(screen.getByTestId('prompt-option-0')).toBeTruthy();
      act(() => fake.emit(snap([host('h', online, ready, [], all)])));
      expect(screen.queryByTestId('prompt-option-0')).toBeNull();
      expect(screen.queryByTestId('prompt-card')).toBeNull();
      expect(screen.queryByTestId('prompt-card-text')).toBeNull();
    });

    it('the Chat View says the Terminal closed: no controls either', () => {
      const fake = start(one(terminal('t1', { agentStatus: 'needs-you', prompt }), all));
      live(fake);
      emit(fake, { kind: 'state', state: { kind: 'gone' } });
      expect(screen.queryByTestId('prompt-option-0')).toBeNull();
    });

    it('a Host gone offline keeps the prompt as text, without buttons', () => {
      const fake = start(one(terminal('t1', { agentStatus: 'needs-you', prompt }), all));
      act(() =>
        fake.emit(snap(one(terminal('t1', { agentStatus: 'needs-you', prompt }), { ...all, session: { kind: 'offline' } }))),
      );
      expect(screen.queryByTestId('prompt-option-0')).toBeNull();
      expect(screen.getByTestId('prompt-why').props.children).toBe(strings.prompt.offline);
    });

    it('an older ottiri: the agent is waiting, with the Terminal View one tap away', () => {
      const old = { daemon: streaming, features: { ...chatOnly.features, terminalView: true, promptButtons: false } };
      start(one(terminal('t1', { agentStatus: 'needs-you' }), old));
      expect(screen.getByTestId('prompt-waiting').props.children).toBe(strings.prompt.waiting);
      expect(screen.queryByTestId('prompt-option-0')).toBeNull();
      fireEvent.press(screen.getByTestId('prompt-open-terminal'));
      expect(screen).toHavePathname('/terminal/key-h/t1/raw');
    });

    it('a text-only prompt: its text and Open terminal', () => {
      start(one(terminal('t1', { agentStatus: 'needs-you', prompt: { ...prompt, options: [] } }), all));
      expect(screen.getByTestId('prompt-text').props.children).toBe(prompt.text);
      expect(screen.getByTestId('prompt-why').props.children).toBe(strings.prompt.unrecognised);
      fireEvent.press(screen.getByTestId('prompt-open-terminal'));
      expect(screen).toHavePathname('/terminal/key-h/t1/raw');
    });

    it('no Terminal View either: answer it on the computer', () => {
      start(one(terminal('t1', { agentStatus: 'needs-you' }), { features: featuresWithout('terminalView', 'promptButtons') }));
      expect(screen.getByTestId('prompt-on-computer').props.children).toBe(strings.prompt.answerOnComputer);
      expect(screen.queryByTestId('prompt-open-terminal')).toBeNull();
    });
  });
  describe('Stop', () => {
    const s = strings.chat.stop;
    const settle = () => act(async () => {});
    const works = (at = 40, over: Partial<Host> = {}) =>
      one(terminal('t1', { agentStatus: 'working', statusAtMs: at }), { sessionEpoch: 5, ...over });
    const opened = (hosts: Host[]) => {
      const fake = start(hosts);
      live(fake);
      emit(fake, { kind: 'reset', session: 's', hasOlder: false, entries: [user('hi', 'u1')] });
      return fake;
    };
    const off = () => screen.getByTestId('chat-stop').props.accessibilityState.disabled;
    beforeEach(() => clearReplies());
    afterEach(() => jest.useRealTimers());

    it('stays when the terminal has unsent text, which Send waits for', () => {
      const fake = opened(one(terminal('t1', { agentStatus: 'working', statusAtMs: 40, inputHeld: true }), { sessionEpoch: 5 }));
      fireEvent.changeText(screen.getByTestId('chat-compose'), 'later');
      expect(screen.getByTestId('chat-compose-hint').props.children).toBe(strings.chat.reply.held);
      expect(screen.getByTestId('chat-send').props.accessibilityState.disabled).toBe(true);
      expect(off()).toBe(false);
      act(() => fake.emit(snap(works())));
      expect(screen.queryByTestId('chat-compose-hint')).toBeNull();
      expect(screen.getByTestId('chat-send').props.accessibilityState.disabled).toBe(false);
    });

    it('is there while the agent works, stops the turn on screen once, and goes with it', async () => {
      const fake = opened(works());
      expect(screen.getByTestId('chat-stop').props.accessibilityLabel).toBe(s.a11y(strings.agentName.claude));
      fireEvent.press(screen.getByTestId('chat-stop'));
      fireEvent.press(screen.getByTestId('chat-stop'));
      await settle();
      expect(fake.calls.filter((c) => c.startsWith('stop:'))).toEqual(['stop:key-h:t1:40:5']);
      expect(off()).toBe(true);
      act(() => fake.emit(snap(one(terminal('t1', { agentStatus: 'finished', statusAtMs: 41 }), { sessionEpoch: 5 }))));
      emit(fake, { kind: 'append', entries: [user('[Request interrupted by user]', 'x')] });
      expect(screen.queryByTestId('chat-stop')).toBeNull();
      expect(screen.getByTestId('chat-stopped').props.children).toBe(strings.chat.stopped);
      expect(screen.queryByTestId('chat-user-x')).toBeNull();
    });

    it('is not there on an older computer, while it asks, idles or is offline', () => {
      const fake = opened(works(40, { features: { ...chatOnly.features, stop: false } }));
      const none = (hosts: Host[]) => {
        act(() => fake.emit(snap(hosts)));
        expect(screen.queryByTestId('chat-stop')).toBeNull();
      };
      none(works(40, { features: { ...chatOnly.features, stop: false } }));
      none(one(terminal('t1', { agentStatus: 'needs-you', statusAtMs: 41 })));
      none(one(terminal('t1', { agentStatus: 'finished', statusAtMs: 42 })));
      none(works(43, { session: { kind: 'offline' }, stale: true }));
      act(() => fake.emit(snap(works(44))));
      expect(screen.getByTestId('chat-stop')).toBeTruthy();
    });

    it('says when nothing was stopped, and can be pressed again; the next turn starts afresh', async () => {
      const fake = opened(works());
      const press = async (r: typeof fake.stopResult) => {
        fake.stopResult = r;
        fireEvent.press(screen.getByTestId('chat-stop'));
        await settle();
      };
      await press({ failure: { kind: 'host-offline' } });
      expect(screen.getByTestId('chat-stop-note').props.children).toBe(s.failed);
      expect(off()).toBe(false);
      await press('not-now');
      expect(screen.getByTestId('chat-stop-note').props.children).toBe(s.notNow);
      act(() => fake.emit(snap(works(50))));
      expect(screen.queryByTestId('chat-stop-note')).toBeNull();
      jest.useFakeTimers();
      await press('asked');
      expect(off()).toBe(true);
      act(() => jest.advanceTimersByTime(STOP_WAIT_MS));
      expect(screen.getByTestId('chat-stop-note').props.children).toBe(s.stillWorks);
      expect(off()).toBe(false);
    });
  });
  describe('Commands', () => {
    const settle = () => act(async () => {});
    const at = (over: Partial<Terminal> = {}, host: Partial<Host> = {}) =>
      one(terminal('t1', { agentStatus: 'finished', ...over }), {
        sessionEpoch: 5,
        features: { ...chatOnly.features, commands: true },
        ...host,
      });
    const type = (text: string) => fireEvent.changeText(screen.getByTestId('chat-compose'), text);
    const opened = (hosts: Host[]) => {
      const fake = start(hosts);
      fake.commands = ['code-review', 'tidy', 'tidy-up'].map((name) => ({ name, text: `/${name}`, about: `Does ${name}` }));
      live(fake);
      emit(fake, { kind: 'reset', session: 's', hasOlder: false, entries: [user('hi', 'u1')] });
      return fake;
    };
    beforeEach(() => clearReplies());

    it('completes a skill and asks the computer once', async () => {
      const fake = opened(at());
      type('/');
      await settle();
      expect(screen.getByTestId('chat-command-code-review')).toBeTruthy();
      type('/ti');
      await settle();
      expect(screen.queryByTestId('chat-command-code-review')).toBeNull();
      fireEvent.press(screen.getByTestId('chat-command-tidy-up'));
      expect(screen.getByTestId('chat-compose').props.value).toBe('/tidy-up ');
      expect(screen.queryByTestId('chat-commands')).toBeNull();
      expect(fake.calls.filter((c) => c.startsWith('commands:'))).toEqual(['commands:key-h:t1']);
    });

    it('offers nothing on an older computer or within a text', async () => {
      const fake = opened(at({}, { features: chatOnly.features }));
      type('/');
      await settle();
      expect(screen.queryByTestId('chat-commands')).toBeNull();
      type('see /ti');
      act(() => fake.emit(snap(at())));
      await settle();
      expect(screen.queryByTestId('chat-commands')).toBeNull();
      expect(fake.calls.filter((c) => c.startsWith('commands:'))).toEqual([]);
    });

    it('opens the terminal for the screen of a command that was sent here, and for no other', async () => {
      const features = { ...chatOnly.features, commands: true, terminalView: true };
      const fake = opened(at({}, { features }));
      act(() => fake.emit(snap(at({ ownScreen: true }, { features }))));
      expect(screen).toHavePathname('/terminal/key-h/t1');
      act(() => fake.emit(snap(at({}, { features }))));
      const send = async (text: string) => {
        type(text);
        fireEvent.press(screen.getByTestId('chat-send'));
        await settle();
      };
      await send('/mcp');
      // The next message was none.
      await send('hello');
      act(() => fake.emit(snap(at({ ownScreen: true }, { features }))));
      expect(screen).toHavePathname('/terminal/key-h/t1');
      act(() => fake.emit(snap(at({}, { features }))));
      await send('/mcp');
      expect(screen).toHavePathname('/terminal/key-h/t1');
      act(() => fake.emit(snap(at({ ownScreen: true }, { features }))));
      expect(screen).toHavePathname('/terminal/key-h/t1/raw');
    });

    it('says that the agent shows a screen of its own', () => {
      const fake = opened(at({ ownScreen: true }));
      type('hello');
      expect(screen.getByTestId('chat-compose-hint').props.children).toBe(strings.chat.reply.screen);
      expect(screen.getByTestId('chat-send').props.accessibilityState.disabled).toBe(true);
      act(() => fake.emit(snap(at())));
      expect(screen.queryByTestId('chat-compose-hint')).toBeNull();
    });
  });
  describe('Replies', () => {
    const r = strings.chat.reply;
    const claude = strings.agentName.claude;
    beforeEach(() => clearReplies());
    const settle = () => act(async () => {});
    const at = (over: Partial<Host> = {}) => one(terminal('t1', { agentStatus: 'finished' }), { sessionEpoch: 5, ...over });
    const type = (text: string) => fireEvent.changeText(screen.getByTestId('chat-compose'), text);
    const opened = (hosts: Host[]) => {
      const fake = start(hosts);
      live(fake);
      emit(fake, { kind: 'reset', session: 's', hasOlder: false, entries: [user('hi', 'u1')] });
      return fake;
    };
    const pendingState = () => screen.getByTestId(/^chat-pending-state-/).props.children;

    it('sends the draft on the confirmed session; the bubble goes when the conversation shows it', async () => {
      const fake = opened(at());
      expect(screen.getByTestId('chat-compose').props.placeholder).toBe(r.placeholder(claude));
      expect(screen.getByTestId('chat-send').props.accessibilityState).toEqual({ disabled: true });
      type('fix it\nplease');
      expect(screen.getByTestId('chat-send').props.accessibilityState).toEqual({ disabled: false });
      fireEvent.press(screen.getByTestId('chat-send'));
      await settle();
      expect(fake.calls).toContain('reply:key-h:t1:fix it\nplease:5');
      expect(screen.getByTestId('chat-compose').props.value).toBe('');
      expect(pendingState()).toBe(r.sent);
      emit(fake, { kind: 'append', entries: [user('fix it\nplease', 'u2')] });
      expect(screen.queryByTestId(/^chat-pending-/)).toBeNull();
      expect(screen.getByTestId('chat-user-u2')).toBeTruthy();
    });

    it('two taps on Send in one batch send once; two taps on Try again retry once', async () => {
      const fake = opened(at());
      fake.sendReplyResult = { failure: { kind: 'host-offline' } };
      type('twice');
      act(() => {
        fireEvent.press(screen.getByTestId('chat-send'));
        fireEvent.press(screen.getByTestId('chat-send'));
      });
      await settle();
      expect(fake.calls.filter((c) => c.startsWith('reply:'))).toHaveLength(1);
      fake.sendReplyResult = 'hold';
      const retry = screen.getByTestId(/^chat-pending-retry-/);
      act(() => {
        fireEvent.press(retry);
        fireEvent.press(retry);
      });
      await settle();
      expect(fake.calls.filter((c) => c.startsWith('reply:'))).toHaveLength(2);
      expect(pendingState()).toBe(r.sending);
    });

    it('replies survive Chat → Terminal → Chat: held, unknown and not sent', async () => {
      const fake = opened(at());
      fake.sendReplyResult = 'hold';
      type('held');
      fireEvent.press(screen.getByTestId('chat-send'));
      fake.sendReplyResult = { failure: { kind: 'indeterminate', reason: 'ended' } };
      type('lost');
      fireEvent.press(screen.getByTestId('chat-send'));
      fake.sendReplyResult = { failure: { kind: 'busy' } };
      type('refused');
      fireEvent.press(screen.getByTestId('chat-send'));
      await settle();
      // A draft typed meanwhile: the refused text is not restored over it.
      type('other draft');
      act(() => router.replace('/terminal/key-h/t1/raw'));
      // The held reply completes while the Chat View is not there.
      await act(async () => fake.releaseReply());
      act(() => router.replace('/terminal/key-h/t1'));
      live(fake);
      emit(fake, { kind: 'reset', session: 's', hasOlder: false, entries: [user('hi', 'u1')] });
      const shown = screen.getAllByTestId(/^chat-pending-state-/).map((n) => n.props.children);
      // Newest first (an inverted list).
      expect(shown).toEqual([r.notSent, r.unknown, r.sent]);
      expect(screen.getByTestId('chat-compose').props.value).toBe('other draft');
    });

    it('a held reply shows Sending; while the agent works, Sent says it went while it worked', async () => {
      const fake = opened(one(terminal('t1', { agentStatus: 'working' }), { sessionEpoch: 5 }));
      fake.sendReplyResult = 'hold';
      type('and then');
      fireEvent.press(screen.getByTestId('chat-send'));
      await settle();
      expect(pendingState()).toBe(r.sending);
      await act(async () => fake.releaseReply());
      expect(pendingState()).toBe(r.sentWhileWorking(claude));
    });

    it('a reply the computer holds says so, with Cancel; Cancel puts it back into the box', async () => {
      const fake = opened(one(terminal('t1', { agentStatus: 'working' }), { sessionEpoch: 5 }));
      fake.sendReplyResult = 'queue';
      type('after this');
      fireEvent.press(screen.getByTestId('chat-send'));
      await settle();
      expect(pendingState()).toBe(r.waiting(claude));
      const cancel = screen.getByTestId(/^chat-pending-cancel-/);
      expect(cancel.props.accessibilityLabel).toBe(r.cancelA11y);
      expect(screen.queryByTestId(/^chat-pending-retry-/)).toBeNull();
      expect(screen.getByTestId('chat-compose').props.value).toBe('');
      // Being typed: Sending again, no Cancel.
      await act(async () => fake.progress('typing'));
      expect(pendingState()).toBe(r.sending);
      expect(screen.queryByTestId(/^chat-pending-cancel-/)).toBeNull();
      await act(async () => fake.progress('queued'));
      fireEvent.press(screen.getByTestId(/^chat-pending-cancel-/));
      await settle();
      expect(fake.calls).toContain(`reply-cancel:key-h:t1:${fake.replyIds[0]}`);
      expect(screen.queryByTestId(/^chat-pending-/)).toBeNull();
      expect(screen.getByTestId('chat-compose').props.value).toBe('after this');
      // No notice for a reply taken back.
      expect(screen.queryByTestId('chat-compose-notice')).toBeNull();
    });

    it('a waiting reply that comes back says why, and its text is back in the box', async () => {
      const fake = opened(at());
      fake.sendReplyResult = 'queue';
      type('later');
      fireEvent.press(screen.getByTestId('chat-send'));
      await settle();
      await act(async () => fake.releaseReply({ failure: { kind: 'reply-refused', reason: 'needs-you', returned: true } }));
      // The reason says it wasn't sent: it is the only line (not "wasn't sent" twice).
      expect(screen.queryByTestId(/^chat-pending-state-/)).toBeNull();
      expect(screen.getByTestId(/^chat-pending-why-/).props.children).toBe(r.returnedNeedsYou(claude));
      expect(screen.getAllByText(/wasn’t sent|wasn't sent/)).toHaveLength(1);
      expect(screen.getByTestId('chat-compose').props.value).toBe('later');
      expect(screen.queryByTestId('chat-compose-to-terminal')).toBeNull();
    });

    it('with the keyboard open, the first tap on a reply action acts (the list keeps taps)', () => {
      opened(at());
      expect(screen.getByTestId('chat-list').props.keyboardShouldPersistTaps).toBe('handled');
    });

    it('a refusal whose reason does not say "not sent" keeps both lines', async () => {
      const fake = opened(at());
      fake.sendReplyResult = { failure: { kind: 'reply-refused', reason: 'backlog-full', returned: false } };
      type('busy');
      fireEvent.press(screen.getByTestId('chat-send'));
      await settle();
      expect(pendingState()).toBe(r.notSent);
      expect(screen.getByTestId(/^chat-pending-why-/).props.children).toBe(r.error.input_backlog_full);
    });

    it('an unknown outcome is not refilled or retried; Edit puts the text back', async () => {
      const fake = opened(at());
      fake.sendReplyResult = { failure: { kind: 'indeterminate', reason: 'ended' } };
      type('maybe');
      fireEvent.press(screen.getByTestId('chat-send'));
      await settle();
      expect(pendingState()).toBe(r.unknown);
      expect(screen.getByTestId('chat-compose').props.value).toBe('');
      expect(screen.queryByTestId(/^chat-pending-retry-/)).toBeNull();
      fireEvent.press(screen.getByTestId(/^chat-pending-edit-/));
      expect(screen.getByTestId('chat-compose').props.value).toBe('maybe');
      expect(screen.queryByTestId(/^chat-pending-/)).toBeNull();
      expect(fake.calls.filter((c) => c.startsWith('reply:'))).toHaveLength(1);
    });

    it('pasted but not submitted is the unknown state too, with the same words', async () => {
      const fake = opened(at());
      fake.sendReplyResult = { failure: { kind: 'indeterminate', reason: 'unconfirmed' } };
      type('half');
      fireEvent.press(screen.getByTestId('chat-send'));
      await settle();
      expect(pendingState()).toBe(r.unknown);
      expect(screen.getByTestId('chat-compose').props.value).toBe('');
    });

    it('not sent: the text is back in the box; Try again sends it again', async () => {
      const fake = opened(at());
      fake.sendReplyResult = { failure: { kind: 'host-offline' } };
      type('again');
      fireEvent.press(screen.getByTestId('chat-send'));
      await settle();
      expect(pendingState()).toBe(r.notSent);
      expect(screen.getByTestId(/^chat-pending-why-/).props.children).toBe(r.offline('h'));
      expect(screen.getByTestId('chat-compose').props.value).toBe('again');
      fake.sendReplyResult = 'ok';
      fireEvent.press(screen.getByTestId(/^chat-pending-retry-/));
      await settle();
      expect(fake.calls.filter((c) => c === 'reply:key-h:t1:again:5')).toHaveLength(2);
      expect(pendingState()).toBe(r.sent);
      // The box held the same text: it was the retry's.
      expect(screen.getByTestId('chat-compose').props.value).toBe('');
    });

    it('a waiting reply the agent was never ready for: the composer offers the Terminal View', async () => {
      const fake = opened(at({ features: { ...chatOnly.features, terminalView: true } }));
      fake.sendReplyResult = { failure: { kind: 'reply-refused', reason: 'not-ready', returned: true } };
      type('hello');
      fireEvent.press(screen.getByTestId('chat-send'));
      await settle();
      // Reason and action together in the composer (always in sight); the row does not repeat it.
      expect(screen.getByTestId('chat-compose-notice').props.children).toBe(r.returnedNotReady(claude));
      expect(screen.queryByTestId(/^chat-pending-why-/)).toBeNull();
      expect(screen.queryByTestId(/^chat-pending-state-/)).toBeNull();
      expect(screen.queryAllByText(/wasn’t sent|wasn't sent/)).toHaveLength(1);
      fireEvent.press(screen.getByTestId('chat-compose-to-terminal'));
      expect(screen).toHavePathname('/terminal/key-h/t1/raw');
    });

    it('Edit on a not-ready reply takes its notice and the Terminal offer with it', async () => {
      const fake = opened(at({ features: { ...chatOnly.features, terminalView: true } }));
      fake.sendReplyResult = { failure: { kind: 'reply-refused', reason: 'not-ready', returned: true } };
      type('hello');
      fireEvent.press(screen.getByTestId('chat-send'));
      await settle();
      expect(screen.getByTestId('chat-compose-notice')).toBeTruthy();
      fireEvent.press(screen.getByTestId(/^chat-pending-edit-/));
      expect(screen.queryByTestId(/^chat-pending-/)).toBeNull();
      expect(screen.queryByTestId('chat-compose-notice')).toBeNull();
      expect(screen.queryByTestId('chat-compose-to-terminal')).toBeNull();
      expect(screen.getByTestId('chat-compose').props.value).toBe('hello');
    });

    it('a not-ready reply retried: its notice goes', async () => {
      const fake = opened(at({ features: { ...chatOnly.features, terminalView: true } }));
      fake.sendReplyResult = { failure: { kind: 'reply-refused', reason: 'not-ready', returned: true } };
      type('hello');
      fireEvent.press(screen.getByTestId('chat-send'));
      await settle();
      fake.sendReplyResult = 'hold';
      fireEvent.press(screen.getByTestId(/^chat-pending-retry-/));
      await settle();
      expect(screen.queryByTestId('chat-compose-notice')).toBeNull();
      expect(screen.queryByTestId('chat-compose-to-terminal')).toBeNull();
      expect(pendingState()).toBe(r.sending);
    });

    describe('every outcome says "not sent" exactly once, or not at all when it is unknown', () => {
      const notSent = /wasn’t sent|wasn't sent/;
      const back = (reason: ReplyRefusal): RingFailure => ({ kind: 'reply-refused', reason, returned: true });
      const cases: [string, RingFailure, number][] = [
        ['needs-you', back('needs-you'), 1],
        ['ended', back('ended'), 1],
        ['expired', back('expired'), 1],
        ['not-ready', back('not-ready'), 1],
        ['stopping', back('stopping'), 1],
        ['stuck', back('stuck'), 1],
        ['other', back('other'), 1],
        ['queue-full', { kind: 'reply-refused', reason: 'queue-full', returned: false }, 1],
        ['unconfirmed', { kind: 'indeterminate', reason: 'unconfirmed' }, 0],
        ['unknown', { kind: 'indeterminate', reason: 'unknown' }, 0],
      ];
      it.each(cases)('%s', async (_name, failure, statements) => {
        const fake = opened(at({ features: { ...chatOnly.features, terminalView: true } }));
        fake.sendReplyResult = { failure };
        type('text');
        fireEvent.press(screen.getByTestId('chat-send'));
        await settle();
        expect(screen.getByTestId(/^chat-pending-r\d+$/)).toBeTruthy();
        expect(screen.queryAllByText(notSent)).toHaveLength(statements);
        if (statements === 0) {
          expect(screen.getAllByText(r.unknown)).toHaveLength(1);
        }
      });

      it('cancelled into an empty composer: no row, no notice, the text is back', async () => {
        const fake = opened(at());
        fake.sendReplyResult = { failure: back('cancelled') };
        type('text');
        fireEvent.press(screen.getByTestId('chat-send'));
        await settle();
        expect(screen.queryByTestId(/^chat-pending-/)).toBeNull();
        expect(screen.queryByTestId('chat-compose-notice')).toBeNull();
        expect(screen.queryAllByText(notSent)).toHaveLength(0);
        expect(screen.getByTestId('chat-compose').props.value).toBe('text');
      });

      it('cancelled with a draft in the composer: the draft stays, the reply is a plain not-sent row', async () => {
        const fake = opened(at());
        fake.sendReplyResult = 'queue';
        type('first');
        fireEvent.press(screen.getByTestId('chat-send'));
        await settle();
        type('typing here');
        await act(async () => fake.releaseReply({ failure: back('cancelled') }));
        expect(screen.getByTestId('chat-compose').props.value).toBe('typing here');
        expect(pendingState()).toBe(r.notSent);
        expect(screen.queryByTestId(/^chat-pending-why-/)).toBeNull();
        expect(screen.queryByTestId('chat-compose-notice')).toBeNull();
        expect(screen.queryAllByText(notSent)).toHaveLength(1);
      });
    });

    it('a text the rules refuse makes no bubble and stays in the box', async () => {
      const fake = opened(at());
      fake.sendReplyResult = { failure: { kind: 'invalid-reply', reason: 'too-long' } };
      type('long');
      fireEvent.press(screen.getByTestId('chat-send'));
      await settle();
      expect(screen.queryByTestId(/^chat-pending-/)).toBeNull();
      expect(screen.getByTestId('chat-compose').props.value).toBe('long');
      expect(screen.getByTestId('chat-compose-notice').props.children).toBe(r.tooLong);
    });

    it('a current Permission Prompt hides the field: only the hint and the Terminal View', () => {
      const prompt = { id: 9, text: 'Run it?', options: ['Yes', 'No'] };
      opened(one(terminal('t1', { agentStatus: 'needs-you', prompt }), { features: { ...chatOnly.features, terminalView: true } }));
      expect(screen.getByTestId('prompt-card')).toBeTruthy();
      expect(screen.queryByTestId('chat-compose')).toBeNull();
      expect(screen.queryByTestId('chat-send')).toBeNull();
      expect(screen.queryByTestId('chat-compose-hint')).toBeNull();
      expect(screen.getByTestId('chat-to-terminal')).toBeTruthy();
      expect(screen.queryByTestId('prompt-open-terminal')).toBeNull();
      fireEvent.press(screen.getByTestId('chat-to-terminal'));
      expect(screen).toHavePathname('/terminal/key-h/t1/raw');
    });

    it('a Host without replies gets the note and no composer', () => {
      opened(at({ features: featuresWithout('terminalView', 'reply') }));
      expect(screen.getByTestId('chat-reply-unsupported').props.children).toBe(r.unsupported('h'));
      expect(screen.queryByTestId('chat-compose')).toBeNull();
    });

    it('an ended agent: no field', () => {
      opened(one(terminal('t1', { agentStatus: 'ended', exitCode: 0 })));
      expect(screen.getByTestId('chat-compose-hint').props.children).toBe(r.ended);
      expect(screen.queryByTestId('chat-compose')).toBeNull();
    });

    it('an ended agent started again (a Relaunch from the parameters panel): the field is back', () => {
      const fake = opened(one(terminal('t1', { agentStatus: 'ended', exitCode: 3, hasSession: true, sessionId: 's' })));
      expect(screen.queryByTestId('chat-compose')).toBeNull();
      act(() => fake.emit(snap(one(terminal('t1', { agentStatus: 'finished', hasSession: true, sessionId: 's' })))));
      expect(screen.getByTestId('chat-compose')).toBeTruthy();
      expect(screen.queryByTestId('chat-compose-hint')).toBeNull();
    });

    it('offline with no draft: one notice, from the banner only', () => {
      const fake = opened(at());
      const t = terminal('t1', { agentStatus: 'finished' });
      act(() => fake.emit(snap([host('h', { kind: 'closed', reason: 'quit' }, { kind: 'offline' }, [t], { ...chatOnly, stale: true })])));
      expect(screen.getByTestId('chat-banner').props.children).toBe(strings.chat.offline('h'));
      expect(screen.queryByTestId('chat-compose-hint')).toBeNull();
      expect(screen.queryAllByText(/isn't connected/)).toHaveLength(1);
      type('draft');
      expect(screen.getByTestId('chat-compose-hint').props.children).toBe(r.draftKept);
      expect(screen.queryAllByText(/isn't connected/)).toHaveLength(1);
    });

    it.each([
      ['refused', { kind: 'refused' as const, reason: 'removed' }, () => strings.chat.refused('h')],
      ['failed', { kind: 'failed' as const, reason: 'x' }, () => strings.chat.failed('h')],
    ])('a %s session says so in the banner, never "Connecting…"; the composer adds nothing else', (_k, session, text) => {
      const fake = opened(at());
      const t = terminal('t1', { agentStatus: 'finished' });
      act(() => fake.emit(snap([host('h', online, session, [t], { ...chatOnly, stale: true })])));
      expect(screen.getByTestId('chat-banner').props.children).toBe(text());
      expect(screen.queryByText(strings.chat.connecting)).toBeNull();
      expect(screen.queryByTestId('chat-compose-hint')).toBeNull();
    });

    it('offline: Send is off and the draft is kept, across a re-render and a remount', async () => {
      const fake = opened(at());
      type('draft');
      const t = terminal('t1', { agentStatus: 'finished' });
      act(() => fake.emit(snap([host('h', online, { kind: 'offline' }, [t], { ...chatOnly, stale: true })])));
      // One notice about the Host (the banner); the composer only says the draft is kept.
      expect(screen.getByTestId('chat-banner').props.children).toBe(strings.chat.connecting);
      expect(screen.getByTestId('chat-compose-hint').props.children).toBe(r.draftKept);
      expect(screen.getByTestId('chat-send').props.accessibilityState).toEqual({ disabled: true });
      fireEvent.press(screen.getByTestId('chat-send'));
      await settle();
      expect(fake.calls.some((c) => c.startsWith('reply:'))).toBe(false);
      expect(screen.getByTestId('chat-compose').props.value).toBe('draft');
      // To the Terminal View and back: the draft is still there.
      act(() => fake.emit(snap(at())));
      act(() => router.replace('/terminal/key-h/t1/raw'));
      act(() => router.replace('/terminal/key-h/t1'));
      expect(screen.getByTestId('chat-compose').props.value).toBe('draft');
      expect(screen.getByTestId('chat-send').props.accessibilityState).toEqual({ disabled: false });
    });
  });
});

it('consumes the persisted tool-detail default and displays useful named input fields', () => {
  fs.data.set('document/chat-preferences.json', JSON.stringify({ preferences: { wrapCode: false, expandTools: true } }));
  const fake = start(one(terminal('t1')));
  live(fake);
  emit(fake, { kind: 'reset', hasOlder: false, entries: [call('tool', 'Bash', 'Run tests', 'c1', '{"command":"npm test","timeout_ms":5000}')] });
  expect(screen.getByTestId('chat-tool-c1').props.accessibilityState.expanded).toBe(true);
  expect(screen.getByText('npm test')).toBeTruthy();
  fireEvent.press(screen.getByTestId('chat-tool-c1'));
  expect(screen.queryByTestId('chat-tool-detail-c1')).toBeNull();
});

it('an unreadable prompt has exactly one fallback explanation and one Open terminal action', () => {
  start(one(terminal('t1', { agentStatus: 'needs-you', prompt: { id: 19, text: 'Choose:', options: [] } }), { features: { ...chatOnly.features, terminalView: true } }));
  expect(screen.getAllByTestId('prompt-why')).toHaveLength(1);
  expect(screen.getAllByTestId('prompt-open-terminal')).toHaveLength(1);
  expect(screen.queryByTestId('chat-compose-hint')).toBeNull();
  expect(screen.queryByTestId('chat-compose-to-terminal')).toBeNull();
  expect(screen.queryByTestId('chat-to-terminal')).toBeNull();
  expect(screen.getByTestId('terminal-actions').props.accessibilityLabel).toBe(strings.terminalActions.openA11y);
  fireEvent.press(screen.getByTestId('prompt-open-terminal'));
  expect(screen).toHavePathname('/terminal/key-h/t1/raw');
});

it('steps fold into one card, and opening one moves the list by what it grew', () => {
  const fake = start(one(terminal('t1', { agentStatus: 'finished' })));
  live(fake);
  emit(fake, {
    kind: 'reset', session: 's', hasOlder: false,
    entries: [
      user('go', 'u'), step('s1', 'read', 'a.rs'), result('s1', 'x'), step('s2', 'run', 'npm test'), result('s2', 'TypeError: no', true),
      step('s3', 'edit', 'a.rs', { added: 1, removed: 1 }, '-old\n+new'), result('s3', 'ok'), agent('Done', 'a'),
    ],
  });
  const w = strings.chat.steps;
  expect(screen.getByText(strings.chat.answer(strings.agentName.claude))).toBeTruthy();
  expect(screen.getByTestId('chat-steps-s1').props.accessibilityLabel).toBe('3 steps, 1 failed · 1 edit · 1 command · 1 file read');
  expect(screen.queryByTestId('chat-tool-s1')).toBeNull();
  expect(screen.getByTestId('chat-tool-state-s2').props.children).toBe(w.failed);
  expect(screen.getByText('TypeError: no')).toBeTruthy();

  const scrolled = jest.spyOn(FlatList.prototype, 'scrollToOffset').mockImplementation(() => undefined);
  const card = () => screen.getByTestId('chat-card-s1');
  const height = (h: number) => fireEvent(card(), 'layout', { nativeEvent: { layout: { height: h } } });
  height(100);
  fireEvent.scroll(screen.getByTestId('chat-list'), { nativeEvent: { contentOffset: { y: 300 }, contentSize: { height: 2000 }, layoutMeasurement: { height: 600 } } });
  fireEvent.press(screen.getByTestId('chat-steps-s1'));
  height(260);
  expect(scrolled).toHaveBeenLastCalledWith({ offset: 460, animated: false });
  fireEvent.press(screen.getByTestId('chat-tool-s3'));
  expect(screen.getByText('+ new')).toBeTruthy();
  height(360);
  expect(scrolled).toHaveBeenLastCalledWith({ offset: 560, animated: false });
  // From its end it closes above what is below it: nothing moves. All in it is closed.
  fireEvent.press(screen.getByTestId('chat-steps-close-s1'));
  height(100);
  // Growth that nobody pressed for does not move the list either.
  height(120);
  const moved = scrolled.mock.calls;
  expect(moved.every(([to]) => to.offset === 460 || to.offset === 560)).toBe(true);
  fireEvent.press(screen.getByTestId('chat-steps-s1'));
  expect(screen.queryByTestId('chat-tool-detail-s3')).toBeNull();
  scrolled.mockRestore();
});

it('shows a compaction as a line that opens and closes, and only as a line without a summary', () => {
  const fake = start(one(terminal('t1', { agentStatus: 'finished' })));
  live(fake);
  const made = (id: string, summary: string) => ({ id, item: { kind: 'compacted' as const, summary, truncated: false } });
  emit(fake, { kind: 'reset', session: 's', hasOlder: false, entries: [user('go', 'u1'), made('c1', 'It did the work.'), made('c2', '')] });
  const line = () => screen.getByTestId('chat-compacted-c1');
  expect(line().props.accessibilityLabel).toBe(strings.chat.compacted);
  expect(line().props.accessibilityState).toMatchObject({ expanded: false });
  expect(screen.queryByText('It did the work.')).toBeNull();
  fireEvent.press(line());
  expect(line().props.accessibilityState).toMatchObject({ expanded: true });
  expect(screen.getByTestId('chat-compacted-summary-c1')).toBeTruthy();
  fireEvent.press(line());
  expect(screen.queryByTestId('chat-compacted-summary-c1')).toBeNull();
  expect(screen.getByTestId('chat-compacted-c2').props.accessibilityRole).toBeUndefined();
});
