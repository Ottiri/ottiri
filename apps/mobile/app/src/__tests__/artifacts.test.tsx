import { Stack } from 'expo-router';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import { Linking, Text } from 'react-native';
import ArtifactRoute from '../app/terminal/[host]/[id]/artifact';
import ArtifactsRoute from '../app/terminal/[host]/[id]/artifacts';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import { strings } from '../strings';
import { artifactLink, newestUnseen, OpenArtifact, openError, pageLoad } from '../ui/artifacts';
import { Markdown } from '../ui/Markdown';
import { NewArtifact } from '../ui/NewArtifact';
import { artifactRoute, artifactsRoute } from '../ui/routes';
import { host, snap, terminal } from '../../test/fixtures';

const webview: { props?: Record<string, any> } = {};
jest.mock('react-native-webview', () => ({
  WebView: (props: Record<string, unknown>) => {
    webview.props = props;
    const { View } = require('react-native');
    return <View testID={props.testID as string} />;
  },
}));

const A = '0b5a1c1e-1234-4abc-8def-00000000000a';
const B = '0b5a1c1e-1234-4abc-8def-00000000000b';
const LINK = `https://ottiri.com/artifact/${A}`;
/** As 0.3.6 wrote it, and as models misspell both. */
const ODD = [`ottiri://artifact/${A}`, `https://ottiri.artifact/${A}`, `https://ottiri://artifact/${A}`];
const list = [
  { id: A, title: 'The plan', version: 2, changedAtMs: Date.now() },
  { id: B, title: 'Older', version: 1, changedAtMs: Date.now() - 3_600_000 },
];

const hosts = (artifacts = list) => [
  host('h', { kind: 'online', since: 1 }, { kind: 'ready' }, [terminal('t1', { artifacts })], { sessionEpoch: 1, listRevision: 1 }),
];

function start(url: string, prepare?: (fake: FakeRingClient) => void) {
  webview.props = undefined;
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(snap(hosts()));
  prepare?.(fake);
  renderRouter(
    {
      _layout: () => <RingProvider client={fake}><Stack /></RingProvider>,
      'terminal/[host]/[id]/artifacts': ArtifactsRoute,
      'terminal/[host]/[id]/artifact': ArtifactRoute,
    },
    { initialUrl: url },
  );
  return fake;
}

const settle = () => act(async () => { await Promise.resolve(); });

test('only the link of an Artifact is one', () => {
  for (const url of [LINK, `${LINK}/`, ...ODD]) expect(artifactLink(url)).toBe(A);
  for (const url of [`${LINK}/x`, 'ottiri://pair/x', `https://artifact/${A}`, 'ottiri://artifact/', `https://e.test/?to=${LINK}`]) {
    expect(artifactLink(url)).toBeNull();
  }
  // An address with the id of one of the session is meant for it.
  expect(artifactLink(`https://artifact/${A}`, list)).toBe(A);
  expect(artifactLink('https://example.com/', list)).toBeNull();
});

test('the bar names the newest one nobody has seen, opens it and dismisses that version', async () => {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  let shown = [{ ...list[0], unseen: true }, { ...list[1], unseen: true }];
  const Bar = () => <NewArtifact hostKey="key-h" id="t1" list={shown} />;
  renderRouter({
    _layout: () => <RingProvider client={fake}><Stack /></RingProvider>,
    index: Bar,
    'terminal/[host]/[id]/artifact': ArtifactRoute,
  });
  expect(screen.getByText('The plan')).toBeTruthy();
  expect(screen.getByText('+1')).toBeTruthy();
  fireEvent.press(screen.getByTestId('new-artifact-dismiss'));
  await settle();
  expect(fake.calls).toContain(`dismissArtifact:key-h:${A}:2`);
  fake.failArtifact.set(A, { kind: 'host-offline' });
  fireEvent.press(screen.getByTestId('new-artifact-dismiss'));
  await settle();
  expect(screen.getByText(/^Not dismissed/)).toBeTruthy();
  fake.failArtifact.clear();
  fireEvent.press(screen.getByTestId('new-artifact-open'));
  await settle();
  expect(fake.calls).toContain(`openArtifact:key-h:${A}`);
});

test('there is no bar for what was seen, or from an older computer', () => {
  expect(newestUnseen(list)).toBeNull();
  expect(newestUnseen(undefined)).toBeNull();
  expect(newestUnseen([list[0], { ...list[1], unseen: true }])).toEqual({ one: { ...list[1], unseen: true }, more: 0 });
});

test('the page stays on this phone; only the bar hands a web page to the browser', () => {
  const base = 'http://127.0.0.1:4000/open/abc';
  expect(pageLoad(base, { url: 'http://127.0.0.1:4000/a/secret/' })).toBe('load');
  expect(pageLoad(base, { url: 'http://127.0.0.1:40001/a/secret/' })).toBe('browser');
  expect(pageLoad(base, { url: 'http://127.0.0.1:4000@evil.example/' })).toBe('browser');
  expect(pageLoad(base, { url: 'https://example.com/', isTopFrame: true })).toBe('browser');
  expect(pageLoad(base, { url: 'https://example.com/', isTopFrame: false })).toBe('refuse');
  expect(pageLoad(base, { url: 'http://example.com/' })).toBe('browser');
  for (const url of ['intent://x', 'file:///etc/passwd', 'javascript:1', 'tel:1', 'ottiri://pair/x']) {
    expect(pageLoad(base, { url, isTopFrame: true })).toBe('refuse');
  }
});

