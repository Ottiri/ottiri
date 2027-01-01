import { Stack, router } from 'expo-router';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import * as LocalAuthentication from 'expo-local-authentication';
import { AppState, StyleSheet, Text, type AppStateStatus } from 'react-native';
import TerminalScreen from '../app/terminal/[host]/[id]';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Host, Terminal } from '../ring/types';
import { AUTH_HOLD_MAX_MS, RESUME_GRACE_MS, authInProgress } from '../security/biometric';
import { strings } from '../strings';
import { RELAUNCH_WINDOW_MS, SETTLE_MS } from '../ui/TerminalActions';
import { featuresWithout, host, snap, terminal } from '../../test/fixtures';

jest.mock('expo-local-authentication', () => ({
  SecurityLevel: { NONE: 0, SECRET: 1, BIOMETRIC_WEAK: 2, BIOMETRIC_STRONG: 3 },
  hasHardwareAsync: jest.fn(),
  getEnrolledLevelAsync: jest.fn(),
  authenticateAsync: jest.fn(),
}));

const la = LocalAuthentication as jest.Mocked<typeof LocalAuthentication>;
type LocalAuthenticationResultLike = LocalAuthentication.LocalAuthenticationResult;

/** Authentication prompts still open, oldest first. */
let prompts: ((r: LocalAuthenticationResultLike) => void)[] = [];
let appState: ((s: AppStateStatus) => void)[] = [];

beforeEach(() => {
  prompts = [];
  appState = [];
  jest.clearAllMocks();
  la.getEnrolledLevelAsync.mockResolvedValue(1);
  la.authenticateAsync.mockImplementation(
    () => new Promise<LocalAuthenticationResultLike>((resolve) => prompts.push(resolve)) as never,
  );
  jest.spyOn(AppState, 'addEventListener').mockImplementation((_type, h) => {
    appState.push(h as (s: AppStateStatus) => void);
    return { remove: jest.fn() } as unknown as ReturnType<typeof AppState.addEventListener>;
  });
});

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };

function hosts(t: Partial<Terminal> = {}, over: Partial<Host> = {}): Host[] {
  return [host('h', online, ready, [terminal('t1', { hasSession: true, ...t })], { sessionEpoch: 1, listRevision: 1, syncedAtMs: Date.now(), ...over })];
}

function start(hs: Host[]) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(snap(hs));
  renderRouter(
    {
      _layout: () => (
        <RingProvider client={fake}>
          <Stack />
        </RingProvider>
      ),
      'terminal/[host]/[id]': TerminalScreen,
      inbox: () => <Text>inbox screen</Text>,
    },
    { initialUrl: '/terminal/key-h/t1' },
  );
  return fake;
}

const relaunches = (fake: FakeRingClient) => fake.calls.filter((c) => c.startsWith('relaunch:'));

function openSheet() {
  fireEvent.press(screen.getByTestId('terminal-actions'));
}

function toggle(value: boolean) {
  fireEvent(screen.getByTestId('skip-switch'), 'valueChange', value);
}

/** Lets pending promise steps run (the router's tests run on fake timers). */
async function flush() {
  await act(async () => {
    for (let i = 0; i < 5; i += 1) {
      await Promise.resolve();
    }
  });
}

/** The app's state changes (and RN reports it). */
async function appGoes(s: AppStateStatus) {
  (AppState as { currentState: unknown }).currentState = s;
  await act(async () => {
    [...appState].forEach((h) => h(s));
  });
  await flush();
}

/** Answers the oldest open prompt. */
async function answer(r: LocalAuthenticationResultLike) {
  const p = prompts.shift();
  expect(p).toBeDefined();
  await act(async () => {
    p!(r);
  });
  await flush();
}

const switchValue = () => screen.getByTestId('skip-switch').props.value;
const switchDisabled = () => screen.getByTestId('skip-switch').props.disabled;

