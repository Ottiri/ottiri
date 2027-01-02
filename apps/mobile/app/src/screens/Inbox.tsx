import { useMemo, useState } from 'react';
import { Pressable, SectionList, StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { inboxRows } from '../ui/inbox';
import { InboxListRow } from '../ui/InboxListRow';
import { filterCount, INBOX_FILTERS, inboxSections, shownRows, type InboxFilter } from '../ui/overview';
import { EmptyNotice, NoMatches, OverviewNotices } from '../ui/OverviewNotices';
import { useOverview } from '../ui/OverviewProvider';
import { minimumTarget, ThemedText as Text, useTextSizeKey } from '../ui/ThemedControls';
import { TopBar } from '../ui/TopBar';
import { useKeyboardOverlap } from '../ui/useKeyboardOverlap';
import { useNow } from '../ui/useNow';
import { useOpenSession } from '../ui/useOpenSession';
import { usePull } from '../ui/usePull';

/** The Inbox: every computer's agent sessions in one list, what needs the person first. */
export default function Inbox() {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { viewport, measureViewport, overlap } = useKeyboardOverlap();
  const textSize = useTextSizeKey();
  const now = useNow();
  const { refreshControl } = usePull();
  const { client, snapshot } = useRing();
  const { project, query } = useOverview();
  const { open, canReviewAccess } = useOpenSession();
  const [filter, setFilter] = useState<InboxFilter>('all');
  const agentWords = client.pushState().agentWords !== false;
  const all = useMemo(() => inboxRows(snapshot, agentWords), [snapshot, agentWords]);
  const rows = useMemo(() => shownRows(all, { project, query }), [all, project, query]);
  const sections = useMemo(() => inboxSections(rows, filter), [rows, filter]);
  const o = strings.overview;
  return (
    <View style={styles.screen}>
      <TopBar />
      <View style={styles.filters}>
        {INBOX_FILTERS.map((key) => {
          const selected = filter === key;
          const count = filterCount(rows, key);
          return (
            <Pressable key={key} testID={`inbox-filter-${key}`} accessibilityRole="button" accessibilityState={{ selected }}
              accessibilityLabel={o.filterA11y(o.filters[key], count)} onPress={() => setFilter(key)}
              style={({ pressed }) => [styles.filter, selected && styles.selected, pressed && styles.pressed]}>
              <Text style={[styles.filterText, selected && styles.selectedText]} maxFontSizeMultiplier={1.35}>{o.filters[key]}</Text>
              <Text style={[styles.count, selected && styles.selectedText]} maxFontSizeMultiplier={1.35}>{count}</Text>
            </Pressable>
          );
        })}
      </View>
      <View testID="inbox-viewport" ref={viewport} onLayout={measureViewport} collapsable={false} style={styles.viewport}>
        <SectionList
          key={textSize}
          testID="inbox-list"
          refreshControl={refreshControl}
          style={overlap > 0 ? { marginBottom: overlap } : undefined}
          contentContainerStyle={styles.content}
          automaticallyAdjustKeyboardInsets={false}
          stickySectionHeadersEnabled={false}
          sections={sections}
          keyExtractor={(r) => r.key}
          renderSectionHeader={({ section }) => (
            <View style={styles.heading}>
              <Text testID={`inbox-section-${section.lane}`} accessibilityRole="header" style={styles.headingText}>{o.sections[section.lane]}</Text>
              <View style={styles.rule} />
            </View>
          )}
          renderItem={({ item }) => <InboxListRow row={item} now={now} canReviewAccess={canReviewAccess(item)} onOpen={open} />}
          ItemSeparatorComponent={() => <View style={styles.separator} />}
          keyboardShouldPersistTaps="handled"
          ListHeaderComponent={<OverviewNotices />}
          ListEmptyComponent={all.length === 0 ? <EmptyNotice /> : <NoMatches />}
          initialNumToRender={20}
        />
      </View>
    </View>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  screen: { flex: 1, backgroundColor: palette.surface },
  viewport: { flex: 1 },
  content: { paddingBottom: 24 },
  filters: { flexDirection: 'row', justifyContent: 'space-between', paddingHorizontal: 12, borderBottomWidth: 1, borderBottomColor: palette.border },
  filter: { minHeight: minimumTarget(), minWidth: minimumTarget(), flexDirection: 'row', alignItems: 'center', justifyContent: 'center',
    gap: 5, paddingHorizontal: 3, paddingTop: 2, borderBottomWidth: 2, borderBottomColor: 'transparent' },
  selected: { borderBottomColor: palette.accentText },
  filterText: { fontSize: 13, fontWeight: '600', color: palette.text2 },
  count: { fontSize: 11, fontWeight: '600', color: palette.text2, fontVariant: ['tabular-nums'] },
  selectedText: { color: palette.accentText },
  pressed: { opacity: 0.65 },
  heading: { flexDirection: 'row', alignItems: 'center', gap: 11, paddingHorizontal: 17, paddingTop: 20, paddingBottom: 8 },
  headingText: { fontSize: 11, fontWeight: '600', letterSpacing: 1.25, textTransform: 'uppercase', color: palette.text2, flexShrink: 1 },
  rule: { flex: 1, height: 1, backgroundColor: palette.border },
  separator: { height: 1, marginHorizontal: 8, backgroundColor: palette.border },
});
