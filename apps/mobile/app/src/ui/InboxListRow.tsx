import { Pressable, StyleSheet, View } from 'react-native';
import { strings } from '../strings';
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

export function InboxListRow({ row, now, canReviewAccess, onOpen }: {
  row: InboxRow;
  now: number;
  canReviewAccess: boolean;
  onOpen: (row: InboxRow, destination: 'conversation' | 'access') => void;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const t = row.terminal;
  const i = strings.inbox;
  const title = terminalName(t);
  const line = row.words ?? lastLineText(t);
  const request = requestLine(row);
  const preview = line !== title && line !== request ? line : '';
  const age = inboxRowAge(row, now);
  const state = rowState(row);
  const color = stateColor(palette, state.tone);
  return (
    <View>
      <Pressable
        testID={`row-${t.id}`}
        accessibilityRole="button"
        accessibilityLabel={rowLabel(row, age, [request, preview].filter(Boolean).join(' '))}
        accessibilityHint={request && row.group === 'needs-you' ? i.reviewPromptHint : undefined}
        onPress={() => onOpen(row, 'conversation')}
        style={({ pressed }) => [styles.row, pressed && styles.pressed]}
      >
        <View style={styles.body}>
          <View style={styles.head}>
            <Icon name={state.icon} size={15} color={color} />
            <Text testID={`row-status-${t.id}`} style={[styles.status, { color }]}>{row.group === 'needs-you' ? state.action ?? state.label : state.label}</Text>
            {t.unread ? <View testID={`row-unread-${t.id}`} style={styles.dot} /> : null}
            <Text testID={`row-age-${t.id}`} style={styles.age}>{age}</Text>
          </View>
          <SessionTitle terminal={t}>
            <Text testID={`row-title-${t.id}`} style={styles.title} numberOfLines={2} ellipsizeMode="tail">{title}</Text>
          </SessionTitle>
          {request ? <Text testID={`row-request-${t.id}`} style={styles.request} numberOfLines={4}>{request}</Text> : null}
          {preview ? <Text testID={`row-line-${t.id}`} style={[styles.preview, row.words ? styles.words : null]} numberOfLines={row.words ? 3 : 1}>{preview}</Text> : null}
          <Text style={styles.meta} numberOfLines={2}>
            {projectLabel(t)}{' · '}
            <Text testID={`row-host-${t.id}`} style={styles.meta}>{row.hostName}</Text>{' · '}
            <Text style={styles.agent}>{agentAndRole(t)}</Text>
          </Text>
          {row.stale ? <Text testID={`row-stale-${t.id}`} style={styles.meta}>{i.staleRow}</Text> : null}
          <AccessMarks terminal={t} testID={`row-access-${t.id}`} />
        </View>
        <Icon name="closed" size={16} color={palette.text2} />
      </Pressable>
      {canReviewAccess ? (
        <Pressable testID={`access-review-${t.id}`} accessibilityRole="button"
          accessibilityLabel={`${i.reviewRequest}: ${title} · ${row.hostName}`}
          accessibilityHint={i.reviewAccessHint} onPress={() => onOpen(row, 'access')}
          style={({ pressed }) => [styles.review, pressed && styles.pressed]}>
          <Text style={styles.reviewText}>{i.reviewRequest}</Text>
          <Icon name="arrow" size={14} color={palette.attention} />
        </Pressable>
      ) : null}
    </View>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  row: { minHeight: minimumTarget(), flexDirection: 'row', alignItems: 'center', gap: 13, paddingVertical: 13, paddingStart: 17, paddingEnd: 12 },
  pressed: { opacity: 0.65 },
  body: { flex: 1, gap: 6 },
  head: { flexDirection: 'row', alignItems: 'center', gap: 6 },
  status: { fontSize: 12, fontWeight: '600', flexShrink: 1 },
  dot: { width: 6, height: 6, borderRadius: 3, backgroundColor: palette.accentText },
  age: { marginStart: 'auto', color: palette.text2, fontSize: 12, fontWeight: '500' },
  title: { fontSize: 14, lineHeight: 19, fontWeight: '600' },
  request: { fontFamily: MONO, fontSize: 12, lineHeight: 17, paddingHorizontal: 8, paddingVertical: 6, borderRadius: 5, overflow: 'hidden',
    backgroundColor: palette.code, color: palette.text },
  preview: { fontSize: 12, lineHeight: 17, color: palette.said },
  words: { fontSize: 13, lineHeight: 18, color: palette.text },
  meta: { fontSize: 12, lineHeight: 17, color: palette.text2 },
  agent: { fontSize: 12, color: palette.progress },
  review: { minHeight: minimumTarget(), flexDirection: 'row', alignItems: 'center', alignSelf: 'flex-start', gap: 8,
    marginStart: 17, marginBottom: 12, paddingHorizontal: 13, borderRadius: 9, borderWidth: 1, borderColor: palette.border, backgroundColor: palette.surface2 },
  reviewText: { fontSize: 13, fontWeight: '600', color: palette.attention },
});
