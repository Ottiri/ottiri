import type { ReactNode } from 'react';
import { StyleSheet, View } from 'react-native';
import type { Terminal } from '../ring/types';
import { useAppearance } from '../theme/AppearanceProvider';
import { strings } from '../strings';
import { Icon } from './Icon';
import { groupColors, groupOf } from './inbox';
import { terminalNameA11y, terminalPlace, statusLabel } from './terminalName';
import { HeaderTitle, ThemedText as Text, useTextSizeKey } from './ThemedControls';

// Related sessions often share a long prefix. Keep the distinguishing suffix visible.
export function TerminalTitle({ children }: { children: string }) {
  const textSize = useTextSizeKey();
  return <HeaderTitle key={textSize} ellipsizeMode="middle">{children}</HeaderTitle>;
}

/**
 * The line under a Chat or Terminal View's title: agent, role, Project and Host on one line, the
 * Agent Status on its own line in its Inbox colour, so a long Project name never hides it.
 */
export function TerminalHeader({ terminal: t, host, children }: { terminal: Terminal; host: string; children?: ReactNode }) {
  const { palette } = useAppearance();
  // Opening it is seeing it: here it stays said as long as the reason is shown below.
  const stopped = t.notices?.some((n) => n.kind === 'stopped');
  return (
    // Not one accessible block: a child such as the skip-permissions badge must stay its own element.
    <View testID="terminal-header" style={[styles.header, { borderBottomColor: palette.border }]}>
      <Text testID="terminal-header-place" accessibilityLabel={terminalNameA11y(t, host)} style={[styles.place, { color: palette.text2 }]} numberOfLines={1} ellipsizeMode="middle">
        {terminalPlace(t, host)}
      </Text>
      <View style={styles.statusRow}>
        {/* Already read in the line above's label. */}
        <Text testID="terminal-header-status" accessible={false} style={[styles.status, { color: groupColors(palette)[stopped ? 'stopped' : groupOf(t)] }]}>
          {stopped ? strings.overview.state.stopped : statusLabel(t)}
        </Text>
        {t.persistent ? (
          <View testID="terminal-header-persistent" style={styles.persistent}>
            <Icon name="pin" size={13} color={palette.text2} />
            <Text accessible={false} style={[styles.status, { color: palette.text2 }]}>{strings.terminalActions.persistent}</Text>
          </View>
        ) : null}
        {children}
      </View>
    </View>
  );
}

const styles = StyleSheet.create({
  header: { paddingHorizontal: 16, paddingVertical: 6, gap: 2, borderBottomWidth: StyleSheet.hairlineWidth },
  place: { fontSize: 13 },
  statusRow: { flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 8 },
  persistent: { flexDirection: 'row', alignItems: 'center', gap: 4 },
  status: { fontSize: 13, fontWeight: '600', flexShrink: 1 },
});
