import MainTabs from '../app/(tabs)/_layout';
import Projects from '../app/projects';
import Board from '../screens/Board';
import Terminals from '../screens/Terminals';
import Settings from '../screens/Settings';
import { act, renderRouter, screen } from 'expo-router/testing-library';
import * as LocalAuthentication from 'expo-local-authentication';
import { AppState, StyleSheet, type AppStateStatus } from 'react-native';
import Index from '../app/index';
import Inbox from '../screens/Inbox';
import Pair from '../app/pair';
import TerminalScreen from '../app/terminal/[host]/[id]';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import { RingLayout } from '../ring/layout';
import { strings } from '../strings';
import { host, snap, terminal } from '../../test/fixtures';
import { appearanceFiles as fs } from '../../test/mocks/appearanceFileSystem';
import { palettes } from '../theme/palette';

/** The push module as the native side drives it: events and a cold-start tap. */
jest.mock('../../modules/ottiri-push/src', () => {
  type MockM = Record<string, unknown> & {
    listeners: Map<string, Set<(e: unknown) => void>>;
    coldTap: string | null;
  };
  const m: MockM = {
    listeners: new Map<string, Set<(e: unknown) => void>>(),
    coldTap: null as string | null,
    pushDir: () => '/push',
    permission: jest.fn(async () => 'undetermined'),
    requestPermission: jest.fn(async () => 'granted'),
    getToken: jest.fn(async () => null),
    deleteToken: jest.fn(async () => undefined),
    takeTokenChanged: () => false,
    takeTap: jest.fn((): string | null => {
      const t: string | null = m.coldTap;
      m.coldTap = null;
      return t;
    }),
    clearDelivered: jest.fn(),
    openSettings: jest.fn(),
    addListener(event: string, cb: (e: unknown) => void) {
      const set = m.listeners.get(event) ?? new Set();
      set.add(cb);
      m.listeners.set(event, set);
      return { remove: () => set.delete(cb) };
    },
    emit(event: string, e: unknown) {
      m.listeners.get(event)?.forEach((cb: (e: unknown) => void) => cb(e));
    },
  };
  return { __esModule: true, OttiriPush: m, default: m };
});
const mockPush = jest.requireMock('../../modules/ottiri-push/src').OttiriPush as {
  listeners: Map<string, Set<(e: unknown) => void>>;
  coldTap: string | null;
  takeTap: jest.Mock;
  emit(event: string, e: unknown): void;
};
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
let prompts: ((r: Result) => void)[] = [];
let appState: ((s: AppStateStatus) => void)[] = [];

const T = '0f8fad5b-d9cb-469f-a165-70867728950e';
const hidden = { includeHiddenElements: true };
const covered = () => screen.queryByTestId('app-lock') !== null;

