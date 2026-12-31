import { useMemo, useState } from 'react';
import { Pressable, ScrollView, StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import type { Host, Terminal } from '../ring/types';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { hostNotice, hostStale, hostStatus, toneColors } from '../ui/hostStatus';
import { Icon } from '../ui/Icon';
import { SessionTitle } from '../ui/SessionTitle';
import { agentName, inboxRowAge, inboxRows, projectLabel, rowLabel, type InboxRow } from '../ui/inbox';
import { loadGrouping, saveGrouping, type Grouping } from '../ui/listGrouping';
import { hostGroups, projectGroups, rowState, stateColor } from '../ui/overview';
import { EmptyNotice, NoMatches, OverviewNotices } from '../ui/OverviewNotices';
import { useOverview } from '../ui/OverviewProvider';
import { ProjectMenu } from '../ui/ProjectMenu';
import { StatusMark } from '../ui/StatusMark';
import { folderLabel, terminalName } from '../ui/terminalName';
import { minimumTarget, ThemedText as Text, useTextSizeKey } from '../ui/ThemedControls';
import { TopBar } from '../ui/TopBar';
import { useKeyboardOverlap } from '../ui/useKeyboardOverlap';
import { useNow } from '../ui/useNow';
import { useOpenSession } from '../ui/useOpenSession';
import { usePull } from '../ui/usePull';

/**
 * The Terminals: every computer with what runs on it, and how this phone reaches it; or every
 * Project with what runs in it on all computers.
 */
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
  const [groupBy, setGroupBy] = useState(loadGrouping);
  const [menu, setMenu] = useState<string | null>(null);
  const byProject = groupBy === 'project';
  const hosts = useMemo(() => hostGroups(snapshot, { project, query }), [snapshot, project, query]);
  const projects = useMemo(() => (byProject ? projectGroups(snapshot, { project, query }) : []), [byProject, snapshot, project, query]);
  const total = hosts.reduce((n, g) => n + g.rows.length + g.shells.length, 0);
  const o = strings.overview;
  const toggle = (key: string) => setClosed((current) => {
    const next = new Set(current);
    if (!next.delete(key)) next.add(key);
    return next;
  });
  const group = (by: Grouping, label: string) => (
    <Pressable testID={`group-${by}`} accessibilityRole="radio" accessibilityState={{ checked: groupBy === by }}
      onPress={() => { setGroupBy(by); saveGrouping(by); }} style={({ pressed }) => [styles.tab, groupBy === by && styles.tabOn, pressed && styles.pressed]}>
      <Text style={[styles.tabText, groupBy === by && styles.tabTextOn]}>{label}</Text>
    </Pressable>
  );
  /** How this phone reaches a computer, and what to do about it. */
  const hostHead = (host: Host, fold?: { isOpen: boolean; toggle: () => void }) => {
    const name = host.member.name;
    const st = hostStatus(host, snapshot.link);
    const stale = hostStale(host, now) ?? (host.stale ? strings.inbox.staleRow : null);
    // What to update; never a button: the phone does not update the computer.
    const update = host.session.kind === 'needs-update' ? hostNotice(host, snapshot.link) : null;
    return (
      <>
        <Pressable testID={`host-head-${name}`} accessibilityRole={fold ? 'button' : undefined} accessibilityLabel={`${name}. ${st.label}.`}
          accessibilityState={fold ? { expanded: fold.isOpen } : undefined} disabled={!fold} onPress={fold?.toggle}
          style={({ pressed }) => [styles.head, pressed && styles.pressed]}>
          {fold ? <Icon name={fold.isOpen ? 'chevron' : 'closed'} size={14} color={palette.text2} /> : null}
          <Icon name="laptop" size={16} color={palette.text} />
          <Text style={styles.name} numberOfLines={2}>{name}</Text>
          <StatusMark tone={st.tone} dot testID={`host-connecting-${name}`} />
          <Text testID={`host-status-${name}`} style={[styles.hostStatus, st.tone === 'ok' ? null : { color: tones[st.tone] }]}>{st.label}</Text>
        </Pressable>
        {update?.detail ? <Text testID={`host-detail-${name}`} style={styles.note}>{update.detail}</Text> : null}
        {update?.version ? <Text testID={`host-version-${name}`} style={styles.note}>{update.version}</Text> : null}
        {stale ? <Text testID={`host-stale-${name}`} style={styles.note}>{stale}</Text> : null}
      </>
    );
  };
  // Under a computer a row says its Project; under a Project, its computer and folder.
  const place = (t: Terminal, hostName: string) => (byProject ? `${hostName} · ${folderLabel(t)}` : projectLabel(t));
  const sessionRow = (row: InboxRow) => {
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
            <Text testID={`terminal-place-${t.id}`} style={styles.small} numberOfLines={byProject ? 3 : 2}>{`${agentName(t.agent)} · ${place(t, row.hostName)}`}</Text>
            <Text testID={`terminal-state-${t.id}`} style={[styles.state, { color }]}>{state.label}</Text>
          </View>
        </View>
      </Pressable>
    );
  };
  const shellRow = (t: Terminal, hostKey: string, hostName: string) => (
    <View key={`${hostKey} ${t.id}`} testID={`shell-${t.id}`} accessible style={styles.row}>
      <Icon name="terminal" size={15} color={palette.text3} />
      <View style={styles.rowBody}>
        <SessionTitle terminal={t}>
          <Text style={[styles.rowTitle, styles.quiet]} numberOfLines={2}>{t.customTitle || t.title || o.shell}</Text>
        </SessionTitle>
        <View style={styles.rowLine}>
          <Text style={styles.small} numberOfLines={byProject ? 3 : 2}>{`${o.shell} · ${place(t, hostName)}`}</Text>
          <Text style={[styles.state, styles.quiet]}>{o.computerOnly}</Text>
        </View>
      </View>
    </View>
  );
  const hostList = () => hosts.map(({ host, rows, shells }, index) => {
    const key = host.member.signKey;
    const name = host.member.name;
    const isOpen = !closed.has(key);
    return (
      <View key={key} testID={`host-${name}`} style={[styles.host, index > 0 && styles.next]}>
        {hostHead(host, { isOpen, toggle: () => toggle(key) })}
        {isOpen ? (
          <>
            {rows.map(sessionRow)}
            {shells.map((t) => shellRow(t, key, name))}
            {rows.length + shells.length === 0 && host.session.kind === 'ready' && !host.stale
              ? <Text testID={`host-empty-${name}`} style={styles.note}>{o.noTerminals}</Text> : null}
          </>
        ) : null}
      </View>
    );
  });
  // Computers that are not connected: the headings below say nothing about them.
  const away = byProject ? hosts.filter(({ host }) => host.session.kind !== 'ready') : [];
  const projectList = () => projects.map(({ project: it, rows, shells }, index) => {
    const id = it?.id ?? '';
    const name = it?.name ?? strings.project.none;
    const key = `project ${id}`;
    const isOpen = !closed.has(key);
    return (
      <View key={key} testID={`group-of-${id || 'none'}`} style={[styles.host, (index > 0 || away.length > 0) && styles.next]}>
        <View style={styles.projectHead}>
          <Pressable testID={`project-head-${id || 'none'}`} accessibilityRole="button" accessibilityLabel={name}
            accessibilityState={{ expanded: isOpen }} onPress={() => toggle(key)}
            style={({ pressed }) => [styles.head, styles.projectName, pressed && styles.pressed]}>
            <Icon name={isOpen ? 'chevron' : 'closed'} size={14} color={palette.text2} />
            <Icon name="folder" size={16} color={it ? palette.text : palette.text2} />
            <Text style={[styles.name, !it && styles.quiet]} numberOfLines={2}>{name}</Text>
            <Text style={styles.small}>{rows.length + shells.length}</Text>
          </Pressable>
          {it ? (
            <Pressable testID={`project-menu-${id}`} accessibilityRole="button" accessibilityLabel={strings.project.menuA11y(name)}
              onPress={() => setMenu(id)} style={({ pressed }) => [styles.more, pressed && styles.pressed]}>
              {[0, 1, 2].map((n) => <View key={n} style={styles.dot} />)}
            </Pressable>
          ) : <View style={styles.more} />}
        </View>
        {isOpen ? (
          <>
            {rows.map(sessionRow)}
            {shells.map((x) => shellRow(x.terminal, x.hostKey, x.hostName))}
            {rows.length + shells.length === 0 ? <Text style={styles.note}>{strings.project.empty}</Text> : null}
          </>
        ) : null}
      </View>
    );
  });
  const chosen = byProject ? snapshot.projects?.find((x) => x.id === menu) : undefined;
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
          <View accessibilityRole="radiogroup" style={styles.tabs}>
            {group('host', strings.project.byHost)}
            {group('project', strings.project.byProject)}
          </View>
          {byProject ? (
            <>
              {away.map(({ host }) => <View key={host.member.signKey} testID={`away-${host.member.name}`}>{hostHead(host)}</View>)}
              {projectList()}
            </>
          ) : hostList()}
          {snapshot.hosts.length === 0 ? <EmptyNotice />
            : hosts.length === 0 ? (inboxRows(snapshot).length === 0 ? <EmptyNotice /> : <NoMatches />) : null}
        </ScrollView>
      </View>
      {chosen ? <ProjectMenu project={chosen} onClose={() => setMenu(null)} /> : null}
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
  tabs: { flexDirection: 'row', marginHorizontal: 20, marginBottom: 8, padding: 3, gap: 3, borderRadius: 10, backgroundColor: palette.surface2 },
  tab: { flex: 1, minHeight: minimumTarget() - 8, alignItems: 'center', justifyContent: 'center', paddingHorizontal: 6, borderRadius: 8 },
  tabOn: { backgroundColor: palette.surface },
  tabText: { fontSize: 13, color: palette.text2, textAlign: 'center' },
  tabTextOn: { color: palette.text, fontWeight: '600' },
  projectHead: { flexDirection: 'row', alignItems: 'center' },
  projectName: { flex: 1, paddingEnd: 4 },
  more: { width: minimumTarget(), minHeight: minimumTarget(), marginEnd: 8, flexDirection: 'row', alignItems: 'center', justifyContent: 'center', gap: 3 },
  dot: { width: 4, height: 4, borderRadius: 2, backgroundColor: palette.text2 },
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
