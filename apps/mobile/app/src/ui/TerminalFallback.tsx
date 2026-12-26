import { ThemedText as Text } from './ThemedControls';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { Pressable, StyleSheet, View } from 'react-native';
import { strings } from '../strings';

/**
 * What an opened Terminal shows instead of the Chat View: an agent without one, or a Host
 * whose Ottiri is too old. The Terminal View replaces it; until then it says what to do.
 */
export function TerminalFallback({ message, onTerminal }: { message: string; onTerminal?: () => void }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  return (
    <View testID="terminal-fallback" style={styles.root}>
      <Text testID="terminal-fallback-text" style={styles.text}>
        {message}
      </Text>
      {onTerminal ? (
        <Pressable testID="terminal-fallback-open" accessibilityRole="button" onPress={onTerminal} style={styles.button}>
          <Text style={styles.buttonText}>{strings.chat.toTerminal}</Text>
        </Pressable>
      ) : null}
    </View>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  root: { padding: 16, gap: 12 },
  text: { fontSize: 15, lineHeight: 21, color: palette.text },
  button: { minHeight: 48, alignSelf: 'flex-start', paddingVertical: 12, paddingHorizontal: 12, borderRadius: 6, backgroundColor: palette.accentTint },
  buttonText: { color: palette.accent, fontWeight: '600' },
});
