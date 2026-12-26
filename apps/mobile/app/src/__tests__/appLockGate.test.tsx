import MainTabs from '../app/(tabs)/_layout';
import Projects from '../app/projects';
import Board from '../screens/Board';
import Terminals from '../screens/Terminals';
import ProjectScreen from '../app/project/[host]';
import { router } from 'expo-router';
import Devices from '../app/devices';
import AppLockSettings from '../app/app-lock';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import * as LocalAuthentication from 'expo-local-authentication';
import { AppState, Keyboard, type AppStateStatus } from 'react-native';
import Index from '../app/index';
import Inbox from '../screens/Inbox';
import Pair from '../app/pair';
import Settings from '../screens/Settings';
import TerminalScreen from '../app/terminal/[host]/[id]';
import TerminalViewScreen from '../app/terminal/[host]/[id]/raw';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import { RingLayout } from '../ring/layout';
import type { Host, ProjectChoice, RingClient, Terminal } from '../ring/types';
import { AUTH_HOLD_MAX_MS, RESUME_GRACE_MS, authInProgress, confirmFresh } from '../security/biometric';
import { strings } from '../strings';
import { projectRoute } from '../ui/routes';
import { host, snap, terminal } from '../../test/fixtures';
import { webview } from '../../test/mocks/react-native-webview';
import { keyboard } from '../../test/mocks/terminalKeyboard';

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

function hosts(t: Partial<Terminal> = {}): Host[] {
  return [
    host('h', online, ready, [terminal('t1', { hasSession: true, ...t })], {
      daemon: mobile,
      sessionEpoch: 1,
      listRevision: 1,
      syncedAtMs: Date.now(),
    }),
  ];
}

