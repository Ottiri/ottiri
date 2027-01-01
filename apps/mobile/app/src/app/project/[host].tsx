import { ThemedText as Text, ThemedButton as Button, minimumTarget } from '../../ui/ThemedControls';
import { useAppearance } from '../../theme/AppearanceProvider';
import type { Palette } from '../../theme/palette';
// A Project's past sessions: its Claude Code, Codex and Pi sessions on one Host, newest
// first, paged; a tap resumes one in a new agent Terminal, or opens the Terminal that has it
// open already. Rows are kept in memory only, for this screen.
//
// Forget, this phone's removal and the Host refusing it drop the rows and every load or
// resume still on its way (no navigation after one of them).
import { Stack, useLocalSearchParams, useRouter } from 'expo-router';
import { useCallback, useLayoutEffect, useReducer, useRef, useState } from 'react';
import { FlatList, Pressable, StyleSheet, View } from 'react-native';
import { useRing } from '../../ring/context';
import { RingError, type Favourite, type PastSession, type RingFailure } from '../../ring/types';
import { useAppLock } from '../../security/AppLockProvider';
import { strings } from '../../strings';
import { hasCurrentHostSession, isFavourite } from '../../ui/projects';
import { HostNotice } from '../../ui/HostNotice';
import { agentName, relativeTime, statusLabel } from '../../ui/inbox';
import {
  LoadFence,
  autoLoadMore,
  initialPast,
  loadError,
  openTerminalFor,
  pastReducer,
  resumeError,
  resumeIndeterminate,
  sessionKey,
} from '../../ui/pastSessions';
import { chatRoute, newChatRoute } from '../../ui/routes';
import { useBottomInset } from '../../ui/useBottomInset';
import { usePull } from '../../ui/usePull';

const one = (v: string | string[] | undefined): string => (Array.isArray(v) ? (v[0] ?? '') : (v ?? ''));

const failureOf = (e: unknown): RingFailure =>
  e instanceof RingError ? e.failure : { kind: 'internal', message: String(e) };

export default function ProjectScreen() {
  const params = useLocalSearchParams<{ host: string; path: string; name: string }>();
  const hostKey = one(params.host);
  const path = one(params.path);
  const name = one(params.name);
  // Another Project is another list: nothing carries over.
  return <PastSessions key={JSON.stringify([hostKey, path])} hostKey={hostKey} path={path} name={name} />;
}

