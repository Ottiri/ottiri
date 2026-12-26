import { act, fireEvent, render, screen } from '@testing-library/react-native';
import { AppState, BackHandler, Keyboard, ScrollView, StyleSheet, Text, View, type AppStateStatus } from 'react-native';
import { appearanceFiles as files } from '../../test/mocks/appearanceFileSystem';
import { TerminalDisplay, TerminalDisplayPanel, TerminalDisplayProvider } from '../ui/TerminalDisplay';

let mockFocused: boolean;
let mockLocked: boolean;
const mockNavigation = { isFocused: () => mockFocused };
const mockIsLocked = () => mockLocked;

jest.mock('expo-router', () => ({
  useNavigation: () => mockNavigation,
  useFocusEffect: (effect: () => () => void) => {
    require('react').useEffect(() => mockFocused ? effect() : undefined, [effect, mockFocused]);
  },
}));
jest.mock('../security/AppLockProvider', () => ({
  useAppLock: () => ({ locked: mockLocked, isLocked: mockIsLocked }),
}));

const path = 'document/terminal-display.json';
const normal = { older: true, newer: false, alternate: false };
const onDisplay = jest.fn();
const onHistory = jest.fn();

afterEach(() => jest.restoreAllMocks());
beforeEach(() => {
  mockFocused = true;
  mockLocked = false;
  onDisplay.mockClear();
  onHistory.mockClear();
});

function subject(props: Partial<React.ComponentProps<typeof TerminalDisplay>> = {}) {
  return (
    <TerminalDisplayProvider>
      <View testID="terminal-output">
        <Text>Terminal output</Text>
        <TerminalDisplayPanel />
      </View>
      <View testID="key-bar">
        <TerminalDisplay size={{ cols: 120, rows: 30 }} history={normal} onDisplay={onDisplay} onHistory={onHistory} {...props} />
      </View>
    </TerminalDisplayProvider>
  );
}
const button = (name: string) => screen.getByTestId(`terminal-display${name ? `-${name}` : ''}`);
const open = () => fireEvent.press(button(''));
const panel = () => screen.queryByTestId('terminal-display-panel');

it('loads the phone’s display preference, emits changes and persists them across views', () => {
  files.data.set(path, JSON.stringify({ fontSize: 16, fitWidth: true }));
  const view = render(subject());
  expect(onDisplay.mock.calls).toEqual([[{ fontSize: 16, fitWidth: true }]]);
  expect(panel()).toBeNull();
  open();
  expect(screen.getByRole('radio', { name: 'Text size 16', checked: true })).toBeVisible();
  expect(screen.getByRole('switch', { name: 'Fit width', checked: true })).toBeVisible();
  const updatedDisplay = jest.fn();
  view.rerender(subject({ onDisplay: updatedDisplay }));
  expect(updatedDisplay).not.toHaveBeenCalled();
  fireEvent.press(button('size-19'));
  fireEvent.press(screen.getByRole('switch', { name: 'Fit width' }));
  expect(updatedDisplay.mock.calls).toEqual([[{ fontSize: 19, fitWidth: true }], [{ fontSize: 19, fitWidth: false }]]);
  expect(JSON.parse(files.data.get(path)!)).toEqual({ fontSize: 19, fitWidth: false });

  view.unmount();
  render(subject());
  expect(onDisplay).toHaveBeenLastCalledWith({ fontSize: 19, fitWidth: false });
});

it.each([undefined, '{', '{"fontSize":99,"fitWidth":false}', '{"fontSize":16,"fitWidth":"false"}'])(
  'uses readable 13 when there is no valid preference: %s', invalid => {
    if (invalid !== undefined) files.data.set(path, invalid);
    render(subject({ size: null }));
    expect(onDisplay.mock.calls).toEqual([[{ fontSize: 13, fitWidth: false }]]);
    expect(files.data.get(path)).toBe(invalid);
    open();
    expect(screen.getByText('Terminal grid: not yet available')).toBeVisible();
  },
);

it('keeps unsaved display changes usable and reports a storage failure', () => {
  files.failWrite.add(path);
  render(subject());
  open();
  fireEvent.press(button('size-19'));
  expect(onDisplay).toHaveBeenLastCalledWith({ fontSize: 19, fitWidth: false });
  expect(screen.getByRole('alert')).toHaveTextContent(/Couldn’t save your display settings/);
  files.failWrite.delete(path);
  fireEvent.press(button('size-19'));
  expect(screen.queryByRole('alert')).toBeNull();
  expect(onDisplay).toHaveBeenCalledTimes(2);
});

