import { Stack } from 'expo-router';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import { DeviceEventEmitter, Platform, StyleSheet, Text } from 'react-native';
import TerminalScreen from '../app/terminal/[host]/[id]';
import TerminalViewScreen from '../app/terminal/[host]/[id]/raw';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Host, Terminal } from '../ring/types';
import { strings } from '../strings';
import { AppearanceProvider } from '../theme/AppearanceProvider';
import { CONFIRM_WAIT_MS } from '../ui/RenameForm';
import { featuresWithout, host, snap, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const mobile = { version: '1', protocol: 1, capabilities: ['session.stream', 'term.mobile'] };

function hosts(t: Partial<Terminal> = {}, over: Partial<Host> = {}): Host[] {
  return [
    host('h', online, ready, [terminal('t1', { hasSession: true, title: 'auto title', ...t })], {
      sessionEpoch: 1,
      listRevision: 1,
      syncedAtMs: Date.now(),
      daemon: mobile,
      ...over,
    }),
  ];
}

function start(hs: Host[], path = '/terminal/key-h/t1') {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(snap(hs));
  renderRouter(
    {
      _layout: () => (
        <AppearanceProvider>
          <RingProvider client={fake}>
            <Stack />
          </RingProvider>
        </AppearanceProvider>
      ),
      'terminal/[host]/[id]': TerminalScreen,
      'terminal/[host]/[id]/raw': TerminalViewScreen,
      inbox: () => <Text>inbox screen</Text>,
    },
    { initialUrl: path },
  );
  return fake;
}

async function flush() {
  await act(async () => {
    for (let i = 0; i < 5; i += 1) {
      await Promise.resolve();
    }
  });
}

const openSheet = () => fireEvent.press(screen.getByTestId('terminal-actions'));
const renames = (fake: FakeRingClient) => fake.calls.filter((c) => c.startsWith('rename'));
const saveDisabled = () => screen.getByTestId('rename-save').props.accessibilityState?.disabled;

describe('Rename in the Terminal actions sheet', () => {
  it.each([
    ['Chat View', '/terminal/key-h/t1'],
    ['Terminal View', '/terminal/key-h/t1/raw'],
  ])('the %s offers Rename; Use automatic name only with a custom name', (_name, path) => {
    const fake = start(hosts(), path);
    openSheet();
    expect(screen.getByTestId('rename-terminal').props.accessibilityLabel).toBe(strings.rename.actionA11y);
    expect(screen.getByTestId('rename-terminal').props.accessibilityState).toMatchObject({ disabled: false });
    expect(screen.queryByTestId('use-automatic-name')).toBeNull();
    act(() => fake.emit(snap(hosts({ customTitle: 'Review queue' }))));
    expect(screen.getByTestId('use-automatic-name').props.accessibilityLabel).toBe(strings.rename.useAutomaticA11y);
  });

  it('an older computer: no rename actions', () => {
    start(hosts({ customTitle: 'Review queue' }, { features: featuresWithout('rename') }));
    openSheet();
    expect(screen.queryByTestId('rename-terminal')).toBeNull();
    expect(screen.queryByTestId('use-automatic-name')).toBeNull();
  });

  it('disconnected: no rename actions', () => {
    start(hosts({ customTitle: 'Review queue' }, { stale: true }));
    openSheet();
    expect(screen.queryByTestId('rename-terminal')).toBeNull();
    expect(screen.queryByTestId('use-automatic-name')).toBeNull();
  });

  it('the form starts with the current name and validates through the core', () => {
    const fake = start(hosts({ customTitle: 'Review queue' }));
    fake.nameCheck = (text) =>
      text.trim() === '' ? { ok: false, reason: 'blank', maxChars: 256 } : { ok: true, name: text.trim() };
    openSheet();
    fireEvent.press(screen.getByTestId('rename-terminal'));
    const input = screen.getByTestId('rename-input');
    expect(input.props.value).toBe('Review queue');
    expect(input.props.accessibilityLabel).toBe(strings.rename.fieldLabel);
    expect(saveDisabled()).toBe(false);
    fireEvent.changeText(input, '   ');
    expect(screen.getByTestId('rename-problem').props.children).toBe(strings.rename.blank);
    expect(saveDisabled()).toBe(true);
    fireEvent.press(screen.getByTestId('rename-save'));
    expect(renames(fake)).toEqual([]);
    fireEvent.changeText(screen.getByTestId('rename-input'), '  Fix login ');
    expect(screen.queryByTestId('rename-problem')).toBeNull();
    expect(saveDisabled()).toBe(false);
  });

  it('saving shows progress; the name shows only when the list carries it, then the form closes', async () => {
    const fake = start(hosts());
    fake.nameCheck = (text) => ({ ok: true, name: text.trim() });
    fake.renameResult = 'hold';
    openSheet();
    fireEvent.press(screen.getByTestId('rename-terminal'));
    expect(screen.getByTestId('rename-input').props.value).toBe('auto title');
    fireEvent.changeText(screen.getByTestId('rename-input'), ' Fix login ');
    fireEvent.press(screen.getByTestId('rename-save'));
    await flush();
    expect(renames(fake)).toEqual(['rename:key-h:t1:Fix login']);
    expect(screen.getByTestId('rename-progress').props.children).toBe(strings.rename.saving);
    expect(saveDisabled()).toBe(true);
    // A second tap sends nothing.
    fireEvent.press(screen.getByTestId('rename-save'));
    await flush();
    expect(renames(fake)).toHaveLength(1);
    // The computer saved it; its list has not arrived yet: no new name anywhere.
    await act(async () => fake.releaseRename());
    await flush();
    expect(screen.getByTestId('rename-progress').props.children).toBe(strings.rename.waiting);
    expect(screen.getByTestId('rename-form')).toBeTruthy();
    expect(screen.getByText(strings.rename.close)).toBeTruthy();
    expect(screen.queryAllByText('Fix login')).toHaveLength(0);
    act(() => fake.emit(snap(hosts({ customTitle: 'Fix login' }))));
    await flush();
    expect(screen.queryByTestId('rename-form')).toBeNull();
    expect(screen.queryByTestId('terminal-actions-sheet')).toBeNull();
  });

  it.each([
    [{ kind: 'indeterminate' as const, reason: 'not-durable' }, strings.rename.notDurable('h')],
    [{ kind: 'host-offline' as const }, strings.rename.notConnected('h')],
    [
      { kind: 'daemon' as const, message: 'forbidden for mobile: term.update', forbidden: true, indeterminate: false },
      strings.rename.refused('h'),
    ],
    [{ kind: 'invalid-name' as const, reason: 'controls', maxChars: 256 }, strings.rename.controls],
  ])('a failure (%o) is shown and the form stays with the text', async (failure, text) => {
    const fake = start(hosts());
    fake.renameResult = { failure };
    openSheet();
    fireEvent.press(screen.getByTestId('rename-terminal'));
    fireEvent.changeText(screen.getByTestId('rename-input'), 'Fix login');
    fireEvent.press(screen.getByTestId('rename-save'));
    await flush();
    expect(screen.getByTestId('rename-error').props.children).toBe(text);
    expect(screen.getByTestId('rename-form')).toBeTruthy();
    expect(screen.getByTestId('rename-input').props.value).toBe('Fix login');
    expect(saveDisabled()).toBe(false);
    expect(screen.queryByTestId('rename-progress')).toBeNull();
  });

  it('Cancel goes back to the actions without sending', () => {
    const fake = start(hosts());
    openSheet();
    fireEvent.press(screen.getByTestId('rename-terminal'));
    fireEvent.changeText(screen.getByTestId('rename-input'), 'x');
    fireEvent.press(screen.getByTestId('rename-cancel'));
    expect(screen.queryByTestId('rename-form')).toBeNull();
    expect(screen.getByTestId('rename-terminal')).toBeTruthy();
    expect(renames(fake)).toEqual([]);
  });

  it('a disconnect while the form is open disables Save and says why', () => {
    const fake = start(hosts());
    openSheet();
    fireEvent.press(screen.getByTestId('rename-terminal'));
    act(() => fake.emit(snap(hosts({}, { stale: true }))));
    expect(screen.getByTestId('rename-note').props.children).toBe(strings.rename.notConnected('h'));
    expect(screen.getByTestId('rename-note').props.accessibilityLiveRegion).toBe('polite');
    expect(saveDisabled()).toBe(true);
  });

  it('Use automatic name clears the name and waits for the list', async () => {
    const fake = start(hosts({ customTitle: 'Review queue' }));
    fake.renameResult = 'hold';
    openSheet();
    fireEvent.press(screen.getByTestId('use-automatic-name'));
    await flush();
    expect(renames(fake)).toEqual(['rename:key-h:t1:<auto>']);
    expect(screen.getByTestId('rename-restore-progress').props.children).toBe(strings.rename.restoring);
    expect(screen.getByTestId('use-automatic-name').props.accessibilityState).toMatchObject({ disabled: true, busy: true });
    await act(async () => fake.releaseRename());
    await flush();
    expect(screen.getByTestId('rename-restore-progress').props.children).toBe(strings.rename.waiting);
    act(() => fake.emit(snap(hosts())));
    await flush();
    expect(screen.queryByTestId('rename-restore-progress')).toBeNull();
    expect(screen.queryByTestId('use-automatic-name')).toBeNull();
  });

  it('a failed Use automatic name says so and can be tried again', async () => {
    const fake = start(hosts({ customTitle: 'Review queue' }));
    fake.renameResult = { failure: { kind: 'indeterminate', reason: 'not-durable' } };
    openSheet();
    fireEvent.press(screen.getByTestId('use-automatic-name'));
    await flush();
    expect(screen.getByTestId('rename-restore-error').props.children).toBe(strings.rename.notDurable('h'));
    expect(screen.getByTestId('use-automatic-name').props.accessibilityState).toMatchObject({ disabled: false });
  });

  it('no list ever arrives: after the bounded wait the form is usable again and says so', async () => {
    const fake = start(hosts());
    openSheet();
    fireEvent.press(screen.getByTestId('rename-terminal'));
    fireEvent.changeText(screen.getByTestId('rename-input'), 'Fix login');
    fireEvent.press(screen.getByTestId('rename-save'));
    await flush();
    expect(screen.getByTestId('rename-progress').props.children).toBe(strings.rename.waiting);
    expect(saveDisabled()).toBe(true);
    act(() => jest.advanceTimersByTime(CONFIRM_WAIT_MS - 1));
    expect(screen.getByTestId('rename-progress')).toBeTruthy();
    act(() => jest.advanceTimersByTime(1));
    expect(screen.queryByTestId('rename-progress')).toBeNull();
    expect(screen.getByTestId('rename-notice').props.children).toBe(strings.rename.savedNotShown);
    expect(screen.getByTestId('rename-form')).toBeTruthy();
    expect(saveDisabled()).toBe(false);
    expect(screen.getByText(strings.rename.cancel)).toBeTruthy();
    // A retry is sent (an equal-value save).
    fireEvent.press(screen.getByTestId('rename-save'));
    await flush();
    expect(renames(fake)).toEqual(['rename:key-h:t1:Fix login', 'rename:key-h:t1:Fix login']);
  });

  it('Use automatic name with no list: bounded, and closing the sheet resets it', async () => {
    const fake = start(hosts({ customTitle: 'Review queue' }));
    openSheet();
    fireEvent.press(screen.getByTestId('use-automatic-name'));
    await flush();
    expect(screen.getByTestId('rename-restore-progress').props.children).toBe(strings.rename.waiting);
    expect(screen.getByTestId('rename-terminal').props.accessibilityState).toMatchObject({ disabled: true });
    act(() => jest.advanceTimersByTime(CONFIRM_WAIT_MS));
    expect(screen.queryByTestId('rename-restore-progress')).toBeNull();
    expect(screen.getByTestId('rename-restore-notice').props.children).toBe(strings.rename.savedNotShown);
    expect(screen.getByTestId('use-automatic-name').props.accessibilityState).toMatchObject({ disabled: false });
    // Waiting again, then the sheet is dismissed: reopening finds nothing stuck.
    fireEvent.press(screen.getByTestId('use-automatic-name'));
    await flush();
    expect(screen.getByTestId('rename-restore-progress')).toBeTruthy();
    fireEvent.press(screen.getByTestId('terminal-actions-dismiss'));
    openSheet();
    expect(screen.queryByTestId('rename-restore-progress')).toBeNull();
    expect(screen.queryByTestId('rename-restore-notice')).toBeNull();
    expect(screen.getByTestId('rename-terminal').props.accessibilityState).toMatchObject({ disabled: false });
    expect(screen.getByTestId('use-automatic-name').props.accessibilityState).toMatchObject({ disabled: false });
    expect(renames(fake)).toHaveLength(2);
  });

  it('a request still in flight when the sheet closes changes nothing after reopening', async () => {
    const fake = start(hosts({ customTitle: 'Review queue' }));
    fake.renameResult = 'hold';
    openSheet();
    fireEvent.press(screen.getByTestId('use-automatic-name'));
    await flush();
    fireEvent.press(screen.getByTestId('terminal-actions-dismiss'));
    openSheet();
    await act(async () => fake.releaseRename({ failure: { kind: 'host-offline' } }));
    await flush();
    expect(screen.queryByTestId('rename-restore-error')).toBeNull();
    expect(screen.getByTestId('use-automatic-name').props.accessibilityState).toMatchObject({ disabled: false });
  });
  it('the form sits above the keyboard on Android too (the Modal window is not resized)', () => {
    const os = Platform.OS;
    Platform.OS = 'android';
    try {
      start(hosts());
      openSheet();
      fireEvent.press(screen.getByTestId('rename-terminal'));
      act(() => {
        DeviceEventEmitter.emit('keyboardDidShow', { endCoordinates: { height: 300, screenY: 10_000 } });
      });
      const style = StyleSheet.flatten(screen.getByTestId('terminal-actions-sheet').props.style);
      expect(style.marginBottom).toBe(300);
    } finally {
      Platform.OS = os;
    }
  });
});
