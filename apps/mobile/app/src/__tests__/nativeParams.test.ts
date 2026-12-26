// Startup Parameters through the native adapter, with the real generated
// FfiError and records (only the native calls are stubbed): the Terminal's list and the
// offered lists convert, both error tags convert, and the four calls pass their arguments.

const mockHandle: Record<string, jest.Mock> = {};
const mockCheck = jest.fn();

jest.mock('../../modules/ottiri-ffi/src/generated/ottiri_ffi-ffi', () => ({
  __esModule: true,
  default: new Proxy({}, { get: () => () => { throw new Error('native'); } }),
}));
jest.mock('ottiri-ffi', () => {
  const g = jest.requireActual('../../modules/ottiri-ffi/src/generated/ottiri_ffi');
  return { ...g, RingHandle: { open: () => mockHandle }, checkStartupParameter: (t: string) => mockCheck(t) };
});
jest.mock('../../modules/ottiri-vault/src', () => ({ __esModule: true, default: { ensureInstalled: () => '/data' } }));
jest.mock('../../modules/ottiri-push/src', () => ({ __esModule: true, default: null }));

import {
  FfiError,
  HostSession,
  Link,
  PresenceView,
  PushHostState,
  RosterRole,
} from '../../modules/ottiri-ffi/src/generated/ottiri_ffi';
import { createNativeRingClient, failure, snapshot } from '../ring/native';
import { RingError } from '../ring/types';
import { lockGuardedClient } from '../security/lockedClient';
import { strings } from '../strings';
import { applyFailure } from '../ui/startupParameters';

beforeEach(() => {
  for (const k of Object.keys(mockHandle)) delete mockHandle[k];
  Object.assign(mockHandle, {
    dispose: jest.fn(),
    applyStartupParameters: jest.fn(async () => true),
    cancelStartupParameters: jest.fn(() => true),
    beginStartupParameters: jest.fn(() => BigInt(5)),
    addOfferedParameters: jest.fn(async () => undefined),
    removeOfferedParameter: jest.fn(async () => false),
  });
  mockCheck.mockReset();
});

const terminalView = (startupParameters: string[]) => ({
  id: 't1', agent: 'claude', cwd: '/p', title: undefined, customTitle: undefined, projectName: undefined,
  agentStatus: undefined, statusAtMs: undefined, completionAttention: undefined, lastLine: undefined,
  unread: false, exitCode: undefined, createdAtMs: 1n, skipPermissions: false, hasSession: true,
  startupParameters, prompt: undefined, sessionId: 's1',
});

it('the Terminal’s list and the offered lists convert', () => {
  const s = snapshot({
    link: new Link.Connected({ limited: false }),
    me: undefined, members: [], rosterVersion: 2n, entitlement: undefined, relayHosted: false,
    notice: undefined, ringId: 'r', machines: [], pending: undefined, outcome: undefined,
    hosts: [{
      member: { signKey: 'k', name: 'h', role: RosterRole.Daemon, presence: new PresenceView.Unknown(), isMe: false },
      session: new HostSession.Ready(), daemon: undefined, features: undefined,
      terminals: [terminalView(['--model opus', '--effort high']), { ...terminalView([]), id: 't2' }],
      stale: false, syncedAtMs: 1n, sessionEpoch: 1n, listRevision: 1n, push: new PushHostState.Off(),
    }],
    offeredParameters: [{ agent: 'claude', entries: ['--model opus'] }, { agent: 'pi', entries: ['--thinking high'] }],
  } as never);
  expect(s.hosts[0].terminals[0].startupParameters).toEqual(['--model opus', '--effort high']);
  expect(s.hosts[0].terminals[1].startupParameters).toEqual([]);
  expect(s.offeredParameters).toEqual({ claude: ['--model opus'], pi: ['--thinking high'] });
});

it('both error tags convert', () => {
  for (const reason of ['empty', 'too-long', 'control', 'too-many', 'duplicate']) {
    expect(failure(new FfiError.InvalidParameter({ reason }))).toEqual({ kind: 'invalid-parameter', reason });
  }
  expect(failure(new FfiError.InvalidParameter({ reason: 'future' }))).toEqual({
    kind: 'internal', message: 'invalid parameter: future',
  });
  expect(failure(new FfiError.ParameterRefused({ entry: '--api-key …', code: 'secret', reason: 'takes a credential' }))).toEqual({
    kind: 'parameter-refused', entry: '--api-key …', code: 'secret', reason: 'takes a credential',
  });
});

