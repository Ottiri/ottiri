// The native adapter with the real generated FfiError, enums and tagged unions (only the
// native calls are stubbed): Ring-change errors keep their codes, the words check never echoes,
// machines, pending changes, outcomes and the unpaired notices convert, and nothing is sent
// while locked.

const mockHandle: Record<string, jest.Mock> = {};
const mockCheck = jest.fn();

jest.mock('../../modules/ottiri-ffi/src/generated/ottiri_ffi-ffi', () => ({
  __esModule: true,
  default: new Proxy({}, { get: () => () => { throw new Error('native'); } }),
}));
jest.mock('ottiri-ffi', () => {
  const g = jest.requireActual('../../modules/ottiri-ffi/src/generated/ottiri_ffi');
  return { ...g, RingHandle: { open: () => mockHandle }, checkDeviceCode: (t: string) => mockCheck(t) };
});
jest.mock('../../modules/ottiri-vault/src', () => ({ __esModule: true, default: { ensureInstalled: () => '/data' } }));
jest.mock('../../modules/ottiri-push/src', () => ({ __esModule: true, default: null }));

import {
  AsideReason,
  DeviceStatus,
  FfiError,
  Link,
  MachineKind,
  OpOutcome,
  PendingOpKind,
  PresenceView,
} from '../../modules/ottiri-ffi/src/generated/ottiri_ffi';
import { createNativeRingClient, failure, snapshot } from '../ring/native';
import { RingError } from '../ring/types';
import { lockGuardedClient } from '../security/lockedClient';

beforeEach(() => {
  for (const k of Object.keys(mockHandle)) delete mockHandle[k];
  Object.assign(mockHandle, {
    dispose: jest.fn(),
    status: jest.fn(() => new DeviceStatus.Unpaired({ notice: undefined, joining: false })),
    approveDeviceCode: jest.fn(),
    removeMachine: jest.fn(),
    cancelApproval: jest.fn(),
    checkPending: jest.fn(),
    dismissOutcome: jest.fn(),
  });
  mockCheck.mockReset();
});

it.each(['invalid_code', 'unknown_word', 'not_found', 'closed', 'expired', 'already_used', 'not_approver', 'not_authorized',
  'offline', 'cancelled', 'conflict', 'refused', 'uncertain', 'busy', 'not_done_standalone'])(
  'FfiError.Ring %s keeps its code', (code) => {
    expect(failure(new FfiError.Ring({ code }))).toEqual({ kind: 'ring-change', code });
  });

it('approve and remove reject with the Ring-change code; the result converts', async () => {
  const c = createNativeRingClient();
  mockHandle.approveDeviceCode.mockResolvedValueOnce({ enrollmentId: 'e1', kind: MachineKind.Daemon, names: ['lab'], replacedStandalone: true });
  await expect(c.approveDeviceCode('w1 w2')).resolves.toEqual({ enrollmentId: 'e1', kind: 'daemon', names: ['lab'], replacedStandalone: true });
  expect(mockHandle.approveDeviceCode).toHaveBeenCalledWith('w1 w2');
  mockHandle.approveDeviceCode.mockRejectedValueOnce(new FfiError.Ring({ code: 'uncertain' }));
  await expect(c.approveDeviceCode('w')).rejects.toEqual(new RingError({ kind: 'ring-change', code: 'uncertain' }));
  mockHandle.removeMachine.mockRejectedValueOnce(new FfiError.Ring({ code: 'offline' }));
  const err = await c.removeMachine('e2').catch((x) => x);
  expect(err).toBeInstanceOf(RingError);
  expect(err.failure).toEqual({ kind: 'ring-change', code: 'offline' });
  mockHandle.removeMachine.mockRejectedValueOnce(new FfiError.NotPaired());
  await expect(c.removeMachine('e2')).rejects.toEqual(new RingError({ kind: 'not-paired' }));
  c.cancelApproval();
  c.checkPending();
  c.dismissOutcome();
  expect(mockHandle.cancelApproval).toHaveBeenCalled();
  expect(mockHandle.checkPending).toHaveBeenCalled();
  expect(mockHandle.dismissOutcome).toHaveBeenCalled();
});

