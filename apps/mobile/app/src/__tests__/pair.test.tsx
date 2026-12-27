import { Slot } from 'expo-router';
import { act, fireEvent, renderRouter, screen, waitFor } from 'expo-router/testing-library';
import { AppState, DeviceEventEmitter, Dimensions, Platform, Text } from 'react-native';
import { SafeAreaInsetsContext } from 'react-native-safe-area-context';
import { within } from '@testing-library/react-native';
import Pair from '../app/pair';
import { RingProvider } from '../ring/context';
import { FakeRingClient } from '../ring/fake';
import { strings } from '../strings';

let mockLocked = false;
jest.mock('../security/AppLockProvider', () => ({ useAppLock: () => ({ isLocked: () => mockLocked }) }));
jest.mock('expo-device', () => ({ modelName: 'Pixel 9' }));
jest.mock('expo-clipboard', () => ({ __esModule: true, getStringAsync: jest.fn(async () => ' osp1.from-clipboard ') }));
jest.mock('expo-camera', () => {
  const { View } = require('react-native');
  return {
    useCameraPermissions: () => [{ granted: true, canAskAgain: true }, jest.fn()],
    CameraView: (props: object) => <View testID="pair-camera" {...props} />,
  };
});

function start(fake = new FakeRingClient()) {
  renderRouter(
    {
      _layout: () => (
        <SafeAreaInsetsContext.Provider value={{ top: 0, bottom: 34, left: 0, right: 0 }}>
          <RingProvider client={fake}>
            <Slot />
          </RingProvider>
        </SafeAreaInsetsContext.Provider>
      ),
      pair: Pair,
      inbox: () => <Text>inbox screen</Text>,
    },
    { initialUrl: '/pair' },
  );
  return fake;
}

async function paste(text: string) {
  fireEvent.press(screen.getByText(strings.pair.pasteTab));
  fireEvent.changeText(screen.getByTestId('pair-text'), text);
  await act(async () => {
    fireEvent.press(screen.getByText(strings.pair.useCode));
  });
}

function emitKeyboardFrame(event: 'keyboardDidShow' | 'keyboardDidChangeFrame', height: number, screenY = Dimensions.get('window').height - height) {
  act(() => DeviceEventEmitter.emit(event, { endCoordinates: { height, screenY } }));
}