it('the four calls pass their arguments; the check never throws', async () => {
  const c = createNativeRingClient();
  await expect(c.applyStartupParameters('hk', 't1', ['--a'], 's1', 7, 42)).resolves.toBe(true);
  expect(mockHandle.applyStartupParameters).toHaveBeenCalledWith('hk', 't1', ['--a'], 's1', BigInt(7), BigInt(42));
  mockHandle.applyStartupParameters.mockRejectedValueOnce(
    new FfiError.ParameterRefused({ entry: '--resume x', code: 'managed', reason: 'r' }),
  );
  await expect(c.applyStartupParameters('hk', 't1', ['--resume x'], 's1', 7, 43)).rejects.toEqual(
    new RingError({ kind: 'parameter-refused', entry: '--resume x', code: 'managed', reason: 'r' }),
  );
  expect(c.beginStartupParameters()).toBe(5);
  expect(c.cancelStartupParameters(42)).toBe(true);
  expect(mockHandle.cancelStartupParameters).toHaveBeenCalledWith(BigInt(42));
  await c.addOfferedParameters('claude', ['--a']);
  expect(mockHandle.addOfferedParameters).toHaveBeenCalledWith('claude', ['--a']);
  await expect(c.removeOfferedParameter('claude', '--a')).resolves.toBe(false);
  expect(mockHandle.removeOfferedParameter).toHaveBeenCalledWith('claude', '--a');
  mockCheck.mockReturnValueOnce('--a');
  expect(c.checkStartupParameter(' --a ')).toEqual({ ok: true, entry: '--a' });
  mockCheck.mockImplementationOnce(() => { throw new FfiError.InvalidParameter({ reason: 'too-long' }); });
  expect(c.checkStartupParameter('x')).toEqual({ ok: false, reason: 'too-long' });
  mockCheck.mockImplementationOnce(() => { throw new FfiError.InvalidParameter({ reason: 'empty' }); });
  expect(c.checkStartupParameter(' ')).toEqual({ ok: false, reason: 'empty' });
});

it('locked: Apply and the offered list reach no native call; the check and a withdrawal do', async () => {
  const c = lockGuardedClient(createNativeRingClient(), () => true);
  const locked = new RingError({ kind: 'stale', reason: 'locked' });
  await expect(c.applyStartupParameters('hk', 't1', ['--a'], 's1', 1, 1)).rejects.toEqual(locked);
  await expect(c.addOfferedParameters('claude', ['--a'])).rejects.toEqual(locked);
  await expect(c.removeOfferedParameter('claude', '--a')).rejects.toEqual(locked);
  expect(mockHandle.applyStartupParameters).not.toHaveBeenCalled();
  expect(mockHandle.addOfferedParameters).not.toHaveBeenCalled();
  expect(mockHandle.removeOfferedParameter).not.toHaveBeenCalled();
  mockCheck.mockReturnValueOnce('--a');
  expect(c.checkStartupParameter('--a')).toEqual({ ok: true, entry: '--a' });
  expect(c.cancelStartupParameters(1)).toBe(true);
  expect(c.beginStartupParameters()).toBe(5);
});

it('a refusal code the app does not know shows the Daemon’s English reason', async () => {
  const c = createNativeRingClient();
  mockHandle.applyStartupParameters.mockRejectedValueOnce(
    new FfiError.ParameterRefused({ entry: '--x', code: 'futureCode', reason: 'is not allowed yet' }),
  );
  const e = await c.applyStartupParameters('hk', 't1', ['--x'], 's1', 7, 1).catch((x: unknown) => x);
  expect(e).toBeInstanceOf(RingError);
  const shown = applyFailure((e as RingError).failure, 'Claude Code', 'h', ['--x']);
  expect(shown).toEqual({ row: '--x', message: strings.params.refused('Claude Code', 'is not allowed yet') });
});
