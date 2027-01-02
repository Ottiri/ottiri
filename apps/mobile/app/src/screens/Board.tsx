import { useMemo, useState } from 'react';
import { Pressable, ScrollView, StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { BoardCard } from '../ui/BoardCard';
import { Icon } from '../ui/Icon';
import { inboxRows } from '../ui/inbox';
import { boardLanes, laneMark, shownRows, stateColor, type Lane } from '../ui/overview';
import { EmptyNotice, NoMatches, OverviewNotices } from '../ui/OverviewNotices';
import { useOverview } from '../ui/OverviewProvider';
import { minimumTarget, ThemedText as Text, useTextSizeKey } from '../ui/ThemedControls';
import { TopBar } from '../ui/TopBar';
import { useKeyboardOverlap } from '../ui/useKeyboardOverlap';
import { useNow } from '../ui/useNow';
import { useOpenSession } from '../ui/useOpenSession';
import { usePull } from '../ui/usePull';

/** The Board: the sessions by stage, the same stages as on the computer. */
export default function Board() {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { viewport, measureViewport, overlap } = useKeyboardOverlap();
  const textSize = useTextSizeKey();
  const now = useNow();
  const { refreshControl } = usePull();
  const { client, snapshot } = useRing();
  const { project, query } = useOverview();
  const { open, canReviewAccess } = useOpenSession();
  const [closed, setClosed] = useState<ReadonlySet<Lane>>(() => new Set());
  const agentWords = client.pushState().agentWords !== false;
  const all = useMemo(() => inboxRows(snapshot, agentWords), [snapshot, agentWords]);
  const lanes = useMemo(() => boardLanes(shownRows(all, { project, query })), [all, project, query]);
  const o = strings.overview;
  const toggle = (lane: Lane) => setClosed((current) => {
    const next = new Set(current);
    if (!next.delete(lane)) next.add(lane);
    return next;
  });
  return (
    <View style={styles.screen}>
      <TopBar />
      <View ref={viewport} onLayout={measureViewport} collapsable={false} style={styles.viewport}>
        <ScrollView key={textSize} testID="board" refreshControl={refreshControl} style={overlap > 0 ? { marginBottom: overlap } : undefined} keyboardShouldPersistTaps="handled">
          <OverviewNotices />
          <View style={styles.content}>
            <Text accessibilityRole="header" style={styles.title}>{o.board}</Text>
            {lanes.map(({ lane, data }) => {
              const isOpen = !closed.has(lane);
              const mark = laneMark[lane];
              return (
                <View key={lane} testID={`lane-${lane}`} style={styles.lane}>
                  <Pressable testID={`lane-head-${lane}`} accessibilityRole="button" accessibilityLabel={o.laneA11y(o.lanes[lane], data.length)}
                    accessibilityState={{ expanded: isOpen }} onPress={() => toggle(lane)}
                    style={({ pressed }) => [styles.head, pressed && styles.pressed]}>
                    <Icon name={mark.icon} size={17} color={stateColor(palette, mark.tone)} />
                    <Text style={styles.laneName}>{o.lanes[lane]}</Text>
                    <Text style={styles.count}>{data.length}</Text>
                    <View style={styles.grow} />
                    <Icon name={isOpen ? 'chevron' : 'closed'} size={16} color={palette.text2} />
                  </Pressable>
                  {isOpen ? data.map((row) => <BoardCard key={row.key} row={row} now={now} canReviewAccess={canReviewAccess(row)} onOpen={open} />) : null}
                </View>
              );
            })}
          </View>
          {all.length === 0 ? <EmptyNotice /> : lanes.length === 0 ? <NoMatches /> : null}
        </ScrollView>
      </View>
    </View>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  screen: { flex: 1, backgroundColor: palette.bg },
  viewport: { flex: 1 },
  content: { paddingHorizontal: 14, paddingTop: 18, paddingBottom: 26, gap: 14 },
  title: { fontSize: 18, fontWeight: '700', letterSpacing: -0.4 },
  lane: { gap: 8 },
  head: { minHeight: minimumTarget(), flexDirection: 'row', alignItems: 'center', gap: 8 },
  laneName: { fontSize: 14, fontWeight: '600', letterSpacing: -0.2 },
  count: { minWidth: 20, paddingHorizontal: 6, paddingVertical: 1, textAlign: 'center', borderRadius: 6, overflow: 'hidden',
    backgroundColor: palette.surface2, color: palette.text2, fontSize: 12, fontWeight: '600' },
  grow: { flex: 1 },
  pressed: { opacity: 0.65 },
});
