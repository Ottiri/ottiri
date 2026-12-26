// An unpaired phone (removed, set aside, removed by itself) leaves every screen for Pair,
// not only the ones on a list: Add a machine, Usage and an open Terminal included. Leaving
// cancels what the screen had pending.
import { act, fireEvent, renderRouter, screen, waitFor } from 'expo-router/testing-library';
import MainTabs from '../app/(tabs)/_layout';
import AddMachine from '../app/add-machine';
import Index from '../app/index';
import Pair from '../app/pair';
import TerminalScreen from '../app/terminal/[host]/[id]';
import Usage from '../app/usage';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import { RingLayout } from '../ring/layout';
import type { DeviceStatus } from '../ring/types';
import Inbox from '../screens/Inbox';
import { strings } from '../strings';
import { usageStore } from '../ui/useUsage';
import { Text } from 'react-native';
import { host, snap, terminal } from '../../test/fixtures';

jest.mock('expo-local-authentication', () => ({
  SecurityLevel: { NONE: 0, SECRET: 1, BIOMETRIC_WEAK: 2, BIOMETRIC_STRONG: 3 },
  getEnrolledLevelAsync: jest.fn(async () => 1),
  authenticateAsync: jest.fn(async () => ({ success: true })),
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

const online = { kind: 'online' as const, since: 1 };

function start(initialUrl: string) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(snap([host('h', online, { kind: 'ready' }, [terminal('t1')], { sessionEpoch: 1, listRevision: 1 })]));
  renderRouter(
    {
      _layout: () => <RingLayout client={fake} />,
      index: Index,
      pair: Pair,
      '(tabs)/_layout': MainTabs,
      '(tabs)/inbox': Inbox,
      '(tabs)/projects': () => null,
      '(tabs)/settings': () => null,
      'add-machine': AddMachine,
      usage: Usage,
      'terminal/[host]/[id]': TerminalScreen,
      devices: () => null,
      recover: () => null,
    },
    { initialUrl },
  );
  return fake;
}

async function unlock() {
  await act(async () => {
    for (let i = 0; i < 10; i += 1) await Promise.resolve();
  });
}

async function leaveRing(fake: FakeRingClient, status: DeviceStatus) {
  await act(async () => {
    fake.deviceStatus = status;
    fake.emit({ link: { kind: 'idle' }, members: [], hosts: [], rosterVersion: 0 });
  });
}

afterEach(() => usageStore.useRing(null));

const removed: DeviceStatus = { kind: 'unpaired', notice: { reason: 'removed', ringId: fakeSummary.ringId, atMs: 1 } };

it('a removal while adding a machine leaves for Pair and cancels the approval', async () => {
  const fake = start('/add-machine');
  fake.approveResult = 'hold';
  await unlock();
  expect(screen).toHavePathname('/add-machine');
  fireEvent.changeText(screen.getByTestId('add-machine-words'), 'apple banana cherry delta echo fox golf hotel');
  await act(async () => {
    fireEvent.press(screen.getByTestId('add-machine-submit'));
  });
  await unlock();
  expect(fake.calls).toContain('approveDeviceCode');
  await leaveRing(fake, removed);
  await waitFor(() => expect(screen).toHavePathname('/pair'));
  expect(fake.calls).toContain('cancelApproval');
  expect(screen.getByTestId('pair-notice').props.children).toBe(strings.pair.removedNotice);
});

it('a removal on Usage leaves for Pair', async () => {
  const fake = start('/usage');
  await unlock();
  expect(screen).toHavePathname('/usage');
  await leaveRing(fake, removed);
  await waitFor(() => expect(screen).toHavePathname('/pair'));
});

it('a removal on an open Terminal leaves for Pair', async () => {
  const fake = start('/terminal/key-h/t1');
  await unlock();
  expect(screen).toHavePathname('/terminal/key-h/t1');
  await leaveRing(fake, removed);
  await waitFor(() => expect(screen).toHavePathname('/pair'));
  expect(screen.getByTestId('pair-notice').props.children).toBe(strings.pair.removedNotice);
});

it('an unpaired phone opening Add a machine goes to Pair and approves nothing', async () => {
  const fake = new FakeRingClient();
  renderRouter(
    { _layout: () => <RingLayout client={fake} />, index: Index, pair: Pair, 'add-machine': AddMachine },
    { initialUrl: '/add-machine' },
  );
  await waitFor(() => expect(screen).toHavePathname('/pair'));
  expect(fake.calls).not.toContain('approveDeviceCode');
});