it('the words check answers the code only, never throws', () => {
  const c = createNativeRingClient();
  mockCheck.mockImplementationOnce(() => undefined);
  expect(c.checkDeviceCode('a b c d e f g h')).toEqual({ ok: true });
  mockCheck.mockImplementationOnce(() => { throw new FfiError.Ring({ code: 'unknown_word' }); });
  expect(c.checkDeviceCode('secretword')).toEqual({ ok: false, code: 'unknown_word' });
  mockCheck.mockImplementationOnce(() => { throw new Error('boom'); });
  expect(c.checkDeviceCode('x')).toEqual({ ok: false, code: 'invalid_code' });
});

it('the unpaired status carries the notice and joining', () => {
  const c = createNativeRingClient();
  mockHandle.status.mockReturnValueOnce(new DeviceStatus.Unpaired({ notice: { reason: AsideReason.Removed, ringId: 'r', atMs: 7n }, joining: false }));
  expect(c.status()).toEqual({ kind: 'unpaired', notice: { reason: 'removed', ringId: 'r', atMs: 7 } });
  mockHandle.status.mockReturnValueOnce(new DeviceStatus.Unpaired({ notice: { reason: AsideReason.JoinNotDone, ringId: 'r', atMs: 8n }, joining: false }));
  expect(c.status()).toEqual({ kind: 'unpaired', notice: { reason: 'join-not-done', ringId: 'r', atMs: 8 } });
  mockHandle.status.mockReturnValueOnce(new DeviceStatus.Unpaired({ notice: undefined, joining: true }));
  expect(c.status()).toEqual({ kind: 'unpaired', joining: true });
});

it('machines, a pending change and an outcome convert', () => {
  const s = snapshot({
    link: new Link.Connected({ limited: false }),
    me: undefined, members: [], hosts: [], rosterVersion: 2n, entitlement: undefined, relayHosted: false,
    notice: undefined, ringId: 'r',
    machines: [
      { enrollmentId: 'e1', kind: MachineKind.Computer, name: 'work', memberKeys: ['a', 'b'], isMe: false, presence: new PresenceView.Online({ since: 5n }) },
      { enrollmentId: 'e2', kind: MachineKind.Mobile, name: 'Pixel', memberKeys: ['m'], isMe: true, presence: new PresenceView.Unknown() },
      { enrollmentId: 'e3', kind: MachineKind.Daemon, name: 'lab', memberKeys: ['l'], isMe: false, presence: new PresenceView.Unknown() },
    ],
    pending: { kind: PendingOpKind.Remove, targetName: 'work', selfRemoval: false },
    outcome: new OpOutcome.NotDone({ kind: PendingOpKind.Approve, standaloneRemoved: true }),
  } as never);
  expect(s.machines).toEqual([
    { enrollmentId: 'e1', kind: 'computer', name: 'work', memberKeys: ['a', 'b'], isMe: false, presence: { kind: 'online', since: 5 } },
    { enrollmentId: 'e2', kind: 'mobile', name: 'Pixel', memberKeys: ['m'], isMe: true, presence: { kind: 'unknown' } },
    { enrollmentId: 'e3', kind: 'daemon', name: 'lab', memberKeys: ['l'], isMe: false, presence: { kind: 'unknown' } },
  ]);
  expect(s.pending).toEqual({ kind: 'remove', targetName: 'work', selfRemoval: false });
  expect(s.outcome).toEqual({ kind: 'not-done', op: 'approve', standaloneRemoved: true });
  const done = snapshot({ link: new Link.Idle(), members: [], hosts: [], rosterVersion: 0n, relayHosted: false, machines: [],
    outcome: new OpOutcome.Done({ kind: PendingOpKind.Approve, names: ['lab'] }) } as never);
  expect(done.outcome).toEqual({ kind: 'done', op: 'approve', names: ['lab'] });
  expect(done.pending).toBeUndefined();
});

it('locked: approve and remove reach no native call', async () => {
  const c = lockGuardedClient(createNativeRingClient(), () => true);
  await expect(c.approveDeviceCode('w')).rejects.toEqual(new RingError({ kind: 'stale', reason: 'locked' }));
  await expect(c.removeMachine('e')).rejects.toEqual(new RingError({ kind: 'stale', reason: 'locked' }));
  expect(mockHandle.approveDeviceCode).not.toHaveBeenCalled();
  expect(mockHandle.removeMachine).not.toHaveBeenCalled();
});