describe('pairing', () => {
  it('pastes a code and pairs at once with the name typed on the input screen (no confirm step)', async () => {
    const fake = start();
    expect(screen.getByTestId('pair-name').props.value).toBe('Pixel 9');
    fireEvent.changeText(screen.getByTestId('pair-name'), 'My phone');
    fireEvent.press(screen.getByText(strings.pair.pasteTab));
    fireEvent.changeText(screen.getByTestId('pair-text'), 'osp1.offer');
    await act(async () => {
      fireEvent.press(screen.getByText(strings.pair.useCode));
    });
    expect(fake.pairedWith).toEqual({ offer: 'osp1.offer', name: 'My phone' });
    await waitFor(() => expect(screen).toHavePathname('/inbox'));
  });

  it.each([
    { platform: 'ios', version: '26.0', bottomWithKeyboard: 240 },
    { platform: 'android', version: 35, bottomWithKeyboard: 240 },
    { platform: 'android', version: 34, bottomWithKeyboard: 34 },
  ] as const)('applies the $platform $version synthetic keyboard inset and submits the whole offer on one simulated press', async ({ platform, version, bottomWithKeyboard }) => {
    const os = jest.replaceProperty(Platform, 'OS', platform);
    const osVersion = jest.spyOn(Platform, 'Version', 'get').mockReturnValue(version);
    try {
      const fake = start();
      const preview = jest.spyOn(fake, 'parseOffer');
      fireEvent.press(screen.getByTestId('pair-tab-paste'));
      const form = screen.getByTestId('pair-form');
      const input = screen.getByLabelText(strings.pair.textLabel);
      const inputScreen = screen.getByTestId('pair-input-screen');
      // Continue is outside the scroll responder; the form opts into handling taps on Paste.
      expect(within(form).queryByTestId('pair-continue')).toBeNull();
      expect(within(form).getByTestId('pair-paste')).toBeTruthy();
      expect(form.props.keyboardShouldPersistTaps).toBe('handled');
      expect(input).toHaveStyle({ maxHeight: 112 });
      expect(input.props.scrollEnabled).toBe(true);
      expect(inputScreen).toHaveStyle({ paddingBottom: 34 });

      const offer = `osp1.${'long-pairing-text-'.repeat(100)}`;
      fireEvent.changeText(input, ` ${offer} `);
      emitKeyboardFrame('keyboardDidShow', 240);
      expect(inputScreen).toHaveStyle({ paddingBottom: bottomWithKeyboard });

      await act(async () => fireEvent.press(screen.getByTestId('pair-continue')));
      expect(preview).toHaveBeenCalledTimes(1);
      expect(preview).toHaveBeenCalledWith(offer);
      expect(fake.pairedWith).toEqual({ offer, name: 'Pixel 9' });
      expect(fake.calls.filter(c => c === 'pair')).toHaveLength(1);
      expect(screen).toHavePathname('/inbox');
    } finally {
      act(() => DeviceEventEmitter.emit('keyboardDidHide'));
      osVersion.mockRestore();
      os.restore();
    }
  });
  it('updates the iOS inset on synthetic frame changes without a hide event', () => {
    const os = jest.replaceProperty(Platform, 'OS', 'ios');
    try {
      start();
      fireEvent.press(screen.getByTestId('pair-tab-paste'));
      const inputScreen = screen.getByTestId('pair-input-screen');
      emitKeyboardFrame('keyboardDidShow', 240);
      expect(inputScreen).toHaveStyle({ paddingBottom: 240 });
      emitKeyboardFrame('keyboardDidChangeFrame', 300);
      expect(inputScreen).toHaveStyle({ paddingBottom: 300 });
      emitKeyboardFrame('keyboardDidChangeFrame', 180);
      expect(inputScreen).toHaveStyle({ paddingBottom: 180 });
      // Drag a floating keyboard up from the dock and back down.
      emitKeyboardFrame('keyboardDidChangeFrame', 180, 100);
      expect(inputScreen).toHaveStyle({ paddingBottom: 34 });
      emitKeyboardFrame('keyboardDidChangeFrame', 180);
      expect(inputScreen).toHaveStyle({ paddingBottom: 180 });
      emitKeyboardFrame('keyboardDidChangeFrame', 180, Dimensions.get('window').height);
      expect(inputScreen).toHaveStyle({ paddingBottom: 34 });
    } finally {
      act(() => DeviceEventEmitter.emit('keyboardDidHide'));
      os.restore();
    }
  });

  it('uses the reported height instead of window height for synthetic iOS frames with zero screenY', () => {
    const os = jest.replaceProperty(Platform, 'OS', 'ios');
    try {
      start();
      fireEvent.press(screen.getByTestId('pair-tab-paste'));
      const inputScreen = screen.getByTestId('pair-input-screen');
      emitKeyboardFrame('keyboardDidShow', 260, 0);
      expect(inputScreen).toHaveStyle({ paddingBottom: 260 });
      emitKeyboardFrame('keyboardDidChangeFrame', 300, 0);
      expect(inputScreen).toHaveStyle({ paddingBottom: 300 });
      emitKeyboardFrame('keyboardDidChangeFrame', 0, 0);
      expect(inputScreen).toHaveStyle({ paddingBottom: 34 });
      emitKeyboardFrame('keyboardDidChangeFrame', Dimensions.get('window').height, 0);
      expect(inputScreen).toHaveStyle({ paddingBottom: 34 });
      emitKeyboardFrame('keyboardDidChangeFrame', 280, 0);
      act(() => DeviceEventEmitter.emit('keyboardDidHide'));
      expect(inputScreen).toHaveStyle({ paddingBottom: 34 });
    } finally {
      act(() => DeviceEventEmitter.emit('keyboardDidHide'));
      os.restore();
    }
  });

  it('a scanned code calls pair at once; no confirm button ever shows', async () => {
    const fake = start();
    fake.holdPair = true;
    const camera = screen.getByTestId('pair-camera');
    act(() => camera.props.onBarcodeScanned({ data: 'https://example.com' }));
    expect(fake.calls).not.toContain('pair');
    await act(async () => camera.props.onBarcodeScanned({ data: 'osp1.scanned' }));
    expect(fake.calls.filter((c) => c === 'pair')).toHaveLength(1);
    expect(fake.pairedWith).toEqual({ offer: 'osp1.scanned', name: 'Pixel 9' });
    expect(screen.getByTestId('pair-pairing')).toBeTruthy();
    // The old preview/confirm texts are gone.
    expect(screen.queryByText('Pair')).toBeNull();
    expect(screen.queryByText(/Continue only if/)).toBeNull();
    expect(screen.queryByText('Use a new code')).toBeNull();
    expect((strings.pair as Record<string, unknown>).confirm).toBeUndefined();
    expect((strings.pair as Record<string, unknown>).previewTitle).toBeUndefined();
    // A second scan of the same code during the pairing starts nothing.
    act(() => screen.queryByTestId('pair-camera')?.props.onBarcodeScanned({ data: 'osp1.scanned' }));
    expect(fake.calls.filter((c) => c === 'pair')).toHaveLength(1);
  });

  it('fills the text from the clipboard', async () => {
    start();
    fireEvent.press(screen.getByText(strings.pair.pasteTab));
    await act(async () => {
      fireEvent.press(screen.getByText(strings.pair.pasteButton));
    });
    expect(screen.getByTestId('pair-text').props.value).toBe('osp1.from-clipboard');
  });

  it('says when there is nothing to paste, and keeps the text that is there', async () => {
    const Clipboard = require('expo-clipboard');
    start();
    fireEvent.press(screen.getByText(strings.pair.pasteTab));
    fireEvent.changeText(screen.getByTestId('pair-text'), 'osp1.typed');
    for (const read of [async () => ' ', async () => { throw new Error('refused'); }]) {
      Clipboard.getStringAsync.mockImplementationOnce(read);
      await act(async () => { fireEvent.press(screen.getByTestId('pair-paste')); });
      expect(screen.getByText(strings.pair.pasteEmpty)).toBeTruthy();
      expect(screen.getByTestId('pair-text').props.value).toBe('osp1.typed');
    }
    await act(async () => { fireEvent.press(screen.getByTestId('pair-paste')); });
    expect(screen.queryByText(strings.pair.pasteEmpty)).toBeNull();
  });

  it('iOS: uses the system Paste button and never reads the clipboard by itself', () => {
    const Clipboard = require('expo-clipboard');
    let pressed: (data: { type: string; text: string }) => void = () => {};
    Clipboard.getStringAsync.mockClear();
    Clipboard.isPasteButtonAvailable = true;
    Clipboard.ClipboardPasteButton = ({ onPress }: { onPress: typeof pressed }) => { pressed = onPress; return null; };
    try {
      start();
      fireEvent.press(screen.getByText(strings.pair.pasteTab));
      expect(screen.queryByText(strings.pair.pasteButton)).toBeNull();
      act(() => pressed({ type: 'text', text: ' osp1.system\n' }));
      expect(screen.getByTestId('pair-text').props.value).toBe('osp1.system');
      expect(Clipboard.getStringAsync).not.toHaveBeenCalled();
    } finally {
      delete Clipboard.isPasteButtonAvailable;
      delete Clipboard.ClipboardPasteButton;
    }
  });

  it('refuses text that is not a pairing code, without pairing', async () => {
    const fake = start();
    await paste('hello');
    expect(screen.getByTestId('pair-error').props.children).toBe(strings.pairErrors.invalid);
    expect(fake.calls).not.toContain('pair');
  });

  it('an expired code shows its error and never pairs; a fresh code then pairs', async () => {
    const fake = new FakeRingClient();
    fake.preview.expiresAt = Math.floor(Date.now() / 1000) - 1;
    start(fake);
    await paste('osp1.old');
    expect(screen.getByTestId('pair-error').props.children).toBe(strings.pairErrors.expired);
    expect(fake.calls).not.toContain('pair');
    fireEvent.press(screen.getByTestId('pair-try-again'));
    fake.preview.expiresAt = Math.floor(Date.now() / 1000) + 300;
    await paste('osp1.new');
    expect(fake.pairedWith?.offer).toBe('osp1.new');
  });

  it.each([
    'expired',
    'used',
    'pin',
    'full',
    'not_found',
    'timeout',
    'relay',
    'cancelled',
    'stale',
    'cancelled_by_desktop',
    'not_committed',
    'publication_uncertain',
  ])(
    'shows the message for %s',
    async (code) => {
      const fake = start();
      fake.failNextPair(code);
      await paste('osp1.offer');
      expect(screen.getByTestId('pair-error').props.children).toBe(strings.pairErrors[code]);
    },
  );

  it('a rate-limited pairing open says to wait a minute, not that the relay is unreachable', async () => {
    const fake = start();
    fake.failNextPair('rate_limited');
    await paste('osp1.offer');
    expect(screen.getByTestId('pair-error').props.children).toBe(
      'Too many pairing attempts from this network in the last minute. Wait about a minute, then try again.',
    );
  });

  it('an unknown code gets the generic message', async () => {
    const fake = start();
    fake.failNextPair('something-new');
    await paste('osp1.offer');
    expect(screen.getByTestId('pair-error').props.children).toBe(strings.pairErrors.generic);
  });

  it.each(['inactive', 'locked'] as const)('pairs nothing while the app is %s', async (state) => {
    const fake = new FakeRingClient();
    const locked = state === 'locked';
    mockLocked = locked;
    const before = AppState.currentState;
    (AppState as { currentState: string }).currentState = locked ? 'active' : 'inactive';
    try {
      start(fake);
      await paste('osp1.offer');
      expect(screen.getByTestId('pair-error').props.children).toBe(strings.pairErrors.generic);
      expect(fake.calls).not.toContain('pair');
    } finally {
      mockLocked = false;
      (AppState as { currentState: string }).currentState = before;
    }
  });

  it('starts one pairing for codes scanned in the same moment', async () => {
    const fake = start();
    const pair = jest.spyOn(fake, 'pair');
    const scan = screen.getByTestId('pair-camera').props.onBarcodeScanned;
    await act(async () => {
      scan({ data: 'osp1.one' });
      scan({ data: 'osp1.two' });
    });
    expect(pair).toHaveBeenCalledTimes(1);
    expect(fake.pairedWith?.offer).toBe('osp1.one');
  });

  it('cancel while pairing calls cancelPairing', async () => {
    const fake = start();
    fake.holdPair = true;
    await paste('osp1.offer');
    expect(screen.getByText(strings.pair.pairing)).toBeTruthy();
    await act(async () => {
      fireEvent.press(screen.getByTestId('pair-cancel'));
    });
    expect(fake.calls).toContain('cancelPairing');
    expect(screen.getByTestId('pair-error').props.children).toBe(strings.pairErrors.cancelled);
  });
});

