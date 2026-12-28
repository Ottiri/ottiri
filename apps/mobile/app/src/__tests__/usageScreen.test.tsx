import { Stack, router } from 'expo-router';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import { AppState, StyleSheet, Text, type AppStateStatus } from 'react-native';
import Usage from '../app/usage';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Host, RingFailure } from '../ring/types';
import Settings from '../screens/Settings';
import { strings } from '../strings';
import { PULL_SHOWN_MS } from '../ui/usePull';
import { AppearanceProvider } from '../theme/AppearanceProvider';
import { palettes } from '../theme/palette';
import { USAGE_POLL_MS, usageStore } from '../ui/useUsage';
import { host, snap } from '../../test/fixtures';
import { appearanceFiles as fs } from '../../test/mocks/appearanceFileSystem';

const u = strings.usage;
const HOUR = 3_600_000;
const sec = (ms: number) => Math.floor(ms / 1000);
const online = { kind: 'online' as const };
const ready = { kind: 'ready' as const };
const refusal: RingFailure = { kind: 'daemon', message: 'forbidden for mobile: call get_codex_usage', forbidden: true, indeterminate: false };

let appState: ((s: AppStateStatus) => void)[] = [];

beforeEach(() => {
  usageStore.useRing(null);
  appState = [];
  (AppState as { currentState: unknown }).currentState = 'active';
  jest.spyOn(AppState, 'addEventListener').mockImplementation((_type, h) => {
    const f = h as (s: AppStateStatus) => void;
    appState.push(f);
    return { remove: () => { appState = appState.filter((x) => x !== f); } } as unknown as ReturnType<typeof AppState.addEventListener>;
  });
});

afterEach(() => {
  jest.useRealTimers();
});

function seed(fake: FakeRingClient, key: string, now = Date.now()) {
  fake.usage.set(`${key}:statusline`, JSON.stringify({ has_statusline: true, stats_dir_present: true, stats_session_count: 1 }));
  fake.usage.set(`${key}:claude`, JSON.stringify({
    five_hour_pct: 42, seven_day_pct: 85,
    five_hour_resets_at: sec(now + 2 * HOUR + 90_000), seven_day_resets_at: sec(now + 50 * HOUR),
    last_update_iso: new Date(now - 5 * 60_000).toISOString(),
  }));
  fake.usage.set(`${key}:codex`, JSON.stringify({
    present: true, primary: { used_percent: 10, window_minutes: 300, resets_at: sec(now + HOUR) }, secondary: null,
    plan_type: 'plus', rate_limits_updated_iso: new Date(now - 2 * HOUR).toISOString(),
  }));
}

function start(hosts: Host[], prep: (f: FakeRingClient) => void = () => {}, url = '/usage') {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  for (const h of hosts) seed(fake, h.member.signKey);
  prep(fake);
  fake.emit(snap(hosts));
  renderRouter({
    _layout: () => <AppearanceProvider><RingProvider client={fake}><Stack /></RingProvider></AppearanceProvider>,
    usage: Usage,
    settings: Settings,
    other: () => <Text testID="other">other</Text>,
    devices: () => null, notifications: () => null, appearance: () => null, 'app-lock': () => null, help: () => null, about: () => null, pair: () => null,
  }, { initialUrl: url });
  return fake;
}

async function flush() {
  await act(async () => { for (let i = 0; i < 10; i++) await Promise.resolve(); });
}

const reads = (f: FakeRingClient) => f.calls.filter((c) => c.startsWith('readUsage:'));

