// A message another agent sent into this Terminal may still wait in its input box: the Host
// withheld its Enter (`term.submit-state` with `leftInInput`). Shown above
// the composer until a later event for that message clears it, or the user dismisses it.
import { Pressable, StyleSheet, View } from 'react-native';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { ThemedText as Text } from './ThemedControls';

export function LeftInInputNotice({ onTerminal, onDismiss }: { onTerminal?: () => void; onDismiss: () => void }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const l = strings.chat.leftInInput;
  return (
    <View testID="chat-left-in-input" style={styles.box} accessibilityLiveRegion="polite">
      <Text accessibilityRole="header" style={styles.title}>
        {l.title}
      </Text>
      <Text style={styles.body}>{l.body}</Text>
      <View style={styles.actions}>
        {onTerminal ? (
          <Pressable testID="chat-left-in-input-open" accessibilityRole="button" onPress={onTerminal} style={styles.action}>
            <Text style={styles.link}>{l.open}</Text>
          </Pressable>
        ) : null}
        <Pressable testID="chat-left-in-input-dismiss" accessibilityRole="button" onPress={onDismiss} style={styles.action}>
          <Text style={styles.link}>{l.dismiss}</Text>
        </Pressable>
      </View>
    </View>
  );
}

const stylesFor = (palette: Palette) =>
  StyleSheet.create({
    box: { marginHorizontal: 12, marginVertical: 6, padding: 12, gap: 4, borderRadius: 10, backgroundColor: palette.surface2 },
    title: { color: palette.text, fontSize: 15, fontWeight: '600' },
    body: { color: palette.text2, fontSize: 14 },
    actions: { flexDirection: 'row', gap: 16 },
    action: { minHeight: 44, justifyContent: 'center' },
    link: { color: palette.accentText, fontSize: 15, fontWeight: '600' },
  });
