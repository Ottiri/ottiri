// The Agent access marks of a Terminal: pending access requests, Control,
// the number of Links. In an Inbox row and in the Terminal header (TerminalHeader children).
import { StyleSheet, View } from 'react-native';
import type { Terminal } from '../ring/types';
import { useAppearance } from '../theme/AppearanceProvider';
import { accessMarkLabels, accessMarks } from './access';
import { ThemedText as Text } from './ThemedControls';

export function AccessMarks({ terminal, testID = 'access-marks' }: { terminal: Terminal | null | undefined; testID?: string }) {
  const { palette } = useAppearance();
  const labels = accessMarkLabels(accessMarks(terminal ?? undefined));
  if (labels.length === 0) {
    return null;
  }
  return (
    <View testID={testID} style={styles.row}>
      {labels.map((l) => (
        <Text key={l} style={[styles.mark, { color: palette.access, borderColor: palette.access }]}>
          {l}
        </Text>
      ))}
    </View>
  );
}

const styles = StyleSheet.create({
  row: { flexDirection: 'row', flexWrap: 'wrap', gap: 6 },
  mark: {
    fontSize: 12,
    fontWeight: '600',
    paddingHorizontal: 6,
    paddingVertical: 1,
    borderRadius: 4,
    borderWidth: StyleSheet.hairlineWidth,
    overflow: 'hidden',
  },
});
