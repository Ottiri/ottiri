import { router, Stack } from 'expo-router';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import * as Clipboard from 'expo-clipboard';
import * as Application from 'expo-application';
import { Platform, StyleSheet } from 'react-native';
import MainTabs from '../app/(tabs)/_layout';
import Projects from '../app/projects';
import Licences from '../app/licences';
import { OverviewProvider } from '../ui/OverviewProvider';
import Board from '../screens/Board';
import Terminals from '../screens/Terminals';
import About from '../app/about';
import AppearanceScreen from '../app/appearance';
import Devices from '../app/devices';
import Help from '../app/help';
import { strings } from '../strings';
import Notifications from '../app/notifications';
import AppLockSettings from '../app/app-lock';
import Inbox from '../screens/Inbox';
import Settings from '../screens/Settings';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import { AppearanceProvider } from '../theme/AppearanceProvider';
import { ChatPreferencesProvider } from '../theme/ChatPreferencesProvider';
import { diagnosticText } from '../ui/diagnostics';
import { PRIVACY_URL } from '../gateway/config';
import licences from '../licences.generated.json';
import { palettes } from '../theme/palette';
import { host, snap } from '../../test/fixtures';
import { appearanceFiles as fs } from '../../test/mocks/appearanceFileSystem';

jest.mock('expo-clipboard', () => ({ setStringAsync: jest.fn(async () => {}) }));
jest.mock('expo-constants', () => ({ __esModule: true, default: { expoConfig: { version: '0.1.0' }, platform: { ios: { buildNumber: '2610260001' }, android: {} } } }));
jest.mock('expo-application', () => ({ nativeApplicationVersion: '0.2.0', nativeBuildVersion: '2610260042' }));

function start(url = '/settings', prepare: (fake: FakeRingClient) => void = () => {}) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(snap([host('work', { kind: 'online' }, { kind: 'ready' })]));
  prepare(fake);
  renderRouter({
    _layout: () => <AppearanceProvider><ChatPreferencesProvider><RingProvider client={fake}><OverviewProvider><Stack /></OverviewProvider></RingProvider></ChatPreferencesProvider></AppearanceProvider>,
    '(tabs)/_layout': MainTabs, '(tabs)/inbox': Inbox, '(tabs)/board': Board, '(tabs)/terminals': Terminals, projects: Projects, settings: Settings, licences: Licences, usage: () => null,
    devices: Devices, about: About, help: Help, notifications: Notifications, appearance: AppearanceScreen,
    'app-lock': AppLockSettings, pair: () => null, new: () => null,
  }, { initialUrl: url });
  return fake;
}
async function flush() { await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); }); }

it('the dock has the three views, the bar opens Settings, and Projects open from the project list', async () => {
  start('/inbox');
  expect(screen.getByTestId('tab-inbox')).toBeTruthy();
  expect(screen.queryByTestId('drawer-open')).toBeNull();
  expect(screen.queryAllByRole('tab').map((t) => t.props.testID)).toEqual(['tab-board', 'tab-inbox', 'tab-terminals']);
  expect(screen.getByTestId('tab-inbox').props.accessibilityState.selected).toBe(true);
  for (const view of ['board', 'terminals', 'inbox']) {
    fireEvent.press(screen.getByTestId(`tab-${view}`));
    await flush();
    expect(screen).toHavePathname(`/${view}`);
  }
  fireEvent.press(screen.getByTestId('project-picker'));
  fireEvent.press(screen.getByTestId('projects-more'));
  await flush();
  expect(screen).toHavePathname('/projects');
  expect(screen.getByTestId('projects-host-work')).toBeTruthy();
  act(() => router.back());
  await flush();
  fireEvent.press(screen.getByTestId('open-settings'));
  await flush();
  expect(screen).toHavePathname('/settings');
});

it.each([
  ['settings-devices-open', '/devices'], ['settings-notifications-open', '/notifications'],
  ['settings-appearance-open', '/appearance'], ['settings-lock-open', '/app-lock'],
  ['settings-usage-open', '/usage'], ['settings-help-open', '/help'], ['settings-about-open', '/about'],
])('Settings row %s opens a functioning page', async (id, route) => {
  start(); fireEvent.press(screen.getByTestId(id)); await flush();
  expect(screen).toHavePathname(route);
});

it('does not describe notifications as On when enrollment is unknown', () => {
  start();
  expect(screen.getByText('Notification status unavailable')).toBeTruthy();
  expect(screen.queryByText('On')).toBeNull();
});

it('Your devices offers no local unpair: Remove on this phone\'s row replaces it', () => {
  start('/devices');
  expect(screen.getByTestId('devices-relay').props.children).toBe(fakeSummary.relayUrl);
  expect(screen.queryByTestId('devices-unpair')).toBeNull();
  expect(screen.queryByText(/does not remove its membership/)).toBeNull();
  expect(screen.getByTestId('devices-add-machine')).toBeTruthy();
});