describe('this phone\'s own join finishing', () => {
  it('shows the finishing state, starts no second pairing, and Try again checks', async () => {
    const fake = new FakeRingClient();
    fake.deviceStatus = { kind: 'unpaired', joining: true };
    start(fake);
    expect(screen.getByTestId('pair-joining').props.children).toBe(strings.pair.finishingJoin);
    expect(screen.getByTestId('pair-joining-try-again')).toHaveTextContent(strings.pair.finishingTryAgain);
    // No way to start another pairing meanwhile.
    expect(screen.queryByTestId('pair-camera')).toBeNull();
    expect(screen.queryByTestId('pair-text')).toBeNull();
    expect(screen.queryByText(strings.pair.pasteTab)).toBeNull();
    fireEvent.press(screen.getByTestId('pair-joining-try-again'));
    expect(fake.calls).toContain('checkPending');
    expect(fake.calls).not.toContain('pair');
    // The join finished (the core enrolled it): the status leaves the joining state.
    fake.deviceStatus = { kind: 'unpaired' };
    act(() => fake.emit({ ...fake.snapshot() }));
    expect(screen.queryByTestId('pair-joining')).toBeNull();
    expect(screen.getByTestId('pair-intro')).toBeTruthy();
  });
});

it('does not label committed Pairing as failed when subsequent presentation reconciliation throws', async () => {
  const fake = new FakeRingClient();
  const nativePair = fake.pair.bind(fake);
  jest.spyOn(fake, 'pair').mockImplementation(async (offer, name) => {
    const committed = await nativePair(offer, name);
    jest.spyOn(fake, 'status').mockImplementationOnce(() => { throw new Error('presentation-unavailable'); });
    return committed;
  });
  start(fake);
  await paste('osp1.offer');
  expect(fake.pairedWith).toEqual({ offer: 'osp1.offer', name: 'Pixel 9' });
  expect(screen.queryByTestId('pair-error')).toBeNull();
});

