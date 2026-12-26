// Agent access, the controller (useAccessChange through AccessScreen): every
// enabling change shows a sheet that names it, then needs a fresh confirmation titled with
// it, and sends exactly that change once; a cancelled, failed, expired or late confirmation
// sends nothing; the lock, the background, a new session or a moved list end it; taking
// access away needs no confirmation; the pending state lasts until a list shows the change.
import { Stack } from 'expo-router';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import * as LocalAuthentication from 'expo-local-authentication';
import { AppState, Text, type AppStateStatus } from 'react-native';
import AccessRoute from '../app/terminal/[host]/[id]/access';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Host, Rights, Terminal } from '../ring/types';
import * as biometric from '../security/biometric';
import { strings } from '../strings';
import { ACCESS_SETTLE_MS } from '../ui/useAccessChange';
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

const a = strings.access;
const la = LocalAuthentication as jest.Mocked<typeof LocalAuthentication>;
type Result = LocalAuthentication.LocalAuthenticationResult;

let prompts: ((r: Result) => void)[] = [];
let appState: ((s: AppStateStatus) => void)[] = [];

beforeEach(() => {
  prompts = [];
  appState = [];
  mockLocked = false;
  (AppState as { currentState: unknown }).currentState = 'active';
  jest.restoreAllMocks();
  jest.clearAllMocks();
  la.getEnrolledLevelAsync.mockResolvedValue(1);
  la.authenticateAsync.mockImplementation(() => new Promise<Result>((resolve) => prompts.push(resolve)) as never);
  jest.spyOn(AppState, 'addEventListener').mockImplementation((_type, h) => {
    appState.push(h as (s: AppStateStatus) => void);
    return { remove: jest.fn() } as unknown as ReturnType<typeof AppState.addEventListener>;
  });
});

afterEach(() => {
  jest.useRealTimers();
});

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const OK: Result = { success: true };

function rights(over: Partial<Rights> = {}): Rights {
  return { links: [], inbound: [], control: false, requests: [], answered: [], ...over };
}

const link = (target: string, answerPrompts = false) => ({ target: { terminal: target }, answerPrompts, by: { kind: 'desktop' as const }, atMs: 1 });

function hosts(r: Rights = rights(), over: Partial<Host> = {}, others: Terminal[] = []): Host[] {
  return [
    host(
      'h',
      online,
      ready,
      [
        terminal('A', { customTitle: 'Holder', rights: r }),
        terminal('B', { customTitle: 'Bee' }),
        terminal('C', { customTitle: 'Cee' }),
        ...others,
      ],
      { sessionEpoch: 1, rightsRevision: 3, listRevision: 7, ...over },
    ),
  ];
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
      'terminal/[host]/[id]/access': AccessRoute,
      inbox: () => <Text>inbox</Text>,
    },
    { initialUrl: '/terminal/key-h/A/access' },
  );
  return fake;
}