it('About shows the version, what is private and the licences, and claims no privacy page while there is none', async () => {
  start('/about');
  expect(screen.getByText('Version 0.2.0 (2610260042)')).toBeTruthy();
  expect(screen.getByText(strings.about.privacyBody(false))).toBeTruthy();
  expect(PRIVACY_URL).toBeNull();
  expect(screen.queryByText(strings.about.privacyLink)).toBeNull();
  await act(async () => fireEvent.press(screen.getByText('Copy diagnostics')));
  expect(Clipboard.setStringAsync).toHaveBeenCalledWith(expect.stringContaining('Known Hosts: 1'));
  expect(screen.getByText('Diagnostics copied.')).toBeTruthy();
  fireEvent.press(screen.getByTestId('about-licences'));
  await flush();
  expect(screen).toHavePathname('/licences');
  fireEvent.press(screen.getByText(licences.packages[0].name));
  expect(screen.getByText(licences.texts[licences.packages[0].text])).toBeTruthy();
});

it.each(['android', 'ios'] as const)('About and copied diagnostics use installed native metadata on %s, not Expo config', async os => {
  const previousOS = Platform.OS;
  Object.defineProperty(Platform, 'OS', { configurable: true, value: os });
  try {
    start('/about');
    expect(screen.getByText('Version 0.2.0 (2610260042)')).toBeTruthy();
    await act(async () => fireEvent.press(screen.getByText('Copy diagnostics')));
    expect(Clipboard.setStringAsync).toHaveBeenLastCalledWith(expect.stringContaining('Version: 0.2.0\nBuild: 2610260042'));
  } finally {
    Object.defineProperty(Platform, 'OS', { configurable: true, value: previousOS });
  }
});

it('About and diagnostics report unavailable when native metadata is absent', async () => {
  const metadata = Application as { nativeApplicationVersion: string | null; nativeBuildVersion: string | null };
  const { nativeApplicationVersion, nativeBuildVersion } = metadata;
  metadata.nativeApplicationVersion = null;
  metadata.nativeBuildVersion = null;
  try {
    start('/about');
    expect(screen.getByText(strings.about.version(strings.about.unknown, strings.about.unknown))).toBeTruthy();
    await act(async () => fireEvent.press(screen.getByText('Copy diagnostics')));
    expect(Clipboard.setStringAsync).toHaveBeenLastCalledWith(expect.stringContaining('Version: unavailable\nBuild: unavailable'));
  } finally {
    metadata.nativeApplicationVersion = nativeApplicationVersion;
    metadata.nativeBuildVersion = nativeBuildVersion;
  }
});

it('allowlisted diagnostics omit identifiers, names, Relay credentials, failures and conversation text', () => {
  const data = snap([host('SECRET HOST', { kind: 'online' }, { kind: 'failed', reason: 'SECRET ERROR' })]);
  const output = diagnosticText({ ...data, ringId: 'SECRET RING', entitlement: { token: 'SECRET TOKEN' } as never }, '0.1.0', '12');
  expect(output).toContain('Known Hosts: 1');
  expect(output).not.toMatch(/SECRET|key-|ringId|token|reason/);
  expect(diagnosticText(data, 'SECRET VERSION', 'SECRET BUILD')).not.toContain('SECRET');
});

it('Appearance formatting switches persist both choices without touching enrollment', async () => {
  const fake = start('/appearance');
  await act(async () => fireEvent(screen.getByTestId('appearance-wrapCode'), 'valueChange', true));
  await act(async () => fireEvent(screen.getByTestId('appearance-expandTools'), 'valueChange', true));
  expect(JSON.parse(fs.data.get('document/chat-preferences.json')!)).toEqual({ preferences: { wrapCode: true, expandTools: true } });
  expect(fake.calls.some(c => /^(forget|pair|sendReply|openLive)/.test(c))).toBe(false);
});

it('formatting save failure keeps its prior value and reports the failure', async () => {
  start('/appearance');
  fs.failMoveAfterDeletion.add('document/chat-preferences.json');
  await act(async () => fireEvent(screen.getByTestId('appearance-wrapCode'), 'valueChange', true));
  expect(screen.getByTestId('appearance-wrapCode').props.value).toBe(false);
  expect(screen.getByRole('alert').props.children).toBe(strings.appearance.chatFormattingFailed);
});

it('Help points to Settings → Computers on the computer and uses plain prompt wording', async () => {
  start('/help');
  await flush();
  expect(screen.getByTestId('help-host-offline').props.children).toBe(strings.help.hostOfflineBody);
  expect(strings.help.hostOfflineBody).toContain('Settings → Computers');
  expect(strings.help.hostOfflineBody).not.toContain('Settings → Mobile');
  expect(strings.help.hostOfflineBody).not.toContain('Hosts settings');
  expect(screen.getByText(strings.help.needsInputBody)).toBeTruthy();
  expect(screen.queryByText(/safe answer buttons/)).toBeNull();
});