it('points to Settings → Computers on a machine already in the Ring, and does not invent a computer name', () => {
  start();
  const intro = screen.getByTestId('pair-intro').props.children;
  expect(intro).toBe(strings.pair.intro);
  expect(intro).toContain('Settings → Computers → Add → Pair a phone');
  expect(intro).not.toContain('Settings → Mobile');
  // The native header carries the title: no second in-page title.
  expect(screen.queryByText(strings.pair.title)).toBeNull();
});

it('Enter text: Continue is the primary action, Paste a secondary one', () => {
  start();
  fireEvent.press(screen.getByText(strings.pair.pasteTab));
  const { StyleSheet } = require('react-native');
  const { palettes } = require('../theme/palette');
  const bg = (id: string) => StyleSheet.flatten(screen.getByTestId(id).props.style).backgroundColor;
  // Disabled until there is non-blank text.
  expect(screen.getByTestId('pair-continue')).toBeDisabled();
  fireEvent.changeText(screen.getByTestId('pair-text'), '  \n');
  expect(screen.getByTestId('pair-continue')).toBeDisabled();
  fireEvent.changeText(screen.getByTestId('pair-text'), 'osp1.offer');
  expect(bg('pair-continue')).toBe(palettes.light.accent);
  expect(bg('pair-paste')).toBe(palettes.light.surface2);
  expect(screen.getByLabelText(strings.pair.pasteA11y)).toBeTruthy();
});
