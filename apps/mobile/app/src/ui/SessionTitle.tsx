import type { ReactNode } from 'react';
import { StyleSheet, View } from 'react-native';
import type { Terminal } from '../ring/types';
import { useAppearance } from '../theme/AppearanceProvider';
import { Icon } from './Icon';

/** A row's title, with a pin when the Terminal is persistent. The row's own label says it too. */
export function SessionTitle({ terminal: t, children }: { terminal: Terminal; children: ReactNode }) {
  const { palette } = useAppearance();
  if (!t.persistent) {
    return children;
  }
  return (
    <View style={styles.line}>
      <View style={styles.title}>{children}</View>
      <View testID={`persistent-${t.id}`} style={styles.pin}>
        <Icon name="pin" size={14} color={palette.text2} />
      </View>
    </View>
  );
}

const styles = StyleSheet.create({
  line: { flexDirection: 'row', gap: 6 },
  title: { flexShrink: 1 },
  pin: { paddingTop: 3 },
});
