import { createRef } from 'react';
import { fireEvent, render, screen } from '@testing-library/react-native';
import { Platform, StyleSheet, Switch, TextInput } from 'react-native';
import { AppearanceProvider } from '../theme/AppearanceProvider';
import { palettes } from '../theme/palette';
import { appearanceFiles as fs } from '../../test/mocks/appearanceFileSystem';
import { ThemedButton, ThemedSwitch, ThemedText, ThemedTextInput } from '../ui/ThemedControls';

function contrast(a: string, b: string) {
  const luminance = (hex: string) => {
    const rgb = [1, 3, 5].map((start) => parseInt(hex.slice(start, start + 2), 16) / 255)
      .map((value) => value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4);
    return rgb[0]! * 0.2126 + rgb[1]! * 0.7152 + rgb[2]! * 0.0722;
  };
  const values = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (values[0]! + 0.05) / (values[1]! + 0.05);
}

it.each(['ios', 'android'] as const)('%s button target, label, role, action, wrapping and disabled behavior', (os) => {
  const original = Platform.OS;
  Object.defineProperty(Platform, 'OS', { configurable: true, value: os });
  try {
    const onPress = jest.fn();
    const view = render(<ThemedButton title="A long wrapping action label" onPress={onPress} testID="button" />);
    const button = screen.getByRole('button', { name: 'A long wrapping action label' });
    fireEvent.press(button);
    expect(onPress).toHaveBeenCalledTimes(1);
    const style = StyleSheet.flatten(button.props.style);
    expect(style.minHeight).toBe(os === 'android' ? 48 : 44);
    expect(style.minWidth).toBe(os === 'android' ? 48 : 44);
    expect(style.height).toBeUndefined();
    const text = screen.getByText('A long wrapping action label');
    expect(text.props.allowFontScaling).not.toBe(false);
    expect(text.props.numberOfLines).toBeUndefined();
    view.rerender(<ThemedButton title="A long wrapping action label" onPress={onPress} disabled testID="button" />);
    expect(screen.getByRole('button').props.accessibilityState.disabled).toBe(true);
    fireEvent.press(screen.getByRole('button'));
    expect(onPress).toHaveBeenCalledTimes(1);
  } finally {
    Object.defineProperty(Platform, 'OS', { configurable: true, value: original });
  }
});

it('forwards the native input ref, editing props, value, placeholder and handlers', () => {
  const ref = createRef<TextInput>();
  const onChangeText = jest.fn();
  const view = render(<ThemedTextInput ref={ref} testID="input" value="draft" placeholder="Message" onChangeText={onChangeText} />);
  expect(ref.current).not.toBeNull();
  expect(ref.current).toBe(screen.UNSAFE_getByType(TextInput).instance);
  const focus = jest.spyOn(ref.current!, 'focus');
  ref.current!.focus();
  expect(focus).toHaveBeenCalledTimes(1);
  expect(screen.getByPlaceholderText('Message').props.value).toBe('draft');
  fireEvent.changeText(screen.getByTestId('input'), 'edited');
  expect(onChangeText).toHaveBeenCalledWith('edited');
  expect(screen.getByTestId('input').props.allowFontScaling).not.toBe(false);
  view.rerender(<ThemedTextInput ref={ref} testID="input" value="edited" placeholder="Message" onChangeText={onChangeText} />);
  expect(screen.getByTestId('input').props.value).toBe('edited');
});

it.each(['light', 'dark'] as const)('%s essential paired colors have >=4.5 contrast and controls use them', (mode) => {
  fs.data.set('document/appearance.json', JSON.stringify({ appearance: mode }));
  const p = palettes[mode];
  render(<AppearanceProvider>
    <ThemedText testID="text">Body</ThemedText>
    <ThemedTextInput testID="input" placeholder="Hint" />
    <ThemedButton title="Primary" testID="primary" />
    <ThemedButton title="Secondary" variant="secondary" testID="secondary" />
    <ThemedButton title="Destructive" variant="destructive" testID="destructive" />
    <ThemedButton title="Disabled" disabled testID="disabled" />
  </AppearanceProvider>);
  expect(StyleSheet.flatten(screen.getByTestId('text').props.style).color).toBe(p.text);
  const input = screen.getByTestId('input');
  expect(StyleSheet.flatten(input.props.style).color).toBe(p.text);
  expect(input.props.placeholderTextColor).toBe(p.text2);
  expect(input.props.selectionColor).toBe(p.accentText);
  expect(input.props.keyboardAppearance).toBe(mode);
  for (const [id, color, background] of [
    ['primary', p.onAccent, p.accent], ['secondary', p.text, p.surface2],
    ['destructive', p.danger, p.dangerTint], ['disabled', p.text2, p.surface2],
  ]) {
    expect(StyleSheet.flatten(screen.getByTestId(id!).props.style).backgroundColor).toBe(background);
    expect(contrast(color!, background!)).toBeGreaterThanOrEqual(4.5);
  }
  for (const background of [p.bg, p.surface, p.surface2, p.bar]) {
    expect(contrast(p.text, background)).toBeGreaterThanOrEqual(4.5);
    expect(contrast(p.text2, background)).toBeGreaterThanOrEqual(4.5);
    expect(contrast(p.accentText, background)).toBeGreaterThanOrEqual(4.5);
  }
  // Selected radio and essential outlines on Appearance and Settings.
  expect(contrast(p.accentText, p.surface)).toBeGreaterThanOrEqual(3);
  expect(contrast(p.text2, p.surface)).toBeGreaterThanOrEqual(3);
});

