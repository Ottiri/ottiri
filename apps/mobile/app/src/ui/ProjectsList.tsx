import { useRouter } from 'expo-router';
import { useCallback, useLayoutEffect, useMemo, useRef, useState, type Dispatch, type SetStateAction } from 'react';
import { Pressable, ScrollView, StyleSheet, View } from 'react-native';
import { useKeyboardOverlap } from './useKeyboardOverlap';
import { useRing } from '../ring/context';
import type { Favourite, ProjectChoice } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { favouriteKey, hasCurrentHostSession, isFavourite, projectMatcher, projectSections } from './projects';
import { toneColors } from './hostStatus';
import { StatusMark } from './StatusMark';
import { minimumTarget, ThemedText as Text, ThemedTextInput as TextInput, useTextSizeKey } from './ThemedControls';
import { projectRoute } from './routes';
import { usePull } from './usePull';

type Projects = { kind: 'loading' | 'failed'; epoch: number } | {
  kind: 'ready'; list: ProjectChoice[]; epoch: number; stale: boolean; refreshing: boolean; refreshFailed: boolean;
};

const copy = strings.projects;
const MAX_PROJECT_LOADS = 3;
const PROJECT_ROW_BATCH = 12;
type ProjectRowLimits = ReadonlyMap<string | null, number>;

export function ProjectsList({ focused }: { focused: boolean }) {
  const { snapshot, status } = useRing();
  const { locked } = useAppLock();
  const { viewport, measureViewport, overlap } = useKeyboardOverlap();
  return (
    <View testID="projects-list" ref={viewport} onLayout={measureViewport}
      collapsable={false} style={{ flex: 1, paddingBottom: overlap }}>
      {status.kind === 'paired' && snapshot.link.kind !== 'removed'
        ? <RingProjects key={status.ring.ringId} visible={focused && !locked} />
        : null}
    </View>
  );
}

function RingProjects({ visible }: { visible: boolean }) {
  // Remember browse controls when returning to the tab, not fetched history or search.
  const [collapsed, setCollapsed] = useState<Set<string>>(() => new Set());
  const [browseLimits, setBrowseLimits] = useState<ProjectRowLimits>(() => new Map());
  return visible ? (
    <ProjectBrowser
      browseLimits={browseLimits}
      setBrowseLimits={setBrowseLimits}
      collapsed={collapsed}
      toggleHost={key => setCollapsed(current => {
        const next = new Set(current);
        if (!next.delete(key)) next.add(key);
        return next;
      })}
    />
  ) : null;
}