it('shows one section per computer with Claude and Codex cards and labelled bars', async () => {
  const fake = start([host('work', online, ready), host('lab', { kind: 'unreachable' }, { kind: 'offline' })]);
  expect(screen.getByTestId('usage-message-key-work').props.children).toBe(u.loading);
  await flush();
  // Only the connected computer is read, all three reads.
  expect(reads(fake).sort()).toEqual(['readUsage:key-work:claude', 'readUsage:key-work:codex', 'readUsage:key-work:statusline']);
  const five = screen.getByTestId('usage-key-work-claude-bar-0');
  expect(five.props.accessibilityLabel).toBe('Claude Code 5-hour limit, 42 percent used, resets in 2 hours 1 minute');
  expect(five.props.accessibilityRole).toBe('progressbar');
  expect(five.props.accessibilityValue).toEqual({ min: 0, max: 100, now: 42 });
  expect(screen.getByTestId('usage-key-work-claude-bar-0-value').props.children).toBe('42% used');
  expect(StyleSheet.flatten(screen.getByTestId('usage-key-work-claude-bar-0-fill').props.style).width).toBe('42%');
  expect(screen.getByTestId('usage-key-work-claude-bar-1-value').props.children).toBe('85% used');
  expect(screen.getByTestId('usage-key-work-claude-foot').props.children).toBe(u.asOf(strings.time.minutesAgo(5)));
  expect(screen.getByTestId('usage-key-work-codex-foot').props.children).toBe(u.codexAsOf(strings.time.hoursAgo(2)));
  expect(screen.getByText(u.plan('plus'))).toBeTruthy();
  expect(screen.queryByTestId('usage-key-work-codex-bar-1')).toBeNull();
  // The unreachable one says so; no gauge.
  expect(screen.getByTestId('usage-notice-key-lab').props.children).toBe(u.notConnected('lab', strings.host.unreachable));
  expect(screen.queryByTestId('usage-key-lab-claude')).toBeNull();
  expect(screen.getByTestId('usage-others').props.children).toBe(u.others);
});

it('an older ottiri refusing a method says to update it, with no gauge', async () => {
  start([host('work', online, ready)], (f) => {
    f.failUsage.set('key-work:codex', refusal);
  });
  await flush();
  expect(screen.getByTestId('usage-key-work-codex-message').props.children).toBe(u.updateHost('work'));
  expect(screen.queryByTestId('usage-key-work-codex-bar-0')).toBeNull();
  expect(screen.getByTestId('usage-key-work-claude-bar-0')).toBeTruthy();
});

it('Claude without the hook explains how to turn it on', async () => {
  start([host('work', online, ready)], (f) => {
    f.usage.set('key-work:statusline', JSON.stringify({ has_statusline: false, stats_dir_present: false }));
    f.usage.set('key-work:claude', JSON.stringify({ five_hour_pct: null, seven_day_pct: null }));
  });
  await flush();
  expect(screen.getByTestId('usage-key-work-claude-message').props.children).toBe(u.claudeSetup('work'));
});

it('refreshes on pull and with the button, and polls every 30 s only while shown and foregrounded', async () => {
  jest.useFakeTimers();
  const fake = start([host('work', online, ready)]);
  await flush();
  expect(reads(fake)).toHaveLength(3);
  // Pull to refresh.
  await act(async () => { await screen.getByTestId('usage-screen').props.refreshControl.props.onRefresh(); });
  await flush();
  expect(reads(fake)).toHaveLength(6);
  // It shows long enough to be seen.
  await act(async () => { jest.advanceTimersByTime(PULL_SHOWN_MS); });
  await flush();
  fireEvent.press(screen.getByTestId('usage-refresh'));
  await flush();
  expect(reads(fake)).toHaveLength(9);
  // The poll.
  await act(async () => { jest.advanceTimersByTime(USAGE_POLL_MS); });
  await flush();
  expect(reads(fake)).toHaveLength(12);
  // In the background: no reads.
  (AppState as { currentState: unknown }).currentState = 'background';
  act(() => appState.forEach((f) => f('background')));
  await act(async () => { jest.advanceTimersByTime(3 * USAGE_POLL_MS); });
  await flush();
  expect(reads(fake)).toHaveLength(12);
  // Back: read at once, then poll again.
  act(() => appState.forEach((f) => f('active')));
  await flush();
  expect(reads(fake)).toHaveLength(15);
  // Another screen on top: no reads.
  act(() => router.push('/other'));
  await flush();
  await act(async () => { jest.advanceTimersByTime(3 * USAGE_POLL_MS); });
  await flush();
  expect(reads(fake)).toHaveLength(15);
});

