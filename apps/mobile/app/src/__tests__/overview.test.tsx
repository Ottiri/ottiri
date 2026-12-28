// The three views of the same sessions: stages, Projects, the Board, the Terminals and the dock.
import { act, fireEvent, renderRouter, screen, within } from 'expo-router/testing-library';
import MainTabs from '../app/(tabs)/_layout';
import { Slot } from 'expo-router';
import { Keyboard, Text } from 'react-native';
import Board from '../screens/Board';
import Inbox from '../screens/Inbox';
import Terminals from '../screens/Terminals';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import { strings } from '../strings';
import { inboxRows } from '../ui/inbox';
import { OverviewProvider } from '../ui/OverviewProvider';
import { boardLanes, laneOf, projectNames, promptLine, rowState } from '../ui/overview';
import { host, snap, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const asks = { links: [], inbound: [], control: false, answered: [],
  requests: [{ id: 'q', atMs: 10, right: { kind: 'control' as const }, reason: 'Coordinate tasks' }] };

const ring = () => snap([
  host('Studio', online, ready, [
    terminal('prompt', { projectName: 'relay', agentStatus: 'needs-you', statusAtMs: 9,
      prompt: { id: 2, text: 'npm run migrate\nDo you want to proceed?', options: ['Yes', 'No'] } }),
    terminal('access', { projectName: 'relay', agent: 'codex', rights: asks }),
    terminal('run', { projectName: 'web', statusAtMs: 5 }),
    terminal('done', { projectName: 'web', agentStatus: 'finished', unread: true }),
    terminal('read', { projectName: 'web', agentStatus: 'finished' }),
    terminal('ended', { projectName: 'web', exitCode: 1 }),
    terminal('sh', { projectName: 'web', agent: undefined, title: 'top' }),
  ]),
  host('Laptop', { kind: 'closed', reason: 'quit' }, { kind: 'offline' }, [
    terminal('old', { projectName: 'web', agentStatus: 'needs-you' })], { stale: true, syncedAtMs: 1 }),
]);

function start(url: string) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'strongbox' };
  renderRouter({
    _layout: () => <RingProvider client={fake}><OverviewProvider><Slot /></OverviewProvider></RingProvider>,
    '(tabs)/_layout': MainTabs, '(tabs)/inbox': Inbox, '(tabs)/board': Board, '(tabs)/terminals': Terminals,
    'terminal/[host]/[id]': () => <Text>chat</Text>, 'terminal/[host]/[id]/access': () => <Text>access</Text>,
    new: () => null, devices: () => null, settings: () => null, projects: () => null,
  }, { initialUrl: url });
  act(() => fake.emit(ring()));
  return fake;
}

const byId = (id: string) => inboxRows(ring()).find((r) => r.terminal.id === id)!;
const ids = (prefix: RegExp) => screen.queryAllByTestId(prefix).map((e) => String(e.props.testID).replace(prefix, ''));

it('puts every session in the stage the desktop puts it in; only last known is never a live stage', () => {
  expect(Object.fromEntries(['prompt', 'access', 'run', 'done', 'read', 'ended', 'old'].map((id) => [id, laneOf(byId(id))]))).toEqual({
    prompt: 'attention', access: 'attention', run: 'progress', done: 'ready', read: 'ready', ended: 'other', old: 'other',
  });
  expect(boardLanes(inboxRows(ring())).map((l) => l.lane)).toEqual(['attention', 'progress', 'ready', 'other']);
  expect(boardLanes([])).toEqual([]);
});

it('names the state, and an action only where the Host reports something to act on', () => {
  const s = strings.overview;
  expect(rowState(byId('prompt'))).toMatchObject({ label: s.state.needsInput, action: s.answerPrompt });
  const [bare] = inboxRows(snap([host('a', online, ready, [terminal('x', { agentStatus: 'needs-you' })])]));
  expect(rowState(bare).action).toBeUndefined();
  expect(rowState(byId('ended')).label).toBe(strings.inbox.exited(1));
  expect(rowState(byId('old'))).toMatchObject({ label: s.state.offline });
});

it('a prompt in one line drops the closing question, but never the only line', () => {
  expect(promptLine('Bash command\n  npm test\n\nDo you want to proceed?')).toBe('Bash command · npm test');
  expect(promptLine('Do you want to proceed?')).toBe('Do you want to proceed?');
});