describe('Terminal actions', () => {
  it('the Chat View header has the actions button; the badge shows skipped permissions', () => {
    const fake = start(hosts());
    expect(screen.getByTestId('terminal-actions').props.accessibilityLabel).toBe(strings.terminalActions.openA11y);
    expect(screen.queryByTestId('skip-badge')).toBeNull();
    act(() => fake.emit(snap(hosts({ skipPermissions: true }))));
    expect(screen.getByTestId('skip-badge').props.children).toBe(strings.terminalActions.skipBadge);
  });

  it('the centered three-dot header target opens and dismisses without Close, Relaunch or authentication', () => {
    const fake = start(hosts());
    const trigger = screen.getByTestId('terminal-actions');
    expect(trigger.props).toMatchObject({
      accessibilityRole: 'button', accessibilityLabel: strings.terminalActions.openA11y, hitSlop: 8,
    });
    expect(StyleSheet.flatten(trigger.props.style)).toMatchObject({
      minHeight: 48, flexDirection: 'row', alignItems: 'center', paddingHorizontal: 10, paddingVertical: 12,
    });
    const dots = trigger.findAll((node) => node !== trigger && node.type === trigger.type);
    expect(dots).toHaveLength(3);
    for (const dot of dots) {
      expect(StyleSheet.flatten(dot.props.style)).toMatchObject({ width: 5, height: 5, borderRadius: 3 });
    }
    const calls = [...fake.calls];
    openSheet();
    expect(screen.getByTestId('terminal-actions-sheet')).toBeTruthy();
    fireEvent.press(screen.getByTestId('terminal-actions-dismiss'));
    expect(screen.queryByTestId('terminal-actions-sheet')).toBeNull();
    expect(fake.calls).toEqual(calls);
    expect(la.authenticateAsync).not.toHaveBeenCalled();
  });

  it('the prompt comes before any Relaunch; confirmed sends the chosen value', async () => {
    const fake = start(hosts());
    openSheet();
    expect(switchValue()).toBe(false);
    toggle(true);
    await flush();
    expect(la.authenticateAsync).toHaveBeenCalledTimes(1);
    expect(la.authenticateAsync.mock.calls[0][0]?.promptMessage).toBe(strings.biometric.promptOn);
    expect(relaunches(fake)).toEqual([]);
    expect(switchDisabled()).toBe(true);
    await answer({ success: true });
    expect(relaunches(fake)).toEqual(['relaunch:key-h:t1:true']);
    // The switch keeps the new value until the list agrees.
    expect(switchValue()).toBe(true);
    expect(screen.getByTestId('terminal-actions-progress').props.children).toBe(strings.terminalActions.relaunching);
    // A newer list that does not agree yet (sent before the Relaunch finished) keeps it.
    act(() => fake.emit(snap(hosts({}, { listRevision: 2 }))));
    expect(switchDisabled()).toBe(true);
    act(() => fake.emit(snap(hosts({ skipPermissions: true }, { listRevision: 3 }))));
    expect(screen.queryByTestId('terminal-actions-progress')).toBeNull();
    expect(switchValue()).toBe(true);
    expect(switchDisabled()).toBe(false);
    // Off again: a fresh prompt.
    toggle(false);
    await flush();
    expect(la.authenticateAsync).toHaveBeenCalledTimes(2);
    expect(la.authenticateAsync.mock.calls[1][0]?.promptMessage).toBe(strings.biometric.promptOff);
    await answer({ success: true });
    expect(relaunches(fake)).toEqual(['relaunch:key-h:t1:true', 'relaunch:key-h:t1:false']);
  });

  it('cancelled, failed or unavailable sends nothing and the switch goes back', async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    await flush();
    await answer({ success: false, error: 'user_cancel' });
    expect(switchValue()).toBe(false);
    expect(screen.queryByTestId('terminal-actions-message')).toBeNull();
    toggle(true);
    await flush();
    await answer({ success: false, error: 'lockout' });
    expect(switchValue()).toBe(false);
    expect(screen.getByTestId('terminal-actions-message').props.children).toBe(strings.biometric.failed);
    la.getEnrolledLevelAsync.mockResolvedValue(0);
    toggle(true);
    await flush();
    expect(screen.getByTestId('terminal-actions-message').props.children).toBe(strings.biometric.unavailable);
    expect(switchValue()).toBe(false);
    expect(la.authenticateAsync).toHaveBeenCalledTimes(2);
    expect(relaunches(fake)).toEqual([]);
  });

  it('a double tap prompts once and sends once', async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    toggle(true);
    toggle(false);
    await flush();
    expect(la.authenticateAsync).toHaveBeenCalledTimes(1);
    await answer({ success: true });
    expect(relaunches(fake)).toEqual(['relaunch:key-h:t1:true']);
  });

  it('dismissing the sheet during the prompt sends nothing', async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    await flush();
    fireEvent.press(screen.getByTestId('terminal-actions-dismiss'));
    await answer({ success: true });
    expect(relaunches(fake)).toEqual([]);
    // Reopened, the next change prompts again and works.
    openSheet();
    expect(switchValue()).toBe(false);
    toggle(true);
    await flush();
    await answer({ success: true });
    expect(relaunches(fake)).toEqual(['relaunch:key-h:t1:true']);
  });

  it("the prompt's own pause (Android's PIN screen) neither drops the confirmation nor disconnects", async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    await flush();
    await appGoes('background');
    await appGoes('active');
    await answer({ success: true });
    expect(relaunches(fake)).toEqual(['relaunch:key-h:t1:true']);
    expect(fake.calls).not.toContain('disconnect');
  });

  it('the result can come before the app is active again (within the grace)', async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    await flush();
    await appGoes('background');
    await answer({ success: true });
    expect(relaunches(fake)).toEqual([]);
    await appGoes('active');
    expect(relaunches(fake)).toEqual(['relaunch:key-h:t1:true']);
    expect(fake.calls).not.toContain('disconnect');
  });

  it("the prompt's pause, then cancel: nothing is sent and the connection stays", async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    await flush();
    await appGoes('background');
    await appGoes('active');
    await answer({ success: false, error: 'user_cancel' });
    expect(relaunches(fake)).toEqual([]);
    expect(fake.calls).not.toContain('disconnect');
    expect(switchValue()).toBe(false);
  });

  it('really leaving the app during the prompt drops it and disconnects once it settles', async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    await flush();
    await appGoes('background');
    // Held while the prompt is up.
    expect(fake.calls).not.toContain('disconnect');
    await answer({ success: true });
    // Still away after the grace.
    await act(async () => {
      jest.advanceTimersByTime(RESUME_GRACE_MS);
    });
    await flush();
    expect(relaunches(fake)).toEqual([]);
    expect(fake.calls).toContain('disconnect');
  });

  it('leaving the app with no prompt up drops a pending Close and disconnects at once', async () => {
    const fake = start(hosts());
    openSheet();
    fireEvent.press(screen.getByTestId('close-terminal'));
    await appGoes('background');
    expect(fake.calls).toContain('disconnect');
    fireEvent.press(screen.getByTestId('close-confirm-ok'));
    await flush();
    expect(fake.calls.filter((c) => c.startsWith('close:'))).toEqual([]);
  });

  it('a session replaced in the core before the app saw it: nothing is sent', async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    await flush();
    // The core has a new session; no snapshot has shown it yet.
    fake.sessionEpochs.set('key-h', 2);
    await answer({ success: true });
    expect(relaunches(fake)).toEqual([]);
    expect(fake.calls).toContain('relaunch-stale:key-h:t1:true');
    expect(screen.getByTestId('terminal-actions-message').props.children).toBe(strings.terminalActions.notConnected('h'));
    expect(switchValue()).toBe(false);
  });

  it('leaving the screen during the prompt sends nothing', async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    await flush();
    act(() => router.push('/inbox'));
    expect(screen.getByText('inbox screen')).toBeTruthy();
    await answer({ success: true });
    expect(relaunches(fake)).toEqual([]);
  });

  it('a new session during the prompt sends nothing', async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    await flush();
    // Reconnected: the same list, but another session.
    act(() => fake.emit(snap(hosts({}, { sessionEpoch: 2 }))));
    await answer({ success: true });
    expect(relaunches(fake)).toEqual([]);
  });

  it('the Terminal ending during the prompt sends nothing', async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    await flush();
    act(() => fake.emit(snap(hosts({ exitCode: 0 }))));
    await answer({ success: true });
    expect(relaunches(fake)).toEqual([]);
  });

  it('the Terminal leaving the list during the prompt sends nothing', async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    await flush();
    act(() => fake.emit(snap([host('h', online, ready, [], { sessionEpoch: 1 })])));
    await answer({ success: true });
    expect(relaunches(fake)).toEqual([]);
  });

  it('a stale list during the prompt sends nothing', async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    await flush();
    act(() => fake.emit(snap(hosts({}, { stale: true, session: { kind: 'opening' } }))));
    act(() => fake.emit(snap(hosts())));
    await answer({ success: true });
    expect(relaunches(fake)).toEqual([]);
  });

  it('the switch is off where a Relaunch cannot work', () => {
    const cases: [Host[], string][] = [
      [hosts({ agent: 'codex', hasSession: false }), strings.terminalActions.needsSession],
      [hosts({}, { features: featuresWithout('relaunch') }), strings.terminalActions.oldDaemon('h')],
      [hosts({}, { session: { kind: 'opening' } }), strings.terminalActions.notConnected('h')],
      [hosts({}, { stale: true }), strings.terminalActions.notConnected('h')],
      [hosts({ exitCode: 0 }), strings.terminalActions.ended],
    ];
    for (const [hs, note] of cases) {
      const fake = start(hs);
      openSheet();
      expect(switchDisabled()).toBe(true);
      expect(screen.getByTestId('terminal-actions-note').props.children).toBe(note);
      toggle(true);
      expect(la.authenticateAsync).not.toHaveBeenCalled();
      expect(relaunches(fake)).toEqual([]);
      screen.unmount();
    }
  });

  it('an unknown outcome invites no retry: the next list shows the value', async () => {
    const fake = start(hosts());
    fake.relaunchResult = { failure: { kind: 'indeterminate', reason: 'timeout' } };
    openSheet();
    toggle(true);
    await flush();
    await answer({ success: true });
    expect(screen.queryByTestId('terminal-actions-message')).toBeNull();
    expect(screen.getByTestId('terminal-actions-progress').props.children).toBe(strings.terminalActions.relaunching);
    expect(switchDisabled()).toBe(true);
    // Time alone settles nothing: it says the outcome is unknown and keeps waiting.
    await act(async () => {
      jest.advanceTimersByTime(SETTLE_MS + 1000);
    });
    expect(screen.getByTestId('terminal-actions-unknown').props.children).toBe(strings.terminalActions.unknownOutcome);
    expect(switchDisabled()).toBe(true);
    expect(switchValue()).toBe(true);
    // Neither does a snapshot without a newer list (another Host's change, say).
    act(() => fake.emit(snap(hosts({ agentStatus: 'needs-you' }))));
    expect(switchDisabled()).toBe(true);
    // Nor a newer list that disagrees, received within the Relaunch window: it may
    // predate the Relaunch.
    act(() => fake.emit(snap(hosts({ skipPermissions: false }, { listRevision: 2 }))));
    expect(switchDisabled()).toBe(true);
    // A list received after the window does: the Relaunch did not happen after all.
    await act(async () => {
      jest.advanceTimersByTime(RELAUNCH_WINDOW_MS);
    });
    expect(switchDisabled()).toBe(true);
    act(() => fake.emit(snap(hosts({ skipPermissions: false }, { listRevision: 3 }))));
    expect(screen.queryByTestId('terminal-actions-progress')).toBeNull();
    expect(screen.queryByTestId('terminal-actions-unknown')).toBeNull();
    expect(switchValue()).toBe(false);
    expect(switchDisabled()).toBe(false);
  });

  it('a disagreeing list during the request, then no answer: locked until a list agrees', async () => {
    const fake = start(hosts());
    fake.relaunchResult = 'hold';
    openSheet();
    toggle(true);
    await flush();
    await answer({ success: true });
    expect(relaunches(fake)).toEqual(['relaunch:key-h:t1:true']);
    // A list while the request is held (from before the Relaunch took effect).
    act(() => fake.emit(snap(hosts({ skipPermissions: false }, { listRevision: 2 }))));
    await act(async () => fake.releaseRelaunch({ failure: { kind: 'indeterminate', reason: 'timeout' } }));
    await flush();
    expect(switchDisabled()).toBe(true);
    expect(switchValue()).toBe(true);
    act(() => fake.emit(snap(hosts({ skipPermissions: false, agentStatus: 'needs-you' }, { listRevision: 3 }))));
    expect(switchDisabled()).toBe(true);
    // The Relaunch took effect: a list shows it.
    act(() => fake.emit(snap(hosts({ skipPermissions: true }, { listRevision: 4 }))));
    expect(switchDisabled()).toBe(false);
    expect(switchValue()).toBe(true);
  });

  it('an answered Relaunch settles on a list received after the answer, or after the window', async () => {
    const fake = start(hosts());
    fake.relaunchResult = 'hold';
    openSheet();
    toggle(true);
    await flush();
    await answer({ success: true });
    // An agreeing list before the answer is not "after the answer"; it still shows the value.
    await act(async () => fake.releaseRelaunch(true));
    await flush();
    act(() => fake.emit(snap(hosts({ skipPermissions: false }, { listRevision: 2 }))));
    expect(switchDisabled()).toBe(true);
    await act(async () => {
      jest.advanceTimersByTime(RELAUNCH_WINDOW_MS);
    });
    act(() => fake.emit(snap(hosts({ skipPermissions: false }, { listRevision: 3 }))));
    expect(switchDisabled()).toBe(false);
    expect(switchValue()).toBe(false);
  });

  it('a prompt that never answers holds the app for a bounded time only', async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    await flush();
    await appGoes('background');
    expect(authInProgress()).toBe(true);
    expect(fake.calls).not.toContain('disconnect');
    await act(async () => {
      jest.advanceTimersByTime(AUTH_HOLD_MAX_MS);
    });
    await flush();
    expect(authInProgress()).toBe(false);
    expect(fake.calls).toContain('disconnect');
    // A late success is ignored.
    await appGoes('active');
    await answer({ success: true });
    expect(relaunches(fake)).toEqual([]);
    expect(switchValue()).toBe(false);
  });

  it('leaving the screen during the prompt ends its hold', async () => {
    const fake = start(hosts());
    openSheet();
    toggle(true);
    await flush();
    expect(authInProgress()).toBe(true);
    act(() => router.replace('/inbox'));
    await flush();
    expect(authInProgress()).toBe(false);
    // A background now is a background.
    await appGoes('background');
    expect(fake.calls).toContain('disconnect');
    await appGoes('active');
    await answer({ success: true });
    expect(relaunches(fake)).toEqual([]);
  });

  it('a refusal is shown', async () => {
    const fake = start(hosts());
    fake.relaunchResult = {
      failure: { kind: 'daemon', message: 'already relaunching', forbidden: false, indeterminate: false },
    };
    openSheet();
    toggle(true);
    await flush();
    await answer({ success: true });
    expect(screen.getByTestId('terminal-actions-message').props.children).toBe(
      strings.terminalActions.relaunchFailed('already relaunching'),
    );
    expect(switchValue()).toBe(false);
  });

  it('Close asks first (in the sheet); Cancel does nothing, Close closes and goes to the Inbox', async () => {
    const fake = start(hosts());
    openSheet();
    expect(screen.getByText(strings.terminalActions.close)).toBeTruthy();
    fireEvent.press(screen.getByTestId('close-terminal'));
    expect(screen.getByTestId('close-confirm')).toBeTruthy();
    expect(screen.getAllByText(strings.terminalActions.cancel)).toHaveLength(1);
    expect(screen.queryByTestId('terminal-actions-dismiss')).toBeNull();
    expect(screen.getByText(strings.terminalActions.closeConfirmTitle)).toBeTruthy();
    expect(screen.getByText(strings.terminalActions.closeConfirmBody('Claude Code', 'h'))).toBeTruthy();
    fireEvent.press(screen.getByTestId('close-confirm-cancel'));
    expect(screen.queryByTestId('close-confirm')).toBeNull();
    expect(fake.calls.filter((c) => c.startsWith('close:'))).toEqual([]);
    fireEvent.press(screen.getByTestId('close-terminal'));
    fireEvent.press(screen.getByTestId('close-confirm-ok'));
    await flush();
    expect(fake.calls.filter((c) => c.startsWith('close:'))).toEqual(['close:key-h:t1']);
    expect(screen.getByText('inbox screen')).toBeTruthy();
  });

  it('moves a Terminal to a Project: the suggested one is always there, also when it was deleted', async () => {
    const suggestedProject = { id: 'git:x/api', name: 'api' };
    const fake = start(hosts({ projectName: undefined, suggestedProject }));
    openSheet();
    expect(screen.getByTestId('move-current').props.children).toBe(strings.project.none);
    fireEvent.press(screen.getByTestId('move-open'));
    expect(screen.getByTestId('pick-none').props.accessibilityState.selected).toBe(true);
    fake.failProject = { kind: 'host-offline' };
    await act(async () => { fireEvent.press(screen.getByTestId('pick-git:x/api')); });
    expect(screen.getByTestId('project-error').props.children).toBe(strings.project.offline('h'));
    await act(async () => { fireEvent.press(screen.getByTestId('pick-git:x/api')); });
    expect(screen.queryByTestId('terminal-actions-sheet')).toBeNull();
    openSheet();
    fireEvent.press(screen.getByTestId('move-open'));
    fireEvent.press(screen.getByTestId('pick-new'));
    fireEvent.changeText(screen.getByTestId('project-name-input'), 'Launch');
    await act(async () => { fireEvent.press(screen.getByTestId('project-name-save')); });
    expect(fake.calls.filter((c) => /^(move|createProject)/.test(c))).toEqual([
      'move:key-h:t1:git:x/api', 'move:key-h:t1:git:x/api', 'createProject:Launch', 'move:key-h:t1:new-Launch',
    ]);
    // An older computer: said, not offered.
    act(() => fake.emit(snap(hosts({}, { features: featuresWithout('projects') }))));
    openSheet();
    expect(screen.getByTestId('move-open').props.accessibilityState.disabled).toBe(true);
    expect(screen.getByTestId('move-current').props.children).toBe(strings.project.oldHost('h'));
  });

  it('gives the agent a role, or none, with one tap; only where the computer knows roles', async () => {
    const roles = [{ id: 'programmer', name: 'Programmer', purpose: 'You build.' }, { id: 'x1', name: 'Tester', purpose: '' }];
    const fake = start(hosts({ role: 'x1', roleName: 'Tester' }));
    act(() => fake.emit(snap(hosts({ role: 'x1', roleName: 'Tester' }), { roles })));
    openSheet();
    expect(screen.getByTestId('role-current').props.children).toBe('Tester');
    fireEvent.press(screen.getByTestId('role-open'));
    const chosen = ['none', 'programmer', 'x1'].map((id) => screen.getByTestId(`pick-${id}`).props.accessibilityState.selected);
    expect(chosen).toEqual([false, false, true]);
    fake.failProject = { kind: 'host-offline' };
    await act(async () => { fireEvent.press(screen.getByTestId('pick-programmer')); });
    expect(screen.getByTestId('project-error').props.children).toBe(strings.project.offline('h'));
    await act(async () => { fireEvent.press(screen.getByTestId('pick-programmer')); });
    expect(screen.queryByTestId('terminal-actions-sheet')).toBeNull();
    openSheet();
    fireEvent.press(screen.getByTestId('role-open'));
    await act(async () => { fireEvent.press(screen.getByTestId('pick-none')); });
    expect(fake.calls.filter((c) => c.startsWith('role:'))).toEqual(['role:key-h:t1:programmer', 'role:key-h:t1:programmer', 'role:key-h:t1:']);
    openSheet();
    act(() => fake.emit(snap(hosts({}, { session: { kind: 'offline' } }), { roles })));
    expect(screen.getByTestId('role-open').props.accessibilityState.disabled).toBe(true);
    act(() => fake.emit(snap(hosts({}, { features: featuresWithout('roles') }), { roles })));
    expect(screen.queryByTestId('role-open')).toBeNull();
  });

  it('offers the project manager only in a project, on a computer that knows it', () => {
    const roles = [{ id: 'manager', name: 'Project manager', purpose: 'You run this project.' }];
    const projects = [{ id: 'one', name: 'One', changeable: true, parts: [] }];
    const features = { ...featuresWithout(), manager: true };
    const offered = (h: ReturnType<typeof hosts>) => {
      const fake = start(h);
      act(() => fake.emit(snap(h, { roles, projects })));
      openSheet();
      fireEvent.press(screen.getByTestId('role-open'));
      const it = screen.queryByTestId('pick-manager');
      const said = it?.props.accessibilityLabel;
      screen.unmount();
      return said;
    };
    expect(offered(hosts({ project: 'one' }, { features }))).toContain(strings.role.managerNeeds);
    expect(offered(hosts({}, { features }))).toBeUndefined();
    expect(offered(hosts({ project: 'one' }))).toBeUndefined();
  });

  it('a persistent Terminal, running or ended, closes only after its own confirmation', async () => {
    for (const exitCode of [undefined, 0]) {
      const features = { ...featuresWithout(), persistent: true };
      const fake = start(hosts({ exitCode }, { features }));
      openSheet();
      fireEvent(screen.getByTestId('persistent-switch'), 'valueChange', true);
      await flush();
      expect(fake.calls).toContain('persist:key-h:t1:true');
      if (exitCode === undefined) {
        // It is marked, here or elsewhere, while the usual question is open.
        fireEvent.press(screen.getByTestId('close-terminal'));
      }
      await act(async () => fake.emit(snap(hosts({ exitCode, persistent: true }, { features }))));
      if (exitCode !== undefined) {
        fireEvent.press(screen.getByTestId('close-terminal'));
      }
      expect(screen.getByText(strings.terminalActions.persistentTitle(exitCode !== undefined))).toBeTruthy();
      fireEvent.press(screen.getByTestId('close-confirm-ok'));
      await flush();
      expect(fake.calls.filter((c) => /^close(-persistent)?:/.test(c))).toEqual([]);
      // A tick that was given up does not count for the next question.
      fireEvent(screen.getByTestId('close-persistent-sure'), 'valueChange', true);
      fireEvent.press(screen.getByTestId('close-confirm-cancel'));
      fireEvent.press(screen.getByTestId('close-terminal'));
      fireEvent.press(screen.getByTestId('close-confirm-ok'));
      await flush();
      expect(fake.calls.filter((c) => /^close(-persistent)?:/.test(c))).toEqual([]);
      fireEvent(screen.getByTestId('close-persistent-sure'), 'valueChange', true);
      fireEvent.press(screen.getByTestId('close-confirm-ok'));
      await flush();
      expect(fake.calls.filter((c) => /^close(-persistent)?:/.test(c))).toEqual(['close-persistent:key-h:t1']);
      screen.unmount();
    }
  });

  it('a failed Close is shown and stays on the screen', async () => {
    const fake = start(hosts());
    fake.closeResult = { failure: { kind: 'host-offline' } };
    openSheet();
    fireEvent.press(screen.getByTestId('close-terminal'));
    fireEvent.press(screen.getByTestId('close-confirm-ok'));
    await flush();
    expect(screen.getByTestId('terminal-actions-message').props.children).toBe(strings.newChat.error.offline('h'));
    expect(screen.queryByText('inbox screen')).toBeNull();
  });

  it('an ended Terminal shows Remove, which needs no confirmation', async () => {
    const fake = start(hosts({ exitCode: 0 }));
    openSheet();
    expect(screen.getByText(strings.terminalActions.remove)).toBeTruthy();
    fireEvent.press(screen.getByTestId('close-terminal'));
    await flush();
    expect(screen.queryByTestId('close-confirm')).toBeNull();
    expect(fake.calls.filter((c) => c.startsWith('close:'))).toEqual(['close:key-h:t1']);
  });
});
