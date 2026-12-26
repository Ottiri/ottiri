import { Stack, router } from 'expo-router';
import MainTabs from '../app/(tabs)/_layout';
import Projects from '../app/projects';
import Board from '../screens/Board';
import Terminals from '../screens/Terminals';
import Devices from '../app/devices';
import AppLockSettings from '../app/app-lock';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import * as LocalAuthentication from 'expo-local-authentication';
import { AccessibilityInfo, AppState, Platform, StyleSheet, type AppStateStatus } from 'react-native';
import Index from '../app/index';
import AppearanceScreen from '../app/appearance';
import Inbox from '../screens/Inbox';
import Pair from '../app/pair';
import Settings from '../screens/Settings';
import TerminalScreen from '../app/terminal/[host]/[id]';
import TerminalViewScreen from '../app/terminal/[host]/[id]/raw';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import { RingLayout } from '../ring/layout';
import type { Host } from '../ring/types';
import { AUTH_HOLD_MAX_MS, RESUME_GRACE_MS, authInProgress, confirmFresh } from '../security/biometric';
import { strings } from '../strings';
import { host, snap, terminal } from '../../test/fixtures';
import { webview } from '../../test/mocks/react-native-webview';
import { appearanceFiles as fs } from '../../test/mocks/appearanceFileSystem';
import { appearanceNative } from '../../test/mocks/appearance';
import { palettes } from '../theme/palette';
import { loadAppearance } from '../theme/storage';
import * as SystemUI from 'expo-system-ui';

jest.mock('expo-local-authentication', () => ({
  SecurityLevel: { NONE: 0, SECRET: 1, BIOMETRIC_WEAK: 2, BIOMETRIC_STRONG: 3 },
  hasHardwareAsync: jest.fn(),
  getEnrolledLevelAsync: jest.fn(),
  authenticateAsync: jest.fn(),
}));
jest.mock('expo-device', () => ({ modelName: 'Pixel 9' }));
jest.mock('expo-clipboard', () => ({ getStringAsync: jest.fn(async () => '') }));
jest.mock('expo-camera', () => {
  const { View } = require('react-native');
  return {
    useCameraPermissions: () => [{ granted: true, canAskAgain: true }, jest.fn()],
    CameraView: (props: object) => <View testID="pair-camera" {...props} />,
  };
});

const la = LocalAuthentication as jest.Mocked<typeof LocalAuthentication>;
type Result = LocalAuthentication.LocalAuthenticationResult;

/** Prompts still open, oldest first. */
let prompts: ((r: Result) => void)[] = [];
let appState: ((s: AppStateStatus) => void)[] = [];

beforeEach(() => {
  prompts = [];
  appState = [];
  jest.clearAllMocks();
  jest.spyOn(AccessibilityInfo, 'announceForAccessibility').mockImplementation(() => {});
  la.getEnrolledLevelAsync.mockResolvedValue(1);
  la.authenticateAsync.mockImplementation(() => new Promise<Result>((resolve) => prompts.push(resolve)) as never);
  jest.spyOn(AppState, 'addEventListener').mockImplementation((_type, h) => {
    const f = h as (s: AppStateStatus) => void;
    appState.push(f);
    return {
      remove: () => {
        appState = appState.filter((x) => x !== f);
      },
    } as unknown as ReturnType<typeof AppState.addEventListener>;
  });
});

// Confirmations are module state (biometric.ts): none outlives its test.
afterEach(async () => {
  prompts.splice(0).forEach((p) => p({ success: false, error: 'user_cancel' }));
  await act(async () => {
    jest.advanceTimersByTime(AUTH_HOLD_MAX_MS + RESUME_GRACE_MS);
  });
  await flush();
  expect(authInProgress()).toBe(false);
});

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const mobile = { version: '1', protocol: 1, capabilities: ['session.stream', 'term.mobile', 'term.relaunch'] };

function hosts(): Host[] {
  return [
    host('h', online, ready, [terminal('t1', { hasSession: true })], {
      daemon: mobile,
      sessionEpoch: 1,
      listRevision: 1,
      syncedAtMs: Date.now(),
    }),
  ];
}

function start(opts: { paired?: boolean; afterS?: number; url?: string } = {}) {
  webview.reset();
  const fake = new FakeRingClient();
  if (opts.paired !== false) {
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    fake.emit(snap(hosts()));
  }
  if (opts.afterS !== undefined) {
    fake.lockAfterS = opts.afterS;
  }
  renderRouter(
    {
      _layout: () => <RingLayout client={fake} />,
      index: Index,
      pair: Pair,
      '(tabs)/_layout': MainTabs,
      '(tabs)/inbox': Inbox,
      '(tabs)/board': Board,
      '(tabs)/terminals': Terminals,
      projects: Projects,
      settings: Settings,
      licences: () => null,
      devices: Devices,
      'app-lock': AppLockSettings,
      appearance: AppearanceScreen,
      recover: () => null,
      new: () => null,
      'project/[host]': () => null,
      'terminal/[host]/[id]': TerminalScreen,
      'terminal/[host]/[id]/raw': TerminalViewScreen,
      'about': () => null,
      'help': () => null,
      'notifications': () => null,
      usage: () => null,
    },
    { initialUrl: opts.url ?? '/inbox' },
  );
  return fake;
}

