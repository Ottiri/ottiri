import MainTabs from '../app/(tabs)/_layout';
import Projects from '../app/projects';
import Board from '../screens/Board';
import Terminals from '../screens/Terminals';
import Devices from '../app/devices';
import AppLockSettings from '../app/app-lock';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import * as LocalAuthentication from 'expo-local-authentication';
import { AppState, Linking, Platform, StyleSheet, TextInput, type AppStateStatus } from 'react-native';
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

jest.mock('expo-local-authentication', () => ({
  SecurityLevel: { NONE: 0, SECRET: 1, BIOMETRIC_WEAK: 2, BIOMETRIC_STRONG: 3 },
  AuthenticationType: { FINGERPRINT: 1, FACIAL_RECOGNITION: 2, IRIS: 3 },
  supportedAuthenticationTypesAsync: jest.fn(async () => [2]),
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
      'terminal/[host]/[id]': TerminalScreen,
      'terminal/[host]/[id]/raw': TerminalViewScreen,
      'about': () => null,
      'help': () => null,
      'notifications': () => null,
      usage: () => null,
      'project/[host]': () => null,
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

const checked = (s: number) => screen.getByTestId(`lock-after-${s}`).props.accessibilityState.checked;

describe('Settings: App lock timeout', () => {
  it('shows the stored timeout', async () => {
    await startUnlocked({ afterS: 900, url: '/app-lock' });
    expect(checked(900)).toBe(true);
    expect(checked(300)).toBe(false);
    // A standard radio: ring for every choice, a dot only in the chosen one.
    expect(screen.getByTestId('lock-after-900-dot')).toBeTruthy();
    expect(screen.queryByTestId('lock-after-300-dot')).toBeNull();
    expect(StyleSheet.flatten(screen.getByTestId('lock-after-300-radio').props.style).borderWidth).toBe(2);
    expect(screen.getByText(strings.settings.appLock.hint)).toBeTruthy();
  });

  it('a shorter or equal timeout saves without a prompt', async () => {
    const fake = await startUnlocked({ url: '/app-lock' });
    expect(checked(300)).toBe(true);
    await act(async () => {
      fireEvent.press(screen.getByTestId('lock-after-60'));
    });
    await flush();
    expect(fake.calls).toContain('setAppLockAfterS:60');
    expect(la.authenticateAsync).toHaveBeenCalledTimes(1);
    expect(checked(60)).toBe(true);
    await act(async () => {
      fireEvent.press(screen.getByTestId('lock-after-0'));
    });
    await flush();
    expect(fake.lockAfterS).toBe(0);
    expect(la.authenticateAsync).toHaveBeenCalledTimes(1);
  });

  it('a longer timeout needs a fresh confirmation; a cancel keeps the old value', async () => {
    const fake = await startUnlocked({ afterS: 60, url: '/app-lock' });
    fireEvent.press(screen.getByTestId('lock-after-900'));
    await flush();
    expect(la.authenticateAsync).toHaveBeenCalledTimes(2);
    expect(la.authenticateAsync.mock.calls[1][0]!.promptMessage).toBe(strings.settings.appLock.confirmLonger);
    await answer({ success: false, error: 'user_cancel' });
    expect(fake.calls.filter((c) => c.startsWith('setAppLockAfterS'))).toEqual([]);
    expect(checked(60)).toBe(true);
    fireEvent.press(screen.getByTestId('lock-after-900'));
    await flush();
    await answer({ success: false, error: 'lockout' });
    expect(fake.lockAfterS).toBe(60);
    fireEvent.press(screen.getByTestId('lock-after-900'));
    await flush();
    await answer({ success: true });
    expect(fake.calls).toContain('setAppLockAfterS:900');
    expect(checked(900)).toBe(true);
  });

  it('a failed save says so and keeps the old value', async () => {
    const fake = await startUnlocked({ url: '/app-lock' });
    fake.failLockSave = { kind: 'internal', message: 'disk full' };
    await act(async () => {
      fireEvent.press(screen.getByTestId('lock-after-60'));
    });
    await flush();
    expect(screen.getByTestId('settings-error').props.children).toBe(strings.settings.appLock.saveFailed);
    expect(checked(300)).toBe(true);
  });

  it('no screen lock: the notice', async () => {
    la.getEnrolledLevelAsync.mockResolvedValue(0);
    start({ url: '/app-lock' });
    await flush();
    expect(screen.getByTestId('settings-no-screen-lock').props.children).toBe(strings.settings.appLock.noScreenLock);
  });

  it('Settings opens from the bar and leads to the App lock page', async () => {
    await startUnlocked();
    fireEvent.press(screen.getByTestId('open-settings'));
    await flush();
    expect(screen).toHavePathname('/settings');
    fireEvent.press(screen.getByTestId('settings-lock-open'));
    await flush();
    expect(screen).toHavePathname('/app-lock');
    expect(checked(300)).toBe(true);
  });
});

describe("Settings: the Ring's access", () => {
  const limited = () => ({ ...snap(hosts()), relayHosted: true, ringId: fakeSummary.ringId, link: { kind: 'connected' as const, limited: true } });

  it('no access: says it is set up on the computer, offers no purchase, code field or link, and can ask again', async () => {
    const fetchImpl = jest.fn(async () => ({ status: 402, text: async () => JSON.stringify({ error: { code: 'subscription_inactive', message: 'none' } }) }));
    const before = globalThis.fetch;
    globalThis.fetch = fetchImpl as unknown as typeof fetch;
    const links = jest.spyOn(Linking, 'openURL');
    try {
      const fake = await startUnlocked({ url: '/settings' });
      act(() => fake.emit(limited()));
      await flush();
      expect(screen.getByTestId('settings-access-status').props.children).toBe(strings.ringAccess.none);
      expect(screen.getByTestId('settings-access-detail').props.children).toBe(strings.ringAccess.setUp);
      expect(screen.UNSAFE_queryAllByType(TextInput)).toHaveLength(0);
      const asked = fetchImpl.mock.calls.length;
      fireEvent.press(screen.getByTestId('settings-access-check'));
      await flush();
      expect(fetchImpl.mock.calls.length).toBe(asked + 1);
      expect((fetchImpl.mock.calls as unknown as [string][])[asked][0]).toBe('https://push.ottiri.com/v2/register');
      expect(screen.getByTestId('settings-access-notice').props.children).toBe(strings.ringAccess.notice.none);
      expect(links).not.toHaveBeenCalled();
      expect(screen).toHavePathname('/settings');
    } finally {
      globalThis.fetch = before;
    }
  });

  it('a Ring on its own Relay: says so, with nothing to do', async () => {
    await startUnlocked({ url: '/settings' });
    expect(screen.getByTestId('settings-access-status').props.children).toBe(strings.ringAccess.ownRelay);
    expect(screen.queryByTestId('settings-access-check')).toBeNull();
  });
});

describe('Settings: App lock says what unlocks it', () => {
  it.each([
    [3, [2], 'face'], [3, [1], 'fingerprint'], [3, [2, 1], 'fingerprint'], [1, [], 'screen-lock'],
  ] as const)('level %s, types %j: %s', async (level, types, method) => {
    la.getEnrolledLevelAsync.mockResolvedValue(level as never);
    (la.supportedAuthenticationTypesAsync as jest.Mock).mockResolvedValue(types);
    await startUnlocked({ url: '/app-lock' });
    await flush();
    const os = Platform.OS === 'ios' ? 'ios' : 'android';
    expect(screen.getByTestId('settings-unlock-method').props.children).toBe(strings.settings.appLock.unlocksWith[os][method]);
  });
});
