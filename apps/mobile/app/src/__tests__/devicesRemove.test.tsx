// Remove on Your devices: every row, this phone's included; a confirm sheet,
// then a fresh confirmation by the owner every time; offline sends nothing and prompts for
// nothing; a pending change shows Finishing with Try again (which settles the stored change:
// the resume may re-send that identical stored candidate, never a new change).
import { Slot, router } from 'expo-router';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import * as LocalAuthentication from 'expo-local-authentication';
import { Text } from 'react-native';
import Devices from '../app/devices';
import { RingProvider, StatusRouter } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Machine, Snapshot } from '../ring/types';
import { strings } from '../strings';
import { host, snap } from '../../test/fixtures';

jest.mock('expo-local-authentication', () => ({
  SecurityLevel: { NONE: 0, SECRET: 1, BIOMETRIC_WEAK: 2, BIOMETRIC_STRONG: 3 },
  getEnrolledLevelAsync: jest.fn(),
  authenticateAsync: jest.fn(),
}));

const la = LocalAuthentication as jest.Mocked<typeof LocalAuthentication>;
let mockLocked = false;
jest.mock('../security/AppLockProvider', () => ({
  useAppLock: () => ({ locked: mockLocked, isLocked: () => mockLocked }),
}));

const online = { kind: 'online' as const };
const work: Machine = { enrollmentId: 'enr-work', kind: 'computer', name: 'work', memberKeys: ['key-work', 'key-work-desk'], isMe: false, presence: online };
const own: Machine = { enrollmentId: 'enr-own', kind: 'mobile', name: 'Pixel', memberKeys: ['me-key'], isMe: true, presence: online };

function ringSnap(over: Partial<Snapshot> = {}): Snapshot {
  return snap([host('work', online, { kind: 'ready' })], { machines: [work, own], ...over });
}

function start(prepare: (fake: FakeRingClient) => void = () => {}) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(ringSnap());
  prepare(fake);
  renderRouter(
    {
      _layout: () => <RingProvider client={fake}><StatusRouter /><Slot /></RingProvider>,
      devices: Devices,
      pair: () => <Text>pair screen</Text>,
      inbox: () => <Text>inbox screen</Text>,
      'add-machine': () => <Text>add machine screen</Text>,
    },
    { initialUrl: '/devices' },
  );
  return fake;
}

async function flush() {
  await act(async () => {
    for (let i = 0; i < 10; i += 1) await Promise.resolve();
  });
}

async function removeRow(id: string) {
  fireEvent.press(screen.getByTestId(`devices-remove-${id}`));
  await act(async () => {
    fireEvent.press(screen.getByTestId('devices-remove-confirm'));
  });
  await flush();
}

const sent = (fake: FakeRingClient) => fake.calls.filter((c) => c.startsWith('removeMachine:'));

beforeEach(() => {
  mockLocked = false;
  jest.clearAllMocks();
  la.getEnrolledLevelAsync.mockResolvedValue(1 as never);
  la.authenticateAsync.mockResolvedValue({ success: true } as never);
});

it('lists every machine with Remove, this phone included, and the Relay info', () => {
  start();
  expect(screen.getByTestId('devices-remove-enr-work')).toBeTruthy();
  expect(screen.getByTestId('devices-remove-enr-own')).toBeTruthy();
  expect(screen.getByText(`Pixel${strings.devices.thisPhone}`)).toBeTruthy();
  expect(screen.getByTestId('devices-relay').props.children).toBe(fakeSummary.relayUrl);
  // The local "Unpair this phone" is gone from Your devices.
  expect(screen.queryByTestId('devices-unpair')).toBeNull();
  expect(screen.queryByText(/Unpair/)).toBeNull();
});

it('asks for a fresh confirmation on every removal, with the fixed title, after the sheet', async () => {
  const fake = start((f) => { f.removeResult = { failure: { kind: 'ring-change', code: 'refused' } }; });
  fireEvent.press(screen.getByTestId('devices-remove-enr-work'));
  expect(screen.getByText(strings.devices.removeConfirmTitle('work'))).toBeTruthy();
  expect(screen.getByText(strings.devices.removeConfirmBody('work'))).toBeTruthy();
  // The sheet alone prompts for nothing and sends nothing.
  expect(la.authenticateAsync).not.toHaveBeenCalled();
  await act(async () => {
    fireEvent.press(screen.getByTestId('devices-remove-confirm'));
  });
  await flush();
  expect(la.authenticateAsync).toHaveBeenCalledTimes(1);
  expect(la.authenticateAsync.mock.calls[0][0]).toEqual(expect.objectContaining({ promptMessage: strings.biometric.promptRemove }));
  expect(sent(fake)).toEqual(['removeMachine:enr-work']);
  expect(screen.getByTestId('devices-remove-message').props.children).toBe(strings.devices.removeRefused);
  // Again: prompted again (no cached confirmation).
  await removeRow('enr-work');
  expect(la.authenticateAsync).toHaveBeenCalledTimes(2);
  expect(sent(fake)).toHaveLength(2);
});