function PastSessions({ hostKey, path, name }: { hostKey: string; path: string; name: string }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const bottom = useBottomInset();
  const { client, snapshot, status } = useRing();
  const { isLocked, locked } = useAppLock();
  const router = useRouter();
  const host = snapshot.hosts.find((h) => h.member.signKey === hostKey);
  const hostName = host?.member.name ?? '';
  const current = hasCurrentHostSession(host, snapshot.link);
  const supported = !!host?.features?.pastSessions;
  const canLoad = current && supported;
  const epoch = host?.sessionEpoch;

  // The Ring and the Host this screen was opened for are still there and still take this
  // phone. Anything that ends that drops the rows and what is on its way.
  const [ringAtStart] = useState(() => (status.kind === 'paired' ? status.ring.ringId : null));
  const valid =
    status.kind === 'paired' &&
    status.ring.ringId === ringAtStart &&
    snapshot.link.kind !== 'removed' &&
    !!host &&
    host.session.kind !== 'refused';
  const active = valid && !locked;
  const alive = useRef(false);
  // A lock invalidates UI actions, not the outcome of a resume in this Project.
  const generation = useRef(0);
  const resumeGeneration = useRef(0);

  const [state, dispatch] = useReducer(pastReducer, initialPast);
  const fence = useRef(new LoadFence());
  const pullToken = useRef<ReturnType<LoadFence['begin']> | null>(null);
  const [reload, setReload] = useState(0);
  const [favs, setFavs] = useState<Favourite[]>([]);
  const fav = isFavourite(favs, hostKey, path);
  const inFlight = useRef<string | null>(null);
  const [resuming, setResuming] = useState<string | null>(null);
  // Queued presses must see uncertain resumes even if their render predates the outcome.
  const [uncertainResumes, setUncertainResumes] = useState<ReadonlySet<string>>(() => new Set());
  const uncertainResumesRef = useRef(uncertainResumes);
  const [error, setError] = useState<string | null>(null);
  const [unknownProject, setUnknownProject] = useState(false);

  useLayoutEffect(() => {
    if (active) {
      // Usable again: the favourites as stored now.
      try {
        setFavs(client.favourites());
      } catch {
        setFavs([]);
      }
    } else {
      setFavs([]);
      setResuming(null);
      setError(null);
      setUnknownProject(false);
    }
  }, [active, client]);

  useLayoutEffect(() => {
    alive.current = active;
    return () => {
      alive.current = false;
      generation.current += 1;
      fence.current.end();
    };
  }, [active, client]);

  useLayoutEffect(() => () => {
    resumeGeneration.current += 1;
  }, [valid, client]);

  // Page one, whenever the list can be loaded (again).
  useLayoutEffect(() => {
    if (!canLoad || !active) {
      fence.current.end();
      dispatch({ type: 'reset' });
      return;
    }
    const abort = new AbortController();
    const token = fence.current.begin(hostKey);
    dispatch({ type: 'load' });
    client
      .listPastSessions(hostKey, path, undefined, abort.signal)
      .then((page) => {
        if (fence.current.accepts(token, hostKey)) {
          dispatch({ type: 'loaded', page });
          setUnknownProject(false);
        }
      })
      .catch((e) => {
        if (fence.current.accepts(token, hostKey)) {
          const f = failureOf(e);
          dispatch({ type: 'failed', failure: f });
          setUnknownProject(f.kind === 'daemon' && f.forbidden);
        }
      });
    return () => {
      abort.abort();
      fence.current.end();
    };
  }, [canLoad, active, client, hostKey, path, reload, epoch]);

  const loadMore = useCallback(() => {
    // A pull reads the first page now: the next one belongs to that.
    if (pullToken.current !== null || !canLoad || isLocked() || !alive.current || (state.kind !== 'ready' && state.kind !== 'more-failed') || !state.next) {
      return;
    }
    const before = state.next;
    const token = fence.current.begin(hostKey);
    dispatch({ type: 'load-more' });
    client
      .listPastSessions(hostKey, path, before)
      .then((page) => {
        if (fence.current.accepts(token, hostKey)) {
          dispatch({ type: 'more', page });
        }
      })
      .catch((e) => {
        if (fence.current.accepts(token, hostKey)) {
          const f = failureOf(e);
          if (f.kind === 'daemon' && f.forbidden) {
            // The Project left the Host's history between pages: no more pages.
            dispatch({ type: 'end' });
            setUnknownProject(true);
          } else {
            dispatch({ type: 'more-failed' });
          }
        }
      });
  }, [canLoad, isLocked, state, client, hostKey, path]);

  // The rows stay until the new first page is there.
  const { refreshControl } = usePull(async () => {
    if (!canLoad || !alive.current) {
      return;
    }
    if (!('rows' in state)) {
      setReload((n) => n + 1);
      return;
    }
    const token = fence.current.begin(hostKey);
    pullToken.current = token;
    // A page that was on its way is not wanted any more.
    dispatch({ type: 'more-failed' });
    try {
      const page = await client.listPastSessions(hostKey, path);
      if (fence.current.accepts(token, hostKey)) {
        dispatch({ type: 'loaded', page });
        setUnknownProject(false);
      }
    } catch (e) {
      const f = failureOf(e);
      if (fence.current.accepts(token, hostKey) && f.kind === 'daemon' && f.forbidden) {
        dispatch({ type: 'end' });
        setUnknownProject(true);
      }
    } finally {
      if (pullToken.current === token) {
        pullToken.current = null;
      }
    }
  });

  const onEnd = () => {
    if (autoLoadMore(state)) {
      loadMore();
    }
  };

  const toggleFavourite = async (on: boolean) => {
    if (isLocked() || !alive.current) {
      return;
    }
    // An answer after removal, refusal or leaving (even if usable again since) is dropped.
    const gen = generation.current;
    try {
      const now = await client.setFavourite({ hostKey, path, name: name || path }, on);
      if (alive.current && gen === generation.current) {
        setFavs(now);
      }
    } catch {
      // Unchanged; the star shows what is stored.
    }
  };

  const tap = async (s: PastSession) => {
    const key = sessionKey(s);
    if (!canLoad || isLocked() || inFlight.current !== null || !alive.current) {
      return;
    }
    // Live in a Terminal now (also one whose resume had an unknown outcome): open it.
    const open = openTerminalFor(snapshot, hostKey, s);
    if (open) {
      router.push(chatRoute(hostKey, open.id));
      return;
    }
    // Only a new resume is held back after an unknown outcome.
    if (uncertainResumesRef.current.has(key)) {
      return;
    }
    inFlight.current = key;
    const gen = generation.current;
    const resumeGen = resumeGeneration.current;
    setResuming(key);
    setError(null);
    try {
      const r = await client.resumeSession({
        hostKey,
        cwd: path,
        agent: s.agent,
        sessionId: s.id,
        title: s.title,
        projectName: name,
      });
      if (alive.current && gen === generation.current && !isLocked()) {
        router.replace(chatRoute(hostKey, r.terminal));
      }
    } catch (e) {
      const f = failureOf(e);
      if (resumeIndeterminate(f) && resumeGen === resumeGeneration.current) {
        const next = new Set(uncertainResumesRef.current).add(key);
        uncertainResumesRef.current = next;
        setUncertainResumes(next);
        setError(resumeError(f, hostName));
      } else if (alive.current && gen === generation.current && !isLocked()) {
        if (f.kind === 'daemon' && f.forbidden) {
          // The notice says it (with Remove from favourites).
          setUnknownProject(true);
        } else {
          setError(resumeError(f, hostName));
        }
      }
    } finally {
      inFlight.current = null;
      if (gen === generation.current) {
        setResuming(null);
      }
    }
  };

  const now = Date.now();
  const rows = active && canLoad && 'rows' in state ? state.rows : [];
  const canStart = active && current && !unknownProject;

  const header = !active ? (host && !locked ? <HostNotice host={host} link={snapshot.link} /> : null) : (
    <View>
      <View style={styles.projectDetails}>
        {name ? <Text style={styles.projectName} accessibilityRole="header">{name}</Text> : null}
        <Text style={styles.small}>{hostName}</Text>
        <Text testID="project-full-path" style={styles.small} selectable>{path}</Text>
      </View>
      {/* The favourite toggle has its own row, apart from the New chat header action. */}
      <Pressable
        testID="project-star"
        accessibilityRole="togglebutton"
        accessibilityLabel={fav ? strings.projects.favouriteRemove : strings.projects.favouriteAdd}
        accessibilityState={{ checked: fav }}
        onPress={() => void toggleFavourite(!fav)}
        style={styles.favRow}
      >
        <Text style={[styles.star, fav ? styles.starOn : null]}>{fav ? '★' : '☆'}</Text>
        <Text style={fav ? styles.starOn : styles.muted}>{fav ? strings.projects.favouriteOn : strings.projects.favouriteOff}</Text>
      </Pressable>
      {host ? <HostNotice host={host} link={snapshot.link} /> : null}
      {!current && host?.session.kind !== 'needs-update' ? (
        <Text testID="past-unavailable" style={styles.notice}>{strings.pastSessions.unavailable(hostName)}</Text>
      ) : null}
      {current && !supported ? (
        <Text testID="past-unsupported" style={styles.notice}>
          {strings.pastSessions.unsupported(hostName)}
        </Text>
      ) : null}
      {unknownProject ? (
        <View testID="past-unknown-project" style={styles.block}>
          <Text style={styles.notice}>{strings.pastSessions.unknownProject(hostName)}</Text>
          {fav ? (
            <Button
              testID="past-remove-favourite"
              title={strings.pastSessions.removeFavourite}
              onPress={() => void toggleFavourite(false)}
            />
          ) : null}
        </View>
      ) : null}
      {canLoad && state.kind === 'loading' ? (
        <Text testID="past-loading" style={styles.muted}>
          {strings.pastSessions.loading}
        </Text>
      ) : null}
      {canLoad && state.kind === 'failed' && !unknownProject ? (
        <View style={styles.block}>
          <Text testID="past-failed" style={styles.muted}>
            {loadError(state.failure, hostName)}
          </Text>
          <Button testID="past-retry" title={strings.newChat.retry} onPress={() => setReload((n) => n + 1)} />
        </View>
      ) : null}
      {canLoad && state.kind === 'ready' && rows.length === 0 ? (
        <Text testID="past-empty" style={styles.muted}>
          {strings.pastSessions.empty}
        </Text>
      ) : null}
      {error ? (
        <Text testID="past-error" style={styles.error}>
          {error}
        </Text>
      ) : null}
    </View>
  );

  const footer = !active || !canLoad ? null : (
    state.kind === 'loading-more' ? (
      <Text testID="past-loading-more" style={styles.muted}>
        {strings.pastSessions.loading}
      </Text>
    ) : state.kind === 'more-failed' ? (
      <Pressable testID="past-more-failed" accessibilityRole="button" onPress={loadMore} style={styles.footerRow}>
        <Text style={styles.link}>{strings.pastSessions.moreFailed}</Text>
      </Pressable>
    ) : state.kind === 'ready' && state.next && !autoLoadMore(state) ? (
      <Pressable testID="past-load-more" accessibilityRole="button" onPress={loadMore} style={styles.footerRow}>
        <Text style={styles.link}>{strings.pastSessions.loadMore}</Text>
      </Pressable>
    ) : null
  );

  return (
    <>
      <Stack.Screen
        options={{
          title: strings.pastSessions.title,
          headerRight: () => (
            <View style={styles.headerRight}>
              <Pressable
                testID="project-new-chat"
                accessibilityRole="button"
                accessibilityState={{ disabled: !canStart }}
                disabled={!canStart}
                style={styles.headerAction}
                onPress={() => {
                  if (canStart && alive.current && !isLocked()) {
                    router.push(newChatRoute(hostKey, path));
                  }
                }}
              >
                <Text style={[styles.headerLink, !canStart && styles.headerLinkDisabled]}>{strings.pastSessions.newChatHere}</Text>
              </Pressable>
            </View>
          ),
        }}
      />
      <FlatList
        testID="past-list"
        refreshControl={refreshControl}
        contentContainerStyle={[styles.root, bottom]}
        data={rows}
        keyExtractor={sessionKey}
        ListHeaderComponent={header}
        ListFooterComponent={footer}
        onEndReached={onEnd}
        onEndReachedThreshold={0.5}
        initialNumToRender={20}
        renderItem={({ item }) => {
          const key = sessionKey(item);
          const open = openTerminalFor(snapshot, hostKey, item);
          const busy = resuming === key;
          const disabled = !open && (resuming !== null || uncertainResumes.has(key));
          const title = item.title || strings.pastSessions.untitled;
          const time = relativeTime(item.modifiedMs, now);
          const agent = agentName(item.agent);
          const terminalState = open ? strings.pastSessions.openTerminalState(statusLabel(open)) : undefined;
          return (
            <Pressable
              testID={`past-row-${item.id}`}
              accessibilityRole="button"
              accessibilityLabel={strings.pastSessions.rowA11y(agent, title, time, terminalState)}
              accessibilityHint={open ? strings.pastSessions.openHint : strings.pastSessions.resumeHint}
              accessibilityState={{ disabled, busy }}
              disabled={disabled}
              onPress={() => void tap(item)}
              style={({ pressed }) => [styles.row, pressed ? styles.pressed : null, disabled ? styles.dim : null]}
            >
              <Text style={styles.rowTitle} numberOfLines={2}>
                {agent} · {title}
              </Text>
              {terminalState ? (
                <Text testID={`past-open-${item.id}`} style={styles.badge}>{terminalState}</Text>
              ) : null}
              <Text style={styles.small} numberOfLines={1}>
                {[time, strings.pastSessions.messages(item.messageCount), item.gitBranch].filter(Boolean).join(' · ')}
              </Text>
              {busy ? (
                <Text testID={`past-resuming-${item.id}`} style={styles.small}>
                  {strings.pastSessions.resuming}
                </Text>
              ) : null}
            </Pressable>
          );
        }}
      />
    </>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  root: { padding: 16, gap: 4 },
  block: { gap: 8, marginBottom: 8 },
  notice: { color: palette.accentText, backgroundColor: palette.accentTint, padding: 8, borderRadius: 6, marginBottom: 8 },
  muted: { color: palette.text2, marginVertical: 8 },
  error: { color: palette.danger, marginVertical: 8 },
  row: { paddingVertical: 10, gap: 2, borderBottomWidth: StyleSheet.hairlineWidth, borderColor: palette.border },
  pressed: { opacity: 0.6 },
  dim: { opacity: 0.5 },
  projectDetails: { marginBottom: 8, gap: 4 },
  projectName: { fontSize: 18, fontWeight: '600' },
  rowTitle: { fontSize: 16 },
  badge: { fontSize: 13, color: palette.text2, fontWeight: '600' },
  small: { color: palette.text2, fontSize: 12 },
  footerRow: { paddingVertical: 14 },
  favRow: { flexDirection: 'row', alignItems: 'center', gap: 8, minHeight: minimumTarget(), alignSelf: 'flex-start' },
  link: { minHeight: 48, color: palette.accent },
  headerRight: { flexDirection: 'row', alignItems: 'center', gap: 12 },
  headerAction: { minHeight: minimumTarget(), minWidth: minimumTarget(), justifyContent: 'center' },
  star: { fontSize: 22, color: palette.text2 },
  starOn: { color: palette.accentText },
  headerLink: { fontSize: 16, color: palette.accent },
  headerLinkDisabled: { color: palette.text2 },
});