function ProjectBrowser({ browseLimits, setBrowseLimits, collapsed, toggleHost }: {
  browseLimits: ProjectRowLimits;
  setBrowseLimits: Dispatch<SetStateAction<ProjectRowLimits>>;
  collapsed: ReadonlySet<string>;
  toggleHost: (key: string) => void;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const toneColor = toneColors(palette);
  const { client, snapshot } = useRing();
  const textSize = useTextSizeKey();
  const { isLocked } = useAppLock();
  const router = useRouter();
  const [favs, setFavs] = useState<Favourite[]>([]);
  const [projects, setProjects] = useState<Map<string, Projects>>(() => new Map());
  const [query, setQuery] = useState('');
  const [searchLimits, setSearchLimits] = useState<ProjectRowLimits>(() => new Map());
  const queued = useRef(new Map<string, number>());
  const loads = useRef(new Map<string, { epoch: number; abort: AbortController }>());
  const available = useRef(new Map<string, number>());
  const allowedHosts = useRef(new Set<string>());
  const starring = useRef(new Map<string, { hostKey: string }>());
  const active = useRef(false);
  /** Who waits until every list that is on its way has come. */
  const idle = useRef<(() => void)[]>([]);
  const sections = useMemo(() => projectSections(snapshot, favs), [snapshot, favs]);

  useLayoutEffect(() => {
    active.current = true;
    try {
      setFavs(client.favourites());
    } catch {
      setFavs([]);
    }
    return () => {
      active.current = false;
      queued.current.clear();
      for (const { abort } of loads.current.values()) abort.abort();
      loads.current.clear();
      available.current.clear();
      allowedHosts.current.clear();
      starring.current.clear();
    };
  }, [client]);

  const settle = useCallback(() => {
    if (loads.current.size === 0) idle.current.splice(0).forEach(done => done());
  }, []);

  const pumpProjects = useCallback(function pumpProjects() {
    if (!active.current || isLocked()) return;
    for (const [key, epoch] of queued.current) {
      if (loads.current.size >= MAX_PROJECT_LOADS) break;
      queued.current.delete(key);
      const abort = new AbortController();
      loads.current.set(key, { epoch, abort });
      const finish = (result: (cached?: Projects) => Projects) => {
        if (!active.current || isLocked() || loads.current.get(key)?.abort !== abort) return;
        loads.current.delete(key);
        setProjects(current => new Map(current).set(key, result(current.get(key))));
        pumpProjects();
        settle();
      };
      client.listProjects(key, abort.signal).then(
        list => finish(() => ({ kind: 'ready', list, epoch, stale: false, refreshing: false, refreshFailed: false })),
        () => finish(cached => cached?.kind === 'ready'
          ? { ...cached, refreshing: false, refreshFailed: true }
          : { kind: 'failed', epoch }),
      );
    }
  }, [client, isLocked, settle]);

  const queueProjectLoad = useCallback((key: string, epoch: number) => {
    if (!active.current || isLocked() || loads.current.has(key) || queued.current.has(key)) return;
    queued.current.set(key, epoch);
    setProjects(current => {
      const cached = current.get(key);
      return new Map(current).set(key, cached?.kind === 'ready'
        ? { ...cached, refreshing: true, refreshFailed: false }
        : { kind: 'loading', epoch });
    });
  }, [isLocked]);

  useLayoutEffect(() => {
    const next = new Map<string, number>();
    const allowed = new Set<string>();
    for (const { host, canLoad } of sections.hosts) {
      const key = host.member.signKey;
      if (host.session.kind !== 'refused') allowed.add(key);
      if (canLoad) next.set(key, host.sessionEpoch ?? 0);
    }
    allowedHosts.current = allowed;
    for (const [key, write] of starring.current) {
      if (!allowed.has(write.hostKey)) starring.current.delete(key);
    }
    for (const [key, epoch] of queued.current) {
      if (next.get(key) !== epoch) queued.current.delete(key);
    }
    for (const [key, request] of loads.current) {
      if (next.get(key) !== request.epoch) {
        loads.current.delete(key);
        request.abort.abort();
      }
    }
    const previous = available.current;
    available.current = next;
    setProjects(current => {
      const updated = new Map(current);
      let changed = false;
      for (const [key, cached] of current) {
        if (!allowed.has(key) || (cached.kind !== 'ready' && next.get(key) !== cached.epoch)) {
          updated.delete(key);
          changed = true;
        } else if (cached.kind === 'ready' && next.get(key) !== cached.epoch &&
          (!cached.stale || (previous.get(key) !== next.get(key) && (cached.refreshing || cached.refreshFailed)))) {
          updated.set(key, { ...cached, stale: true, refreshing: false, refreshFailed: false });
          changed = true;
        }
      }
      return changed ? updated : current;
    });
    // Search covers every reachable Host, including ones the user collapsed. On reconnect,
    // cached rows stay last-known until the new session returns its own list.
    for (const [key, epoch] of next) {
      if (previous.get(key) !== epoch) queueProjectLoad(key, epoch);
    }
    pumpProjects();
    // A computer that left takes its load with it.
    settle();
  }, [sections.hosts, queueProjectLoad, pumpProjects, settle]);

  const { refreshControl } = usePull(() => {
    for (const [key, epoch] of available.current) queueProjectLoad(key, epoch);
    pumpProjects();
    const all = new Promise<void>(done => idle.current.push(done));
    settle();
    return all;
  });

  const star = (hostKey: string, path: string, name: string, on: boolean) => {
    const key = favouriteKey(hostKey, path);
    if (!active.current || isLocked() || !allowedHosts.current.has(hostKey) || starring.current.has(key)) return;
    const write = { hostKey };
    starring.current.set(key, write);
    client.setFavourite({ hostKey, path, name }, !on).then(now => {
      if (!isLocked() && starring.current.get(key) === write) setFavs(now);
    }).catch(() => {
      // Unchanged; the star shows what is stored.
    }).finally(() => {
      if (starring.current.get(key) === write) starring.current.delete(key);
    });
  };

  const projectRow = (hostKey: string, hostName: string, name: string, path: string, isSaved: boolean, lastKnown: boolean) => {
    const on = isSaved || isFavourite(favs, hostKey, path);
    return (
      <View key={favouriteKey(hostKey, path)} style={styles.projectRow}>
        <Pressable
          testID={isSaved ? `projects-fav-${name}` : `projects-project-${hostName}-${name}`}
          accessibilityRole="button"
          accessibilityLabel={copy.projectA11y(name, hostName, path, lastKnown)}
          accessibilityHint={copy.openHistory}
          style={styles.projectMain}
          onPress={() => {
            if (active.current && !isLocked() && allowedHosts.current.has(hostKey)) router.push(projectRoute(hostKey, path, name));
          }}
        >
          <Text style={styles.projectName} numberOfLines={2}>{name}</Text>
          {isSaved ? <Text style={styles.small}>{hostName}{lastKnown ? ` · ${copy.lastKnown}` : ''}</Text> : null}
          <Text style={styles.small} numberOfLines={1} ellipsizeMode="head">{path}</Text>
        </Pressable>
        <Pressable
          testID={isSaved ? `projects-fav-star-${name}` : `projects-star-${hostName}-${name}`}
          accessibilityRole="togglebutton"
          accessibilityLabel={copy.favouriteA11y(on, name, hostName, path)}
          accessibilityState={{ checked: on }}
          style={styles.starTarget}
          onPress={() => star(hostKey, path, name, on)}
        >
          <Text style={[styles.star, on ? styles.starOn : null]}>{on ? '★' : '☆'}</Text>
        </Pressable>
      </View>
    );
  };

  const searching = query.trim() !== '';
  const rowLimits = searching ? searchLimits : browseLimits;
  const setRowLimits = searching ? setSearchLimits : setBrowseLimits;
  const changeQuery = (text: string) => {
    setQuery(text);
    setSearchLimits(new Map());
  };
  const rowLimit = (hostKey: string | null) => rowLimits.get(hostKey) ?? PROJECT_ROW_BATCH;
  const moreRows = (hostKey: string | null, section: string, remaining: number) => (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={copy.showMoreA11y(section, Math.min(remaining, PROJECT_ROW_BATCH))}
      style={styles.listAction}
      onPress={() => setRowLimits(current => new Map(current).set(hostKey, (current.get(hostKey) ?? PROJECT_ROW_BATCH) + PROJECT_ROW_BATCH))}
    >
      <Text style={styles.listActionLabel}>{copy.showMore}</Text>
    </Pressable>
  );
  const matches = projectMatcher(query);
  const favourites = sections.favourites.filter(({ favourite, host }) => matches(favourite, host.member.name));
  const favouriteLimit = rowLimit(null);
  const savedMatches = new Set(favourites.map(({ favourite: f }) => favouriteKey(f.hostKey, f.path)));
  const hosts = sections.hosts.map(row => {
    const key = row.host.member.signKey;
    const cached = row.host.session.kind === 'refused' ? undefined : projects.get(key);
    const list = cached?.kind === 'ready' ? cached.list : [];
    return {
      ...row,
      cached,
      lastKnown: cached?.kind === 'ready' && (cached.stale || !row.canLoad || cached.epoch !== (row.host.sessionEpoch ?? 0)),
      loading: row.canLoad && (!cached || cached.kind === 'loading' || (cached.kind === 'ready' && cached.refreshing)),
      failed: row.canLoad && (cached?.kind === 'failed' || (cached?.kind === 'ready' && cached.refreshFailed)),
      shown: searching ? list.filter(project => !savedMatches.has(favouriteKey(key, project.path)) && matches(project, row.host.member.name)) : list,
    };
  });
  const searchingHosts = searching && hosts.some(h => h.loading);
  const incompleteSearch = searching && hosts.some(h => !h.canLoad || h.failed || (h.lastKnown && !h.loading));

  return (
    <ScrollView key={textSize} testID="projects-scroll" refreshControl={refreshControl} contentContainerStyle={styles.content} keyboardShouldPersistTaps="handled">
      <View style={styles.searchRow}>
        <TextInput
          testID="projects-search"
          accessibilityLabel={copy.search}
          placeholder={copy.search}
          value={query}
          onChangeText={changeQuery}
          autoCapitalize="none"
          autoCorrect={false}
          returnKeyType="search"
          style={styles.input}
        />
        {query !== '' ? (
          <Pressable accessibilityRole="button" accessibilityLabel={copy.clearSearch} style={styles.starTarget} onPress={() => changeQuery('')}>
            <Text style={styles.star}>×</Text>
          </Pressable>
        ) : null}
      </View>
      {searchingHosts ? <Text style={styles.muted} accessibilityLiveRegion="polite">{copy.searching}</Text> : null}
      {incompleteSearch ? <Text style={styles.muted}>{copy.searchIncomplete}</Text> : null}
      {searching && !searchingHosts && favourites.length === 0 && !hosts.some(h => h.shown.length > 0) ? (
        <Text style={styles.muted} accessibilityLiveRegion="polite">{incompleteSearch ? copy.noAvailableMatches : copy.noMatches}</Text>
      ) : null}
      {favourites.length > 0 ? (
        <>
          <Text style={styles.heading} accessibilityRole="header">{copy.favourites}</Text>
          {favourites.slice(0, favouriteLimit).map(({ favourite: f, host }) => projectRow(f.hostKey, host.member.name, f.name, f.path, true,
            !hasCurrentHostSession(host, snapshot.link) || !!hosts.find(h => h.host === host)?.lastKnown))}
          {favourites.length > favouriteLimit ? moreRows(null, copy.favourites, favourites.length - favouriteLimit) : null}
        </>
      ) : null}
      {!searching || hosts.some(h => h.shown.length > 0 || h.failed) ? (
        <Text style={styles.heading} accessibilityRole="header">{copy.byHost}</Text>
      ) : null}
      {hosts.map(({ host, status, canLoad, cached, lastKnown, loading, failed, shown }) => {
        const key = host.member.signKey;
        const name = host.member.name;
        const canExpand = canLoad || cached?.kind === 'ready';
        const isOpen = canExpand && (searching || !collapsed.has(key));
        const limit = rowLimit(key);
        if (searching && shown.length === 0 && !failed) return null;
        const label = lastKnown ? `${status.label} · ${copy.lastKnown}` : status.label;
        const hostTitle = (
          <View style={styles.hostText}>
            <Text style={styles.hostName} numberOfLines={2} ellipsizeMode="tail">{name}</Text>
            <View style={styles.hostStatus}>
              <StatusMark tone={status.tone} testID={`projects-host-connecting-${name}`} />
              <Text testID={`projects-host-status-${name}`} style={[styles.small, styles.shrink, { color: toneColor[status.tone] }]}>{label}</Text>
            </View>
            {!canExpand && host.session.kind !== 'refused' ? (
              <Text testID={`projects-host-offline-${name}`} style={styles.small}>{copy.offlineHint}</Text>
            ) : null}
          </View>
        );
        return (
          <View key={key} style={styles.host}>
            {searching ? <View style={styles.hostRow} accessible accessibilityRole="header">{hostTitle}</View> : (
              <Pressable
                testID={`projects-host-${name}`}
                accessibilityRole="button"
                accessibilityLabel={`${name}. ${label}${!canExpand && host.session.kind !== 'refused' ? `. ${copy.offlineHint}` : ''}`}
                accessibilityState={{ expanded: isOpen, disabled: !canExpand }}
                disabled={!canExpand}
                onPress={() => { if (!isLocked()) toggleHost(key); }}
                style={styles.hostRow}
              >
                <Text style={styles.caret}>{canExpand ? (isOpen ? '▾' : '▸') : ' '}</Text>
                {hostTitle}
              </Pressable>
            )}
            {isOpen ? (
              <View style={styles.projects}>
                {!searching && loading ? (
                  <Text testID={`projects-projects-loading-${name}`} style={styles.muted} accessibilityLiveRegion="polite">{copy.projectsLoading}</Text>
                ) : null}
                {failed ? (
                  <Pressable
                    testID={`projects-projects-failed-${name}`}
                    accessibilityRole="button"
                    style={styles.listAction}
                    onPress={() => {
                      const epoch = available.current.get(key);
                      if (epoch !== undefined) {
                        queueProjectLoad(key, epoch);
                        pumpProjects();
                      }
                    }}
                  >
                    <Text style={styles.muted}>{copy.projectsFailed(name)}</Text>
                    <Text style={styles.listActionLabel}>{copy.retry}</Text>
                  </Pressable>
                ) : null}
                {!searching && cached?.kind === 'ready' && shown.length === 0 ? (
                  <Text testID={`projects-no-projects-${name}`} style={styles.muted}>{lastKnown ? copy.noLastKnownProjects : copy.noProjects(name)}</Text>
                ) : null}
                {shown.slice(0, limit).map(pr => projectRow(key, name, pr.name, pr.path, false, lastKnown))}
                {shown.length > limit ? moreRows(key, name, shown.length - limit) : null}
              </View>
            ) : null}
          </View>
        );
      })}
      {!searching && favourites.length === 0 ? (
        <>
          <Text style={styles.heading} accessibilityRole="header">{copy.favourites}</Text>
          <Text testID="projects-no-favourites" style={styles.muted}>{copy.noFavourites}</Text>
        </>
      ) : null}
    </ScrollView>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  content: { paddingHorizontal: 16, paddingBottom: 16, gap: 8 },
  heading: { fontSize: 11, letterSpacing: 1.25, fontWeight: '600', color: palette.text2, textTransform: 'uppercase' },
  muted: { color: palette.text2 },
  small: { color: palette.text2, fontSize: 12 },
  host: { gap: 4, borderRadius: 11, borderWidth: 1, borderColor: palette.border, backgroundColor: palette.surface, paddingHorizontal: 12, marginBottom: 4 },
  hostRow: { minHeight: minimumTarget(), flexDirection: 'row', alignItems: 'center', gap: 6, paddingVertical: 8 },
  caret: { width: 14, color: palette.text2 },
  hostText: { flex: 1, gap: 2 },
  hostStatus: { flexDirection: 'row', alignItems: 'center', gap: 6 },
  shrink: { flexShrink: 1 },
  hostName: { fontSize: 16, fontWeight: '600' },
  projects: { paddingLeft: 8, paddingBottom: 6, gap: 4 },
  projectRow: { flexDirection: 'row', alignItems: 'center', gap: 8 },
  projectMain: { minHeight: minimumTarget(), flex: 1, paddingVertical: 6 },
  projectName: { fontSize: 15 },
  starTarget: { minWidth: minimumTarget(), minHeight: minimumTarget(), alignItems: 'center', justifyContent: 'center' },
  star: { fontSize: 22, color: palette.text2, paddingHorizontal: 4 },
  starOn: { color: palette.accentText },
  searchRow: { flexDirection: 'row', alignItems: 'center', gap: 4 },
  input: { flex: 1, borderWidth: 1, borderRadius: 8 },
  listAction: { minHeight: minimumTarget(), justifyContent: 'center', paddingVertical: 6 },
  listActionLabel: { color: palette.accentText, fontWeight: '600' },
});
