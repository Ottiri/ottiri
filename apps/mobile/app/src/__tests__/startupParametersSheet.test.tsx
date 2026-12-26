// The Startup Parameters panel in the Terminal actions sheet: a fresh
// confirmation for every Apply, one fence with the skip switch, nothing sent when the
// confirmation is void, refusals in the panel, and the progress until a list shows the set.
import { Stack, router } from 'expo-router';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import * as LocalAuthentication from 'expo-local-authentication';
import { AppState, Platform, Text, type AppStateStatus } from 'react-native';
import TerminalScreen from '../app/terminal/[host]/[id]';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Host, Terminal } from '../ring/types';
import { strings } from '../strings';
import { RELAUNCH_WINDOW_MS, SETTLE_MS, TerminalActions } from '../ui/TerminalActions';
import { host, snap, terminal } from '../../test/fixtures';

jest.mock('expo-local-authentication', () => ({
  SecurityLevel: { NONE: 0, SECRET: 1, BIOMETRIC_WEAK: 2, BIOMETRIC_STRONG: 3 },
  hasHardwareAsync: jest.fn(),
  getEnrolledLevelAsync: jest.fn(),
  authenticateAsync: jest.fn(),
}));

let mockLocked = false;
jest.mock('../security/AppLockProvider', () => ({
  useAppLock: () => ({ locked: mockLocked, isLocked: () => mockLocked }),
}));

const la = LocalAuthentication as jest.Mocked<typeof LocalAuthentication>;
type Result = LocalAuthentication.LocalAuthenticationResult;

let prompts: ((r: Result) => void)[] = [];
let appState: ((s: AppStateStatus) => void)[] = [];

beforeEach(() => {
  prompts = [];
  appState = [];
  mockLocked = false;
  (AppState as { currentState: unknown }).currentState = 'active';
  jest.clearAllMocks();
  la.getEnrolledLevelAsync.mockResolvedValue(1);
  la.authenticateAsync.mockImplementation(() => new Promise<Result>((resolve) => prompts.push(resolve)) as never);
  jest.spyOn(AppState, 'addEventListener').mockImplementation((_type, h) => {
    appState.push(h as (s: AppStateStatus) => void);
    return { remove: jest.fn() } as unknown as ReturnType<typeof AppState.addEventListener>;
  });
});

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };

function hosts(t: Partial<Terminal> = {}, over: Partial<Host> = {}): Host[] {
  return [
    host('h', online, ready, [terminal('t1', { hasSession: true, sessionId: 's1', agentStatus: 'finished', ...t })], {
      sessionEpoch: 1,
      listRevision: 1,
      syncedAtMs: Date.now(),
      ...over,
    }),
  ];
}

function start(hs: Host[], offered: Record<string, string[]> = {}, initialUrl = '/terminal/key-h/t1') {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(snap(hs, { offeredParameters: offered }));
  renderRouter(
    {
      _layout: () => (
        <RingProvider client={fake}>
          <Stack />
        </RingProvider>
      ),
      'terminal/[host]/[id]': TerminalScreen,
      inbox: () => <Text>inbox screen</Text>,
      probe: () => <TerminalActions hostKey="key-h" terminalId="t1" />,
    },
    { initialUrl },
  );
  return fake;
}

/** A new snapshot, keeping the offered lists the fake has now. */
function emit(fake: FakeRingClient, hs: Host[]) {
  act(() => fake.emit(snap(hs, { offeredParameters: fake.snapshot().offeredParameters })));
}

const sent = (fake: FakeRingClient) => fake.calls.filter((c) => c.startsWith('params:') || c.startsWith('relaunch:'));

