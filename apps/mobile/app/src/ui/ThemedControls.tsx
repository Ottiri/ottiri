import { forwardRef } from 'react';
import {
  Platform, Pressable, Switch, Text, TextInput, View, useWindowDimensions,
  type SwitchProps, type TextProps, type TextInputProps, type PressableProps,
} from 'react-native';
import { useAppearance } from '../theme/AppearanceProvider';
import { SANS } from '../theme/fonts';

export const minimumTarget = () => Platform.OS === 'android' ? 48 : 44;

export function ThemedText({ style, ...props }: TextProps) {
  const { palette } = useAppearance();
  return <Text {...props} style={[{ color: palette.text, fontFamily: SANS }, style]} />;
}

export const ThemedTextInput = forwardRef<TextInput, TextInputProps>(function ThemedTextInput(
  { style, placeholderTextColor, selectionColor, keyboardAppearance, ...props }, ref,
) {
  const { mode, palette } = useAppearance();
  return <TextInput
    {...props} ref={ref}
    placeholderTextColor={placeholderTextColor ?? palette.text2}
    selectionColor={selectionColor ?? palette.accentText}
    keyboardAppearance={keyboardAppearance ?? mode}
    style={[{ color: palette.text, fontFamily: SANS, backgroundColor: palette.surface, borderColor: palette.border,
      minHeight: minimumTarget(), padding: 12, borderRadius: 12, fontSize: 16 }, style]}
  />;
});

export interface ThemedButtonProps extends Omit<PressableProps, 'children' | 'style'> {
  title: string;
  variant?: 'primary' | 'secondary' | 'destructive';
}

export function ThemedButton({ title, variant = 'primary', disabled, accessibilityState, ...props }: ThemedButtonProps) {
  const { palette } = useAppearance();
  const foreground = variant === 'primary' ? palette.onAccent : variant === 'destructive' ? palette.danger : palette.accentText;
  const background = variant === 'primary' ? palette.accent : variant === 'destructive' ? palette.dangerTint : palette.surface2;
  return <Pressable
    {...props} disabled={disabled} accessibilityRole="button"
    accessibilityState={{ ...accessibilityState, disabled: !!disabled }}
    style={({ pressed }) => ({ minHeight: minimumTarget(), minWidth: minimumTarget(),
      paddingVertical: 12, paddingHorizontal: 16, borderRadius: 9, justifyContent: 'center',
      backgroundColor: disabled ? palette.surface2 : background,
      borderWidth: 1, borderColor: pressed && !disabled ? foreground : variant === 'secondary' ? palette.border : 'transparent' })}
  >
    <ThemedText style={{ color: disabled ? palette.text2 : variant === 'secondary' ? palette.text : foreground, fontSize: 15, fontWeight: '600', textAlign: 'center' }}>
      {title}
    </ThemedText>
  </Pressable>;
}

/**
 * A native switch in the app's colours. The switch keeps its own native size: a larger frame
 * on the iOS switch paints `ios_backgroundColor` outside the track (a half-filled track in
 * Dark). A Pressable around it is the 44/48 pt target and the one accessible switch; the
 * native switch takes no touches itself, so a tap never toggles twice.
 */
export function ThemedSwitch({ style, value, disabled, onValueChange, accessibilityLabel, testID, ...props }:
  Omit<SwitchProps, 'trackColor' | 'thumbColor' | 'ios_backgroundColor'>) {
  const { palette } = useAppearance();
  return <Pressable
    testID={testID ? `${testID}-target` : undefined}
    accessibilityRole="switch"
    accessibilityLabel={accessibilityLabel}
    accessibilityState={{ checked: !!value, disabled: !!disabled }}
    disabled={disabled}
    onPress={() => onValueChange?.(!value)}
    style={[{ minHeight: minimumTarget(), minWidth: minimumTarget(), alignItems: 'center', justifyContent: 'center' }, style]}
  >
    <View pointerEvents="none">
      <Switch
        {...props}
        testID={testID}
        accessible={false}
        importantForAccessibility="no"
        value={value}
        disabled={disabled}
        onValueChange={onValueChange}
        trackColor={{ false: palette.text3, true: palette.switchOn }}
        thumbColor={palette.switchThumb}
        ios_backgroundColor={palette.text3}
      />
    </View>
  </Pressable>;
}

/** Header titles stop growing here: like the system's own bars, they never truncate to "Setti…". */
export const HEADER_MAX_FONT_SCALE = 1.35;

/** A tab screen's header title: one line, scaled with the phone's text size up to a limit. */
export function HeaderTitle({ children, ellipsizeMode = 'tail' }: { children: string; ellipsizeMode?: TextProps['ellipsizeMode'] }) {
  const { palette } = useAppearance();
  return <Text
    accessibilityRole="header" numberOfLines={1} ellipsizeMode={ellipsizeMode}
    maxFontSizeMultiplier={HEADER_MAX_FONT_SCALE}
    style={{ color: palette.text, fontFamily: SANS, fontSize: 17, fontWeight: '600' }}
  >{children}</Text>;
}

/**
 * A key that changes with the phone's text size. Text measured before a text-size change can
 * keep its old height and width on iOS (clipped descenders, "Subscriptio"); screens that stay
 * mounted key their content on it so it is laid out again at the new size.
 */
export function useTextSizeKey(): string {
  return `text-${useWindowDimensions().fontScale}`;
}
