import MainTabs from '../app/(tabs)/_layout';
import Projects from '../app/projects';
import Board from '../screens/Board';
import Terminals from '../screens/Terminals';
import Settings from '../screens/Settings';
import { act, fireEvent, renderRouter, screen, waitFor } from 'expo-router/testing-library';
import Inbox from '../screens/Inbox';
import Index from '../app/index';
import Pair from '../app/pair';
import ProjectScreen from '../app/project/[host]';
import Recover from '../app/recover';
import TerminalScreen from '../app/terminal/[host]/[id]';
import TerminalViewScreen from '../app/terminal/[host]/[id]/raw';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import { RingLayout } from '../ring/layout';
import { strings } from '../strings';

// The App lock (paired: locked at start) unlocks at its first prompt.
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

function start(fake: FakeRingClient, initialUrl = '/') {
  renderRouter(
    {
      _layout: () => <RingLayout client={fake} />,
      appearance: () => null,
      devices: () => null,
      about: () => null,
      help: () => null,
      notifications: () => null,
      usage: () => null,
      'app-lock': () => null,
      new: () => null,
      index: Index,
      pair: Pair,
      '(tabs)/_layout': MainTabs,
      '(tabs)/inbox': Inbox,
      '(tabs)/board': Board,
      '(tabs)/terminals': Terminals,
      projects: Projects,
      settings: Settings,
      licences: () => null,
      recover: Recover,
      'terminal/[host]/[id]': TerminalScreen,
      'terminal/[host]/[id]/raw': TerminalViewScreen,
      'project/[host]': ProjectScreen,
    },
    { initialUrl },
  );
}

describe('status routing in the root layout', () => {
  it('a rejected connect with lost keys leads from the Inbox to recovery, and reset to pairing', async () => {
    const fake = new FakeRingClient();
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    fake.failConnect = { kind: 'keys-unavailable' };
    start(fake);
    await waitFor(() => expect(screen).toHavePathname('/recover'));
    expect(screen.getByText(strings.recover.body)).toBeTruthy();
    await act(async () => {
      fireEvent.press(screen.getByText(strings.recover.reset));
    });
    await waitFor(() => expect(screen).toHavePathname('/pair'));
    expect(fake.calls).toContain('forget');
  });

  it('a pairing that fails on lost keys leads to recovery', async () => {
    const fake = new FakeRingClient();
    start(fake);
    await waitFor(() => expect(screen).toHavePathname('/pair'));
    fake.failNextPair('keys_unavailable');
    fake.deviceStatus = { kind: 'keys-unavailable' };
    fireEvent.press(screen.getByText(strings.pair.pasteTab));
    fireEvent.changeText(screen.getByTestId('pair-text'), 'osp1.offer');
    await act(async () => {
      fireEvent.press(screen.getByText(strings.pair.useCode));
    });
    await waitFor(() => expect(screen).toHavePathname('/recover'));
  });

  it('an unpaired phone opening a Terminal View goes to pairing, and never attaches', async () => {
    const fake = new FakeRingClient();
    start(fake, '/terminal/h/i/raw');
    await waitFor(() => expect(screen).toHavePathname('/pair'));
    expect(fake.calls.some((c) => c.startsWith('openLive:'))).toBe(false);
  });

  it('an unpaired phone opening a Project\'s past sessions goes to pairing, and lists nothing', async () => {
    const fake = new FakeRingClient();
    start(fake, '/project/h?path=%2Fp&name=p');
    await waitFor(() => expect(screen).toHavePathname('/pair'));
    expect(fake.calls.some((c) => c.startsWith('listPastSessions:'))).toBe(false);
  });

  it.each(['/board', '/terminals', '/projects', '/settings', '/licences', '/devices', '/notifications', '/app-lock', '/help', '/about'])('an unpaired phone opening %s is redirected by the real guard', async path => {
    const fake = new FakeRingClient();
    start(fake, path);
    await waitFor(() => expect(screen).toHavePathname('/pair'));
    expect(fake.calls.some(c => /^(listProjects:|openChat:|openLive:)/.test(c))).toBe(false);
  });

});
