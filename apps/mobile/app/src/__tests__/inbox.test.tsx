import { Slot } from 'expo-router';
import { act, fireEvent, renderRouter, screen, within } from 'expo-router/testing-library';
import { AppState, Dimensions, Keyboard, Platform, Text, View, type AppStateStatus, type KeyboardEvent } from 'react-native';
import Inbox from '../screens/Inbox';
import Terminals from '../screens/Terminals';
import TerminalScreen from '../app/terminal/[host]/[id]';
import AccessRoute from '../app/terminal/[host]/[id]/access';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Entitlement, Snapshot } from '../ring/types';
import { strings } from '../strings';
import { OverviewProvider } from '../ui/OverviewProvider';
import { featuresWithout, host, snap, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const closed = { kind: 'closed' as const, reason: 'quit' };
const ready = { kind: 'ready' as const };
const range = { min: 1, max: 1 };

function start(initialUrl = '/inbox') {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'strongbox' };
  renderRouter(
    {
      _layout: () => (
        <RingProvider client={fake}>
          <OverviewProvider>
            <Slot />
          </OverviewProvider>
        </RingProvider>
      ),
      inbox: Inbox,
      terminals: Terminals,
      'terminal/[host]/[id]': TerminalScreen,
      'terminal/[host]/[id]/access': AccessRoute,
      pair: () => <Text>pair screen</Text>,
    },
    { initialUrl },
  );
  return fake;
}

const label = (name: string) => screen.getByTestId(`host-status-${name}`).props.children;
const text = (id: string) => screen.getByTestId(id).props.children;
const filter = (key: keyof typeof strings.overview.filters) => screen.getByTestId(`inbox-filter-${key}`);
/** The rows' Terminal ids, top to bottom. */
const rowIds = () =>
  screen
    .queryAllByTestId(/^row-/)
    .filter((e) => e.props.accessibilityRole === 'button')
    .map((e) => String(e.props.testID))
    .map((id) => id.slice('row-'.length));

