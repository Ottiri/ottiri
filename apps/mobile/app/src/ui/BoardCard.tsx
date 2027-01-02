import { Pressable, StyleSheet, View } from 'react-native';
import { useAppearance } from '../theme/AppearanceProvider';
import { MONO } from '../theme/fonts';
import type { Palette } from '../theme/palette';
import { AccessMarks } from './AccessMarks';
import { Icon } from './Icon';
import { SessionTitle } from './SessionTitle';
import { inboxRowAge, lastLineText, projectLabel, rowLabel, type InboxRow } from './inbox';
import { requestLine, rowState, stateColor } from './overview';
import { agentAndRole, terminalName } from './terminalName';
import { minimumTarget, ThemedText as Text } from './ThemedControls';

/** One session on the Board. The footer names what a tap does, or what the session does now. */
export function BoardCard({ row, now, canReviewAccess, onOpen }: {
  row: InboxRow;
  now: number;
  canReviewAccess: boolean;
  onOpen: (row: InboxRow, destination: 'conversation' | 'access') => void;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const t = row.terminal;
  const title = terminalName(t);
  const line = row.words ?? lastLineText(t);
  const request = requestLine(row);
  const said = line !== title && line !== request ? line : '';
  const age = inboxRowAge(row, now);
  const state = rowState(row);
  const color = stateColor(palette, state.tone);
  const review = canReviewAccess && row.group === 'asks-access';
  const action = row.group === 'asks-access' && !review ? state.label : state.action ?? state.label;
  return (
    <View style={styles.card}>
      <Pressable testID={`card-${t.id}`} accessibilityRole="button"
        accessibilityLabel={rowLabel(row, age, [request, said].filter(Boolean).join(' '))}
        onPress={() => onOpen(row, 'conversation')} style={({ pressed }) => [styles.body, pressed && styles.pressed]}>
        <View style={styles.line}>
          <Text style={[styles.small, styles.grow]} numberOfLines={1}>{projectLabel(t)}</Text>
          <Text style={styles.small}>{age}</Text>
        </View>
        <SessionTitle terminal={t}>
          <Text testID={`card-title-${t.id}`} style={styles.title} numberOfLines={2}>{title}</Text>
        </SessionTitle>
        <View style={styles.people}>
          <View style={styles.who}>
            <Icon name="agent" size={14} color={palette.progress} />
            <Text testID={`card-agent-${t.id}`} style={[styles.small, { color: palette.progress }]} numberOfLines={1}>{agentAndRole(t)}</Text>
          </View>
          <View style={styles.who}>
            <Icon name="laptop" size={14} color={palette.text2} />
            <Text style={styles.small} numberOfLines={1}>{row.hostName}</Text>
          </View>
        </View>
        {request ? <Text testID={`card-request-${t.id}`} style={styles.request} numberOfLines={4}>{request}</Text> : null}
        {said ? <Text style={[styles.said, row.words ? styles.words : null]} numberOfLines={row.words ? 3 : 2}>{said}</Text> : null}
        <AccessMarks terminal={t} testID={`card-access-${t.id}`} />
      </Pressable>
      <Pressable testID={`card-action-${t.id}`} accessibilityRole="button" accessibilityLabel={`${action}: ${title}`}
        onPress={() => onOpen(row, review ? 'access' : 'conversation')} style={({ pressed }) => [styles.footer, pressed && styles.pressed]}>
        <Icon name={state.icon} size={15} color={color} />
        <Text testID={`card-state-${t.id}`} style={[styles.action, { color }]}>{action}</Text>
        <Icon name="arrow" size={13} color={color} />
      </Pressable>
    </View>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  card: { backgroundColor: palette.surface, borderWidth: 1, borderColor: palette.border, borderRadius: 11, overflow: 'hidden' },
  body: { padding: 14, paddingTop: 11, gap: 8 },
  pressed: { opacity: 0.65 },
  line: { flexDirection: 'row', gap: 10 },
  grow: { flex: 1 },
  small: { fontSize: 12, color: palette.text2, flexShrink: 1 },
  title: { fontSize: 15, lineHeight: 20, fontWeight: '600', letterSpacing: -0.2 },
  people: { flexDirection: 'row', flexWrap: 'wrap', columnGap: 14, rowGap: 4 },
  who: { flexDirection: 'row', alignItems: 'center', gap: 6, flexShrink: 1 },
  request: { fontFamily: MONO, fontSize: 11.5, lineHeight: 17, padding: 7, borderRadius: 5, overflow: 'hidden', backgroundColor: palette.code, color: palette.text },
  said: { fontSize: 12, lineHeight: 17, color: palette.said },
  words: { fontSize: 13, lineHeight: 18, color: palette.text },
  footer: { minHeight: minimumTarget(), flexDirection: 'row', alignItems: 'center', gap: 7, paddingHorizontal: 14, borderTopWidth: 1, borderTopColor: palette.cardLine },
  action: { fontSize: 13, fontWeight: '600', flexShrink: 1 },
});