it('cancelling the sheet or the prompt sends nothing', async () => {
  const fake = start();
  fireEvent.press(screen.getByTestId('devices-remove-enr-work'));
  fireEvent.press(screen.getByTestId('devices-remove-cancel'));
  expect(screen.queryByTestId('devices-remove-sheet')).toBeNull();
  la.authenticateAsync.mockResolvedValue({ success: false, error: 'user_cancel' } as never);
  await removeRow('enr-work');
  expect(la.authenticateAsync).toHaveBeenCalledTimes(1);
  expect(sent(fake)).toEqual([]);
  expect(screen.queryByTestId('devices-remove-message')).toBeNull();
});

it('not connected: the offline text, no sheet, no prompt, no call', async () => {
  const fake = start((f) => f.emit(ringSnap({ link: { kind: 'waiting', retryInMs: 1000, error: 'x' } })));
  fireEvent.press(screen.getByTestId('devices-remove-enr-work'));
  await flush();
  expect(screen.queryByTestId('devices-remove-sheet')).toBeNull();
  expect(screen.getByTestId('devices-remove-message').props.children).toBe(strings.devices.removeOffline);
  expect(la.authenticateAsync).not.toHaveBeenCalled();
  expect(sent(fake)).toEqual([]);
});

it.each([
  ['no credential', () => la.getEnrolledLevelAsync.mockResolvedValue(0 as never)],
  ['unavailable', () => la.authenticateAsync.mockResolvedValue({ success: false, error: 'not_enrolled' } as never)],
  ['failed', () => la.authenticateAsync.mockResolvedValue({ success: false, error: 'lockout' } as never)],
])('%s: refused with the confirm text, nothing sent', async (_name, arrange) => {
  const fake = start();
  arrange();
  await removeRow('enr-work');
  expect(screen.getByTestId('devices-remove-message').props.children).toBe(strings.devices.confirmUnavailable);
  expect(sent(fake)).toEqual([]);
});

it('locked: the sheet does not open, and a lock during the prompt sends nothing', async () => {
  const fake = start();
  mockLocked = true;
  fireEvent.press(screen.getByTestId('devices-remove-enr-work'));
  expect(screen.queryByTestId('devices-remove-sheet')).toBeNull();
  mockLocked = false;
  fireEvent.press(screen.getByTestId('devices-remove-enr-work'));
  la.authenticateAsync.mockImplementation(async () => {
    mockLocked = true;
    return { success: true } as never;
  });
  await act(async () => {
    fireEvent.press(screen.getByTestId('devices-remove-confirm'));
  });
  await flush();
  expect(sent(fake)).toEqual([]);
});

it('removing another machine drops its row', async () => {
  const fake = start();
  await removeRow('enr-work');
  expect(sent(fake)).toEqual(['removeMachine:enr-work']);
  expect(screen.queryByTestId('devices-remove-enr-work')).toBeNull();
  expect(screen).toHavePathname('/devices');
});

it('removing this phone (own text) goes to Pair with no notice', async () => {
  const fake = start();
  fireEvent.press(screen.getByTestId('devices-remove-enr-own'));
  expect(screen.getByText(strings.devices.removeSelfConfirmBody)).toBeTruthy();
  await act(async () => {
    fireEvent.press(screen.getByTestId('devices-remove-confirm'));
  });
  await flush();
  expect(sent(fake)).toEqual(['removeMachine:enr-own']);
  expect(fake.deviceStatus).toEqual({ kind: 'unpaired' });
  expect(screen).toHavePathname('/pair');
});

it.each([
  ['offline', strings.devices.removeOffline],
  ['uncertain', strings.devices.removeUncertain],
  ['refused', strings.devices.removeRefused],
  ['not_authorized', strings.devices.removeRefused],
  ['busy', strings.devices.removeBusy],
  ['something_new', strings.devices.removeFailed],
  ['conflict', strings.devices.removeFailed],
])('a failed removal (%s) shows its text', async (code, text) => {
  start((f) => { f.removeResult = { failure: { kind: 'ring-change', code } }; });
  await removeRow('enr-work');
  expect(screen.getByTestId('devices-remove-message').props.children).toBe(text);
});

it('an uncertain removal shows Finishing; Try again settles it without a new removal', async () => {
  const fake = start((f) => { f.removeResult = { failure: { kind: 'ring-change', code: 'uncertain' } }; });
  await removeRow('enr-work');
  expect(screen.getByTestId('devices-finishing').props.children).toBe(strings.devices.finishing('work'));
  expect(screen.getByTestId('devices-try-again')).toHaveTextContent(strings.devices.tryAgain);
  fireEvent.press(screen.getByTestId('devices-try-again'));
  expect(fake.calls).toContain('checkPending');
  // Try again starts no new removal (the core's resume may re-send the identical stored
  // candidate; it never builds a new change).
  expect(sent(fake)).toEqual(['removeMachine:enr-work']);
});

