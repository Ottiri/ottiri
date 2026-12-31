import { useMemo, useState } from 'react';
import { Pressable, ScrollView, StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { hostNotice, hostStale, hostStatus, toneColors } from '../ui/hostStatus';
import { Icon } from '../ui/Icon';
import { SessionTitle } from '../ui/SessionTitle';
import { agentName, inboxRowAge, inboxRows, projectLabel, rowLabel } from '../ui/inbox';
import { hostGroups, rowState, stateColor } from '../ui/overview';
import { EmptyNotice, NoMatches, OverviewNotices } from '../ui/OverviewNotices';
import { useOverview } from '../ui/OverviewProvider';
import { StatusMark } from '../ui/StatusMark';
import { terminalName } from '../ui/terminalName';
import { minimumTarget, ThemedText as Text, useTextSizeKey } from '../ui/ThemedControls';
import { TopBar } from '../ui/TopBar';
import { useKeyboardOverlap } from '../ui/useKeyboardOverlap';
import { useNow } from '../ui/useNow';
import { useOpenSession } from '../ui/useOpenSession';
import { usePull } from '../ui/usePull';

/** The Terminals: every computer with what runs on it, and how this phone reaches it. */
export default function Terminals() {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const tones = toneColors(palette);
  const { viewport, measureViewport, overlap } = useKeyboardOverlap();
  const textSize = useTextSizeKey();
  const now = useNow();
  const { refreshControl } = usePull();
  const { snapshot } = useRing();
  const { project, query } = useOverview();
  const { open } = useOpenSession();
  const [closed, setClosed] = useState<ReadonlySet<string>>(() => new Set());
  const groups = useMemo(() => hostGroups(snapshot, { project, query }), [snapshot, project, query]);
  const total = groups.reduce((n, g) => n + g.rows.length + g.shells.length, 0);
  const o = strings.overview;
  const toggle = (key: string) => setClosed((current) => {
    const next = new Set(current);
    if (!next.delete(key)) next.add(key);
    return next;
  });
  return (
    <View style={styles.screen}>
      <TopBar />
      <View ref={viewport} onLayout={measureViewport} collapsable={false} style={styles.viewport}>
        <ScrollView key={textSize} testID="terminals" refreshControl={refreshControl} style={overlap > 0 ? { marginBottom: overlap } : undefined} keyboardShouldPersistTaps="handled">
          <OverviewNotices />
          <View style={styles.title}>
            <Text accessibilityRole="header" style={styles.titleText}>{o.terminals}</Text>
            <Text testID="terminals-count" style={styles.count}>{total}</Text>
          </View>
          {groups.map(({ host, rows, shells }, index) => {
            const key = host.member.signKey;
            const name = host.member.name;
            const isOpen = !closed.has(key);
            const st = hostStatus(host, snapshot.link);
            const stale = hostStale(host, now) ?? (host.stale ? strings.inbox.staleRow : null);
            // What to update; never a button: the phone does not update the computer.
            const update = host.session.kind === 'needs-update' ? hostNotice(host, snapshot.link) : null;
            return (
              <View key={key} testID={`host-${name}`} style={[styles.host, index > 0 && styles.next]}>
                <Pressable testID={`host-head-${name}`} accessibilityRole="button" accessibilityLabel={`${name}. ${st.label}.`}
                  accessibilityState={{ expanded: isOpen }} onPress={() => toggle(key)}
                  style={({ pressed }) => [styles.head, pressed && styles.pressed]}>
                  <Icon name={isOpen ? 'chevron' : 'closed'} size={14} color={palette.text2} />
                  <Icon name="laptop" size={16} color={palette.text} />
                  <Text style={styles.name} numberOfLines={2}>{name}</Text>
                  <StatusMark tone={st.tone} dot testID={`host-connecting-${name}`} />
                  <Text testID={`host-status-${name}`} style={[styles.hostStatus, st.tone === 'ok' ? null : { color: tones[st.tone] }]}>{st.label}</Text>
                </Pressable>
                {update?.detail ? <Text testID={`host-detail-${name}`} style={styles.note}>{update.detail}</Text> : null}
                {update?.version ? <Text testID={`host-version-${name}`} style={styles.note}>{update.version}</Text> : null}
                {stale ? <Text testID={`host-stale-${name}`} style={styles.note}>{stale}</Text> : null}
                {isOpen ? (
                  <>
                    {rows.map((row) => {
                      const t = row.terminal;
                      const state = rowState(row);
                      const color = stateColor(palette, state.tone);
                      return (
                        <Pressable key={row.key} testID={`terminal-${t.id}`} accessibilityRole="button"
                          accessibilityLabel={rowLabel(row, inboxRowAge(row, now), '')} onPress={() => open(row, 'conversation')}
                          style={({ pressed }) => [styles.row, pressed && styles.pressed]}>
                          <Icon name={state.icon === 'question' ? 'question' : 'terminal'} size={15} color={color} />
                          <View style={styles.rowBody}>
                            <SessionTitle terminal={t}>
                              <Text style={styles.rowTitle} numberOfLines={2}>{terminalName(t)}</Text>
                            </SessionTitle>
                            <View style={styles.rowLine}>
                              <Text style={styles.small} numberOfLines={1}>{`${agentName(t.agent)} · ${projectLabel(t)}`}</Text>
                              <Text testID={`terminal-state-${t.id}`} style={[styles.state, { color }]}>{state.label}</Text>
                            </View>
                          </View>
                        </Pressable>
                      );
                    })}
                    {shells.map((t) => (
                      <View key={t.id} testID={`shell-${t.id}`} accessible style={styles.row}>
                        <Icon name="terminal" size={15} color={palette.text3} />
                        <View style={styles.rowBody}>
                          <SessionTitle terminal={t}>
                            <Text style={[styles.rowTitle, styles.quiet]} numberOfLines={2}>{t.customTitle || t.title || o.shell}</Text>
                          </SessionTitle>
                          <View style={styles.rowLine}>
                            <Text style={styles.small} numberOfLines={1}>{`${o.shell} · ${projectLabel(t)}`}</Text>
                            <Text style={[styles.state, styles.quiet]}>{o.computerOnly}</Text>
                          </View>
                        </View>
                      </View>
                    ))}
                    {rows.length + shells.length === 0 && host.session.kind === 'ready' && !host.stale
                      ? <Text testID={`host-empty-${name}`} style={styles.note}>{o.noTerminals}</Text> : null}
                  </>
                ) : null}
              </View>
            );
          })}
          {snapshot.hosts.length === 0 ? <EmptyNotice />
            : groups.length === 0 ? (inboxRows(snapshot).length === 0 ? <EmptyNotice /> : <NoMatches />) : null}
        </ScrollView>
      </View>
    </View>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  screen: { flex: 1, backgroundColor: palette.surface },
  viewport: { flex: 1 },
  title: { flexDirection: 'row', alignItems: 'center', gap: 9, paddingHorizontal: 20, paddingTop: 16, paddingBottom: 6 },
  titleText: { fontSize: 19, fontWeight: '700', letterSpacing: -0.4 },
  count: { minWidth: 20, paddingHorizontal: 6, paddingVertical: 2, textAlign: 'center', borderRadius: 6, overflow: 'hidden',
    backgroundColor: palette.surface2, color: palette.text2, fontSize: 12 },
  host: { paddingBottom: 12 },
  next: { marginHorizontal: 0, borderTopWidth: 1, borderTopColor: palette.border, paddingTop: 6 },
  head: { minHeight: minimumTarget(), flexDirection: 'row', alignItems: 'center', gap: 8, paddingHorizontal: 18 },
  name: { flex: 1, fontSize: 14, fontWeight: '600' },
  hostStatus: { fontSize: 11, color: palette.text2, flexShrink: 1, textAlign: 'right' },
  note: { color: palette.text2, fontSize: 12, lineHeight: 17, paddingHorizontal: 40, paddingBottom: 6 },
  row: { minHeight: minimumTarget(), flexDirection: 'row', gap: 11, paddingVertical: 10, paddingStart: 27, paddingEnd: 22 },
  rowBody: { flex: 1, gap: 5 },
  rowTitle: { fontSize: 14, lineHeight: 18, fontWeight: '600' },
  rowLine: { flexDirection: 'row', flexWrap: 'wrap', justifyContent: 'space-between', columnGap: 10, rowGap: 2 },
  small: { fontSize: 12, color: palette.text2, flexShrink: 1 },
  state: { fontSize: 12, fontWeight: '500' },
  quiet: { color: palette.text2 },
  pressed: { opacity: 0.65 },
});