async function flush() {
  await act(async () => {
    for (let i = 0; i < 8; i += 1) {
      await Promise.resolve();
    }
  });
}

async function appGoes(s: AppStateStatus) {
  (AppState as { currentState: unknown }).currentState = s;
  await act(async () => {
    [...appState].forEach((h) => h(s));
  });
  await flush();
}

async function answer(r: Result) {
  const p = prompts.shift();
  expect(p).toBeDefined();
  await act(async () => {
    p!(r);
  });
  await flush();
}

const covered = () => screen.queryByTestId('app-lock') !== null;
const hidden = { includeHiddenElements: true };

/** Starts paired and unlocks at the first prompt. */
async function startUnlocked(opts: { afterS?: number; url?: string } = {}) {
  const fake = start(opts);
  await flush();
  await answer({ success: true });
  expect(covered()).toBe(false);
  return fake;
}

const checked = (mode: string) => screen.getByTestId(`appearance-${mode}`).props.accessibilityState.checked;

it.each(['light', 'dark'] as const)('%s root Stack keeps native back minimal and themed across Inbox, Chat and Terminal navigation', async (mode) => {
  fs.data.set('document/appearance.json', JSON.stringify({ appearance: mode }));
  await startUnlocked();
  const expectRootOptions = () => {
    const root = screen.UNSAFE_getByType(RingLayout).findByType(Stack);
    expect(root.props.screenOptions).toMatchObject({
      headerBackButtonDisplayMode: 'minimal',
      headerStyle: { backgroundColor: palettes[mode].bar },
      headerTitleStyle: { color: palettes[mode].text },
      headerTintColor: palettes[mode].accentText,
      contentStyle: { backgroundColor: palettes[mode].bg },
    });
    // iOS (this test's platform): no per-screen status bar style, which needs
    // UIViewControllerBasedStatusBarAppearance YES; <StatusBar> sets it (Expo's NO).
    expect(Platform.OS).toBe('ios');
    expect(root.props.screenOptions.statusBarStyle).toBeUndefined();
    expect(root.props.screenOptions.headerLeft).toBeUndefined();
    expect(root.props.screenOptions.gestureEnabled).toBeUndefined();
  };
  expect(screen).toHavePathname('/inbox');
  expectRootOptions();
  fireEvent.press(screen.getByTestId('row-t1'));
  await flush();
  expect(screen).toHavePathname('/terminal/key-h/t1');
  expectRootOptions();
  fireEvent.press(screen.getByTestId('chat-to-terminal'));
  await flush();
  expect(screen).toHavePathname('/terminal/key-h/t1/raw');
  expectRootOptions();
  fireEvent.press(screen.getByTestId('terminal-to-chat'));
  await flush();
  expect(screen).toHavePathname('/terminal/key-h/t1');
  await act(async () => router.back());
  await flush();
  expect(screen).toHavePathname('/inbox');
  expectRootOptions();
});


it('Inbox → Settings → Appearance → choose → Back updates the summary and persists the phone preference', async () => {
  const fake = await startUnlocked();
  fireEvent.press(screen.getByTestId('open-settings'));
  await flush();
  expect(screen).toHavePathname('/settings');
  expect(screen.getByTestId('settings-appearance-summary').props.children).toBe(strings.appearance.system);
  fireEvent.press(screen.getByTestId('settings-appearance-open'));
  await flush();
  expect(screen).toHavePathname('/appearance');
  expect(checked('system')).toBe(true);
  const callsBefore = [...fake.calls];
  const authBefore = la.authenticateAsync.mock.calls.length;
  const subscribe = jest.spyOn(fake, 'subscribe');
  await act(async () => fireEvent.press(screen.getByRole('radio', { name: strings.appearance.dark })));
  await flush();
  expect(checked('dark')).toBe(true);
  expect(fake.calls).toEqual(callsBefore); // no reconnect/dispose/send/read/size side effects
  expect(subscribe).not.toHaveBeenCalled();
  expect(la.authenticateAsync).toHaveBeenCalledTimes(authBefore);
  expect(SystemUI.setBackgroundColorAsync).toHaveBeenLastCalledWith(palettes.dark.bg);
  await act(async () => require('expo-router').router.back());
  await flush();
  expect(screen).toHavePathname('/settings');
  expect(screen.getByTestId('settings-appearance-summary').props.children).toBe(strings.appearance.dark);
  expect(loadAppearance()).toEqual({ preference: 'dark', loadFailed: false });
});