it.each(['light', 'dark'] as const)('%s switch keeps its native size, a light thumb and a visible off track', (mode) => {
  fs.data.set('document/appearance.json', JSON.stringify({ appearance: mode }));
  const p = palettes[mode];
  const onValueChange = jest.fn();
  render(<AppearanceProvider>
    <ThemedSwitch testID="switch" accessibilityLabel="Wrap code lines" value onValueChange={onValueChange} />
  </AppearanceProvider>);
  const native = screen.UNSAFE_getByType(Switch);
  // A frame larger than the native switch paints ios_backgroundColor below the track.
  const own = StyleSheet.flatten(native.props.style) ?? {};
  expect(own.minHeight).toBeUndefined();
  expect(own.height).toBeUndefined();
  expect(native.props.thumbColor).toBe(p.switchThumb);
  expect(native.props.trackColor).toEqual({ false: p.text3, true: p.switchOn });
  expect(native.props.ios_backgroundColor).toBe(p.text3);
  expect(contrast(p.switchThumb, p.switchOn)).toBeGreaterThanOrEqual(3);
  expect(contrast(p.switchThumb, p.text3)).toBeGreaterThanOrEqual(2);
  // The whole 44/48 pt target is one accessible switch that toggles on press.
  const target = screen.getByRole('switch', { name: 'Wrap code lines' });
  expect(target.props.testID).toBe('switch-target');
  expect(StyleSheet.flatten(target.props.style).minHeight).toBeGreaterThanOrEqual(44);
  expect(target.props.accessibilityState).toEqual({ checked: true, disabled: false });
  fireEvent.press(target);
  expect(onValueChange).toHaveBeenCalledTimes(1);
  expect(onValueChange).toHaveBeenCalledWith(false);
  // The native switch takes no touches itself (no second toggle from one tap).
  expect(native.parent!.props.pointerEvents).toBe('none');
  expect(screen.getAllByRole('switch')).toHaveLength(1);
});

it('a disabled switch target does not toggle', () => {
  const onValueChange = jest.fn();
  render(<ThemedSwitch testID="switch" accessibilityLabel="Skip" value={false} disabled onValueChange={onValueChange} />);
  const target = screen.getByTestId('switch-target');
  expect(target.props.accessibilityState).toEqual({ checked: false, disabled: true });
  fireEvent.press(target);
  expect(onValueChange).not.toHaveBeenCalled();
});

it.each(['light', 'dark'] as const)('%s Appearance swatches stay visible on the card, the current theme too', (mode) => {
  fs.data.set('document/appearance.json', JSON.stringify({ appearance: mode }));
  const AppearanceScreen = require('../app/appearance').default;
  const { SafeAreaProvider } = require('react-native-safe-area-context');
  const metrics = { frame: { x: 0, y: 0, width: 390, height: 844 }, insets: { top: 0, left: 0, right: 0, bottom: 0 } };
  render(<SafeAreaProvider initialMetrics={metrics}><AppearanceProvider><AppearanceScreen /></AppearanceProvider></SafeAreaProvider>);
  for (const choice of ['system', 'light', 'dark']) {
    const swatch = screen.getByTestId(`appearance-swatch-${choice}`, { includeHiddenElements: true });
    expect(StyleSheet.flatten(swatch.props.style).borderWidth).toBe(2);
  }
  // Each half shows its own text colour on its own page colour.
  for (const m of ['light', 'dark'] as const) {
    expect(contrast(palettes[m].text, palettes[m].bg)).toBeGreaterThanOrEqual(4.5);
  }
  expect(contrast(palettes[mode].text2, palettes[mode].surface)).toBeGreaterThanOrEqual(3);
});
