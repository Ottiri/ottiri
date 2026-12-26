// Why this phone is on Pair by itself: a verified removal, or a join
// that did not happen. The notice shows first; Pair again opens the scanner.
import { Slot } from 'expo-router';
import { fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import { Text } from 'react-native';
import Pair from '../app/pair';
import { RingProvider, StatusRouter } from '../ring/context';
import { FakeRingClient } from '../ring/fake';
import type { AsideNotice } from '../ring/types';
import { strings } from '../strings';

jest.mock('expo-device', () => ({ modelName: 'Pixel 9' }));
jest.mock('expo-clipboard', () => ({ getStringAsync: jest.fn(async () => '') }));
jest.mock('expo-camera', () => {
  const { View } = require('react-native');
  return {
    useCameraPermissions: () => [{ granted: true, canAskAgain: true }, jest.fn()],
    CameraView: (props: object) => <View testID="pair-camera" {...props} />,
  };
});

function start(notice?: AsideNotice, initialUrl = '/pair') {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'unpaired', notice };
  renderRouter(
    {
      _layout: () => <RingProvider client={fake}><StatusRouter /><Slot /></RingProvider>,
      pair: Pair,
      inbox: () => <Text>inbox screen</Text>,
    },
    { initialUrl },
  );
  return fake;
}

it.each([
  ['removed' as const, strings.pair.removedNotice, 'This phone was removed from your Ring and no longer has access. Pair again'],
  // This phone's own interrupted join was checked and did not happen: never a silent drop.
  ['join-not-done' as const, strings.pairErrors.not_committed, 'Your computer didn\'t add this phone. Choose Pair a phone again in Ottiri on your computer, then try again.'],
])('the %s notice shows first, then Pair again opens the scanner', (reason, key, text) => {
  const fake = start({ reason, ringId: 'old-ring', atMs: 1 });
  expect(screen.getByTestId('pair-notice').props.children).toBe(key);
  expect(key).toBe(text);
  expect(screen.queryByTestId('pair-camera')).toBeNull();
  expect(screen.queryByTestId('pair-intro')).toBeNull();
  fireEvent.press(screen.getByTestId('pair-again'));
  expect(screen.queryByTestId('pair-notice')).toBeNull();
  expect(screen.getByTestId('pair-camera')).toBeTruthy();
  expect(screen.getByTestId('pair-intro')).toBeTruthy();
  expect(fake.calls).not.toContain('pair');
});

it('a removal of this phone by itself (no notice) shows Pair directly', () => {
  start(undefined);
  expect(screen.queryByTestId('pair-notice')).toBeNull();
  expect(screen.getByTestId('pair-camera')).toBeTruthy();
});

it('a removed phone on the Inbox is routed to Pair and sees the notice', () => {
  start({ reason: 'removed', ringId: 'old-ring', atMs: 1 }, '/inbox');
  expect(screen).toHavePathname('/pair');
  expect(screen.getByTestId('pair-notice').props.children).toBe(strings.pair.removedNotice);
});