function start(opts: { paired?: boolean; afterS?: number; url?: string; terminal?: Partial<Terminal> } = {}) {
  webview.reset();
  const fake = new FakeRingClient();
  if (opts.paired !== false) {
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    fake.emit(snap(hosts(opts.terminal)));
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
      recover: () => null,
      new: () => null,
      'terminal/[host]/[id]': TerminalScreen,
      'terminal/[host]/[id]/raw': TerminalViewScreen,
      'about': () => null,
      'help': () => null,
      'notifications': () => null,
      usage: () => null,
      'project/[host]': ProjectScreen,
      'appearance': () => null,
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
function reportCurrentTerminalFit() {
  const measurements: number[] = [];
  for (const script of webview.injected) {
    new Function('window', script)({ ottiriRecv(raw: string) {
      const msg = JSON.parse(raw);
      if (msg.t === 'measure') measurements.push(msg.request);
    } });
  }
  expect(measurements.length).toBeGreaterThan(0);
  act(() => webview.message({ t: 'fit', cols: 40, rows: 24, request: measurements.at(-1) }));
}

/** Starts paired and unlocks at the first prompt. */
async function startUnlocked(opts: { afterS?: number; url?: string; terminal?: Partial<Terminal> } = {}) {
  const fake = start(opts);
  await flush();
  await answer({ success: true });
  expect(covered()).toBe(false);
  return fake;
}

describe('App lock', () => {
  it('ends a pairing the moment the app locks, before the cover is drawn', async () => {
    const fake = await startUnlocked({ afterS: 0 });
    const cancel = jest.spyOn(fake, 'cancelPairing');
    const keyboard = jest.spyOn(Keyboard, 'dismiss');
    await appGoes('background');
    await appGoes('active');
    expect(cancel).toHaveBeenCalledTimes(1);
    expect(cancel.mock.invocationCallOrder[0]).toBeLessThan(keyboard.mock.invocationCallOrder[0]);
    expect(covered()).toBe(true);
  });

  it('the first render is the cover, before any Ring data (AC 1)', () => {
    start();
    expect(screen.getByTestId('app-lock')).toBeTruthy();
    const content = screen.getByTestId('app-content', hidden);
    expect(content.props.accessibilityElementsHidden).toBe(true);
    expect(content.props.importantForAccessibility).toBe('no-hide-descendants');
    expect(content.props.pointerEvents).toBe('none');
    // The Inbox is mounted under it, but not reachable.
    expect(screen.queryByTestId('row-t1')).toBeNull();
  });

  it('prompts once by itself; a cancel stays locked with Unlock; Unlock then confirmed opens the Inbox (AC 2)', async () => {
    start();
    await flush();
    expect(la.authenticateAsync).toHaveBeenCalledTimes(1);
    expect(la.authenticateAsync.mock.calls[0][0]!.promptMessage).toBe(strings.appLock.prompt);
    await answer({ success: false, error: 'user_cancel' });
    expect(covered()).toBe(true);
    expect(screen.getByTestId('app-lock-message').props.children).toBe(strings.appLock.cancelled);
    expect(la.authenticateAsync).toHaveBeenCalledTimes(1);
    fireEvent.press(screen.getByTestId('app-lock-unlock'));
    await flush();
    expect(la.authenticateAsync).toHaveBeenCalledTimes(2);
    await answer({ success: true });
    expect(covered()).toBe(false);
    expect(screen.getByTestId('row-t1')).toBeTruthy();
  });

  it('failed and expired stay locked', async () => {
    start();
    await flush();
    await answer({ success: false, error: 'lockout' });
    expect(screen.getByTestId('app-lock-message').props.children).toBe(strings.appLock.failed);
    fireEvent.press(screen.getByTestId('app-lock-unlock'));
    await flush();
    await act(async () => {
      jest.advanceTimersByTime(AUTH_HOLD_MAX_MS);
    });
    await flush();
    expect(covered()).toBe(true);
    expect(screen.getByTestId('app-lock-message').props.children).toBe(strings.appLock.expired);
  });

  it('back after more than the timeout locks again and prompts', async () => {
    await startUnlocked({ afterS: 60 });
    await appGoes('background');
    jest.setSystemTime(Date.now() + 30_000);
    await appGoes('active');
    expect(covered()).toBe(false);
    await appGoes('background');
    jest.setSystemTime(Date.now() + 61_000);
    await appGoes('active');
    expect(covered()).toBe(true);
    expect(la.authenticateAsync).toHaveBeenCalledTimes(2);
  });

  it('inactive and back never locks, even with a timeout of 0', async () => {
    await startUnlocked({ afterS: 0 });
    await appGoes('inactive');
    jest.setSystemTime(Date.now() + 600_000);
    await appGoes('active');
    expect(covered()).toBe(false);
  });

  it('no lock and no second prompt over a skip-permissions confirmation', async () => {
    await startUnlocked({ afterS: 0 });
    let pending!: Promise<unknown>;
    act(() => {
      pending = confirmFresh(strings.biometric.promptOn);
    });
    await flush();
    expect(la.authenticateAsync).toHaveBeenCalledTimes(2);
    await appGoes('background');
    await appGoes('active');
    expect(covered()).toBe(false);
    await answer({ success: true });
    await act(async () => {
      await pending;
    });
    await flush();
    expect(covered()).toBe(false);
    expect(la.authenticateAsync).toHaveBeenCalledTimes(2);
  });

  it('away past the hold deadline locks; the confirmation expires on return', async () => {
    await startUnlocked({ afterS: 0 });
    let skip!: Promise<unknown>;
    act(() => {
      skip = confirmFresh(strings.biometric.promptOn);
    });
    await flush();
    await appGoes('background');
    // Wall time moves on; no timer ran in the background.
    jest.setSystemTime(Date.now() + AUTH_HOLD_MAX_MS + 1000);
    await appGoes('active');
    expect(covered()).toBe(true);
    // The skip-permissions confirmation expired on return (never confirmed) ...
    await act(async () => {
      await expect(skip).resolves.toBe('expired');
    });
    // ... so the lock asks for a fresh unlock at once.
    expect(la.authenticateAsync).toHaveBeenCalledTimes(3);
    expect(la.authenticateAsync.mock.calls[2][0]!.promptMessage).toBe(strings.appLock.prompt);
    // Its late native answer changes nothing.
    await answer({ success: true });
    expect(covered()).toBe(true);
    expect(screen.queryByTestId('row-t1')).toBeNull();
    // Only the fresh unlock removes the cover.
    await answer({ success: true });
    expect(covered()).toBe(false);
  });

  it("the lock's own prompt: a success past its deadline never removes the cover", async () => {
    start();
    await flush();
    expect(la.authenticateAsync).toHaveBeenCalledTimes(1);
    // On Android's PIN screen for longer than the deadline; no timer ran meanwhile.
    await appGoes('background');
    jest.setSystemTime(Date.now() + AUTH_HOLD_MAX_MS + 1000);
    await answer({ success: true });
    expect(covered()).toBe(true);
    await appGoes('active');
    await act(async () => {
      jest.advanceTimersByTime(AUTH_HOLD_MAX_MS + RESUME_GRACE_MS);
    });
    await flush();
    expect(covered()).toBe(true);
    expect(screen.queryByTestId('row-t1')).toBeNull();
    expect(screen.getByTestId('app-lock-message').props.children).toBe(strings.appLock.expired);
  });

  it("the lock's own prompt: back past its deadline with the answer still pending stays locked", async () => {
    start();
    await flush();
    await appGoes('background');
    jest.setSystemTime(Date.now() + AUTH_HOLD_MAX_MS + 1000);
    await appGoes('active');
    expect(covered()).toBe(true);
    // The late native answer changes nothing.
    await answer({ success: true });
    await act(async () => {
      jest.advanceTimersByTime(AUTH_HOLD_MAX_MS + RESUME_GRACE_MS);
    });
    await flush();
    expect(covered()).toBe(true);
    expect(screen.queryByTestId('row-t1')).toBeNull();
  });

  it('no credential at all (verified): no lock, and the Inbox says so', async () => {
    la.getEnrolledLevelAsync.mockResolvedValue(0);
    start();
    await flush();
    expect(la.authenticateAsync).not.toHaveBeenCalled();
    expect(covered()).toBe(false);
    expect(screen.getByTestId('no-screen-lock-banner').props.children).toBe(strings.appLock.noScreenLockBanner);
  });

  it('any unverified unavailable or error keeps Ring data covered', async () => {
    for (const error of ['not_enrolled', 'passcode_not_set', 'not_available', 'lockout', 'unknown'] as const) {
      start();
      await flush();
      await answer({ success: false, error });
      expect(covered()).toBe(true);
      expect(screen.queryByTestId('row-t1')).toBeNull();
      screen.unmount();
    }
    la.getEnrolledLevelAsync.mockRejectedValue(new Error('boom'));
    start();
    await flush();
    expect(covered()).toBe(true);
    expect(screen.queryByTestId('row-t1')).toBeNull();
  });

  it("the lock's own prompt keeps the connection through Android's PIN screen", async () => {
    const fake = start();
    await flush();
    await appGoes('background');
    expect(fake.calls).not.toContain('disconnect');
    await appGoes('active');
    await answer({ success: true });
    expect(covered()).toBe(false);
    expect(fake.calls).not.toContain('disconnect');
  });

  it('locked: the compose field lets go, and a submit sends nothing', async () => {
    const fake = await startUnlocked({ afterS: 0, url: '/terminal/key-h/t1/raw' });
    fireEvent.press(screen.getByTestId('terminal-compose-mode'));
    act(() => fake.emitLive({ kind: 'state', state: { kind: 'live' } }));
    act(() => webview.message({ t: 'ready' }));
    fireEvent.changeText(screen.getByTestId('terminal-compose'), 'ls');
    await appGoes('background');
    await appGoes('active');
    expect(covered()).toBe(true);
    const compose = screen.getByTestId('terminal-compose', hidden);
    expect(compose.props.editable).toBe(false);
    fireEvent(compose, 'submitEditing');
    fireEvent.press(screen.getByTestId('terminal-send', hidden));
    fireEvent.press(screen.getByTestId('key-esc', hidden));
    expect(fake.calls.filter((c) => c.startsWith('input:'))).toEqual([]);
    // Unlock asks for the current layout. A premature submit retains the draft.
    await answer({ success: true });
    fireEvent(screen.getByTestId('terminal-compose'), 'submitEditing');
    expect(fake.calls.filter((c) => c.startsWith('input:'))).toEqual([]);
    expect(screen.getByTestId('terminal-compose').props.value).toBe('ls');
    reportCurrentTerminalFit();
    fireEvent(screen.getByTestId('terminal-compose'), 'submitEditing');
    expect(fake.calls.filter((c) => c.startsWith('input:'))).toEqual(['input:ls\r']);
  });

  it('background and lock revoke Direct focus without replaying keys at unlock', async () => {
    const fake = await startUnlocked({ afterS: 0, url: '/terminal/key-h/t1/raw' });
    act(() => fake.emitLive({ kind: 'state', state: { kind: 'live' } }));
    act(() => webview.message({ t: 'ready' }));
    reportCurrentTerminalFit();
    const native = () => screen.getByTestId('terminal-native-input', hidden).props;
    const before = native();
    expect(before.active).toBe(true);
    const focus = (generation: string) => ({ nativeEvent: { generation, focused: true } });
    const key = (generation: string, text: string) => ({ nativeEvent: { generation, kind: 'text', text } });
    const inputs = () => fake.calls.filter((c) => c.startsWith('input:'));
    fireEvent.press(screen.getByTestId('terminal-direct-focus'));
    act(() => before.onTerminalFocus(focus(before.generation)));
    act(() => before.onTerminalInput(key(before.generation, 'y')));
    expect(inputs()).toEqual(['input:y']);
    keyboard.blur.mockClear();
    keyboard.focus.mockClear();

    await appGoes('background');
    expect(keyboard.blur).toHaveBeenCalled();
    act(() => before.onTerminalInput(key(before.generation, 'background')));
    await appGoes('active');
    expect(covered()).toBe(true);
    expect(native().active).toBe(false);
    act(() => before.onTerminalInput(key(before.generation, 'locked')));
    expect(inputs()).toEqual(['input:y']);

    await answer({ success: true });
    expect(native().active).toBe(false);
    reportCurrentTerminalFit();
    const after = native();
    expect(after.active).toBe(true);
    expect(after.generation).not.toBe(before.generation);
    expect(keyboard.focus).not.toHaveBeenCalled();
    act(() => after.onTerminalFocus(focus(before.generation)));
    act(() => after.onTerminalInput(key(after.generation, 'not focused')));
    expect(inputs()).toEqual(['input:y']);
    fireEvent.press(screen.getByTestId('terminal-direct-focus'));
    act(() => after.onTerminalFocus(focus(after.generation)));
    act(() => after.onTerminalInput(key(before.generation, 'stale')));
    act(() => after.onTerminalInput(key(after.generation, '/')));
    expect(inputs()).toEqual(['input:y', 'input:/']);
  });

  it('Removing this phone resets the timeout and the lock; pairing again does not lock', async () => {
    const fake = await startUnlocked({ afterS: 0 });
    fake.emit({
      ...snap(hosts()),
      machines: [{ enrollmentId: 'own', kind: 'mobile', name: 'Pixel', memberKeys: ['me-key'], isMe: true, presence: online }],
    });
    fireEvent.press(screen.getByTestId('open-settings'));
    await flush();
    fireEvent.press(screen.getByTestId('settings-devices-open'));
    await flush();
    fireEvent.press(screen.getByTestId('devices-remove-own'));
    await flush();
    await act(async () => {
      fireEvent.press(screen.getByTestId('devices-remove-confirm'));
    });
    await flush();
    // A fresh confirmation for the removal itself.
    await answer({ success: true });
    await flush();
    expect(fake.calls).toContain('removeMachine:own');
    expect(fake.lockAfterS).toBe(300);
    expect(screen).toHavePathname('/pair');
    // Away and back: unpaired, nothing locks.
    await appGoes('background');
    await appGoes('active');
    expect(covered()).toBe(false);
    // Paired again, in the same run: the code pairs at once.
    fireEvent.press(screen.getByText(strings.pair.pasteTab));
    fireEvent.changeText(screen.getByTestId('pair-text'), 'osp1.offer');
    await act(async () => {
      fireEvent.press(screen.getByText(strings.pair.useCode));
    });
    await flush();
    expect(fake.calls).toContain('pair');
    expect(covered()).toBe(false);
    // The default timeout (5 minutes) again: a short leave does not lock.
    await appGoes('background');
    jest.setSystemTime(Date.now() + 10_000);
    await appGoes('active');
    expect(covered()).toBe(false);
  });

  it('the Terminal actions sheet and its Close question close when the app locks', async () => {
    const fake = await startUnlocked({ afterS: 0, url: '/terminal/key-h/t1' });
    fireEvent.press(screen.getByTestId('terminal-actions'));
    fireEvent.press(screen.getByTestId('close-terminal'));
    expect(screen.getByTestId('close-confirm')).toBeTruthy();
    await appGoes('background');
    await appGoes('active');
    expect(covered()).toBe(true);
    // Nothing of it survives: no text, nothing for accessibility, even hidden.
    expect(screen.queryByTestId('close-confirm', hidden)).toBeNull();
    expect(screen.queryByTestId('terminal-actions-sheet', hidden)).toBeNull();
    expect(screen.queryByText(strings.terminalActions.closeConfirmBody('Claude Code', 'h'), hidden)).toBeNull();
    await answer({ success: true });
    expect(screen.queryByTestId('terminal-actions-sheet')).toBeNull();
    expect(fake.calls.filter((c) => c.startsWith('close:'))).toEqual([]);
    // The fence was freed: the sheet works again.
    fireEvent.press(screen.getByTestId('terminal-actions'));
    fireEvent.press(screen.getByTestId('close-terminal'));
    fireEvent.press(screen.getByTestId('close-confirm-ok'));
    await flush();
    expect(fake.calls.filter((c) => c.startsWith('close:'))).toEqual(['close:key-h:t1']);
  });

  it('Projects clear when locked and old presses and loads do not affect the unlocked list', async () => {
    const fake = await startUnlocked({ afterS: 0 });
    const projectChoice = { path: '/p/web', name: 'web', lastActive: '', agents: ['claude'] };
    fake.projects.set('key-h', [projectChoice]);
    act(() => router.push('/projects'));
    await flush();
    let releaseOld!: (list: ProjectChoice[]) => void;
    const list = jest.spyOn(fake as RingClient, 'listProjects').mockImplementationOnce(() => new Promise(resolve => { releaseOld = resolve; }));
    act(() => fake.emit(snap(hosts().map(h => ({ ...h, sessionEpoch: 2 })))));
    await flush();
    expect(screen.getByTestId('projects-projects-loading-h')).toBeTruthy();
    type Node = { props: { onPress?: unknown }; parent: Node | null };
    const handler = (id: string) => {
      let node: Node | null = screen.getByTestId(id) as unknown as Node;
      while (node && typeof node.props.onPress !== 'function') {
        node = node.parent;
      }
      return node!.props.onPress as () => void;
    };
    const star = handler('projects-star-h-web');
    const project = handler('projects-project-h-web');
    await appGoes('background');
    await appGoes('active');
    expect(covered()).toBe(true);
    expect(screen.queryByTestId('projects-project-h-web', hidden)).toBeNull();
    expect(screen.queryByText('web', hidden)).toBeNull();
    act(() => star());
    act(() => project());
    await flush();
    expect(fake.calls.filter((c) => c.startsWith('setFavourite:'))).toEqual([]);
    expect(list.mock.calls[0][1]?.aborted).toBe(true);
    fake.holdProjects = true;
    await answer({ success: true });
    expect(screen).toHavePathname('/projects');
    await act(async () => releaseOld([{ ...projectChoice, name: 'old' }]));
    expect(screen.queryByTestId('projects-project-h-old')).toBeNull();
    expect(screen.queryByTestId('projects-project-h-web')).toBeNull();
    await act(async () => fake.releaseProjects('key-h'));
    expect(screen.getByTestId('projects-project-h-web')).toBeTruthy();
  });

  it('a held Project resume that times out while locked cannot retry even through a queued press', async () => {
    const fake = await startUnlocked({ afterS: 0 });
    const path = '/home/dev/p';
    fake.pastSessions.set(`key-h:${path}`, [
      { id: 's1', agent: 'claude', title: 'past chat', modifiedMs: 1, messageCount: 1 },
    ]);
    fake.resumeResult = 'hold';
    act(() => router.push(projectRoute('key-h', path, 'p')));
    await flush();
    const row = screen.getByTestId('past-row-s1');
    let target: typeof row | null = row;
    while (target && typeof target.props.onPress !== 'function') target = target.parent;
    const queuedPress = target!.props.onPress as () => void;
    fireEvent.press(row);
    await flush();
    expect(screen.getByTestId('past-resuming-s1')).toBeTruthy();

    await appGoes('background');
    await appGoes('active');
    expect(covered()).toBe(true);
    await act(async () => fake.releaseResume({ failure: { kind: 'indeterminate', reason: 'timeout' } }));
    expect(screen.queryByTestId('past-row-s1', hidden)).toBeNull();
    expect(screen.queryByTestId('past-error', hidden)).toBeNull();
    await answer({ success: true });
    expect(screen).toHavePathname('/project/key-h');
    expect(screen.getByTestId('past-error').props.children).toBe(strings.pastSessions.error.indeterminate);
    expect(screen.getByTestId('past-row-s1').props.accessibilityState.disabled).toBe(true);
    act(() => queuedPress());
    await flush();
    expect(fake.calls.filter(c => c.startsWith('resumeSession:'))).toHaveLength(1);
  });

  it('a delayed press of the actions button opens nothing over the cover', async () => {
    await startUnlocked({ afterS: 0, url: '/terminal/key-h/t1' });
    // The press handler as rendered before the lock (a press queued then, delivered after).
    type Node = { props: { onPress?: unknown }; parent: Node | null };
    let node: Node | null = screen.getByTestId('terminal-actions') as unknown as Node;
    while (node && typeof node.props.onPress !== 'function') {
      node = node.parent;
    }
    const press = node!.props.onPress as () => void;
    await appGoes('background');
    await appGoes('active');
    expect(covered()).toBe(true);
    act(() => press());
    expect(screen.queryByTestId('terminal-actions-sheet', hidden)).toBeNull();
    expect(screen.queryByTestId('close-confirm', hidden)).toBeNull();
    expect(screen.queryByText(strings.terminalActions.skipPermissions, hidden)).toBeNull();
    // Unlocked, the sheet did not pop up by itself.
    await answer({ success: true });
    expect(screen.queryByTestId('terminal-actions-sheet')).toBeNull();
  });

  it('the prompt card is not kept under the cover, and a press delivered after the lock sends nothing', async () => {
    const prompt = { id: 7, text: 'Do you want to proceed?', options: ['Yes', 'No'] };
    const fake = await startUnlocked({
      afterS: 0,
      url: '/terminal/key-h/t1',
      terminal: { agentStatus: 'needs-you', prompt },
    });
    expect(screen.getByTestId('prompt-card')).toBeTruthy();
    // The press handler as rendered before the lock (a press queued then, delivered after).
    type Node = { props: { onPress?: unknown }; parent: Node | null };
    let node: Node | null = screen.getByTestId('prompt-option-0') as unknown as Node;
    while (node && typeof node.props.onPress !== 'function') {
      node = node.parent;
    }
    const press = node!.props.onPress as () => void;
    await appGoes('background');
    await appGoes('active');
    expect(covered()).toBe(true);
    // Nothing of the agent's prompt under the cover, not even for accessibility.
    expect(screen.queryByTestId('prompt-card', hidden)).toBeNull();
    expect(screen.queryByText(prompt.text, hidden)).toBeNull();
    act(() => press());
    await flush();
    expect(fake.calls.filter((c) => c.startsWith('answerPrompt'))).toEqual([]);
    await answer({ success: true });
    fireEvent.press(screen.getByTestId('prompt-option-1'));
    await flush();
    expect(fake.calls.filter((c) => c.startsWith('answerPrompt'))).toEqual(['answerPrompt:key-h:t1:7:1:1']);
  });

  it('a locked deep link to an unread finished Terminal marks it read only after unlock', async () => {
    const fake = start({ url: '/terminal/key-h/t1', terminal: { unread: true, agentStatus: 'finished', statusAtMs: 500 } });
    await flush();
    expect(covered()).toBe(true);
    expect(fake.calls.filter((c) => c.startsWith('markRead:'))).toEqual([]);
    await answer({ success: true });
    expect(covered()).toBe(false);
    expect(fake.calls.filter((c) => c.startsWith('markRead:'))).toEqual(['markRead:key-h:t1:500']);
  });

  it('a turn that finishes under the cover is marked read only after unlock', async () => {
    const fake = await startUnlocked({ afterS: 0, url: '/terminal/key-h/t1' });
    await appGoes('background');
    await appGoes('active');
    expect(covered()).toBe(true);
    act(() => fake.emit(snap(hosts({ unread: true, agentStatus: 'finished', statusAtMs: 900 }))));
    await flush();
    expect(fake.calls.filter((c) => c.startsWith('markRead:'))).toEqual([]);
    await answer({ success: true });
    expect(fake.calls.filter((c) => c.startsWith('markRead:'))).toEqual(['markRead:key-h:t1:900']);
  });
});

