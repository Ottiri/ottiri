// Add a machine by its eight words: live validation by the core's check,
// a fresh confirmation before the approval, every error code mapped to its text, Finishing and
// not-done outcomes, and locking or leaving cancels. The words never reach the fake's records.
import { Slot, router } from 'expo-router';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import * as LocalAuthentication from 'expo-local-authentication';
import { Text } from 'react-native';
import AddMachine from '../app/add-machine';
import Devices from '../app/devices';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Snapshot } from '../ring/types';
import { strings } from '../strings';
import { snap } from '../../test/fixtures';

jest.mock('expo-local-authentication', () => ({
  SecurityLevel: { NONE: 0, SECRET: 1, BIOMETRIC_WEAK: 2, BIOMETRIC_STRONG: 3 },
  getEnrolledLevelAsync: jest.fn(),
  authenticateAsync: jest.fn(),
}));

const la = LocalAuthentication as jest.Mocked<typeof LocalAuthentication>;
let mockLocked = false;
let mockLockedFlag = false;
jest.mock('../security/AppLockProvider', () => ({
  useAppLock: () => ({ locked: mockLockedFlag, isLocked: () => mockLocked }),
}));

const WORDS = 'apple-banana-cherry-delta-echo-fox-golf-hotel';

function start(prepare: (fake: FakeRingClient) => void = () => {}, over: Partial<Snapshot> = {}) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(snap([], over));
  prepare(fake);
  renderRouter(
    {
      _layout: () => <RingProvider client={fake}><Slot /></RingProvider>,
      'add-machine': AddMachine,
      devices: Devices,
      inbox: () => <Text>inbox screen</Text>,
    },
    { initialUrl: '/add-machine' },
  );
  return fake;
}

async function flush() {
  await act(async () => {
    for (let i = 0; i < 10; i += 1) await Promise.resolve();
  });
}

function type(text: string) {
  fireEvent.changeText(screen.getByTestId('add-machine-words'), text);
}

async function submit() {
  await act(async () => {
    fireEvent.press(screen.getByTestId('add-machine-submit'));
  });
  await flush();
}

const disabled = () => screen.getByTestId('add-machine-submit').props.accessibilityState.disabled;
const approvals = (fake: FakeRingClient) => fake.calls.filter((c) => c === 'approveDeviceCode');

beforeEach(() => {
  mockLocked = false;
  mockLockedFlag = false;
  jest.clearAllMocks();
  la.getEnrolledLevelAsync.mockResolvedValue(1 as never);
  la.authenticateAsync.mockResolvedValue({ success: true } as never);
});

it('one plain words field: no autocorrect, no capitals, not hidden, no scan tab', () => {
  start();
  const field = screen.getByTestId('add-machine-words');
  expect(field.props.autoCapitalize).toBe('none');
  expect(field.props.autoCorrect).toBe(false);
  expect(field.props.secureTextEntry).toBe(false);
  expect(field.props.placeholder).toBe(strings.addMachine.wordsPlaceholder);
  expect(screen.getByText(strings.addMachine.wordsLabel)).toBeTruthy();
  expect(screen.getByTestId('add-machine-intro').props.children).toBe(strings.addMachine.intro);
  expect(screen.queryByText(strings.addMachine.scanTab)).toBeNull();
  expect(screen.queryByText(strings.addMachine.typeTab)).toBeNull();
});

it('invalid words disable Add with the mapped text, never echoing the words', () => {
  const fake = start();
  expect(disabled()).toBe(true);
  type('apple banana');
  expect(disabled()).toBe(true);
  expect(screen.getByTestId('add-machine-words-error').props.children).toBe(strings.addMachine.errors.invalid_code);
  type('apple banana cherry delta echo fox golf h0tel');
  expect(disabled()).toBe(true);
  expect(screen.getByTestId('add-machine-words-error').props.children).toBe(strings.addMachine.errors.unknown_word);
  expect(screen.getByTestId('add-machine-words-error').props.children).not.toContain('h0tel');
  fireEvent.press(screen.getByTestId('add-machine-submit'));
  expect(approvals(fake)).toEqual([]);
  type(WORDS);
  expect(disabled()).toBe(false);
  expect(screen.queryByTestId('add-machine-words-error')).toBeNull();
});

it('asks for a fresh confirmation before approving; the words are cleared and never recorded', async () => {
  const fake = start();
  const approve = jest.spyOn(fake, 'approveDeviceCode');
  la.authenticateAsync.mockImplementation(async () => {
    // The prompt comes first: nothing approved yet.
    expect(approve).not.toHaveBeenCalled();
    return { success: true } as never;
  });
  type(WORDS);
  await submit();
  expect(la.authenticateAsync).toHaveBeenCalledTimes(1);
  expect(la.authenticateAsync.mock.calls[0][0]).toEqual(expect.objectContaining({ promptMessage: strings.biometric.promptAdd }));
  expect(approve).toHaveBeenCalledWith(WORDS);
  expect(screen.getByTestId('add-machine-result').props.children).toBe(strings.addMachine.added('new-machine'));
  expect(fake.calls.join(' ')).not.toMatch(/apple|banana|hotel/);
  expect(screen.queryByTestId('add-machine-words')).toBeNull();
});