test('the list opens one and deletes one', async () => {
  const fake = start(artifactsRoute('key-h', 't1'));
  expect(screen.getByText('The plan')).toBeTruthy();
  fireEvent.press(screen.getByTestId(`artifact-delete-${B}`));
  await settle();
  expect(fake.calls).toContain(`deleteArtifact:key-h:${B}`);
  fake.failArtifact.set(B, { kind: 'host-offline' });
  fireEvent.press(screen.getByTestId(`artifact-delete-${B}`));
  await settle();
  expect(screen.getByTestId('artifacts-error')).toBeTruthy();
  fireEvent.press(screen.getByTestId(`artifact-${A}`));
  await settle();
  expect(fake.calls).toContain(`openArtifact:key-h:${A}`);
  expect(webview.props?.source.uri).toMatch(/^http:\/\/127\.0\.0\.1:4000\/open\//);
  act(() => fake.emit(snap(hosts([]))));
});

test('the page view is locked down and hears nothing from the page', async () => {
  const open = jest.spyOn(Linking, 'openURL').mockResolvedValue(true);
  start(artifactRoute('key-h', 't1', A));
  await settle();
  const p = webview.props!;
  expect(p.onMessage).toBeUndefined();
  expect(p.onOpenWindow).toBeUndefined();
  expect([p.incognito, p.cacheEnabled, p.allowFileAccess, p.setSupportMultipleWindows]).toEqual([true, false, false, false]);
  expect(p.onShouldStartLoadWithRequest({ url: 'intent://x', isTopFrame: true })).toBe(false);
  expect(open).not.toHaveBeenCalled();
  expect(p.onShouldStartLoadWithRequest({ url: 'https://example.com/', isTopFrame: true })).toBe(false);
  expect(open).toHaveBeenCalledWith('https://example.com/');
  open.mockRestore();
});

test('a page that the system threw away is opened again, with a new address', async () => {
  const fake = start(artifactRoute('key-h', 't1', A));
  await settle();
  const before = webview.props!.source.uri;
  await act(async () => { webview.props!.onContentProcessDidTerminate(); });
  await settle();
  expect(fake.calls.filter((c) => c.startsWith('openArtifact:'))).toHaveLength(2);
  expect(webview.props!.source.uri).not.toBe(before);
});

test('without its computer the page says so, and can be tried again', async () => {
  const fake = start(artifactRoute('key-h', 't1', A), (it) => it.failArtifact.set(A, { kind: 'host-offline' }));
  await settle();
  expect(screen.getByTestId('artifact-error').props.children).toBe(openError({ kind: 'host-offline' }, hosts()[0]));
  expect(fake.calls.filter((c) => c.startsWith('openArtifact:'))).toHaveLength(1);
  fake.failArtifact.clear();
  fireEvent.press(screen.getByTestId('artifact-retry'));
  await settle();
  expect(screen.getByTestId('artifact-webview')).toBeTruthy();
  expect(strings.artifacts.old('x')).toContain('Update');
});

test('a link in a message opens it, with or without marks around it', () => {
  const opened: string[] = [];
  const fake = new FakeRingClient();
  renderRouter({
    index: () => (
      <RingProvider client={fake}>
        <OpenArtifact.Provider value={{ known: [], open: (id) => opened.push(id) }}>
          <Markdown text={`Here: ${LINK}.\n\nOr \`${LINK}\`\n\nOr [the plan](${LINK})\n\n${ODD.join(' and ')}`} />
          <Text>end</Text>
        </OpenArtifact.Provider>
      </RingProvider>
    ),
  });
  screen.getAllByRole('link').forEach((link) => fireEvent.press(link));
  expect(opened).toEqual([A, A, A, A, A, A]);
});

it('the list of Artifacts refreshes when it is pulled down', async () => {
  const fake = start(artifactsRoute('key-h', 't1'));
  await act(async () => { screen.getByTestId('artifacts').props.refreshControl.props.onRefresh(); });
  expect(fake.calls).toContain('refresh');
});

test('a page on its way shows how far it is, and leaving stops it', async () => {
  jest.useFakeTimers();
  try {
    const fake = start(artifactRoute('key-h', 't1', A), (it) => { it.artifactOnItsWay = { words: 'Loading…', part: null }; });
    await act(async () => { jest.advanceTimersByTime(400); });
    expect(screen.queryByTestId('artifact-progress')).toBeNull();
    fake.artifactOnItsWay = { words: '1.2 of 4.8 MB', part: 0.25 };
    await act(async () => { jest.advanceTimersByTime(400); });
    expect(screen.getByText('1.2 of 4.8 MB')).toBeTruthy();
    expect(screen.getByTestId('artifact-progress').props.accessibilityValue.now).toBe(25);
    screen.unmount();
    expect(fake.calls).toContain(`stopArtifact:key-h:${A}`);
  } finally {
    jest.useRealTimers();
  }
});