it('unpaired /appearance is redirected to Pair by the real status guard', async () => {
  start({ paired: false, url: '/appearance' });
  await flush();
  expect(screen).toHavePathname('/pair');
  expect(screen.queryByTestId('appearance-dark')).toBeNull();
});

it.each(['light', 'dark'] as const)('%s stored choice covers the first paired frame and cancelled unlock stays covered', async (mode) => {
  fs.data.set('document/appearance.json', JSON.stringify({ appearance: mode }));
  const fake = start({ url: '/appearance' });
  const cover = screen.getByTestId('app-lock');
  expect(StyleSheet.flatten(cover.props.style)).toMatchObject({
    backgroundColor: palettes[mode].bg, position: 'absolute', top: 0, bottom: 0, zIndex: 1000, elevation: 1000,
  });
  const content = screen.getByTestId('app-content', hidden);
  expect(content.props.pointerEvents).toBe('none');
  expect(content.props.accessibilityElementsHidden).toBe(true);
  expect(content.props.importantForAccessibility).toBe('no-hide-descendants');
  expect(screen.queryByTestId('appearance-system')).toBeNull();
  fireEvent.press(screen.getByTestId('appearance-system', hidden));
  await flush();
  expect(loadAppearance().preference).toBe(mode);
  await answer({ success: false, error: 'user_cancel' });
  expect(covered()).toBe(true);
  expect(screen.getByTestId('app-lock-message').props.children).toBe(strings.appLock.cancelled);
  expect(fake.calls.some((c) => /^(markRead:|input:|resize:|reply:)/.test(c))).toBe(false);
  act(() => appearanceNative.emit(mode === 'dark' ? 'light' : 'dark'));
  expect(StyleSheet.flatten(screen.getByTestId('app-lock').props.style).backgroundColor).toBe(palettes[mode].bg);
});

it('a System cover follows native events while remaining locked, with unchanged Ring/security lifetimes', async () => {
  const fake = start({ url: '/appearance' });
  await flush();
  await answer({ success: false, error: 'user_cancel' });
  const calls = [...fake.calls];
  act(() => appearanceNative.emit('dark'));
  expect(StyleSheet.flatten(screen.getByTestId('app-lock').props.style).backgroundColor).toBe(palettes.dark.bg);
  expect(fake.calls).toEqual(calls);
  expect(la.authenticateAsync).toHaveBeenCalledTimes(1);
  expect(screen.queryByTestId('appearance-dark')).toBeNull();
});

it('save failure is an accessible inline error, keeps selection, and retry works', async () => {
  await startUnlocked({ url: '/appearance' });
  fs.failMoveAfterDeletion.add('document/appearance.json');
  await act(async () => fireEvent.press(screen.getByTestId('appearance-dark')));
  await flush();
  expect(checked('system')).toBe(true);
  const error = screen.getByTestId('appearance-error');
  expect(error.props.children).toBe(strings.appearance.saveFailed);
  expect(error.props.accessibilityRole).toBe('alert');
  expect(error.props.accessibilityLiveRegion).toBe('polite');
  if (Platform.OS === 'ios') expect(AccessibilityInfo.announceForAccessibility).toHaveBeenCalledWith(strings.appearance.saveFailed);
  fs.failMoveAfterDeletion.clear();
  await act(async () => fireEvent.press(screen.getByTestId('appearance-dark')));
  await flush();
  expect(checked('dark')).toBe(true);
  expect(screen.queryByTestId('appearance-error')).toBeNull();
});

it.each([false, true])('load warning is limited to actual System fallback (backup recovery: %s)', async (recover) => {
  fs.data.set('document/appearance.json', 'corrupt');
  if (recover) fs.data.set('document/appearance.backup.json', JSON.stringify({ appearance: 'dark' }));
  await startUnlocked({ url: '/appearance' });
  expect(checked(recover ? 'dark' : 'system')).toBe(true);
  if (recover) {
    expect(screen.queryByRole('alert')).toBeNull();
  } else {
    expect(screen.getByRole('alert').props.children).toBe(strings.appearance.loadFailed);
  }
});

it('does not announce a load error from content hidden by App lock', async () => {
  fs.data.set('document/appearance.json', 'corrupt');
  start({ url: '/appearance' });
  await flush();
  expect(covered()).toBe(true);
  expect(AccessibilityInfo.announceForAccessibility).not.toHaveBeenCalled();
  await answer({ success: false, error: 'user_cancel' });
  expect(AccessibilityInfo.announceForAccessibility).not.toHaveBeenCalled();
  fireEvent.press(screen.getByTestId('app-lock-unlock'));
  await flush();
  await answer({ success: true });
  expect(covered()).toBe(false);
  if (Platform.OS === 'ios') expect(AccessibilityInfo.announceForAccessibility).toHaveBeenCalledWith(strings.appearance.loadFailed);
});