async function flush() {
  await act(async () => {
    for (let i = 0; i < 6; i += 1) {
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

function openPanel() {
  fireEvent.press(screen.getByTestId('terminal-actions'));
  fireEvent.press(screen.getByTestId('params-open'));
}

const disabled = (id: string) => {
  const n = screen.getByTestId(id);
  return n.props.accessibilityState?.disabled === true || n.props.disabled === true;
};
const checked = (entry: string) => screen.getByTestId(`params-row-${entry}`).props.accessibilityState.checked;
const applyLabel = () => screen.getByTestId('params-apply').findByType(Text).props.children;

function typeAndAdd(text: string) {
  fireEvent.changeText(screen.getByTestId('params-input'), text);
  fireEvent.press(screen.getByTestId('params-add'));
}

/** Types `--model opus`, presses Apply: the prompt is up. */
async function applyTyped(text = '--model opus') {
  typeAndAdd(text);
  fireEvent.press(screen.getByTestId('params-apply'));
  await flush();
}

describe('the parameters row', () => {
  for (const agent of ['claude', 'codex', 'pi']) {
    it(`is there for ${agent}`, () => {
      // Pi has no Chat View: the sheet itself, as the Terminal View shows it.
      start(hosts({ agent }), {}, '/probe');
      fireEvent.press(screen.getByTestId('terminal-actions'));
      expect(disabled('params-open')).toBe(false);
    });
  }

  it('is disabled with the note when not connected', () => {
    start(hosts({}, { stale: true, session: { kind: 'opening' } }));
    fireEvent.press(screen.getByTestId('terminal-actions'));
    expect(disabled('params-open')).toBe(true);
    expect(screen.getByTestId('params-open').props.accessibilityHint).toBe(strings.terminalActions.notConnected('h'));
  });

  it('is disabled without a session', () => {
    start(hosts({ hasSession: false, sessionId: undefined }));
    fireEvent.press(screen.getByTestId('terminal-actions'));
    expect(disabled('params-open')).toBe(true);
    expect(screen.getByTestId('params-open').props.accessibilityHint).toBe(strings.terminalActions.needsSession);
  });

  it('is enabled on an ended Terminal with a session, where the skip switch is not', () => {
    start(hosts({ exitCode: 3 }));
    fireEvent.press(screen.getByTestId('terminal-actions'));
    expect(disabled('params-open')).toBe(false);
    expect(screen.getByTestId('skip-switch').props.disabled).toBe(true);
  });

  it('shows the current list', () => {
    start(hosts({ startupParameters: ['--model opus', '--effort high'] }));
    fireEvent.press(screen.getByTestId('terminal-actions'));
    expect(screen.getByTestId('params-current').props.children).toBe('--model opus --effort high');
  });
});

describe('the panel', () => {
  it('lists offered and spec entries, ticked from the spec; X only on unheld ones', () => {
    start(hosts({ startupParameters: ['--model opus'] }), { claude: ['--effort high', '--model opus'], codex: ['-m o3'] });
    openPanel();
    expect(checked('--model opus')).toBe(true);
    expect(checked('--effort high')).toBe(false);
    expect(screen.queryByTestId('params-row--m o3')).toBeNull();
    expect(screen.getByTestId('params-remove---effort high')).toBeTruthy();
    expect(screen.queryByTestId('params-remove---model opus')).toBeNull();
    expect(screen.getByTestId('params-row---model opus').props.accessibilityHint).toBe(strings.params.popover.held);
  });

  it('empty: says so; typing adds a ticked row; invalid text adds nothing', () => {
    const fake = start(hosts());
    openPanel();
    expect(screen.getByTestId('params-empty')).toBeTruthy();
    expect(screen.getByTestId('params-input').props.placeholder).toBe('--chrome');
    expect(disabled('params-add')).toBe(true);
    typeAndAdd('  --model opus ');
    expect(checked('--model opus')).toBe(true);
    typeAndAdd(`--${'a'.repeat(199)}`);
    expect(screen.getByTestId('params-input-error').props.children).toBe(strings.params.invalid.tooLong);
    typeAndAdd('--a\tb');
    expect(screen.getByTestId('params-input-error').props.children).toBe(strings.params.invalid.control);
    expect(sent(fake)).toEqual([]);
  });

  it('Apply is enabled only while the ticked set differs', () => {
    start(hosts({ startupParameters: ['--a'] }), { claude: ['--a', '--b'] });
    openPanel();
    expect(disabled('params-apply')).toBe(true);
    expect(screen.getByTestId('params-no-changes').props.children).toBe(strings.params.popover.noChanges);
    fireEvent.press(screen.getByTestId('params-row---b'));
    expect(disabled('params-apply')).toBe(false);
    fireEvent.press(screen.getByTestId('params-row---b'));
    expect(disabled('params-apply')).toBe(true);
  });

  it('the label says it interrupts while working, and relaunching during the prompt', async () => {
    const fake = start(hosts({ agentStatus: 'working' }));
    openPanel();
    typeAndAdd('--x');
    expect(applyLabel()).toBe(strings.params.popover.applyInterrupts);
    emit(fake, hosts({ agentStatus: 'finished' }));
    expect(applyLabel()).toBe(strings.params.popover.apply('Claude Code'));
    fireEvent.press(screen.getByTestId('params-apply'));
    await flush();
    expect(applyLabel()).toBe(strings.params.popover.applying('Claude Code'));
  });
});

describe('Apply', () => {
  it('the prompt comes first; confirmed sends exactly the list, never the skip Relaunch', async () => {
    const fake = start(hosts());
    openPanel();
    await applyTyped();
    expect(la.authenticateAsync).toHaveBeenCalledTimes(1);
    expect(la.authenticateAsync.mock.calls[0][0]?.promptMessage).toBe(strings.params.confirm.reason('Claude Code'));
    expect(sent(fake)).toEqual([]);
    await answer({ success: true });
    expect(sent(fake)).toEqual(['params:key-h:t1:["--model opus"]']);
    expect(fake.paramsSessions).toEqual(['s1']);
    // Back to the actions; the typed entry joins the offered list; progress until a list shows it.
    expect(screen.queryByTestId('params-form')).toBeNull();
    expect(fake.calls).toContain('addOffered:claude:["--model opus"]');
    expect(screen.getByTestId('terminal-actions-progress').props.children).toBe(strings.terminalActions.relaunching);
    expect(disabled('params-open')).toBe(true);
    expect(screen.getByTestId('skip-switch').props.disabled).toBe(true);
    emit(fake, hosts({ startupParameters: ['--model opus'] }, { listRevision: 2 }));
    expect(screen.queryByTestId('terminal-actions-progress')).toBeNull();
    expect(disabled('params-open')).toBe(false);
    expect(screen.getByTestId('skip-switch').props.disabled).toBe(false);
  });

  it('a list that shows the set before the answer settles it at once', async () => {
    const fake = start(hosts());
    fake.paramsResult = 'hold';
    openPanel();
    await applyTyped();
    await answer({ success: true });
    emit(fake, hosts({ startupParameters: ['--model opus'] }, { listRevision: 2 }));
    await act(async () => fake.releaseParams(true));
    await flush();
    expect(screen.queryByTestId('terminal-actions-progress')).toBeNull();
  });

  it('a no-op answer needs no wait', async () => {
    const fake = start(hosts());
    fake.paramsResult = false;
    openPanel();
    await applyTyped();
    await answer({ success: true });
    expect(sent(fake)).toHaveLength(1);
    expect(screen.queryByTestId('terminal-actions-progress')).toBeNull();
  });

  it('cancelled, failed, unavailable: nothing sent, the draft and the panel stay', async () => {
    const fake = start(hosts());
    openPanel();
    await applyTyped();
    await answer({ success: false, error: 'user_cancel' });
    expect(screen.getByTestId('params-error').props.children).toBe(strings.params.confirm.cancelled);
    expect(checked('--model opus')).toBe(true);
    // A fresh prompt for every Apply.
    fireEvent.press(screen.getByTestId('params-apply'));
    await flush();
    expect(la.authenticateAsync).toHaveBeenCalledTimes(2);
    await answer({ success: false, error: 'lockout' });
    expect(screen.getByTestId('params-error').props.children).toBe(strings.params.confirm.failed);
    la.getEnrolledLevelAsync.mockResolvedValue(0);
    fireEvent.press(screen.getByTestId('params-apply'));
    await flush();
    expect(screen.getByTestId('params-error').props.children).toBe(strings.params.confirm.unavailable);
    la.getEnrolledLevelAsync.mockResolvedValue(1);
    la.authenticateAsync.mockResolvedValueOnce({ success: false, error: 'not_enrolled' } as never);
    fireEvent.press(screen.getByTestId('params-apply'));
    await flush();
    await flush();
    expect(screen.getByTestId('params-error').props.children).toBe(strings.params.confirm.unavailable);
    expect(sent(fake)).toEqual([]);
    expect(screen.getByTestId('params-form')).toBeTruthy();
  });

  it('a double tap prompts once and sends once; the skip switch waits for the same fence', async () => {
    const fake = start(hosts());
    openPanel();
    typeAndAdd('--x');
    fireEvent.press(screen.getByTestId('params-apply'));
    fireEvent.press(screen.getByTestId('params-apply'));
    await flush();
    expect(la.authenticateAsync).toHaveBeenCalledTimes(1);
    await answer({ success: true });
    expect(sent(fake)).toEqual(['params:key-h:t1:["--x"]']);
  });

  it('the skip switch sends only skipPermissions and is off while an Apply waits for its prompt', async () => {
    const fake = start(hosts({ startupParameters: ['--a'] }));
    fireEvent.press(screen.getByTestId('terminal-actions'));
    fireEvent(screen.getByTestId('skip-switch'), 'valueChange', true);
    await flush();
    await answer({ success: true });
    expect(sent(fake)).toEqual(['relaunch:key-h:t1:true']);
    emit(fake, hosts({ startupParameters: ['--a'], skipPermissions: true }, { listRevision: 2 }));
    fireEvent.press(screen.getByTestId('params-open'));
    expect(checked('--a')).toBe(true);
  });

  for (const [what, act_] of [
    ['dismissing the sheet', async () => fireEvent(screen.getByTestId('terminal-actions-backdrop'), 'press')],
    ['the panel’s Cancel', async () => fireEvent.press(screen.getByTestId('params-cancel'))],
    ['leaving the screen', async () => act(() => router.push('/inbox'))],
    ['a new session', async (fake: FakeRingClient) => emit(fake, hosts({}, { sessionEpoch: 2 }))],
    ['the Terminal leaving the list', async (fake: FakeRingClient) =>
      emit(fake, [host('h', online, ready, [], { sessionEpoch: 1 })])],
    ['a stale list', async (fake: FakeRingClient) => {
      emit(fake, hosts({}, { stale: true, session: { kind: 'opening' } }));
      emit(fake, hosts());
    }],
    ['another agent session', async (fake: FakeRingClient) => emit(fake, hosts({ sessionId: 's2' }))],
  ] as [string, (f: FakeRingClient) => Promise<void>][]) {
    it(`${what} during the prompt sends nothing`, async () => {
      const fake = start(hosts());
      openPanel();
      await applyTyped();
      await act_(fake);
      await flush();
      if (prompts.length > 0) {
        await answer({ success: true });
      }
      expect(sent(fake)).toEqual([]);
    });
  }

  it('the App lock during the prompt sends nothing', async () => {
    const fake = start(hosts());
    openPanel();
    await applyTyped();
    mockLocked = true;
    emit(fake, hosts({}, { listRevision: 2 }));
    await flush();
    if (prompts.length > 0) {
      await answer({ success: true });
    }
    expect(sent(fake)).toEqual([]);
  });

  it('a list that changes the set during the prompt needs a new Apply', async () => {
    const fake = start(hosts());
    openPanel();
    await applyTyped();
    emit(fake, hosts({ startupParameters: ['--effort high'] }, { listRevision: 2 }));
    await answer({ success: true });
    expect(sent(fake)).toEqual([]);
    expect(screen.getByTestId('params-changed').props.children).toBe(strings.params.popover.changedElsewhere);
  });

  it('really leaving the app during the prompt (iOS) voids it and says so', async () => {
    const fake = start(hosts());
    openPanel();
    await applyTyped();
    await appGoes('background');
    await appGoes('active');
    await answer({ success: true });
    expect(sent(fake)).toEqual([]);
    expect(screen.getByTestId('params-error').props.children).toBe(strings.params.confirm.cancelled);
  });

  describe('on Android', () => {
    const os = Platform.OS;
    beforeEach(() => Object.defineProperty(Platform, 'OS', { get: () => 'android', configurable: true }));
    afterEach(() => Object.defineProperty(Platform, 'OS', { get: () => os, configurable: true }));

    it('a system dialog over the app (inactive, then active) keeps the confirmation', async () => {
      const fake = start(hosts());
      openPanel();
      await applyTyped();
      await appGoes('inactive');
      await appGoes('active');
      await answer({ success: true });
      expect(sent(fake)).toEqual(['params:key-h:t1:["--model opus"]']);
    });

    it('Home during the credential fallback, back, then confirmed: voided, says so, nothing sent', async () => {
      const fake = start(hosts());
      openPanel();
      await applyTyped();
      await appGoes('background');
      await appGoes('active');
      await answer({ success: true });
      expect(sent(fake)).toEqual([]);
      expect(screen.getByTestId('params-error').props.children).toBe(strings.params.confirm.cancelled);
      // A second Apply asks again and sends.
      fireEvent.press(screen.getByTestId('params-apply'));
      await flush();
      await answer({ success: true });
      expect(sent(fake)).toEqual(['params:key-h:t1:["--model opus"]']);
    });
  });

  it('a background after the prompt withdraws a request that has not gone out', async () => {
    const fake = start(hosts());
    fake.paramsResult = 'hold';
    openPanel();
    await applyTyped();
    await answer({ success: true });
    expect(sent(fake)).toEqual(['params:key-h:t1:["--model opus"]']);
    await appGoes('background');
    expect(fake.calls.some((c) => c.startsWith('params-cancel:'))).toBe(true);
    // Withdrawn before it went out: no error, no progress.
    expect(screen.queryByTestId('terminal-actions-progress')).toBeNull();
  });

  it('a refusal marks the named row; a credential refusal is panel-level; the panel stays', async () => {
    const fake = start(hosts());
    fake.paramsResult = { failure: { kind: 'parameter-refused', entry: '--resume x', code: 'managed', reason: 'r' } };
    openPanel();
    await applyTyped('--resume x');
    await answer({ success: true });
    expect(screen.getByTestId('params-row-error').props.children).toBe(
      strings.params.refused('Claude Code', strings.params.refusal.managed('--resume x')),
    );
    expect(screen.getByTestId('params-form')).toBeTruthy();
    fake.paramsResult = { failure: { kind: 'parameter-refused', entry: '--api-key …', code: 'secret', reason: 'r' } };
    typeAndAdd('--api-key sk-1');
    fireEvent.press(screen.getByTestId('params-apply'));
    await flush();
    await answer({ success: true });
    const msg = screen.getByTestId('params-error').props.children as string;
    expect(msg).toBe(strings.params.refused('Claude Code', strings.params.refusal.secret('--api-key …')));
    expect(msg).not.toContain('sk-1');
  });

  it('an unknown outcome offers no retry and says so after a while; not durable says so at once', async () => {
    const fake = start(hosts());
    fake.paramsResult = { failure: { kind: 'indeterminate', reason: 'timeout' } };
    openPanel();
    await applyTyped();
    await answer({ success: true });
    expect(screen.queryByTestId('params-form')).toBeNull();
    expect(screen.queryByTestId('params-unknown')).toBeNull();
    await act(async () => {
      jest.advanceTimersByTime(SETTLE_MS);
    });
    expect(screen.getByTestId('params-unknown').props.children).toBe(strings.params.unknownOutcome);
    emit(fake, hosts({ startupParameters: ['--model opus'] }, { listRevision: 2 }));
    expect(screen.queryByTestId('params-unknown')).toBeNull();
  });

  it('not durable says so at once, and a list showing the set does not clear it', async () => {
    const fake = start(hosts());
    fake.paramsResult = { failure: { kind: 'indeterminate', reason: 'not-durable' } };
    openPanel();
    await applyTyped();
    await answer({ success: true });
    expect(screen.getByTestId('params-unknown').props.children).toBe(strings.params.unknownOutcome);
    emit(fake, hosts({ startupParameters: ['--model opus'] }, { listRevision: 2 }));
    expect(screen.queryByTestId('terminal-actions-progress')).toBeNull();
    expect(disabled('params-open')).toBe(false);
    expect(screen.getByTestId('params-unknown').props.children).toBe(strings.params.unknownOutcome);
  });

  it('not durable after the list already showed the set (the Daemon broadcasts first): still says so', async () => {
    const fake = start(hosts());
    fake.paramsResult = 'hold';
    openPanel();
    await applyTyped();
    await answer({ success: true });
    emit(fake, hosts({ startupParameters: ['--model opus'] }, { listRevision: 2 }));
    await act(async () => fake.releaseParams({ failure: { kind: 'indeterminate', reason: 'not-durable' } }));
    await flush();
    expect(screen.queryByTestId('terminal-actions-progress')).toBeNull();
    expect(screen.getByTestId('params-unknown').props.children).toBe(strings.params.unknownOutcome);
  });

  it('a quiet Host: an answered Apply no list confirms stops waiting at the Relaunch window', async () => {
    start(hosts());
    openPanel();
    await applyTyped();
    await answer({ success: true });
    expect(disabled('params-open')).toBe(true);
    // Past the first notice, then to the end of the window (each step renders).
    await act(async () => {
      jest.advanceTimersByTime(SETTLE_MS);
    });
    await act(async () => {
      jest.advanceTimersByTime(RELAUNCH_WINDOW_MS - SETTLE_MS);
    });
    expect(screen.queryByTestId('terminal-actions-progress')).toBeNull();
    expect(disabled('params-open')).toBe(false);
    // It relaunched (the Daemon said so): no unknown outcome.
    expect(screen.queryByTestId('params-unknown')).toBeNull();
  });

  it('a quiet Host: an unknown outcome stops waiting at the Relaunch window and keeps saying so', async () => {
    const fake = start(hosts());
    fake.paramsResult = { failure: { kind: 'indeterminate', reason: 'timeout' } };
    openPanel();
    await applyTyped();
    await answer({ success: true });
    // A newer list that does not show the set (superseded) settles nothing early.
    emit(fake, hosts({ startupParameters: ['--other'] }, { listRevision: 2 }));
    expect(disabled('params-open')).toBe(true);
    // Past the first notice, then to the end of the window (each step renders).
    await act(async () => {
      jest.advanceTimersByTime(SETTLE_MS);
    });
    await act(async () => {
      jest.advanceTimersByTime(RELAUNCH_WINDOW_MS - SETTLE_MS);
    });
    expect(disabled('params-open')).toBe(false);
    expect(screen.queryByTestId('terminal-actions-progress')).toBeNull();
    expect(screen.getByTestId('params-unknown').props.children).toBe(strings.params.unknownOutcome);
  });

  it('a skip-permissions no-op (the Desktop changed it first) leaves Startup parameters usable at once', async () => {
    const fake = start(hosts());
    fake.relaunchResult = false;
    fireEvent.press(screen.getByTestId('terminal-actions'));
    fireEvent(screen.getByTestId('skip-switch'), 'valueChange', true);
    await flush();
    await answer({ success: true });
    expect(sent(fake)).toEqual(['relaunch:key-h:t1:true']);
    expect(screen.queryByTestId('terminal-actions-progress')).toBeNull();
    expect(disabled('params-open')).toBe(false);
    expect(screen.getByTestId('skip-switch').props.disabled).toBe(false);
  });

  it('a skip change settles from a list that arrived before the answer', async () => {
    const fake = start(hosts());
    fake.relaunchResult = 'hold';
    fireEvent.press(screen.getByTestId('terminal-actions'));
    fireEvent(screen.getByTestId('skip-switch'), 'valueChange', true);
    await flush();
    await answer({ success: true });
    emit(fake, hosts({ skipPermissions: true }, { listRevision: 2 }));
    await act(async () => fake.releaseRelaunch(true));
    await flush();
    expect(screen.queryByTestId('terminal-actions-progress')).toBeNull();
    expect(disabled('params-open')).toBe(false);
  });

  it('a list that changes the spec: a touched draft says so, an untouched one follows', () => {
    const fake = start(hosts({ startupParameters: ['--a'] }), { claude: ['--a', '--b'] });
    openPanel();
    emit(fake, hosts({ startupParameters: ['--b'] }, { listRevision: 2 }));
    expect(checked('--b')).toBe(true);
    expect(checked('--a')).toBe(false);
    expect(screen.queryByTestId('params-changed')).toBeNull();
    fireEvent.press(screen.getByTestId('params-row---a'));
    emit(fake, hosts({ startupParameters: [] }, { listRevision: 3 }));
    expect(screen.getByTestId('params-changed')).toBeTruthy();
    expect(checked('--a')).toBe(true);
  });

  it('X removes without a prompt', async () => {
    const fake = start(hosts(), { claude: ['--a'] });
    openPanel();
    fireEvent.press(screen.getByTestId('params-remove---a'));
    await flush();
    expect(fake.calls).toContain('removeOffered:claude:--a');
    expect(la.authenticateAsync).not.toHaveBeenCalled();
    expect(screen.queryByTestId('params-row---a')).toBeNull();
  });
});

describe('the badge', () => {
  it('shows with parameters, its label lists them', () => {
    const fake = start(hosts());
    expect(screen.queryByTestId('params-badge')).toBeNull();
    emit(fake, hosts({ startupParameters: ['--model opus', '--effort high'] }, { listRevision: 2 }));
    const b = screen.getByTestId('params-badge');
    expect(b.props.children).toBe(strings.params.chip);
    expect(b.props.accessibilityLabel).toBe('Startup parameters for Claude Code:\n--model opus\n--effort high');
  });
});