it('a computer that goes offline keeps its last values, marked', async () => {
  const fake = start([host('work', online, ready)]);
  await flush();
  act(() => fake.emit(snap([host('work', { kind: 'closed', reason: 'quit' }, { kind: 'offline' })])));
  await flush();
  expect(screen.getByTestId('usage-notice-key-work').props.children).toBe(
    `${u.notConnected('work', strings.host.closed)} ${u.lastKnown}`,
  );
  expect(screen.getByTestId('usage-key-work-claude-bar-0')).toBeTruthy();
});

it('no computers: says so', () => {
  start([]);
  expect(screen.getByTestId('usage-no-hosts').props.children).toBe(u.noHosts);
  expect(screen.queryByTestId('usage-refresh')).toBeNull();
  expect(screen.queryByTestId('usage-others')).toBeNull();
});

it.each(['light', 'dark'] as const)('renders cards in the %s palette', async (mode) => {
  fs.data.set('document/appearance.json', JSON.stringify({ appearance: mode }));
  start([host('work', online, ready)]);
  await flush();
  expect(StyleSheet.flatten(screen.getByTestId('usage-key-work-claude').props.style).backgroundColor).toBe(palettes[mode].surface);
  expect(StyleSheet.flatten(screen.getByTestId('usage-screen').props.style).backgroundColor).toBe(palettes[mode].bg);
  // At or past 80 %: the danger colour.
  expect(StyleSheet.flatten(screen.getByTestId('usage-key-work-claude-bar-1-fill').props.style).backgroundColor).toBe(palettes[mode].danger);
});

it('Settings shows a summary row that opens Usage', async () => {
  const fake = start([host('work', online, ready)], () => {}, '/settings');
  await flush();
  expect(reads(fake)).toHaveLength(3);
  expect(screen.getByTestId('settings-usage-summary').props.children).toBe('Claude Code weekly 85% used · Codex 5-hour 10% used');
  fireEvent.press(screen.getByTestId('settings-usage-open'));
  await flush();
  expect(screen).toHavePathname('/usage');
  // Opening Usage reads again.
  expect(reads(fake)).toHaveLength(6);
});

it('a connected computer whose refresh fails keeps its values with a visible notice', async () => {
  const fake = start([host('work', online, ready)]);
  await flush();
  for (const r of ['statusline', 'claude', 'codex']) fake.failUsage.set(`key-work:${r}`, { kind: 'network', message: 'timeout' });
  fireEvent.press(screen.getByTestId('usage-refresh'));
  await flush();
  expect(screen.getByTestId('usage-notice-key-work').props.children).toBe(u.refreshFailed);
  expect(screen.getByTestId('usage-key-work-claude-bar-0')).toBeTruthy();
});

it('a connected computer that never answered says it could not read', async () => {
  start([host('work', online, ready)], (f) => {
    for (const r of ['statusline', 'claude', 'codex']) f.failUsage.set(`key-work:${r}`, { kind: 'network', message: 'timeout' });
  });
  await flush();
  expect(screen.getByTestId('usage-message-key-work').props.children).toBe(u.readFailed('work'));
  expect(screen.queryByTestId('usage-key-work-claude')).toBeNull();
});

it('Settings leaves a computer that is not connected out of the summary', async () => {
  const fake = start([host('work', online, ready)], () => {}, '/usage');
  await flush();
  act(() => fake.emit(snap([host('work', { kind: 'closed', reason: 'quit' }, { kind: 'offline' })])));
  act(() => router.push('/settings'));
  await flush();
  expect(screen.getByTestId('settings-usage-summary').props.children).toBe(u.settingsNone);
});
