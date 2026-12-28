// Pull to refresh: it always ends, runs once at a time and sends nothing while locked.
import * as Haptics from 'expo-haptics';
import fc from 'fast-check';
import { act, render } from '@testing-library/react-native';
import { AccessibilityInfo, Platform, Text } from 'react-native';
import { strings } from '../strings';
import { PULL_LIMIT_MS, PULL_SHOWN_MS, usePull } from '../ui/usePull';

jest.mock('expo-haptics', () => ({
  AndroidHaptics: { Context_Click: 'context-click' },
  performAndroidHapticsAsync: jest.fn(() => Promise.resolve()),
}));
const mockClient = { refresh: jest.fn<Promise<void>, []>() };
const mockLock = { locked: false };
jest.mock('../ring/context', () => ({ useRing: () => ({ client: mockClient }) }));
jest.mock('../security/AppLockProvider', () => ({
  useAppLock: () => ({ locked: mockLock.locked, isLocked: () => mockLock.locked }),
}));
jest.mock('../theme/AppearanceProvider', () => ({ useAppearance: () => ({ palette: {} }) }));

let now: ReturnType<typeof usePull>;
let more: (() => unknown) | undefined;
function List() {
  now = usePull(more);
  return <Text>{String(now.pulling)}</Text>;
}
const later = (ms: number, fails = false) => () =>
  new Promise<void>((ok, no) => setTimeout(() => (fails ? no(new Error('x')) : ok()), ms));
const pass = (ms: number) => act(async () => { await jest.advanceTimersByTimeAsync(ms); });
const pull = () => act(async () => { now.refreshControl.props.onRefresh(); });

const haptic = Haptics.performAndroidHapticsAsync as jest.Mock;
const os = Platform.OS;
beforeEach(() => {
  jest.useFakeTimers();
  mockLock.locked = false;
  more = undefined;
  mockClient.refresh.mockReset().mockResolvedValue(undefined);
  haptic.mockClear();
});
afterEach(() => {
  Platform.OS = os;
  jest.useRealTimers();
});

it('shows long enough to be seen, for as long as it takes, and never past the limit', async () => {
  // Some never answer (`null`), some fail.
  const part = fc.record({ ms: fc.option(fc.integer({ min: 0, max: 15_000 })), fails: fc.boolean() });
  const work = ({ ms, fails }: { ms: number | null; fails: boolean }) => (ms === null ? () => new Promise<void>(() => {}) : later(ms, fails));
  await fc.assert(
    fc.asyncProperty(part, fc.option(part), async (own, extra) => {
      mockClient.refresh.mockImplementation(work(own));
      more = extra ? work(extra) : undefined;
      const view = render(<List />);
      await pull();
      const longest = Math.max(own.ms ?? Infinity, extra ? (extra.ms ?? Infinity) : 0);
      const ends = Math.min(PULL_LIMIT_MS, Math.max(PULL_SHOWN_MS, longest));
      await pass(ends - 1);
      expect(now.pulling).toBe(true);
      await pass(2);
      expect(now.pulling).toBe(false);
      view.unmount();
    }),
    { numRuns: 40 },
  );
});

it('a second pull starts nothing, and the next one after the end does', async () => {
  mockClient.refresh.mockImplementation(later(2000));
  render(<List />);
  await pull();
  await pull();
  expect(mockClient.refresh).toHaveBeenCalledTimes(1);
  await pass(2001);
  await pull();
  expect(mockClient.refresh).toHaveBeenCalledTimes(2);
});

it('sends nothing while locked, and a lock ends the one that runs without touching the next', async () => {
  mockLock.locked = true;
  const view = render(<List />);
  await pull();
  expect(mockClient.refresh).not.toHaveBeenCalled();
  mockLock.locked = false;
  view.rerender(<List />);
  mockClient.refresh.mockImplementation(later(2000));
  await pull();
  mockLock.locked = true;
  view.rerender(<List />);
  expect(now.pulling).toBe(false);
  mockLock.locked = false;
  view.rerender(<List />);
  await pass(1000);
  await pull();
  // The first would have ended now.
  await pass(1100);
  expect(now.pulling).toBe(true);
});

it('taps once on Android, leaves the tap to the system on the iPhone, and tells a screen reader', async () => {
  const say = jest.spyOn(AccessibilityInfo, 'announceForAccessibility').mockImplementation(() => {});
  Platform.OS = 'android';
  const view = render(<List />);
  await pull();
  await pull();
  expect(haptic).toHaveBeenCalledTimes(1);
  expect(say).toHaveBeenCalledWith(strings.overview.refreshing);
  view.unmount();
  haptic.mockClear();
  Platform.OS = 'ios';
  render(<List />);
  await pull();
  expect(haptic).not.toHaveBeenCalled();
});