it('a cancelled prompt sends nothing; no credential is refused', async () => {
  const fake = start();
  la.authenticateAsync.mockResolvedValue({ success: false, error: 'user_cancel' } as never);
  type(WORDS);
  await submit();
  expect(approvals(fake)).toEqual([]);
  expect(screen.queryByTestId('add-machine-error')).toBeNull();
  la.getEnrolledLevelAsync.mockResolvedValue(0 as never);
  type(WORDS);
  await submit();
  expect(approvals(fake)).toEqual([]);
  expect(screen.getByTestId('add-machine-error').props.children).toBe(strings.devices.confirmUnavailable);
});

it('not connected: the offline text without a prompt or a call', async () => {
  const fake = start(() => {}, { link: { kind: 'waiting', retryInMs: 1000, error: 'x' } });
  type(WORDS);
  await submit();
  expect(la.authenticateAsync).not.toHaveBeenCalled();
  expect(approvals(fake)).toEqual([]);
  expect(screen.getByTestId('add-machine-error').props.children).toBe(strings.addMachine.errors.offline);
});

it('a lock during the prompt sends nothing', async () => {
  const fake = start();
  la.authenticateAsync.mockImplementation(async () => {
    mockLocked = true;
    return { success: true } as never;
  });
  type(WORDS);
  await submit();
  expect(approvals(fake)).toEqual([]);
});

const e = strings.addMachine.errors;
it.each([
  ['invalid_code', e.invalid_code],
  ['unknown_word', e.unknown_word],
  ['not_found', e.not_found],
  ['closed', e.closed],
  ['expired', e.expired],
  ['already_used', e.already_used],
  ['not_approver', e.not_approver],
  ['not_authorized', e.not_approver],
  ['offline', e.offline],
  ['cancelled', e.cancelled],
  ['conflict', e.conflict],
  ['refused', e.refused],
  ['uncertain', e.uncertain],
  ['busy', e.busy],
  ['not_done_standalone', strings.addMachine.notDoneStandalone],
  ['something_new', e.generic],
])('the %s error shows its text', async (code, text) => {
  start((f) => { f.approveResult = { failure: { kind: 'ring-change', code } }; });
  type(WORDS);
  await submit();
  expect(screen.getByTestId('add-machine-error').props.children).toBe(text);
});

it('uncertain: the text says check, and Your devices shows Finishing', async () => {
  const fake = start((f) => { f.approveResult = { failure: { kind: 'ring-change', code: 'uncertain' } }; });
  type(WORDS);
  await submit();
  expect(screen.getByTestId('add-machine-error').props.children).toBe(e.uncertain);
  act(() => router.push('/devices'));
  expect(screen.getByTestId('devices-finishing').props.children).toBe(strings.devices.finishingUnknownApprove);
  fireEvent.press(screen.getByTestId('devices-try-again'));
  expect(fake.calls).toContain('checkPending');
  expect(approvals(fake)).toHaveLength(1);
});

it.each([
  [false, strings.addMachine.notDone],
  [true, strings.addMachine.notDoneStandalone],
])('a settled not-done approval (standalone removed: %s) shows once', async (standaloneRemoved, text) => {
  const fake = start();
  act(() => fake.emit(snap([], { outcome: { kind: 'not-done', op: 'approve', standaloneRemoved } })));
  await flush();
  expect(screen.getByTestId('add-machine-outcome').props.children).toBe(text);
  expect(fake.calls).toContain('dismissOutcome');
  expect(fake.snapshot().outcome).toBeUndefined();
});

it('Adding… with Cancel cancels the approval', async () => {
  const fake = start((f) => { f.approveResult = 'hold'; });
  type(WORDS);
  await submit();
  expect(screen.getByTestId('add-machine-adding').props.children).toBe(strings.addMachine.adding);
  await act(async () => {
    fireEvent.press(screen.getByTestId('add-machine-cancel'));
  });
  await flush();
  expect(fake.calls).toContain('cancelApproval');
  expect(screen.getByTestId('add-machine-error').props.children).toBe(e.cancelled);
});

it('locking cancels an approval in flight', async () => {
  const fake = start((f) => { f.approveResult = 'hold'; });
  type(WORDS);
  await submit();
  mockLocked = true;
  mockLockedFlag = true;
  // Any re-render reads the lock: a snapshot arrives.
  await act(async () => fake.emit({ ...fake.snapshot() }));
  await flush();
  expect(fake.calls).toContain('cancelApproval');
});

it('leaving the screen cancels an approval in flight', async () => {
  const fake = start((f) => { f.approveResult = 'hold'; });
  type(WORDS);
  await submit();
  act(() => router.replace('/inbox'));
  await flush();
  expect(fake.calls).toContain('cancelApproval');
});
