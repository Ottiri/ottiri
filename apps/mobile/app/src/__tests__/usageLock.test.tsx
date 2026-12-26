// No usage reads while the App lock covers the app: the screen stops polling, and the locked
// client refuses a read that was on its way.
import { Stack } from 'expo-router';
import { act, renderRouter } from 'expo-router/testing-library';
import Usage from '../app/usage';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import { RingError } from '../ring/types';
import { lockGuardedClient } from '../security/lockedClient';
import { USAGE_POLL_MS, usageStore } from '../ui/useUsage';
import { host, snap } from '../../test/fixtures';

let mockLocked = false;
jest.mock('../security/AppLockProvider', () => ({
  useAppLock: () => ({ locked: mockLocked, isLocked: () => mockLocked }),
}));

const reads = (f: FakeRingClient) => f.calls.filter((c) => c.startsWith('readUsage:'));
async function flush() {
  await act(async () => { for (let i = 0; i < 10; i++) await Promise.resolve(); });
}

beforeEach(() => {
  mockLocked = false;
  usageStore.useRing(null);
});
afterEach(() => jest.useRealTimers());

it('the Usage screen reads nothing while locked, and again once unlocked', async () => {
  jest.useFakeTimers();
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  const hosts = [host('work', { kind: 'online' }, { kind: 'ready' })];
  fake.emit(snap(hosts));
  renderRouter({
    _layout: () => <RingProvider client={fake}><Stack /></RingProvider>,
    usage: Usage,
  }, { initialUrl: '/usage' });
  await flush();
  expect(reads(fake)).toHaveLength(3);
  mockLocked = true;
  act(() => fake.emit(snap(hosts, { rosterVersion: 5 })));
  await act(async () => { jest.advanceTimersByTime(3 * USAGE_POLL_MS); });
  await flush();
  expect(reads(fake)).toHaveLength(3);
  mockLocked = false;
  act(() => fake.emit(snap(hosts, { rosterVersion: 6 })));
  await flush();
  expect(reads(fake)).toHaveLength(6);
});

it('the locked client refuses a usage read and sends nothing', async () => {
  const fake = new FakeRingClient();
  let locked = true;
  const c = lockGuardedClient(fake, () => locked);
  await expect(c.readUsage('h', 'claude')).rejects.toEqual(new RingError({ kind: 'stale', reason: 'locked' }));
  expect(fake.calls).toEqual([]);
  locked = false;
  await expect(c.readUsage('h', 'claude')).resolves.toBe('{}');
});