it('lists the Projects that have sessions, with counts', () => {
  expect(projectNames(ring())).toEqual([{ name: 'relay', count: 2 }, { name: 'web', count: 5 }]);
});

describe('the Board', () => {
  it('shows the stages with their sessions; a stage folds', () => {
    start('/board');
    expect(ids(/^lane-(?!head)/)).toEqual(['attention', 'progress', 'ready', 'other']);
    const lane = (name: string) => within(screen.getByTestId(`lane-${name}`));
    expect(lane('attention').getByTestId('card-prompt')).toBeTruthy();
    expect(lane('attention').getByTestId('card-request-prompt').props.children).toBe('npm run migrate');
    expect(lane('progress').getByTestId('card-run')).toBeTruthy();
    expect(lane('other').getByTestId('card-old')).toBeTruthy();
    expect(screen.queryByTestId('card-sh')).toBeNull();
    const head = screen.getByTestId('lane-head-ready');
    expect(head.props.accessibilityLabel).toBe(strings.overview.laneA11y(strings.overview.lanes.ready, 2));
    fireEvent.press(head);
    expect(screen.queryByTestId('card-done')).toBeNull();
    expect(screen.getByTestId('lane-head-ready').props.accessibilityState).toEqual({ expanded: false });
  });

  it('the card of a prompt opens its session, the one of an access request the access page', () => {
    start('/board');
    expect(screen.getByTestId('card-state-prompt').props.children).toBe(strings.overview.answerPrompt);
    fireEvent.press(screen.getByTestId('card-action-prompt'));
    expect(screen).toHavePathname('/terminal/key-Studio/prompt');
  });

  it('an access request leads to Agent access', () => {
    start('/board');
    fireEvent.press(screen.getByTestId('card-action-access'));
    expect(screen).toHavePathname('/terminal/key-Studio/access/access');
  });
});

it('Terminals list each computer; a shell is named but cannot be opened from here', () => {
  start('/terminals');
  expect(within(screen.getByTestId('host-Studio')).getByTestId('terminal-run')).toBeTruthy();
  expect(within(screen.getByTestId('host-Laptop')).getByTestId('terminal-old')).toBeTruthy();
  const shell = screen.getByTestId('shell-sh');
  expect(within(shell).getByText(strings.overview.computerOnly)).toBeTruthy();
  expect(shell.props.accessibilityRole).toBeUndefined();
  fireEvent.press(screen.getByTestId('terminal-run'));
  expect(screen).toHavePathname('/terminal/key-Studio/run');
});

it('a chosen Project holds in all three views until All projects is chosen', () => {
  start('/inbox');
  fireEvent.press(screen.getByTestId('project-picker'));
  fireEvent.press(screen.getByTestId('project-relay'));
  expect(ids(/^row-(?!(status|title|request|line|age|host|stale|unread|access)-)/)).toEqual(['access', 'prompt']);
  fireEvent.press(screen.getByTestId('tab-board'));
  expect(ids(/^lane-(?!head)/)).toEqual(['attention']);
  fireEvent.press(screen.getByTestId('tab-terminals'));
  expect(screen.queryByTestId('host-Laptop')).toBeNull();
  expect(screen.getByTestId('terminal-prompt')).toBeTruthy();
  fireEvent.press(screen.getByTestId('project-picker'));
  fireEvent.press(screen.getByTestId('project-all'));
  expect(screen.getByTestId('host-Laptop')).toBeTruthy();
});

it('the dock makes room for the keyboard', () => {
  const listen = jest.spyOn(Keyboard, 'addListener');
  start('/inbox');
  const fire = (name: string) => act(() => listen.mock.calls.filter(([n]) => n === name)
    .forEach(([, f]) => (f as (e: unknown) => void)({ endCoordinates: { screenY: 500, height: 300 } })));
  fire('keyboardDidShow');
  expect(screen.queryByTestId('tab-inbox')).toBeNull();
  fire('keyboardDidHide');
  expect(screen.getByTestId('tab-inbox')).toBeTruthy();
  listen.mockRestore();
});

it.each([['/inbox', 'inbox-list'], ['/board', 'board'], ['/terminals', 'terminals']])('%s refreshes when it is pulled down, also when it is empty', async (url, list) => {
  const fake = start(url);
  act(() => fake.emit(snap([])));
  await act(async () => { screen.getByTestId(list).props.refreshControl.props.onRefresh(); });
  expect(fake.calls).toContain('refresh');
});