beforeEach(() => {
  prompts = [];
  appState = [];
  mockPush.listeners.clear();
  mockPush.coldTap = null;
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

afterEach(async () => {
  prompts.splice(0).forEach((p) => p({ success: false, error: 'user_cancel' }));
  await flush();
});

async function flush() {
  await act(async () => {
    for (let i = 0; i < 8; i += 1) {
      await Promise.resolve();
    }
  });
}

async function answer(r: Result) {
  const p = prompts.shift();
  expect(p).toBeDefined();
  await act(async () => {
    p!(r);
  });
  await flush();
}

function start(opts: { paired?: boolean; taps?: [string, { hostKey: string; terminalId: string; status: string }][] } = {}) {
  const fake = new FakeRingClient();
  for (const [h, t] of opts.taps ?? []) {
    fake.taps.set(h, t);
  }
  if (opts.paired !== false) {
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  }
  fake.emit(
    snap([
      host('h', { kind: 'online', since: 1 }, { kind: 'ready' }, [terminal(T, { hasSession: true })], {
        daemon: { version: '1', protocol: 1, capabilities: [] },
        sessionEpoch: 1,
        listRevision: 1,
        syncedAtMs: Date.now(),
      }),
    ]),
  );
  renderRouter(
    {
      _layout: () => <RingLayout client={fake} />,
      appearance: () => null,
      devices: () => null,
      about: () => null,
      help: () => null,
      notifications: () => null,
      usage: () => null,
      'app-lock': () => null,
      index: Index,
      pair: Pair,
      '(tabs)/_layout': MainTabs,
      '(tabs)/inbox': Inbox,
      '(tabs)/board': Board,
      '(tabs)/terminals': Terminals,
      projects: Projects,
      settings: Settings,
      licences: () => null,
      recover: () => null,
      new: () => null,
      'terminal/[host]/[id]': TerminalScreen,
      'terminal/[host]/[id]/raw': () => null,
      'terminal/[host]/[id]/access': () => null,
      'project/[host]': () => null,
    },
    { initialUrl: '/' },
  );
  return fake;
}

/** Every text on screen, hidden ones included. */
function texts(): string[] {
  return screen.UNSAFE_root.findAll((n) => typeof n.props.children === 'string', { deep: true }).map(
    (n) => n.props.children as string,
  );
}

describe('notification taps', () => {
  it.each(['light', 'dark'] as const)('%s: a tap opens the Chat View under the cover; after unlock it shows, and Back is the Inbox', async (mode) => {
    fs.data.set('document/appearance.json', JSON.stringify({ appearance: mode }));
    const fake = start();
    expect(StyleSheet.flatten(screen.getByTestId('app-lock').props.style).backgroundColor).toBe(palettes[mode].bg);
    await flush();
    expect(covered()).toBe(true);
    fake.taps.set('handle-1', { hostKey: 'key-h', terminalId: T, status: 'needs-you' });
    await act(async () => {
      mockPush.emit('onTap', { handle: 'handle-1' });
    });
    await flush();
    expect(fake.calls).toContain('takePushTap:handle-1');
    expect(screen).toHavePathname(`/terminal/key-h/${T}`);
    // The cover stays, and the Chat View under it is hidden from accessibility.
    expect(screen.getByTestId('app-lock')).toBeTruthy();
    const content = screen.getByTestId('app-content', hidden);
    expect(content.props.accessibilityElementsHidden).toBe(true);
    expect(content.props.importantForAccessibility).toBe('no-hide-descendants');
    // Nothing from the notification renders anywhere (no toast or banner).
    const all = texts();
    for (const s of [strings.push.needsYou, strings.push.dropped, strings.push.publicBody]) {
      expect(all).not.toContain(s);
    }
    // Nothing is marked read under the cover.
    expect(fake.calls.filter((c) => c.startsWith('markRead:'))).toEqual([]);
    await answer({ success: true });
    expect(covered()).toBe(false);
    expect(screen).toHavePathname(`/terminal/key-h/${T}`);
    await act(async () => {
      const { router } = require('expo-router');
      router.back();
    });
    await flush();
    expect(screen).toHavePathname('/inbox');
  });

  it('an asks-access tap opens that Terminal\'s Agent access, under the cover', async () => {
    const fake = start();
    await flush();
    fake.taps.set('handle-a', { hostKey: 'key-h', terminalId: T, status: 'asks-access' });
    await act(async () => {
      mockPush.emit('onTap', { handle: 'handle-a' });
    });
    await flush();
    expect(fake.calls).toContain('takePushTap:handle-a');
    expect(screen).toHavePathname(`/terminal/key-h/${T}/access`);
    expect(covered()).toBe(true);
  });

  it('a forged handle opens nothing', async () => {
    const fake = start();
    await flush();
    await answer({ success: true });
    await act(async () => {
      mockPush.emit('onTap', { handle: 'forged' });
      mockPush.emit('onTap', { nope: 1 });
    });
    await flush();
    expect(fake.calls).toContain('takePushTap:forged');
    expect(screen).toHavePathname('/inbox');
  });

  it('a Host this phone no longer knows: the Inbox', async () => {
    const fake = start();
    await flush();
    await answer({ success: true });
    fake.taps.set('h2', { hostKey: 'key-gone', terminalId: T, status: 'needs-you' });
    await act(async () => {
      mockPush.emit('onTap', { handle: 'h2' });
    });
    await flush();
    expect(screen).toHavePathname('/inbox');
  });

  it('a cold-start tap is taken once, after the first screen, under the cover', async () => {
    mockPush.coldTap = 'cold-1';
    const f = start({ taps: [['cold-1', { hostKey: 'key-h', terminalId: T, status: 'finished' }]] });
    await flush();
    await act(async () => {
      jest.advanceTimersByTime(10);
    });
    await flush();
    expect(mockPush.takeTap).toHaveBeenCalled();
    expect(f.calls.filter((c) => c.startsWith('takePushTap:'))).toEqual(['takePushTap:cold-1']);
    expect(screen).toHavePathname(`/terminal/key-h/${T}`);
    expect(covered()).toBe(true);
  });

  it('not paired: a cold-start tap is not taken', async () => {
    mockPush.coldTap = 'cold-2';
    const fake = start({ paired: false });
    await flush();
    expect(mockPush.takeTap).not.toHaveBeenCalled();
    expect(fake.calls.filter((c) => c.startsWith('takePushTap:'))).toEqual([]);
    expect(screen).toHavePathname('/pair');
  });
});
