import { act, fireEvent, render, screen } from '@testing-library/react-native';
import { AppState, Appearance, Text, type AppStateStatus } from 'react-native';
import { appearanceNative } from '../../test/mocks/appearance';
import { appearanceFiles as fs } from '../../test/mocks/appearanceFileSystem';
import { AppearanceProvider, useAppearance } from '../theme/AppearanceProvider';
import * as storage from '../theme/storage';
import { ThemedButton } from '../ui/ThemedControls';

function Probe() {
  const a = useAppearance();
  return <>
    <Text testID="value">{`${a.preference}/${a.mode}/${a.saving}/${a.error}`}</Text>
    {(['system', 'light', 'dark'] as const).map((value) => <ThemedButton key={value} title={value} onPress={() => void a.change(value)} />)}
  </>;
}
const start = () => render(<AppearanceProvider><Probe /></AppearanceProvider>);
const value = () => screen.getByTestId('value').props.children;
async function choose(mode: string) { await act(async () => { fireEvent.press(screen.getByText(mode)); }); }
let states: ((state: AppStateStatus) => void)[];
beforeEach(() => {
  states = [];
  jest.spyOn(AppState, 'addEventListener').mockImplementation((_type, cb) => {
    states.push(cb);
    return { remove: () => { states = states.filter((x) => x !== cb); } };
  });
});
afterEach(() => jest.restoreAllMocks());
const foreground = () => act(() => states.forEach((cb) => cb('active')));

it.each(['light', 'dark', null] as const)('System starts from native %s, null falls back to Light', (scheme) => {
  appearanceNative.reset(scheme);
  start();
  expect(value()).toBe(`system/${scheme === 'dark' ? 'dark' : 'light'}/false/null`);
  expect(Appearance.setColorScheme).toHaveBeenCalledTimes(1);
  expect(Appearance.setColorScheme).toHaveBeenCalledWith('unspecified');
});

it('follows native changes and foreground ordering without reapplying an override', () => {
  start();
  act(() => appearanceNative.emit('dark'));
  expect(value()).toBe('system/dark/false/null');
  foreground(); // cached getter still Dark, not a fabricated OS resample
  expect(value()).toBe('system/dark/false/null');
  act(() => appearanceNative.emit('light')); // delayed background/foreground native event
  expect(value()).toBe('system/light/false/null');
  expect(Appearance.setColorScheme).toHaveBeenCalledTimes(1);
});

it('explicit choice ignores opposite OS events; System waits for the delayed actual event despite a stale immediate getter', async () => {
  start();
  await choose('dark');
  expect(value()).toBe('dark/dark/false/null');
  act(() => appearanceNative.emit('light'));
  expect(value()).toBe('dark/dark/false/null');
  // The native override's last notification is Dark; the OS itself is Light.
  act(() => appearanceNative.emit('dark'));
  await choose('system');
  expect(Appearance.setColorScheme).toHaveBeenLastCalledWith('unspecified');
  expect(Appearance.getColorScheme()).toBe('dark');
  expect(value()).toBe('system/dark/false/null');
  foreground();
  expect(value()).toBe('system/dark/false/null');
  act(() => appearanceNative.emit('light'));
  expect(value()).toBe('system/light/false/null');
  foreground();
  expect(value()).toBe('system/light/false/null');
  expect(Appearance.setColorScheme).toHaveBeenCalledTimes(3);
});

it('loads a saved explicit mode synchronously on remount, including failed-save recovery', async () => {
  const view = start();
  await choose('dark');
  fs.failMoveAfterDeletion.add('document/appearance.json');
  await choose('light');
  expect(value()).toBe('dark/dark/false/save');
  view.unmount();
  start();
  expect(value()).toBe('dark/dark/false/null');
  fs.failMoveAfterDeletion.clear();
  await choose('light');
  expect(value()).toBe('light/light/false/null');
});

it('surfaces load failure only on System fallback and allows repairing the same choice', async () => {
  fs.data.set('document/appearance.json', 'broken');
  start();
  expect(value()).toBe('system/light/false/load');
  await choose('system');
  expect(value()).toBe('system/light/false/null');
  expect(storage.loadAppearance()).toEqual({ preference: 'system', loadFailed: false });
});

it('serializes rapid presses while persisting and publishes only after success', async () => {
  let release!: () => void;
  const save = jest.spyOn(storage, 'saveAppearance').mockImplementationOnce(() => new Promise<void>((r) => { release = r; }));
  start();
  fireEvent.press(screen.getByText('dark'));
  expect(value()).toBe('system/light/true/null');
  fireEvent.press(screen.getByText('light'));
  expect(save).toHaveBeenCalledTimes(1);
  expect(save).toHaveBeenCalledWith('dark');
  await act(async () => release());
  expect(value()).toBe('dark/dark/false/null');
});

it.each(['light', 'dark'] as const)('explicit %s persists on restart against the opposite native scheme', async (mode) => {
  const view = start();
  await choose(mode);
  view.unmount();
  appearanceNative.reset(mode === 'light' ? 'dark' : 'light');
  start();
  expect(value()).toBe(`${mode}/${mode}/false/null`);
  act(() => appearanceNative.emit(mode === 'light' ? 'dark' : 'light'));
  expect(value()).toBe(`${mode}/${mode}/false/null`);
});

it('System accepts native changes while backgrounded, before or after the active event', () => {
  start();
  act(() => states.forEach((cb) => cb('background')));
  act(() => appearanceNative.emit('dark'));
  foreground();
  expect(value()).toBe('system/dark/false/null');
  act(() => states.forEach((cb) => cb('background')));
  foreground(); // still cached Dark, before the native notification arrives
  expect(value()).toBe('system/dark/false/null');
  act(() => appearanceNative.emit('light'));
  expect(value()).toBe('system/light/false/null');
  expect(Appearance.setColorScheme).toHaveBeenCalledTimes(1);
});