it('large text: Settings rows grow, details keep two lines', async () => {
  start('/settings');
  await flush();
  const row = screen.getByTestId('settings-notifications-open');
  const style = StyleSheet.flatten(row.props.style);
  expect(style.height).toBeUndefined();
  expect(style.minHeight).toBeGreaterThanOrEqual(44);
  const detail = screen.getByTestId('settings-notifications-open-detail');
  expect(detail.props.numberOfLines).toBe(2);
  expect(detail.props.ellipsizeMode).toBe('tail');
  expect(StyleSheet.flatten(detail.props.style).lineHeight).toBeUndefined();
  expect(StyleSheet.flatten(detail.props.style).height).toBeUndefined();
  // Titles wrap rather than clip.
  expect(screen.getByText(strings.settings.help).props.numberOfLines).toBeUndefined();
  expect(screen.getByTestId('settings-access-status').props.numberOfLines).toBeUndefined();
  // Every section heading is outside its card, the Ring's access too.
  expect(screen.getByText(strings.ringAccess.heading).props.accessibilityRole).toBe('header');
});

it('a text size change lays Settings out again', async () => {
  const dims = jest.spyOn(require('react-native'), 'useWindowDimensions');
  dims.mockReturnValue({ width: 390, height: 844, scale: 3, fontScale: 1 });
  start('/settings');
  await flush();
  const before = screen.getByTestId('settings-list');
  dims.mockReturnValue({ width: 390, height: 844, scale: 3, fontScale: 1.6 });
  act(() => router.setParams({ again: '1' }));
  await flush();
  expect(screen.getByTestId('settings-list')).not.toBe(before);
  dims.mockRestore();
});

it('Your devices colours each status like the Inbox and names Settings → Computers for pairing', async () => {
  const hosts = [
    host('work', { kind: 'online' }, { kind: 'ready' }),
    host('away', { kind: 'closed', reason: 'quit' }, { kind: 'offline' }),
  ];
  start('/devices', (fake) => fake.emit(snap(hosts, { members: hosts.map((h) => h.member) })));
  await flush();
  const p = palettes.light;
  const color = (id: string) => StyleSheet.flatten(screen.getByTestId(id).props.style).color;
  expect(screen.getByTestId('devices-status-work').props.children).toContain(strings.host.online);
  expect(color('devices-status-work')).toBe(p.success);
  expect(color('devices-status-away')).toBe(p.text2);
  // Host Status words, as on the Inbox.
  expect(screen.getByTestId('devices-status-away').props.children).toContain(strings.host.closed);
  expect(strings.devices.closed).toBe(strings.host.closed);
  expect(strings.devices.never).toBe(strings.host.neverConnected);
  // One title only: the native header's.
  expect(screen.queryAllByText(strings.devices.title)).toHaveLength(0);
  expect(color('devices-relay-status')).toBe(p.success);
  expect(screen.getByTestId('devices-pair-another').props.children).toContain('Settings → Computers');
});

it('About copies the support ID (the Ring and this phone\'s public key) alone, and offers it only while a Ring is known', async () => {
  const supportId = 'r1ngIdAbCdEfGhIjKlMnOpQrStUvWxYz0123456789.me-key';
  start('/about', fake => fake.emit(snap([host('work', { kind: 'online' }, { kind: 'ready' })], { ringId: 'r1ngIdAbCdEfGhIjKlMnOpQrStUvWxYz0123456789', supportId })));
  await act(async () => fireEvent.press(screen.getByText('Copy support ID')));
  expect(Clipboard.setStringAsync).toHaveBeenLastCalledWith(supportId);
  expect(screen.getByText('Support ID copied.')).toBeTruthy();
  await act(async () => fireEvent.press(screen.getByText('Copy diagnostics')));
  expect(Clipboard.setStringAsync).toHaveBeenLastCalledWith(expect.not.stringContaining('r1ngIdAbCdEfGhIjKlMnOpQrStUvWxYz0123456789'));
  expect(Clipboard.setStringAsync).toHaveBeenLastCalledWith(expect.not.stringContaining('me-key'));
});

it('everything About renders keeps to the wording rule; the Support ID keeps its name', () => {
  start('/about', fake => fake.emit(snap([host('work', { kind: 'online' }, { kind: 'ready' })], { ringId: 'r1ngIdAbCdEfGhIjKlMnOpQrStUvWxYz0123456789', supportId: 'r1ngIdAbCdEfGhIjKlMnOpQrStUvWxYz0123456789.me-key' })));
  const texts: string[] = [];
  const walk = (n: unknown): void => {
    if (typeof n === 'string') texts.push(n);
    else if (Array.isArray(n)) n.forEach(walk);
    else if (n && typeof n === 'object' && 'children' in n) walk((n as { children: unknown }).children);
  };
  walk(screen.toJSON());
  expect(texts.length).toBeGreaterThan(10);
  for (const t of texts) {
    expect(t).not.toMatch(/own relay|self-host|grant|\b\d+\s+(devices|phones|computers|machines)\b|set up a subscription/i);
  }
  expect(screen.getByText('Support ID')).toBeTruthy();
  expect(screen.getByText('Copy support ID')).toBeTruthy();
  expect(screen.getByText(strings.about.supportIdBody)).toBeTruthy();
});

it('About has no support ID without a Ring', () => {
  start('/about', fake => fake.emit(snap([], { ringId: undefined, supportId: undefined })));
  expect(screen.queryByText('Copy support ID')).toBeNull();
});