function emit(fake: FakeRingClient, hs: Host[]) {
  act(() => fake.emit(snap(hs)));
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

const promptTitles = () => la.authenticateAsync.mock.calls.map((c) => c[0]?.promptMessage);
const sent = (fake: FakeRingClient) => fake.rightsChanges.map((c) => ({ holder: c.holderId, change: c.change }));

async function toggle(id: string, v: boolean) {
  await act(async () => {
    fireEvent(screen.getByTestId(id), 'valueChange', v);
  });
  await flush();
}

async function press(id: string) {
  await act(async () => {
    fireEvent.press(screen.getByTestId(id));
  });
  await flush();
}

/** The sheet is up with `title`; OK asks for the confirmation. */
async function confirmSheet(title: string) {
  expect(screen.getByTestId('access-confirm')).toBeTruthy();
  expect(screen.getByText(title)).toBeTruthy();
  await press('access-confirm-ok');
}

describe('enabling changes: a sheet, a fresh confirmation of that change, one change sent', () => {
  it('Control on', async () => {
    const fake = start(hosts());
    await toggle('access-control', true);
    expect(la.authenticateAsync).not.toHaveBeenCalled();
    expect(sent(fake)).toEqual([]);
    // The sheet names the holder.
    await confirmSheet(a.biometric.control('Holder'));
    expect(promptTitles()).toEqual([a.biometric.control('Holder')]);
    expect(sent(fake)).toEqual([]);
    await answer(OK);
    expect(sent(fake)).toEqual([{ holder: 'A', change: { op: 'control', on: true } }]);
    expect(fake.rightsChanges[0].basis).toEqual({ sessionEpoch: 1, rightsRevision: 3 });
    // The fake answers with empty rights; the list has not shown it yet: pending.
    expect(screen.getByTestId('access-pending')).toBeTruthy();
    emit(fake, hosts(rights({ control: true }), { rightsRevision: 4 }));
    await flush();
    expect(screen.queryByTestId('access-pending')).toBeNull();
    expect(screen.queryByTestId('access-confirm')).toBeNull();
  });

  it('Add Link (through the picker)', async () => {
    const fake = start(hosts());
    await press('access-link-add');
    expect(screen.getByTestId('link-picker')).toBeTruthy();
    await press('link-picker-row-B');
    await confirmSheet(a.grant.confirm.title);
    expect(screen.getByText(a.grant.confirm.body.link('Holder', 'Bee'))).toBeTruthy();
    expect(promptTitles()).toEqual([a.biometric.linkAdd('Holder', 'Bee')]);
    await answer(OK);
    expect(sent(fake)).toEqual([{ holder: 'A', change: { op: 'link-add', target: 'B', answerPrompts: false } }]);
  });

  it('Answer prompts on', async () => {
    const fake = start(hosts(rights({ links: [link('B')] })));
    await toggle('access-link-answer-B', true);
    await confirmSheet(a.biometric.answerOn('Holder', 'Bee'));
    expect(promptTitles()).toEqual([a.biometric.answerOn('Holder', 'Bee')]);
    await answer(OK);
    expect(sent(fake)).toEqual([{ holder: 'A', change: { op: 'link-set-answer', target: 'B', answerPrompts: true } }]);
  });

  it('inbound Answer prompts on: the other Terminal is the holder', async () => {
    const r = rights({ inbound: [{ holder: { terminal: 'B' }, answerPrompts: false, by: { kind: 'mobile' }, atMs: 1 }] });
    const fake = start(hosts(r));
    await toggle('access-inbound-answer-B', true);
    await confirmSheet(a.biometric.answerOn('Bee', 'Holder'));
    expect(promptTitles()).toEqual([a.biometric.answerOn('Bee', 'Holder')]);
    await answer(OK);
    expect(sent(fake)).toEqual([{ holder: 'B', change: { op: 'link-set-answer', target: 'A', answerPrompts: true } }]);
  });

  it('grant a named Link, answers off by default', async () => {
    const r = rights({ requests: [{ id: 'q1', right: { kind: 'link', target: { terminal: 'B' }, answerPrompts: true }, atMs: 5 }] });
    const fake = start(hosts(r));
    expect(screen.getByTestId('access-request-answer-q1').props.value).toBe(false);
    await press('access-request-grant-q1');
    await confirmSheet(a.grant.confirm.title);
    expect(screen.getByText(a.grant.confirm.body.link('Holder', 'Bee'))).toBeTruthy();
    expect(promptTitles()).toEqual([a.biometric.grantLink('Holder', 'Bee')]);
    await answer(OK);
    expect(sent(fake)).toEqual([{ holder: 'A', change: { op: 'grant', request: 'q1', target: 'B', answerPrompts: false } }]);
  });

  it('grant a Link with answers', async () => {
    const r = rights({ requests: [{ id: 'q1', right: { kind: 'link', target: { terminal: 'B' }, answerPrompts: true }, atMs: 5 }] });
    const fake = start(hosts(r));
    await toggle('access-request-answer-q1', true);
    await press('access-request-grant-q1');
    await confirmSheet(a.grant.confirm.title);
    expect(screen.getByText(a.grant.confirm.body.linkAnswer('Holder', 'Bee'))).toBeTruthy();
    expect(promptTitles()).toEqual([a.biometric.grantLinkAnswer('Holder', 'Bee')]);
    await answer(OK);
    expect(sent(fake)).toEqual([{ holder: 'A', change: { op: 'grant', request: 'q1', target: 'B', answerPrompts: true } }]);
  });

  it('grant a pick-one Link: the person picks the Terminal', async () => {
    const r = rights({ requests: [{ id: 'q2', right: { kind: 'link', targetHint: 'the other one', answerPrompts: false }, atMs: 5 }] });
    const fake = start(hosts(r));
    expect(screen.queryByTestId('access-request-grant-q2')).toBeNull();
    await press('access-request-pick-q2');
    await press('link-picker-row-C');
    await confirmSheet(a.grant.confirm.title);
    expect(promptTitles()).toEqual([a.biometric.grantLink('Holder', 'Cee')]);
    await answer(OK);
    expect(sent(fake)).toEqual([{ holder: 'A', change: { op: 'grant', request: 'q2', target: 'C', answerPrompts: false } }]);
  });

  it('grant Control', async () => {
    const r = rights({ requests: [{ id: 'q3', right: { kind: 'control' }, reason: 'deploy', atMs: 5 }] });
    const fake = start(hosts(r));
    await press('access-request-grant-q3');
    await confirmSheet(a.biometric.grantControl('Holder'));
    expect(promptTitles()).toEqual([a.biometric.grantControl('Holder')]);
    await answer(OK);
    expect(sent(fake)).toEqual([{ holder: 'A', change: { op: 'grant', request: 'q3', answerPrompts: false } }]);
  });
});

describe('taking access away: no confirmation', () => {
  it('Control off, Answer prompts off, Remove Link, inbound Remove, Decline', async () => {
    const r = rights({
      control: true,
      links: [link('B', true), link('C')],
      inbound: [{ holder: { terminal: 'B' }, answerPrompts: false, by: { kind: 'mobile' }, atMs: 1 }],
      requests: [{ id: 'q1', right: { kind: 'control' }, atMs: 5 }],
    });
    const fake = start(hosts(r));
    await toggle('access-control', false);
    await toggle('access-link-answer-B', false);
    await press('access-link-remove-C');
    await press('access-inbound-remove-B');
    await press('access-request-decline-q1');
    expect(la.authenticateAsync).not.toHaveBeenCalled();
    expect(screen.queryByTestId('access-confirm')).toBeNull();
    // One at a time: each waited for the previous to be shown? No: the fake answered with
    // empty rights, so each change is pending until a list shows it; only the first went.
    expect(sent(fake)).toEqual([{ holder: 'A', change: { op: 'control', on: false } }]);
    emit(fake, hosts({ ...r, control: false }, { rightsRevision: 4 }));
    await flush();
    await toggle('access-link-answer-B', false);
    expect(sent(fake)[1]).toEqual({ holder: 'A', change: { op: 'link-set-answer', target: 'B', answerPrompts: false } });
    emit(fake, hosts({ ...r, control: false, links: [link('B'), link('C')] }, { rightsRevision: 5 }));
    await flush();
    await press('access-link-remove-C');
    expect(sent(fake)[2]).toEqual({ holder: 'A', change: { op: 'link-remove', target: 'C' } });
    emit(fake, hosts({ ...r, control: false, links: [link('B')] }, { rightsRevision: 6 }));
    await flush();
    await press('access-inbound-remove-B');
    expect(sent(fake)[3]).toEqual({ holder: 'B', change: { op: 'link-remove', target: 'A' } });
    emit(fake, hosts({ ...r, control: false, links: [link('B')], inbound: [] }, { rightsRevision: 7 }));
    await flush();
    await press('access-request-decline-q1');
    expect(sent(fake)[4]).toEqual({ holder: 'A', change: { op: 'decline', request: 'q1' } });
    expect(la.authenticateAsync).not.toHaveBeenCalled();
  });

  it('nothing is sent while locked', async () => {
    const fake = start(hosts(rights({ control: true })));
    mockLocked = true;
    await toggle('access-control', false);
    expect(sent(fake)).toEqual([]);
    expect(screen.getByTestId('access-error').props.children).toBe(a.unavailable.locked);
  });
});

describe('a confirmation that does not stand sends nothing', () => {
  it('Cancel on the sheet', async () => {
    const fake = start(hosts());
    await toggle('access-control', true);
    await press('access-confirm-cancel');
    expect(screen.queryByTestId('access-confirm')).toBeNull();
    expect(la.authenticateAsync).not.toHaveBeenCalled();
    expect(sent(fake)).toEqual([]);
  });

  it('cancelled, failed, unavailable', async () => {
    const fake = start(hosts());
    await toggle('access-control', true);
    await press('access-confirm-ok');
    await answer({ success: false, error: 'user_cancel' } as Result);
    expect(sent(fake)).toEqual([]);
    expect(screen.queryByTestId('access-confirm')).toBeNull();
    expect(screen.queryByTestId('access-error')).toBeNull();

    await toggle('access-control', true);
    await press('access-confirm-ok');
    await answer({ success: false, error: 'authentication_failed' } as Result);
    expect(sent(fake)).toEqual([]);
    expect(screen.getByTestId('access-error').props.children).toBe(a.confirmFailed);

    await toggle('access-control', true);
    await press('access-confirm-ok');
    await answer({ success: false, error: 'not_enrolled' } as Result);
    expect(sent(fake)).toEqual([]);
    expect(screen.getByTestId('access-error').props.children).toBe(a.confirmUnavailable);
    expect(a.confirmUnavailable).toBe('Couldn’t request confirmation. Agent access didn’t change.');

    // Verifiably no biometric and no screen lock: the setup advice.
    la.getEnrolledLevelAsync.mockResolvedValueOnce(0);
    await toggle('access-control', true);
    await press('access-confirm-ok');
    expect(sent(fake)).toEqual([]);
    expect(screen.getByTestId('access-error').props.children).toBe(a.confirmNoCredential);
  });

  it('expired', async () => {
    jest.spyOn(biometric, 'confirmFresh').mockResolvedValue('expired');
    const fake = start(hosts());
    await toggle('access-control', true);
    await press('access-confirm-ok');
    expect(sent(fake)).toEqual([]);
    expect(screen.queryByTestId('access-confirm')).toBeNull();
  });

  it('a late success after the lock', async () => {
    const fake = start(hosts());
    await toggle('access-control', true);
    await press('access-confirm-ok');
    mockLocked = true;
    emit(fake, hosts());
    await flush();
    // The prompt was aborted; even a success arriving now sends nothing.
    if (prompts.length > 0) {
      await answer(OK);
    }
    expect(sent(fake)).toEqual([]);
    expect(screen.queryByTestId('access-confirm')).toBeNull();
  });

  it('a late success after the app went to the background during the prompt', async () => {
    const fake = start(hosts());
    await toggle('access-control', true);
    await press('access-confirm-ok');
    // The prompt is up (authInProgress): the background is checked once it settles.
    await appGoes('background');
    await appGoes('active');
    await answer(OK);
    expect(sent(fake)).toEqual([]);
  });

  it('the background closes the sheet', async () => {
    const fake = start(hosts());
    await toggle('access-control', true);
    await appGoes('background');
    expect(screen.queryByTestId('access-confirm')).toBeNull();
    expect(sent(fake)).toEqual([]);
  });

  it('a new session while the prompt is up', async () => {
    const fake = start(hosts());
    await toggle('access-control', true);
    await press('access-confirm-ok');
    emit(fake, hosts(rights(), { sessionEpoch: 2 }));
    await flush();
    if (prompts.length > 0) {
      await answer(OK);
    }
    expect(sent(fake)).toEqual([]);
    expect(screen.queryByTestId('access-confirm')).toBeNull();
  });

  it('a list that moves rights while the sheet is up', async () => {
    const fake = start(hosts());
    await toggle('access-control', true);
    expect(screen.getByTestId('access-confirm')).toBeTruthy();
    emit(fake, hosts(rights({ links: [link('B')] }), { rightsRevision: 4 }));
    await flush();
    expect(screen.queryByTestId('access-confirm')).toBeNull();
    expect(sent(fake)).toEqual([]);
  });

  it('a list that only changes status leaves the sheet up', async () => {
    const fake = start(hosts());
    await toggle('access-control', true);
    emit(fake, hosts(rights(), { listRevision: 8 }));
    await flush();
    expect(screen.getByTestId('access-confirm')).toBeTruthy();
    await press('access-confirm-ok');
    await answer(OK);
    expect(sent(fake)).toHaveLength(1);
  });

  it('a core that refuses the basis (stale) sends nothing and says so', async () => {
    const fake = start(hosts());
    fake.rightsRevisions.set('key-h', 9);
    await toggle('access-control', true);
    await press('access-confirm-ok');
    await answer(OK);
    expect(sent(fake)).toEqual([]);
    expect(fake.calls.some((c) => c.startsWith('rights-stale:'))).toBe(true);
    expect(screen.getByTestId('access-error').props.children).toBe(a.err.stale);
  });
});

describe('one confirmation sends one change', () => {
  it('OK twice asks once and sends once', async () => {
    const fake = start(hosts());
    await toggle('access-control', true);
    await act(async () => {
      fireEvent.press(screen.getByTestId('access-confirm-ok'));
      fireEvent.press(screen.getByTestId('access-confirm-ok'));
    });
    await flush();
    expect(la.authenticateAsync).toHaveBeenCalledTimes(1);
    await answer(OK);
    expect(sent(fake)).toHaveLength(1);
    // Each change takes its own op id.
    expect(new Set(fake.rightsChanges.map((c) => c.op)).size).toBe(1);
  });

  it('a second change needs a second confirmation', async () => {
    const fake = start(hosts());
    await toggle('access-control', true);
    await press('access-confirm-ok');
    await answer(OK);
    emit(fake, hosts(rights({ control: true }), { rightsRevision: 4 }));
    await flush();
    await press('access-link-add');
    await press('link-picker-row-B');
    await press('access-confirm-ok');
    expect(la.authenticateAsync).toHaveBeenCalledTimes(2);
    await answer(OK);
    expect(sent(fake).map((c) => c.change.op)).toEqual(['control', 'link-add']);
    expect(fake.rightsChanges[1].basis.rightsRevision).toBe(4);
    expect(fake.rightsChanges[0].op).not.toBe(fake.rightsChanges[1].op);
  });

  it('the lock withdraws a change not yet written', async () => {
    const fake = start(hosts());
    fake.rightsResult = 'hold';
    await toggle('access-control', true);
    await press('access-confirm-ok');
    await answer(OK);
    expect(sent(fake)).toHaveLength(1);
    mockLocked = true;
    emit(fake, hosts());
    await flush();
    expect(fake.calls).toContain(`rights-cancel:${fake.rightsChanges[0].op}`);
    // Withdrawn: no error, nothing pending.
    expect(screen.queryByTestId('access-error')).toBeNull();
    expect(screen.queryByTestId('access-pending')).toBeNull();
  });
});

describe('the sheet and its OK belong to one flight', () => {
  it('an OK handler from a closed sheet does nothing; the token is minted after the confirmation for the frozen change', async () => {
    const fake = start(hosts());
    await toggle('access-control', true);
    // The OK of this sheet, kept after it closes.
    const staleOk = screen
      .UNSAFE_getAllByProps({ testID: 'access-confirm-ok' })
      .map((n) => n.props.onPress)
      .find((f) => typeof f === 'function') as () => void;
    await press('access-confirm-cancel');
    await act(async () => {
      staleOk();
    });
    await flush();
    expect(la.authenticateAsync).not.toHaveBeenCalled();
    // A new sheet for another change: the old handler still does nothing.
    await press('access-link-add');
    await press('link-picker-row-B');
    await act(async () => {
      staleOk();
    });
    await flush();
    expect(la.authenticateAsync).not.toHaveBeenCalled();
    expect(fake.calls.some((c) => c.startsWith('rights-begin:'))).toBe(false);
    // Its own OK: the prompt names its change, then the token, then the one write.
    await press('access-confirm-ok');
    expect(promptTitles()).toEqual([a.biometric.linkAdd('Holder', 'Bee')]);
    expect(fake.calls.some((c) => c.startsWith('rights-begin:'))).toBe(false);
    await answer(OK);
    expect(sent(fake)).toEqual([{ holder: 'A', change: { op: 'link-add', target: 'B', answerPrompts: false } }]);
    expect(fake.calls.filter((c) => c.startsWith('rights-mismatch:'))).toEqual([]);
  });

  it('an enabling change without its confirmation text fails closed', async () => {
    const access = jest.requireActual('../ui/access') as typeof import('../ui/access');
    jest.spyOn(access, 'describeChange').mockReturnValue(null);
    const fake = start(hosts());
    await toggle('access-control', true);
    expect(screen.queryByTestId('access-confirm')).toBeNull();
    expect(la.authenticateAsync).not.toHaveBeenCalled();
    expect(sent(fake)).toEqual([]);
    expect(screen.getByTestId('access-error').props.children).toBe(a.err.notConfirmed);
  });

  it('a new displayed name of the holder or the target closes the sheet or ends the prompt', async () => {
    const fake = start(hosts(rights({ links: [link('B')] })));
    await toggle('access-link-answer-B', true);
    expect(screen.getByText(a.biometric.answerOn('Holder', 'Bee'))).toBeTruthy();
    // The target is renamed (no rights change, no new revision).
    const renamed = hosts(rights({ links: [link('B')] }));
    renamed[0].terminals[1] = { ...renamed[0].terminals[1], customTitle: 'Wasp' };
    emit(fake, renamed);
    await flush();
    expect(screen.queryByTestId('access-confirm')).toBeNull();
    // During the prompt: the holder is renamed; a success sends nothing.
    await toggle('access-link-answer-B', true);
    await press('access-confirm-ok');
    const holderRenamed = hosts(rights({ links: [link('B')] }));
    holderRenamed[0].terminals[0] = { ...holderRenamed[0].terminals[0], customTitle: 'Other name' };
    holderRenamed[0].terminals[1] = { ...holderRenamed[0].terminals[1], customTitle: 'Wasp' };
    emit(fake, holderRenamed);
    await flush();
    if (prompts.length > 0) {
      await answer(OK);
    }
    expect(sent(fake)).toEqual([]);
  });
});

describe('the App lock closes the sheet and the picker', () => {
  it('the picker closes on lock, is hidden while locked and forgets its purpose', async () => {
    const fake = start(hosts());
    await press('access-link-add');
    expect(screen.getByTestId('link-picker')).toBeTruthy();
    mockLocked = true;
    emit(fake, hosts());
    await flush();
    expect(screen.queryByTestId('link-picker')).toBeNull();
    mockLocked = false;
    emit(fake, hosts());
    await flush();
    expect(screen.queryByTestId('link-picker')).toBeNull();
    expect(sent(fake)).toEqual([]);
  });

  it('the sheet is hidden straight from the lock state and closed', async () => {
    const fake = start(hosts());
    await toggle('access-control', true);
    expect(screen.getByTestId('access-confirm')).toBeTruthy();
    mockLocked = true;
    emit(fake, hosts());
    await flush();
    expect(screen.queryByTestId('access-confirm')).toBeNull();
    mockLocked = false;
    emit(fake, hosts());
    await flush();
    expect(screen.queryByTestId('access-confirm')).toBeNull();
    expect(la.authenticateAsync).not.toHaveBeenCalled();
    expect(sent(fake)).toEqual([]);
  });
});

describe('after sending', () => {
  it('the Daemon refuses: its code is shown', async () => {
    const fake = start(hosts());
    fake.rightsResult = { failure: { kind: 'rights', code: 'limit_reached', message: 'limit' } };
    await press('access-link-add');
    await press('link-picker-row-B');
    await press('access-confirm-ok');
    await answer(OK);
    expect(screen.getByTestId('access-error').props.children).toBe(a.err.limit);
    expect(screen.queryByTestId('access-pending')).toBeNull();
  });

  it('sent without an answer (Indeterminate): pending, then at the deadline not confirmed, and the screen is usable again', async () => {
    const fake = start(hosts());
    fake.rightsResult = { failure: { kind: 'indeterminate', reason: 'timeout' } };
    await toggle('access-control', false);
    // Already off: the list shows it at once.
    expect(screen.queryByTestId('access-pending')).toBeNull();
    jest.useFakeTimers();
    await toggle('access-control', true);
    await press('access-confirm-ok');
    await answer(OK);
    expect(screen.getByTestId('access-pending')).toBeTruthy();
    await act(async () => {
      jest.advanceTimersByTime(ACCESS_SETTLE_MS + 10);
    });
    await flush();
    expect(screen.getByTestId('access-error').props.children).toBe(a.err.notConfirmed);
    // The wait is over: the person reviews the current list; the controls are back.
    expect(screen.queryByTestId('access-pending')).toBeNull();
    expect(screen.getByTestId('access-control').props.disabled).toBe(false);
    // A retry is a new change with a new confirmation.
    fake.rightsResult = rights({ control: true });
    await toggle('access-control', true);
    expect(screen.getByTestId('access-confirm')).toBeTruthy();
    await press('access-confirm-ok');
    await answer(OK);
    expect(la.authenticateAsync).toHaveBeenCalledTimes(2);
    // The first Control off, the unconfirmed on, and the retry with its own token.
    expect(sent(fake)).toHaveLength(3);
    expect(fake.rightsChanges[1].op).not.toBe(fake.rightsChanges[2].op);
  });

  it('the deadline is fixed: lists that do not show the change do not restart it', async () => {
    const fake = start(hosts());
    fake.rightsResult = { failure: { kind: 'indeterminate', reason: 'ended' } };
    jest.useFakeTimers();
    await toggle('access-control', true);
    await press('access-confirm-ok');
    await answer(OK);
    expect(screen.getByTestId('access-pending')).toBeTruthy();
    for (let i = 0; i < 4; i += 1) {
      await act(async () => {
        jest.advanceTimersByTime(ACCESS_SETTLE_MS / 4);
      });
      // Status-only lists keep coming.
      emit(fake, hosts(rights(), { listRevision: 8 + i }));
      await flush();
    }
    await act(async () => {
      jest.advanceTimersByTime(20);
    });
    await flush();
    expect(screen.queryByTestId('access-pending')).toBeNull();
    expect(screen.getByTestId('access-error').props.children).toBe(a.err.notConfirmed);
  });

  it('a concurrent reversal (turned on here, off on a computer before any list shows it) never stays pending', async () => {
    const fake = start(hosts());
    // The Host's answer says on; the next list says off again (a Desktop turned it off).
    fake.rightsResult = rights({ control: true });
    jest.useFakeTimers();
    await toggle('access-control', true);
    await press('access-confirm-ok');
    await answer(OK);
    emit(fake, hosts(rights({ control: false }), { rightsRevision: 5 }));
    await flush();
    expect(screen.getByTestId('access-pending')).toBeTruthy();
    await act(async () => {
      jest.advanceTimersByTime(ACCESS_SETTLE_MS + 10);
    });
    await flush();
    expect(screen.queryByTestId('access-pending')).toBeNull();
    expect(screen.getByTestId('access-error').props.children).toBe(a.err.notConfirmed);
    expect(screen.getByTestId('access-control').props.value).toBe(false);
    expect(screen.getByTestId('access-control').props.disabled).toBe(false);
  });

  it('the answer already shows the change: no pending state', async () => {
    const fake = start(hosts());
    fake.rightsResult = rights({ control: true });
    // The Host's list arrives before its answer.
    const real = fake.changeRights.bind(fake);
    jest.spyOn(fake, 'changeRights').mockImplementation(async (...args) => {
      const r = await real(...args);
      act(() => fake.emit(snap(hosts(rights({ control: true }), { rightsRevision: 4 }))));
      return r;
    });
    await toggle('access-control', true);
    await press('access-confirm-ok');
    await answer(OK);
    expect(sent(fake)).toHaveLength(1);
    expect(screen.queryByTestId('access-pending')).toBeNull();
  });
});

describe('what the screen offers', () => {
  it('a Host without term.rights.mobile shows nothing of rights, only the update note', async () => {
    const fake = start(hosts(rights({ control: true }), { features: { ...host('x', online, ready).features!, rightsEdit: false } }));
    expect(screen.getByTestId('access-note').props.children).toBe(a.updateNeeded);
    expect(screen.queryByTestId('access-control')).toBeNull();
    expect(screen.queryByText(a.requests.heading)).toBeNull();
    expect(sent(fake)).toEqual([]);
  });

  it('a Ring removal is read-only: its text and what to do instead, no Give access, Decline only', async () => {
    const r = rights({ requests: [{ id: 'q8', right: { kind: 'ring-remove', device: 'old-laptop', expiresAtMs: 9e12 }, reason: 'sold it', atMs: 5 }] });
    const fake = start(hosts(r));
    expect(screen.getByText('“Holder” asks to remove “old-laptop” from your Ring')).toBeTruthy();
    expect(screen.getByText('Agents can’t remove devices. If you agree, remove it yourself in Devices.')).toBeTruthy();
    expect(screen.getByText(a.request.reason('sold it'))).toBeTruthy();
    expect(screen.queryByTestId('access-request-grant-q8')).toBeNull();
    expect(screen.queryByTestId('access-request-pick-q8')).toBeNull();
    expect(screen.queryByTestId('access-request-answer-q8')).toBeNull();
    await press('access-request-decline-q8');
    expect(sent(fake)).toEqual([{ holder: 'A', change: { op: 'decline', request: 'q8' } }]);
    expect(la.authenticateAsync).not.toHaveBeenCalled();
  });

  it('a request of a kind this app does not know is read-only: Update Ottiri, Decline only', async () => {
    const r = rights({ requests: [{ id: 'q9', right: { kind: 'other', what: 'time-travel' }, atMs: 5 }] });
    const fake = start(hosts(r));
    expect(screen.getByText('Update Ottiri to review this request.')).toBeTruthy();
    expect(screen.queryByTestId('access-request-grant-q9')).toBeNull();
    expect(screen.queryByTestId('access-request-pick-q9')).toBeNull();
    await press('access-request-decline-q9');
    expect(sent(fake)).toEqual([{ holder: 'A', change: { op: 'decline', request: 'q9' } }]);
  });

  it('an answered Ring removal shows its outcome', async () => {
    const rr = { kind: 'ring-remove' as const, device: 'tablet', expiresAtMs: 9 };
    start(
      hosts(
        rights({
          answered: [
            { id: 'a1', right: rr, state: 'given', atMs: 1, answeredAtMs: 2, outcome: { state: 'removed' } },
            { id: 'a2', right: rr, state: 'given', atMs: 1, answeredAtMs: 2, outcome: { state: 'failed', code: 'member_changed' } },
            { id: 'a3', right: rr, state: 'given', atMs: 1, answeredAtMs: 2, outcome: { state: 'uncertain' } },
            { id: 'a4', right: rr, state: 'given', atMs: 1, answeredAtMs: 2 },
          ],
        }),
      ),
    );
    expect(screen.getByTestId('access-answered-outcome-a1').props.children).toBe(a.request.outcome.removed);
    expect(screen.getByTestId('access-answered-outcome-a2').props.children).toBe(a.err.memberChanged);
    expect(screen.getByTestId('access-answered-outcome-a3').props.children).toBe(a.request.outcome.uncertain);
    // Still running at the computer: no outcome yet.
    expect(screen.queryByTestId('access-answered-outcome-a4')).toBeNull();
  });

  it('the picker disables Terminals on another Host', async () => {
    const hs = [...hosts(), host('o', online, ready, [terminal('X', { customTitle: 'Far' })])];
    const fake = start(hs);
    await press('access-link-add');
    expect(screen.getByTestId('link-picker-note-X').props.children).toBe(a.picker.disabled.otherHost);
    await press('link-picker-row-X');
    expect(screen.queryByTestId('access-confirm')).toBeNull();
    expect(sent(fake)).toEqual([]);
  });

  it('answered requests show their state', async () => {
    start(
      hosts(
        rights({
          answered: [
            { id: 'g', right: { kind: 'control' }, state: 'given', atMs: 1, answeredAtMs: 2 },
            { id: 'd', right: { kind: 'control' }, state: 'declined', atMs: 1, answeredAtMs: 2 },
          ],
        }),
      ),
    );
    expect(screen.getByText(a.request.state.given)).toBeTruthy();
    expect(screen.getByText(a.request.state.declined)).toBeTruthy();
  });
});