it.each([
  ['approve' as const, strings.devices.finishingUnknownApprove],
  ['remove' as const, strings.devices.finishingUnknownRemove],
])('a pending %s without a name shows its own Finishing line', (kind, text) => {
  start((f) => f.emit(ringSnap({ pending: { kind, selfRemoval: false } })));
  expect(screen.getByTestId('devices-finishing').props.children).toBe(text);
});

it('a confirmed not-done removal shows the removal failure once', async () => {
  const fake = start();
  act(() => fake.emit(ringSnap({ outcome: { kind: 'not-done', op: 'remove', standaloneRemoved: false } })));
  await flush();
  expect(screen.getByTestId('devices-outcome').props.children).toBe(strings.devices.removeFailed);
});

it('locking during an in-flight removal cancels the native change', async () => {
  const fake = start((f) => { f.removeResult = 'hold'; });
  await removeRow('enr-work');
  expect(sent(fake)).toEqual(['removeMachine:enr-work']);
  expect(fake.calls).not.toContain('cancelApproval');
  mockLocked = true;
  await act(async () => fake.emit({ ...fake.snapshot() }));
  await flush();
  expect(fake.calls).toContain('cancelApproval');
});

it('leaving Your devices during an in-flight removal cancels the native change', async () => {
  const fake = start((f) => { f.removeResult = 'hold'; });
  await removeRow('enr-work');
  act(() => router.replace('/inbox'));
  await flush();
  expect(fake.calls).toContain('cancelApproval');
});

it('the remove sheet\'s Cancel uses its own label and sends nothing', () => {
  const fake = start();
  fireEvent.press(screen.getByTestId('devices-remove-enr-work'));
  expect(screen.getByTestId('devices-remove-cancel')).toHaveTextContent(strings.devices.cancel);
  fireEvent.press(screen.getByTestId('devices-remove-cancel'));
  expect(fake.calls).not.toContain('cancelApproval');
  expect(sent(fake)).toEqual([]);
});

it('a pending change from an earlier run shows Finishing; a not-done approval shows once', async () => {
  const fake = start((f) => f.emit(ringSnap({ pending: { kind: 'approve', targetName: 'lab', selfRemoval: false } })));
  expect(screen.getByTestId('devices-finishing').props.children).toBe(strings.devices.finishing('lab'));
  act(() => fake.emit(ringSnap({ outcome: { kind: 'not-done', op: 'approve', standaloneRemoved: false } })));
  await flush();
  expect(screen.queryByTestId('devices-finishing')).toBeNull();
  expect(screen.getByTestId('devices-outcome').props.children).toBe(strings.addMachine.notDone);
  expect(fake.calls).toContain('dismissOutcome');
  expect(fake.snapshot().outcome).toBeUndefined();
});

it('Add a machine opens its screen', () => {
  start();
  fireEvent.press(screen.getByTestId('devices-add-machine'));
  expect(screen).toHavePathname('/add-machine');
});

it('labels rows with the Desktop\'s words, and this phone\'s own row has no status offline', () => {
  const box: Machine = { enrollmentId: 'enr-box', kind: 'daemon', name: 'box', memberKeys: ['key-box'], isMe: false, presence: online };
  const fake = start((f) => f.emit(ringSnap({ machines: [work, box, own], link: { kind: 'idle' } })));
  const row = (id: string) => screen.getByTestId(`devices-machine-${id}`);
  const { within } = jest.requireActual('expo-router/testing-library');
  expect(within(row('enr-work')).getByText('Computer')).toBeTruthy();
  expect(within(row('enr-box')).getByText('Computer without a window')).toBeTruthy();
  expect(within(row('enr-own')).getByText('Phone')).toBeTruthy();
  expect(screen.queryByText('Desktop')).toBeNull();
  expect(screen.queryByText('Host')).toBeNull();
  // Offline: the own row says nothing (no "Connection status unknown").
  expect(screen.queryByTestId('devices-status-Pixel')).toBeNull();
  expect(screen.queryByText(strings.devices.unknown)).toBeNull();
  // Connected: the own row shows its presence again.
  act(() => fake.emit(ringSnap({ machines: [work, box, own], members: [{ signKey: 'me-key', name: 'Pixel', role: 'mobile', presence: online, isMe: true }] })));
  expect(screen.getByTestId('devices-status-Pixel')).toBeTruthy();
});

it('refreshes when it is pulled down', async () => {
  const fake = start();
  await act(async () => { screen.getByTestId('devices').props.refreshControl.props.onRefresh(); });
  expect(fake.calls).toContain('refresh');
});
