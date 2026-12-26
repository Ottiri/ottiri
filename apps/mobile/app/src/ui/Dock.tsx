// The dock under the three views, as the prototype has it on a phone.
import { Tabs } from 'expo-router';
import { useEffect, useState, type ComponentProps } from 'react';
import { Keyboard, Pressable, StyleSheet, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { Icon, type IconName } from './Icon';
import { HEADER_MAX_FONT_SCALE, minimumTarget, ThemedText as Text } from './ThemedControls';

type DockProps = Parameters<NonNullable<ComponentProps<typeof Tabs>['tabBar']>>[0];

const icons: Record<string, IconName> = { board: 'board', inbox: 'inbox', terminals: 'terminal' };

export function Dock({ state, descriptors, navigation }: DockProps) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { bottom } = useSafeAreaInsets();
  // The keyboard takes the room: nothing to switch to while one types.
  const [typing, setTyping] = useState(false);
  useEffect(() => {
    const show = Keyboard.addListener('keyboardDidShow', () => setTyping(true));
    const hide = Keyboard.addListener('keyboardDidHide', () => setTyping(false));
    return () => { show.remove(); hide.remove(); };
  }, []);
  if (typing) return null;
  return (
    <View style={[styles.bar, { paddingBottom: Math.max(6, bottom) }]}>
      <View style={styles.dock} accessibilityRole="tablist">
        {state.routes.map((route, index) => {
          const on = state.index === index;
          const title = descriptors[route.key].options.title ?? route.name;
          const color = on ? palette.dockOnText : palette.dockOff;
          return (
            <Pressable key={route.key} testID={`tab-${route.name}`} accessibilityRole="tab" accessibilityLabel={title}
              accessibilityState={{ selected: on }}
              onPress={() => {
                const event = navigation.emit({ type: 'tabPress', target: route.key, canPreventDefault: true });
                if (!on && !event.defaultPrevented) navigation.navigate(route.name);
              }}
              style={({ pressed }) => [styles.item, on && styles.on, pressed && !on && styles.pressed]}>
              <Icon name={icons[route.name]} size={16} color={color} />
              <Text numberOfLines={1} maxFontSizeMultiplier={HEADER_MAX_FONT_SCALE} style={[styles.label, { color }]}>{title}</Text>
            </Pressable>
          );
        })}
      </View>
    </View>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  bar: { paddingTop: 6, paddingHorizontal: 7, alignItems: 'center', backgroundColor: palette.dock, borderTopWidth: 1, borderTopColor: palette.dockBorder },
  dock: { flexDirection: 'row', width: '100%', maxWidth: 440, padding: 3, gap: 2, borderRadius: 15, borderWidth: 1,
    borderColor: palette.dockPillBorder, backgroundColor: palette.dockPill },
  item: { flex: 1, minHeight: minimumTarget(), alignItems: 'center', justifyContent: 'center', gap: 2, borderRadius: 11 },
  on: { backgroundColor: palette.dockOn },
  pressed: { opacity: 0.65 },
  label: { fontSize: 11, fontWeight: '600' },
});