it('opens an accessible overlay over unresized output without dismissing the keyboard', () => {
  const dismiss = jest.spyOn(Keyboard, 'dismiss');
  render(subject());
  const output = screen.getByTestId('terminal-output');
  expect(screen.getByRole('button', { name: 'Terminal display', expanded: false })).toBeVisible();
  const triggerStyle = StyleSheet.flatten(button('').props.style);
  expect(triggerStyle.minWidth).toBeGreaterThanOrEqual(44);
  expect(triggerStyle.minHeight).toBeGreaterThanOrEqual(44);
  open();
  expect(screen.getByRole('button', { name: 'Terminal display', expanded: true })).toBeVisible();
  expect(screen.getByRole('header', { name: 'Terminal display' })).toBeVisible();
  const overlay = screen.getByTestId('terminal-display-overlay');
  expect(StyleSheet.flatten(overlay.props.style).position).toBe('absolute');
  expect(overlay.props.pointerEvents).toBe('box-none');
  expect(screen.UNSAFE_getByType(ScrollView).props.keyboardShouldPersistTaps).toBe('always');
  expect(screen.getByText('Terminal output')).toBeVisible();
  expect(screen.getByText('Terminal grid: 120 columns × 30 rows')).toBeVisible();
  expect(screen.getByText(/Sending input may resize the Terminal/)).toBeVisible();
  fireEvent.press(button('close'));
  expect(panel()).toBeNull();
  expect(screen.getByTestId('terminal-output')).toBe(output);
  expect(dismiss).not.toHaveBeenCalled();
  expect(onDisplay).toHaveBeenCalledTimes(1);
  expect(onHistory).not.toHaveBeenCalled();
});

it('keeps a compact row in place for repeated turns and disables unavailable history actions', () => {
  const view = render(subject());
  open();
  const older = button('older');
  expect(button('newer')).toBeDisabled();
  expect(button('live')).toBeDisabled();
  fireEvent.press(button('live'));
  expect(onHistory).not.toHaveBeenCalled();
  fireEvent.press(older);
  expect(button('older')).toBe(older);
  expect(screen.queryByText('Text size')).toBeNull();
  fireEvent.press(older);
  view.rerender(subject({ history: { ...normal, older: false, newer: true } }));
  expect(button('older')).toBeDisabled();
  fireEvent.press(button('newer'));
  fireEvent.press(button('live'));
  expect(onHistory.mock.calls).toEqual([['older'], ['older'], ['newer'], ['live']]);
  expect(onDisplay).toHaveBeenCalledTimes(1);
  expect(panel()).toBeNull(); // Live uncovers the prompt without a second tap.
});

it('shows only panning guidance in the alternate screen and no history controls', () => {
  render(subject({ history: { older: true, newer: true, alternate: true } }));
  open();
  expect(screen.getByText(/pan to see more of the current screen/)).toBeVisible();
  expect(screen.queryByTestId('terminal-display-older')).toBeNull();
  expect(screen.queryByTestId('terminal-display-newer')).toBeNull();
  expect(screen.queryByTestId('terminal-display-live')).toBeNull();
  expect(button('close')).toBeVisible();
});

it('dismisses on route blur and lock without reopening on return, and fences stale presses', () => {
  const view = render(subject());
  open();
  mockFocused = false;
  fireEvent.press(button('older'));
  view.rerender(subject());
  expect(onHistory).not.toHaveBeenCalled();
  expect(panel()).toBeNull();
  mockFocused = true;
  view.rerender(subject());
  expect(panel()).toBeNull();
  open();
  mockLocked = true;
  fireEvent.press(button('size-19'));
  view.rerender(subject());
  expect(panel()).toBeNull();
  expect(button('')).toBeDisabled();
  expect(onDisplay).toHaveBeenCalledTimes(1);
  mockLocked = false;
  view.rerender(subject());
  expect(panel()).toBeNull();
});

it('dismisses on Android Back or when the app is not active', () => {
  const back = jest.spyOn(BackHandler, 'addEventListener');
  const app = jest.spyOn(AppState, 'addEventListener');
  render(subject());
  open();
  act(() => expect(back.mock.lastCall?.[1]({ type: 'hardwareBackPress', timeStamp: 0 })).toBe(true));
  expect(panel()).toBeNull();
  open();
  (AppState as { currentState: AppStateStatus }).currentState = 'inactive';
  act(() => app.mock.lastCall?.[1]('inactive'));
  expect(panel()).toBeNull();
  open();
  expect(panel()).toBeNull();
});