describe('Inbox', () => {
  it('custom title is primary and accessible, survives automatic updates and stale snapshots, and clears on reconnect', () => {
    const fake = start();
    const t = terminal('t1', { customTitle: 'Release notes 📝', title: 'Automatic old', unread: true,
      lastLine: { from: 'agent', text: 'Actual message preview' } });
    const publish = (over: Partial<typeof t>, stale = false) => act(() => fake.emit(snap([
      host('box', online, stale ? { kind: 'offline' } : ready, [{ ...t, ...over }], { stale }),
      host('other', online, ready, [terminal('t1', { customTitle: 'Other Host name' })]),
    ])));
    const heading = (name: string, stale = false) => {
      expect(screen.getAllByText(name).length).toBeGreaterThan(0);
      expect(screen.getByText('Other Host name')).toBeTruthy();
      const label = strings.terminalName.rowA11y(name, strings.agentName.claude, 'p', 'box', strings.agent.working);
      const row = screen.getByRole('button', { name: new RegExp(label.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')) });
      expect(row.props.accessibilityLabel).toContain(`${strings.inbox.unread}.`);
      expect(row.props.accessibilityLabel.includes(strings.inbox.staleRow)).toBe(stale);
      expect(screen.getByText('Actual message preview')).toBeTruthy();
      expect(screen.getAllByText(/^p · (box|other) · Claude Code$/).length).toBe(2);
    };
    publish({}); heading('Release notes 📝');
    publish({ title: 'Automatic latest' }); heading('Release notes 📝');
    publish({ title: 'Automatic latest' }, true); heading('Release notes 📝', true);
    publish({ customTitle: undefined, title: 'Automatic latest' }); heading('Automatic latest');
    publish({ title: undefined }); heading('Release notes 📝');
    publish({ customTitle: undefined, title: undefined }); heading(strings.terminal.title(strings.agentName.claude, 'p'));
    expect(screen.queryByText('Automatic old')).toBeNull();
    expect(screen.queryByText('Rename Tab…')).toBeNull();
  });

  it('orders rows across Hosts', () => {
    const fake = start();
    act(() =>
      fake.emit(
        snap([
          host('one', online, ready, [
            terminal('working', { agentStatus: 'working', statusAtMs: 30 }),
            terminal('read', { agentStatus: 'finished', statusAtMs: 50 }),
          ]),
          host('two', online, ready, [
            terminal('unread', { agentStatus: 'finished', statusAtMs: 10, unread: true }),
            terminal('needs', { agentStatus: 'needs-you', statusAtMs: 5 }),
            terminal('shell', { agent: undefined }),
          ]),
        ]),
      ),
    );
    expect(rowIds()).toEqual(['needs', 'read', 'unread', 'working']);
    expect(screen.queryAllByTestId(/^inbox-section-/).map((e) => e.props.children)).toEqual(
      [strings.overview.sections.attention, strings.overview.sections.ready, strings.overview.sections.progress]);
    expect(screen.getByTestId('row-unread-unread')).toBeTruthy();
    expect(screen.queryByTestId('row-unread-read')).toBeNull();
  });

  it('each row shows agent, Project, Host and last line', () => {
    const fake = start();
    act(() =>
      fake.emit(
        snap([
          host('box', online, ready, [
            terminal('a', { agent: 'codex', projectName: 'api', lastLine: { from: 'user', text: 'run it' } }),
            terminal('b', { projectName: undefined, cwd: '/home/dev/web', title: 'fix login', lastLine: undefined }),
            terminal('c', { lastLine: { from: 'agent', text: 'All done.' }, agentStatus: undefined }),
          ]),
        ]),
      ),
    );
    expect(screen.getByText(`api · box · ${strings.agentName.codex}`)).toBeTruthy();
    expect(text('row-line-a')).toBe(strings.inbox.lastLineYou('run it'));
    expect(text('row-host-a')).toBe('box');
    expect(screen.getByText(`${strings.project.none} · box · ${strings.agentName.claude}`)).toBeTruthy();
    expect(text('row-title-b')).toBe('fix login');
    expect(screen.queryByTestId('row-line-b')).toBeNull(); // don't repeat the title
    expect(text('row-line-c')).toBe('All done.');
    expect(text('row-status-c')).toBe(strings.agent.none);
    expect(screen.getByTestId('row-a').props.accessibilityLabel).toContain(
      strings.terminalName.rowA11y('title a', strings.agentName.codex, 'api', 'box', strings.agent.working),
    );
  });

  it('Terminals show every Host Status', () => {
    const fake = start('/terminals');
    act(() =>
      fake.emit(
        snap([
          host('ready', online, ready),
          host('opening', online, { kind: 'opening' }),
          host('closed', closed, { kind: 'offline' }),
          host('gone', { kind: 'unreachable' }, { kind: 'offline' }),
          host('new', { kind: 'never-connected' }, { kind: 'offline' }),
          host('unknown', { kind: 'unknown' }, { kind: 'offline' }),
          host('old-daemon', online, { kind: 'needs-update', update: 'daemon', ours: range, theirs: { min: 0, max: 0 }, daemonVersion: '0.9.0' }),
          host('new-daemon', online, { kind: 'needs-update', update: 'app', ours: range, theirs: { min: 2, max: 2 }, daemonVersion: '2.0.0' }),
        ]),
      ),
    );
    expect(screen.getByTestId('host-head-ready').props.accessibilityLabel).toBe(`ready. ${strings.host.online}.`);
    expect(label('ready')).toBe(strings.host.online);
    expect(label('opening')).toBe(strings.host.connecting);
    // A turning ring only before the status of a Host that is connecting.
    expect(screen.getByTestId('host-connecting-opening', { includeHiddenElements: true })).toBeTruthy();
    for (const name of ['ready', 'closed', 'gone', 'new', 'unknown', 'old-daemon', 'new-daemon']) {
      expect(screen.queryByTestId(`host-connecting-${name}`, { includeHiddenElements: true })).toBeNull();
    }
    expect(label('closed')).toBe(strings.host.closed);
    expect(label('gone')).toBe(strings.host.unreachable);
    expect(label('new')).toBe(strings.host.neverConnected);
    expect(label('unknown')).toBe(strings.host.unknown);
    expect(label('old-daemon')).toBe(strings.host.updateDaemon);
    expect(label('new-daemon')).toBe(strings.host.updateApp);
    expect(text('host-empty-ready')).toBe(strings.overview.noTerminals);
    expect(screen.queryByTestId('host-empty-closed')).toBeNull();
    expect(screen.queryByTestId('this-phone')).toBeNull();
    expect(screen.queryByText('Forget pairing')).toBeNull();
    expect(screen.queryByTestId('link-banner')).toBeNull();
  });

  it('a Host that needs an update says what to update, keeps its rows and offers no button', () => {
    const fake = start('/terminals');
    const t = terminal('t1');
    const theirs = { min: 0, max: 0 };
    act(() =>
      fake.emit(
        snap([
          host('old', online, { kind: 'needs-update', update: 'daemon', ours: range, theirs, daemonVersion: '0.9.0' }, [t], {
            stale: true,
            syncedAtMs: Date.now() - 60_000,
            daemon: undefined,
            features: undefined,
          }),
          host('new', online, { kind: 'needs-update', update: 'app', ours: range, theirs: { min: 2, max: 2 }, daemonVersion: '2.0.0' }),
        ]),
      ),
    );
    expect(label('old')).toBe(strings.host.updateDaemon);
    expect(text('host-detail-old')).toBe(strings.host.updateDaemonDetail('old'));
    expect(text('host-version-old')).toBe(strings.host.versionDetail('0.9.0'));
    expect(label('new')).toBe(strings.host.updateApp);
    expect(text('host-detail-new')).toBe(strings.host.updateAppDetail);
    expect(text('host-version-new')).toBe(strings.host.versionDetail('2.0.0'));
    // Its last known rows stay, marked.
    expect(text('terminal-state-t1')).toBe(strings.overview.state.offline);
    // The phone never updates Ottiri on the computer: only the line folds and the terminal opens.
    const buttons = screen.getAllByRole('button').map((b) => String(b.props.testID)).filter((id) => /^(host|terminal)-/.test(id));
    expect(buttons).toEqual(['host-head-old', 'terminal-t1', 'host-head-new']);
    // A Ready Host shows no detail.
    act(() => fake.emit(snap([host('old', online, ready, [t])])));
    expect(screen.queryByTestId('host-detail-old')).toBeNull();
    expect(screen.queryByTestId('host-version-old')).toBeNull();
    expect(text('terminal-state-t1')).toBe(strings.overview.state.running);
    // What it waits for, or what stays on after it, stands beside the state.
    const left = (works: boolean, more = 0) => ({ background: { works, label: 'cargo build', more } });
    act(() => fake.emit(snap([host('old', online, ready, [{ ...t, ...left(true, 1) }])])));
    expect(text('terminal-state-t1')).toBe('Running · cargo build +1');
    act(() => fake.emit(snap([host('old', online, ready, [{ ...t, agentStatus: 'finished', unread: true, ...left(false) }])])));
    expect(text('terminal-state-t1')).toBe('Finished · cargo build running');
    act(() => fake.emit(snap([host('old', online, ready, [t])])));
    fireEvent.press(screen.getByTestId('host-head-old'));
    expect(screen.queryByTestId('terminal-t1')).toBeNull();
    expect(label('old')).toBe(strings.host.online);
  });

  it('marks the last known rows of a Host without a session as stale', () => {
    const fake = start();
    const t = terminal('t1');
    act(() =>
      fake.emit(snap([host('h', closed, { kind: 'offline' }, [t], { stale: true, syncedAtMs: Date.now() - 120_500 })])),
    );
    expect(rowIds()).toEqual(['t1']);
    expect(text('row-stale-t1')).toBe(strings.inbox.staleRow);
    expect(screen.getByTestId('row-t1').props.accessibilityLabel).toContain(
      `${strings.overview.state.offline}. ${strings.inbox.staleRow}. ${strings.terminalName.rowA11y('title t1', strings.agentName.claude, 'p', 'h', strings.agent.working)}`,
    );
    act(() => fake.emit(snap([host('h', online, ready, [t], { stale: false, syncedAtMs: Date.now() })])));
    expect(screen.queryByTestId('row-stale-t1')).toBeNull();
  });

  it('Terminals say since when a Host is only last known', () => {
    const fake = start('/terminals');
    const t = terminal('t1');
    act(() =>
      fake.emit(snap([host('h', closed, { kind: 'offline' }, [t], { stale: true, syncedAtMs: Date.now() - 120_500 })])),
    );
    expect(text('host-stale-h')).toBe(strings.inbox.staleSince(strings.time.minutesAgo(2)));
    act(() => fake.emit(snap([host('h', online, ready, [t], { stale: false, syncedAtMs: Date.now() })])));
    expect(screen.queryByTestId('host-stale-h')).toBeNull();
  });

  it('searches title, project, computer and plain previews without resetting when the snapshot changes', () => {
    const fake = start();
    const route = terminal('route', { customTitle: 'Map redesign', projectName: 'Routes',
      lastLine: { from: 'agent', text: '## Ready for **review**' } });
    const make = (first = route) => snap([
      host('Forge', online, ready, [first]),
      host('Laptop', online, ready, [terminal('other', { projectName: 'Routes' })]),
    ]);
    act(() => fake.emit(make()));
    expect(screen.queryByTestId('inbox-search')).toBeNull();
    fireEvent.press(screen.getByTestId('search-toggle'));
    const search = () => screen.getByLabelText(strings.inbox.search);
    fireEvent.changeText(search(), '  MAP\tRoutes Forge review ');
    expect(rowIds()).toEqual(['route']);
    act(() => fake.emit(make({ ...route, lastLine: { from: 'agent', text: 'Testing' } })));
    expect(search().props.value).toBe('  MAP\tRoutes Forge review ');
    expect(rowIds()).toEqual([]);
    expect(text('inbox-no-matches')).toBe(strings.inbox.noMatches);
    expect(screen.queryByTestId('inbox-empty')).toBeNull();
    fireEvent.press(screen.getByRole('button', { name: strings.inbox.clearSearch }));
    expect(search().props.value).toBe('');
    expect(rowIds()).toEqual(['route', 'other']);
    // Closing the search shows everything again.
    fireEvent.changeText(search(), 'review');
    fireEvent.press(screen.getByTestId('search-toggle'));
    expect(screen.queryByTestId('inbox-search')).toBeNull();
    expect(rowIds()).toEqual(['route', 'other']);
  });

  it('shortens the iOS list above the docked keyboard, excluding the tab bar already outside the list', () => {
    const os = jest.replaceProperty(Platform, 'OS', 'ios');
    const listen = jest.spyOn(Keyboard, 'addListener');
    const bottom = Dimensions.get('window').height;
    const measure = jest.spyOn(View.prototype, 'measureInWindow')
      .mockImplementation(callback => callback(0, 60, 390, bottom - 140));
    try {
      start();
      const list = () => screen.getByTestId('inbox-list');
      expect(list().props.automaticallyAdjustKeyboardInsets).toBe(false);
      const frame = listen.mock.calls.find(([name]) => name === 'keyboardDidChangeFrame')![1];
      const move = (screenY: number) => act(() => frame({ endCoordinates: { screenY, height: 300 } } as KeyboardEvent));
      move(bottom - 300);
      expect(list()).toHaveStyle({ marginBottom: 220 });
      move(100);
      expect(list()).not.toHaveStyle({ marginBottom: 220 });
      move(0);
      expect(list()).toHaveStyle({ marginBottom: 220 });
      move(bottom);
      expect(list()).not.toHaveStyle({ marginBottom: 220 });
    } finally {
      screen.unmount();
      measure.mockRestore();
      listen.mockRestore();
      os.restore();
    }
  });

  it('on Android only shortens the list for keyboard overlap that native resize did not handle', () => {
    const os = jest.replaceProperty(Platform, 'OS', 'android');
    const listen = jest.spyOn(Keyboard, 'addListener');
    const y = 60;
    let height = 250;
    const measureInWindow = jest.spyOn(View.prototype, 'measureInWindow')
      .mockImplementation((measured) => measured(0, y, 600, height));
    try {
      start();
      const list = () => screen.getByTestId('inbox-list');
      expect(list().props.automaticallyAdjustKeyboardInsets).toBe(false);
      expect(list()).not.toHaveStyle({ marginBottom: 110 });
      const emit = (event: 'keyboardDidShow' | 'keyboardDidHide') => act(() => {
        const handlers = listen.mock.calls.filter(([name]) => name === event);
        expect(handlers).toHaveLength(1);
        handlers[0][1]({ endCoordinates: { screenY: 200, height: 140 } } as KeyboardEvent);
      });
      emit('keyboardDidShow');
      expect(measureInWindow).toHaveBeenCalled();
      expect(list()).toHaveStyle({ marginBottom: 110 });
      // Same keyboard, but Android has now resized the scene above it.
      height = 140;
      fireEvent(screen.getByTestId('inbox-viewport'), 'layout', { nativeEvent: { layout: { height } } });
      expect(list()).not.toHaveStyle({ marginBottom: 110 });
      // On an overlay-only viewport the margin is cleared as soon as the keyboard hides.
      height = 250;
      fireEvent(screen.getByTestId('inbox-viewport'), 'layout', { nativeEvent: { layout: { height } } });
      expect(list()).toHaveStyle({ marginBottom: 110 });
      emit('keyboardDidHide');
      expect(list()).not.toHaveStyle({ marginBottom: 110 });
    } finally {
      screen.unmount();
      measureInWindow.mockRestore();
      listen.mockRestore();
      os.restore();
    }
  });

  it('retains the selected filter and query while a last known request reconnects', () => {
    const fake = start();
    const cached = terminal('cached', { agentStatus: 'needs-you', prompt: { id: 2, text: 'Run cached checks?', options: ['Run'] },
      customTitle: 'Cached checks' });
    const publish = (stale: boolean) => act(() => fake.emit(snap([
      host('Forge', online, ready, [
        terminal('working'), terminal('finished', { agentStatus: 'finished' }), terminal('exited', { exitCode: 0 }),
      ]),
      host('Laptop', online, ready, [cached], { stale }),
    ])));
    publish(true);
    expect(filter('all').props.accessibilityState.selected).toBe(true);
    expect(text('row-status-cached')).toBe(strings.overview.state.offline);
    expect(screen.queryByTestId('access-review-cached')).toBeNull();
    fireEvent.press(filter('running'));
    expect(rowIds()).toEqual(['working']);
    fireEvent.press(filter('ready'));
    expect(rowIds()).toEqual(['finished']);
    fireEvent.press(filter('attention'));
    fireEvent.press(screen.getByTestId('search-toggle'));
    fireEvent.changeText(screen.getByTestId('inbox-search'), 'cached');
    // Last known only: not something to answer now.
    expect(rowIds()).toEqual([]);
    publish(false);
    expect(filter('attention').props.accessibilityState.selected).toBe(true);
    expect(filter('all').props.accessibilityState.selected).toBe(false);
    expect(screen.getByTestId('inbox-search').props.value).toBe('cached');
    expect(rowIds()).toEqual(['cached']);
    expect(text('row-request-cached')).toBe('Run cached checks?');
  });

  it('shows a live Permission Prompt as text and opens the guarded Chat route to answer it', () => {
    const fake = start();
    act(() => fake.emit(snap([host('Forge', online, ready, [terminal('ask', {
      agentStatus: 'needs-you', statusAtMs: 42, prompt: { id: 2, text: 'Run the simulator tests?', options: ['Run', 'Cancel'] },
      lastLine: { from: 'agent', text: 'The preview is ready.' },
    })])])));
    const card = screen.getByTestId('row-ask');
    expect(card.props.accessibilityRole).toBe('button');
    expect(card.props.accessibilityLabel).toContain('Run the simulator tests?');
    expect(text('row-request-ask')).toBe('Run the simulator tests?');
    expect(text('row-line-ask')).toBe('The preview is ready.');
    expect(text('row-status-ask')).toBe(strings.overview.answerPrompt);
    expect(screen.queryByText('Run')).toBeNull();
    const previousState = AppState.currentState;
    try {
      AppState.currentState = 'background';
      fireEvent.press(screen.getByTestId('row-ask'));
      expect(screen).toHavePathname('/inbox');
      expect(fake.calls).not.toContain('markRead:key-Forge:ask:42');
    } finally {
      AppState.currentState = previousState;
    }
    fireEvent.press(screen.getByTestId('row-ask'));
    expect(screen).toHavePathname('/terminal/key-Forge/ask');
    expect(fake.calls).toContain('markRead:key-Forge:ask:42');
    expect(fake.calls).toContain('openChat:key-Forge:ask');
  });

  it('does not present a conversation preview as a Permission Prompt', () => {
    const fake = start();
    act(() => fake.emit(snap([host('Forge', online, ready, [terminal('ask', {
      agentStatus: 'needs-you', lastLine: { from: 'agent', text: 'Previous task was cancelled.' },
    })])])));
    expect(text('row-request-ask')).toBe(strings.inbox.promptDetail);
    expect(text('row-line-ask')).toBe('Previous task was cancelled.');
  });

  it('opens the actual Agent access controls even if Chat is unsupported', () => {
    const fake = start();
    act(() => fake.emit(snap([host('Forge', online, ready, [terminal('access', {
      rights: { control: true, requests: [{ id: 'q', atMs: 10, right: { kind: 'control' }, reason: 'Coordinate tasks' }],
        links: [], inbound: [], answered: [] },
    })], { features: featuresWithout('chatView') })])));
    fireEvent.press(filter('attention'));
    expect(rowIds()).toEqual(['access']);
    expect(text('row-status-access')).toBe(strings.inbox.state.asksAccess);
    expect(text('row-request-access')).toBe('Coordinate tasks');
    expect(within(screen.getByTestId('row-access-access')).getByText(strings.access.mark.control)).toBeTruthy();
    const row = screen.getByTestId('row-access');
    expect(row.props.accessibilityLabel).toContain(strings.access.mark.asks(1));
    expect(row.props.accessibilityHint).toBeUndefined();
    const review = screen.getByTestId('access-review-access');
    expect(review.props.accessibilityRole).toBe('button');
    expect(review.props.accessibilityHint).toBe(strings.inbox.reviewAccessHint);
    fireEvent.press(review);
    expect(fake.calls.some(call => call.startsWith('markRead:'))).toBe(false);
    expect(screen).toHavePathname('/terminal/key-Forge/access/access');
    expect(screen.getByTestId('access-request-grant-q').props.accessibilityState.disabled).toBe(false);
    expect(screen.getByTestId('access-request-decline-q').props.accessibilityState.disabled).toBe(false);
    expect(fake.calls).not.toContain('openChat:key-Forge:access');
    fireEvent.press(screen.getByTestId('access-request-grant-q'));
    expect(screen.getByTestId('access-confirm')).toBeTruthy();
    expect(fake.rightsChanges).toEqual([]);
  });

  it.each(['conversation', 'access'])('keeps an unread completion separate from reviewing access: %s', (action) => {
    const fake = start();
    act(() => fake.emit(snap([host('Forge', online, ready, [terminal('dual', {
      agentStatus: 'finished', unread: true, statusAtMs: 42,
      rights: { control: false, requests: [{ id: 'q', atMs: 44, right: { kind: 'control' } }],
        links: [], inbound: [], answered: [] },
    })])])));
    expect(screen.getByTestId('row-unread-dual')).toBeTruthy();
    fireEvent.press(screen.getByTestId(action === 'access' ? 'access-review-dual' : 'row-dual'));
    if (action === 'access') {
      expect(screen).toHavePathname('/terminal/key-Forge/dual/access');
      expect(fake.calls.some(call => call.startsWith('markRead:'))).toBe(false);
    } else {
      expect(screen).toHavePathname('/terminal/key-Forge/dual');
      expect(fake.calls).toContain('markRead:key-Forge:dual:42');
    }
  });

  it('does not promise to review access requests on a Host without access controls', () => {
    const fake = start();
    act(() => fake.emit(snap([host('Forge', online, ready, [terminal('old', {
      rights: { control: false, requests: [{ id: 'q', atMs: 10, right: { kind: 'control' } }],
        links: [], inbound: [], answered: [] },
    })], { features: featuresWithout('rightsEdit') })])));
    expect(screen.queryByTestId('access-review-old')).toBeNull();
    expect(screen.getByTestId('row-old').props.accessibilityHint).toBeUndefined();
    fireEvent.press(screen.getByTestId('row-old'));
    expect(screen).toHavePathname('/terminal/key-Forge/old');
  });

  it('updates relative age even without another snapshot', () => {
    jest.useFakeTimers({ now: 1_800_000_000_000 });
    try {
      const fake = start();
      act(() => fake.emit(snap([host('Forge', online, ready, [terminal('age', { statusAtMs: Date.now() })])])));
      expect(text('row-age-age')).toBe(strings.time.justNow);
      act(() => jest.advanceTimersByTime(60_000));
      expect(text('row-age-age')).toBe(strings.time.minutesAgo(1));
      expect(screen.getByTestId('row-age').props.accessibilityLabel).toContain(strings.time.minutesAgo(1));
    } finally {
      screen.unmount();
      jest.useRealTimers();
    }
  });

  it('updates live', () => {
    const fake = start();
    act(() => fake.emit(snap([host('h', online, ready, [terminal('a', { statusAtMs: 1 })])])));
    expect(rowIds()).toEqual(['a']);
    act(() =>
      fake.emit(snap([host('h', online, ready, [terminal('a', { statusAtMs: 1 }), terminal('b', { statusAtMs: 2 })])])),
    );
    expect(rowIds()).toEqual(['b', 'a']);
    act(() =>
      fake.emit(
        snap([
          host('h', online, ready, [
            terminal('a', { statusAtMs: 3, agentStatus: 'needs-you' }),
            terminal('b', { statusAtMs: 2 }),
          ]),
        ]),
      ),
    );
    expect(rowIds()).toEqual(['a', 'b']);
    act(() => fake.emit(snap([host('h', online, ready, [terminal('b', { statusAtMs: 2 })])])));
    expect(rowIds()).toEqual(['b']);
  });

  it('tapping a finished row marks it read and opens it', () => {
    const fake = start();
    act(() =>
      fake.emit(
        snap([
          host('h', online, ready, [
            terminal('t1', { agentStatus: 'finished', statusAtMs: 1234, unread: true, projectName: 'web',
              completionAttention: { completionId: 'done-1', inputHandled: false } }),
          ]),
        ]),
      ),
    );
    expect(screen.getByTestId('row-t1').props.accessibilityLabel).toContain(
      `${strings.terminalName.rowA11y('title t1', strings.agentName.claude, 'web', 'h', strings.agent.finished)} ${strings.inbox.unread}.`,
    );
    fireEvent.press(screen.getByTestId('row-t1'));
    expect(fake.calls).toContain('markRead:key-h:t1:1234:done-1');
    expect(screen).toHavePathname('/terminal/key-h/t1');
    // The Chat View opens and follows the conversation.
    expect(fake.calls).toContain('openChat:key-h:t1');
    expect(screen.getByTestId('chat-loading').props.children).toBe(strings.chat.loading);
  });

  it('says when there are no Hosts', () => {
    const fake = start();
    act(() => fake.emit(snap([])));
    expect(text('inbox-empty')).toBe(strings.inbox.noHosts);
  });

  it('shows the link banner', () => {
    const fake = start();
    act(() => fake.emit(snap([], { link: { kind: 'connecting', attempt: 0 } })));
    expect(screen.getByTestId('link-banner').props.children).toBe(`${strings.link.connecting} · ${fakeSummary.relayUrl}`);
    act(() => fake.emit(snap([], { link: { kind: 'waiting', retryInMs: 2000, error: 'x' } })));
    expect(screen.getByTestId('link-banner').props.children).toBe(`${strings.link.waiting(2)} · ${fakeSummary.relayUrl}`);
    act(() => fake.emit(snap([], { link: { kind: 'connected', limited: true } })));
    expect(screen.getByTestId('link-banner')).toHaveTextContent(strings.link.limited);
  });

  it('the limited banner says where access is set up and is no button', () => {
    const fake = start();
    act(() => fake.emit(snap([], { link: { kind: 'connected', limited: true } })));
    const banner = screen.getByTestId('link-banner');
    expect(banner).toHaveTextContent(/on your computer/);
    expect(banner.props.accessibilityRole).toBeUndefined();
    fireEvent.press(banner);
    expect(screen).toHavePathname('/inbox');
  });

  describe('the Hosted hold', () => {
    const T = 1_800_000_000_000;
    const EXP = T / 1000 + 120;
    const ent = (until: number): Entitlement => ({
      token: 't',
      tier: 'hosted',
      purchaseRef: 'grant:ring:a',
      issuedAt: T / 1000 - 60,
      expiresAt: until,
      verified: true,
      expired: false,
      hostedUntil: until,
    });
    const idle = (until: number, over: Partial<Snapshot> = {}) =>
      snap([host('box', online, ready, [terminal('a')])], { relayHosted: true, entitlement: ent(until), ...over });

    beforeEach(() => {
      jest.useFakeTimers({ now: T });
    });
    afterEach(() => {
      // React's work scheduled on the fake clock runs before the real one returns.
      act(() => jest.runOnlyPendingTimers());
      jest.useRealTimers();
    });

    it("an idle phone shows the on-hold notice at the Hosted token's expiry", () => {
      const fake = start();
      act(() => fake.emit(idle(EXP)));
      expect(screen.queryByTestId('link-banner')).toBeNull();
      act(() => jest.advanceTimersByTime(110_000));
      expect(screen.queryByTestId('link-banner')).toBeNull();
      // No snapshot, no Relay refusal: the expiry alone.
      act(() => jest.advanceTimersByTime(11_000));
      const banner = screen.getByTestId('link-banner');
      expect(banner).toHaveTextContent(strings.link.limited);
    });

    it('access renewed on the computer clears it', () => {
      const fake = start();
      act(() => fake.emit(idle(EXP)));
      act(() => jest.advanceTimersByTime(121_000));
      expect(screen.getByTestId('link-banner')).toHaveTextContent(strings.link.limited);
      act(() => fake.emit(idle(T / 1000 + 30 * 86400, { entitlement: { ...ent(T / 1000 + 30 * 86400), purchaseRef: 'grant:ring:b' } })));
      expect(screen.queryByTestId('link-banner')).toBeNull();
    });

    it("the Ring's own Relay: no notice after the expiry", () => {
      const fake = start();
      act(() => fake.emit(idle(EXP, { relayHosted: false })));
      act(() => jest.advanceTimersByTime(3 * 60_000));
      expect(screen.queryByTestId('link-banner')).toBeNull();
    });

    it('shows it on coming back to the foreground after the expiry', async () => {
      const handlers: ((s: AppStateStatus) => void)[] = [];
      // Replaced, not spied on: the preset's own mock keeps its implementation afterwards.
      const orig = AppState.addEventListener;
      AppState.addEventListener = ((_type: string, h: (s: AppStateStatus) => void) => {
        handlers.push(h);
        return { remove: () => {} };
      }) as unknown as typeof AppState.addEventListener;
      try {
        const fake = start();
        act(() => fake.emit(idle(EXP)));
        // In the background no timer ran; the clock moved on.
        jest.setSystemTime(T + 10 * 60_000);
        expect(screen.queryByTestId('link-banner')).toBeNull();
        // The RingProvider refreshes too: its promises settle inside act.
        await act(async () => handlers.forEach((h) => h('active')));
        expect(screen.getByTestId('link-banner')).toHaveTextContent(strings.link.limited);
      } finally {
        AppState.addEventListener = orig;
      }
    });
  });

  it('shows the quota notice until it resets', () => {
    const fake = start();
    const resetAt = Math.floor(Date.now() / 1000) + 3600;
    const time = new Date(resetAt * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
    act(() => fake.emit(snap([], { relayHosted: true, notice: { kind: 'quota', resetAt } })));
    expect(text('quota-banner')).toBe(strings.link.quota(time));
    // A self-hosted Relay: the limit is the user's own relay's.
    act(() => fake.emit(snap([], { relayHosted: false, notice: { kind: 'quota', resetAt } })));
    expect(text('quota-banner')).toBe(strings.link.quotaOwnRelay(time));
    act(() => fake.emit(snap([], { notice: { kind: 'quota', resetAt: 1 } })));
    expect(screen.queryByTestId('quota-banner')).toBeNull();
  });

  it('shows that this phone was removed', () => {
    const fake = start();
    act(() => fake.emit(snap([], { link: { kind: 'removed', error: 'removed' } })));
    expect(screen.getByTestId('link-banner').props.children).toBe(`${strings.link.removed} · ${fakeSummary.relayUrl}`);
  });
});

it('identifies the unreachable Relay and never calls unknown data empty', () => {
  const fake = start();
  act(() => fake.emit(snap([], { link: { kind: 'waiting', retryInMs: 2000, error: 'private error' } })));
  expect(screen.getByTestId('link-banner').props.children).toContain(fakeSummary.relayUrl);
  expect(screen.getByTestId('inbox-empty').props.children).not.toBe(strings.inbox.noHosts);
  expect(screen.queryByText('private error')).toBeNull();
  act(() => fake.emit(snap([], { rosterVersion: 0 })));
  expect(screen.getByTestId('inbox-empty').props.children).not.toBe(strings.inbox.noHosts);
  act(() => fake.emit(snap([host('cached', online, ready, [], { stale: true })])));
  expect(screen.getByTestId('inbox-empty').props.children).not.toBe(strings.inbox.noAgents);
  act(() => fake.emit(snap([host('current', online, ready, [])])));
  expect(screen.getByTestId('inbox-empty').props.children).toBe(strings.inbox.noAgents);
});

it('shows plain previews and labels disconnected cached rows stale', () => {
  const fake = start();
  act(() => fake.emit(snap([host('cached', online, ready, [terminal('preview', { lastLine: { from: 'agent', text: '## **Done**\n- [x] `tests`' } })])], { link: { kind: 'waiting', retryInMs: 2000, error: 'x' } })));
  expect(screen.getByTestId('row-line-preview').props.children).toBe('Done tests');
  expect(screen.getByTestId('row-stale-preview')).toBeTruthy();
});

it('Terminals name the state of a computer behind a lost link', () => {
  const fake = start('/terminals');
  act(() => fake.emit(snap([host('cached', online, ready)], { link: { kind: 'waiting', retryInMs: 2000, error: 'x' } })));
  expect(screen.getByTestId('host-status-cached').props.children).toBe(strings.host.waiting);
});

it('at narrow widths with large text the state wraps and the title keeps two lines', () => {
  const dims = jest.spyOn(require('react-native'), 'useWindowDimensions');
  dims.mockReturnValue({ width: 320, height: 640, scale: 2, fontScale: 1.6 });
  try {
    const fake = start();
    act(() => fake.emit(snap([host('a very long computer name', online, ready, [terminal('t1', { customTitle: 'A long terminal title' })])])));
    const title = screen.getByTestId('row-title-t1');
    expect(title.props.numberOfLines).toBe(2);
    expect(title.props.ellipsizeMode).toBe('tail');
    expect(text('row-host-t1')).toBe('a very long computer name');
    const status = screen.getByTestId('row-status-t1');
    expect(status.props.numberOfLines).toBeUndefined();
    expect(status).toHaveStyle({ flexShrink: 1 });
  } finally {
    screen.unmount();
    dims.mockRestore();
  }
});

it('an empty Inbox with offline Hosts resolves from the connected Host and names the others', () => {
  const fake = start();
  act(() => fake.emit(snap([
    host('dev', online, ready),
    host('Alpha', closed, { kind: 'offline' }),
    host('Bravo', closed, { kind: 'offline' }),
  ])));
  expect(text('inbox-empty')).toBe(strings.inbox.noAgents);
  expect(text('inbox-empty-offline')).toBe(strings.inbox.offlineHosts('Alpha, Bravo'));
  act(() => fake.emit(snap([host('dev', online, ready)])));
  expect(text('inbox-empty')).toBe(strings.inbox.noAgents);
  expect(screen.queryByTestId('inbox-empty-offline')).toBeNull();
});

it('an empty Inbox with only a refused Host says it cannot show agents, not that nothing is connected', () => {
  const fake = start();
  act(() => fake.emit(snap([host('box', online, { kind: 'refused', reason: 'removed' })])));
  expect(text('inbox-empty')).toBe(strings.inbox.noneUsable);
  expect(screen.queryByText(strings.inbox.noneConnected)).toBeNull();
  act(() => fake.emit(snap([host('dev', online, ready), host('box', online, { kind: 'refused', reason: 'removed' })])));
  expect(text('inbox-empty')).toBe(strings.inbox.noAgents);
  expect(text('inbox-empty-unusable')).toBe(strings.inbox.unusableHosts('box'));
});
