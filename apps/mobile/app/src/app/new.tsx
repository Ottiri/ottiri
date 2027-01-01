import { ThemedText as Text, ThemedTextInput as TextInput, ThemedButton as Button, minimumTarget } from '../ui/ThemedControls';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { useLocalSearchParams, useRouter } from 'expo-router';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Pressable, ScrollView, StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import { useAppLock } from '../security/AppLockProvider';
import { RingError, type ProjectChoice } from '../ring/types';
import { strings } from '../strings';
import { agentName, relativeTime } from '../ui/inbox';
import { BottomSheet } from '../ui/BottomSheet';
import { moveOptions } from '../ui/MoveForm';
import { ProjectPicker } from '../ui/ProjectPicker';
import { givable, managerOf, RolePicker } from '../ui/RoleForm';
import { useChatProject } from '../ui/useChatProject';
import {
  LoadFence,
  newChatAgents,
  defaultAgent,
  defaultHost,
  filterProjects,
  lastActiveMs,
  projectFolder,
  projectHosts,
  selectableHosts,
  startError,
  startHint,
  startIndeterminate,
  validMessage,
} from '../ui/newChat';
import { hostNotice, hostStatus } from '../ui/hostStatus';
import { chatRoute } from '../ui/routes';
import { Icon } from '../ui/Icon';
import { StatusMark } from '../ui/StatusMark';
import { useBottomInset } from '../ui/useBottomInset';

type Projects =
  | { kind: 'loading'; hostKey: string }
  | { kind: 'ready'; hostKey: string; list: ProjectChoice[] }
  | { kind: 'failed'; hostKey: string };

/** The most folders a computer is asked about at once. */
const ASK_FOLDERS = 200;

const one = (v: string | string[] | undefined): string => (Array.isArray(v) ? (v[0] ?? '') : (v ?? ''));

/**
 * A new chat: a Host, one of its folders, a Project, an agent and the first message. Opened with
 * `project` from the heading of a Project, it offers the Hosts that have it. Opened with `host`
 * (and `path`) from a Project's screen ("New chat here"), that Host is picked when it can be,
 * and that folder once its list has it.
 */
export default function NewChat() {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const bottom = useBottomInset();
  const { client, snapshot } = useRing();
  const appLock = useAppLock();
  const router = useRouter();
  const params = useLocalSearchParams<{ host?: string; path?: string; project?: string }>();
  // Applied once: the user's own picks win afterwards.
  const prefill = useRef({ host: one(params.host), path: one(params.path), done: false });
  const from = one(params.project);
  // The folder of a computer that is too old for Projects is none that another one could have.
  const inProject = snapshot.projects?.some((p) => p.id === from && p.changeable) ? from : '';
  const choices = useMemo(() => {
    const all = selectableHosts(snapshot);
    return from ? projectHosts(all, from) : all;
  }, [snapshot, from]);
  const initialHost = (cs: typeof choices) => {
    const want = prefill.current.host;
    return want && cs.some((c) => c.enabled && c.host.member.signKey === want)
      ? want
      : defaultHost(cs, client.lastChatHost());
  };
  const [hostKey, setHostKey] = useState<string | undefined>(() => initialHost(choices));
  const [projects, setProjects] = useState<Projects | null>(null);
  const [filter, setFilter] = useState('');
  const [projectPath, setProjectPath] = useState<string | null>(null);
  const [agent, setAgent] = useState<string>('claude');
  const [roleId, setRoleId] = useState('');
  const [message, setMessage] = useState('');
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // A start was sent without a known outcome: the chat may exist. Kept apart from `error`
  // (Host and Project changes never clear it) until the user changes the message; Start
  // stays off until then, so the same message is never sent again blindly.
  const [unknownStart, setUnknownStart] = useState(false);
  // The Project is no longer known on the Host: offer to load the list again.
  const [stale, setStale] = useState(false);
  // Set before the first await: a second tap in the same frame finds it.
  const inFlight = useRef(false);
  const fence = useRef(new LoadFence());
  const mounted = useRef(true);

  const choice = choices.find((c) => c.host.member.signKey === hostKey);
  const hostEnabled = choice?.enabled ?? false;

  // No Host yet (none could be picked when the screen opened): the default, once one can.
  useEffect(() => {
    if (hostKey === undefined) {
      const d = initialHost(choices);
      if (d !== undefined) {
        setHostKey(d);
      }
    }
  }, [choices, hostKey, client]);

  const load = useCallback(
    (key: string) => {
      const token = fence.current.begin(key);
      const abort = new AbortController();
      setProjects({ kind: 'loading', hostKey: key });
      client
        .listProjects(key, abort.signal)
        .then((list) => {
          if (fence.current.accepts(token, key)) {
            setProjects({ kind: 'ready', hostKey: key, list });
          }
        })
        .catch(() => {
          if (fence.current.accepts(token, key)) {
            setProjects({ kind: 'failed', hostKey: key });
          }
        });
      return abort;
    },
    [client],
  );

  // A Host's Projects, loaded when it is picked and can be used. Changing the Host drops the
  // chosen Project.
  useEffect(() => {
    setProjectPath(null);
    setError(null);
    setStale(false);
    if (!hostKey || !hostEnabled) {
      fence.current.end();
      setProjects(null);
      return;
    }
    const abort = load(hostKey);
    return () => abort.abort();
  }, [hostKey, hostEnabled, load]);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      fence.current.end();
    };
  }, []);

  const supported = choice?.host.features?.projects === true;
  const list = projects?.kind === 'ready' && projects.hostKey === hostKey ? projects.list : [];
  const project = list.find((p) => p.path === projectPath);
  const shown = filterProjects(list, filter);
  const [choosing, setChoosing] = useState(false);
  const hasRoles = choice?.host.features?.roles === true;
  const [choosingRole, setChoosingRole] = useState(false);
  const chatProject = useChatProject(hostKey, project?.path, supported, inProject);
  const chosenId = chatProject.choice ? ('id' in chatProject.choice ? chatProject.choice.id : undefined) : chatProject.suggested?.id;
  const manages = managerOf(choice?.host, snapshot.projects, chosenId);
  const role = hasRoles ? givable(snapshot.roles ?? [], manages).find((r) => r.id === roleId) : undefined;
  const invalid = validMessage(message);
  const canStart = !starting && !unknownStart && hostEnabled && project !== undefined && invalid === null;
  const hint = startHint({ hostEnabled, hasProject: project !== undefined, message: invalid, starting, unknownStart });
  const hostName = choice?.host.member.name ?? '';
  const now = Date.now();

  const reload = () => {
    if (hostKey) {
      setProjectPath(null);
      setError(null);
      setStale(false);
      load(hostKey);
    }
  };

  const pickProject = (p: ProjectChoice) => {
    setProjectPath(p.path);
    setAgent(defaultAgent(p, choice?.host));
    setError(null);
    setStale(false);
  };

  // The prefilled Project, once its Host's list has it (another Host picked first: never).
  useEffect(() => {
    const pf = prefill.current;
    if (pf.done || !pf.path || projects?.kind !== 'ready') {
      return;
    }
    pf.done = true;
    if (projects.hostKey === pf.host && hostKey === pf.host) {
      const p = projects.list.find((x) => x.path === pf.path);
      if (p) {
        pickProject(p);
      }
    }
  }, [projects, hostKey]);

  // From a Project: its folder there. A session names one, else the folders are asked about.
  const filledFor = useRef<string | null>(null);
  const picked = useRef(projectPath);
  picked.current = projectPath;
  useEffect(() => {
    if (!from || !hostKey || projects?.kind !== 'ready' || projects.hostKey !== hostKey || filledFor.current === hostKey) {
      return undefined;
    }
    filledFor.current = hostKey;
    const known = projectFolder(choice?.host, from, projects.list);
    if (known) {
      pickProject(known);
      return undefined;
    }
    if (!supported) {
      return undefined;
    }
    let current = true;
    const folders = projects.list.slice(0, ASK_FOLDERS);
    client.projectsAt(hostKey, folders.map((p) => p.path)).then((at) => {
      const found = folders[at.findIndex((p) => p?.id === from)];
      // The user's own pick wins.
      if (current && found && picked.current === null) {
        pickProject(found);
      }
    }, () => undefined);
    return () => {
      current = false;
    };
  }, [projects, hostKey]);

  const start = async () => {
    if (inFlight.current || !canStart || !hostKey || !project || appLock.isLocked()) {
      return;
    }
    inFlight.current = true;
    setStarting(true);
    setError(null);
    try {
      const chosen = await chatProject.resolve();
      const id = await client.startChat({
        hostKey,
        cwd: project.path,
        agent,
        message,
        projectName: project.name,
        ...(chosen === undefined ? {} : { project: chosen }),
        ...(role ? { role: role.id } : {}),
      });
      if (mounted.current) {
        router.replace(chatRoute(hostKey, id));
      }
    } catch (e) {
      if (mounted.current) {
        const f = e instanceof RingError ? e.failure : { kind: 'internal' as const, message: String(e) };
        if (startIndeterminate(f)) {
          setUnknownStart(true);
        } else {
          setError(startError(f, hostName));
        }
        setStale(f.kind === 'daemon' && f.forbidden);
      }
    } finally {
      inFlight.current = false;
      if (mounted.current) {
        setStarting(false);
      }
    }
  };

  return (
    <ScrollView testID="new-chat-screen" contentContainerStyle={[styles.root, bottom]} keyboardShouldPersistTaps="handled">
      <Text style={styles.heading}>{strings.newChat.hostLabel}</Text>
      {!choices.some((c) => c.host.session.kind === 'ready') ? (
        <Text testID="new-chat-no-hosts" style={styles.muted}>
          {strings.newChat.noHosts}
        </Text>
      ) : null}
      <View style={styles.chips}>
        {choices.map((c) => {
          const key = c.host.member.signKey;
          const selected = key === hostKey;
          // A Host that needs an update also says what to update (the reason is its status).
          const update = c.host.session.kind === 'needs-update' ? hostNotice(c.host, snapshot.link) : null;
          const st = hostStatus(c.host, snapshot.link);
          return (
            <View key={key} style={styles.chipBox}>
              <Pressable
                testID={`host-chip-${c.host.member.name}`}
                accessibilityRole="button"
                accessibilityState={{ selected, disabled: !c.enabled || starting }}
                disabled={!c.enabled || starting}
                onPress={() => setHostKey(key)}
                style={[styles.chip, selected ? styles.chipOn : null, !c.enabled ? styles.chipOff : null]}
              >
                {/* The status sits inside its own chip, never under a neighbour. */}
                <Text style={selected ? styles.chipOnText : null}>{c.host.member.name}</Text>
                {c.reason ? (
                  <View style={styles.chipReason}>
                    {/* Not usable yet because it is still connecting: its reason is its status. */}
                    {c.reason === st.label ? <StatusMark tone={st.tone} testID={`host-connecting-${c.host.member.name}`} /> : null}
                    <Text testID={`host-reason-${c.host.member.name}`} style={[styles.chipStatus, styles.shrink]}>
                      {c.reason}
                    </Text>
                  </View>
                ) : (
                  <Text testID={`host-status-${c.host.member.name}`} style={[styles.chipStatus, selected ? styles.chipOnText : null]}>
                    {st.label}
                  </Text>
                )}
              </Pressable>
              {update?.detail ? (
                <Text testID={`host-detail-${c.host.member.name}`} style={styles.small}>
                  {update.detail}
                </Text>
              ) : null}
              {update?.version ? (
                <Text testID={`host-version-${c.host.member.name}`} style={styles.small}>
                  {update.version}
                </Text>
              ) : null}
            </View>
          );
        })}
      </View>

      {hostKey && hostEnabled ? (
        <View style={styles.section}>
          <Text style={styles.heading}>{strings.newChat.folderLabel}</Text>
          {projects?.kind === 'loading' ? (
            <Text testID="projects-loading" style={styles.muted}>
              {strings.newChat.projectsLoading}
            </Text>
          ) : null}
          {projects?.kind === 'failed' ? (
            <View style={styles.block}>
              <Text testID="projects-failed" style={styles.muted}>
                {strings.newChat.projectsFailed}
              </Text>
              <Button testID="projects-retry" title={strings.newChat.retry} onPress={() => load(hostKey)} />
            </View>
          ) : null}
          {projects?.kind === 'ready' && list.length === 0 ? (
            <Text testID="projects-empty" style={styles.muted}>
              {strings.newChat.projectsEmpty(hostName)}
            </Text>
          ) : null}
          {list.length > 0 ? (
            <TextInput
              testID="project-filter"
              placeholder={strings.newChat.projectFilter}
              value={filter}
              onChangeText={setFilter}
              autoCapitalize="none"
              autoCorrect={false}
              style={styles.input}
            />
          ) : null}
          {shown.map((p) => {
            const at = lastActiveMs(p);
            const time = at === undefined ? null : relativeTime(at, now);
            const selected = p.path === projectPath;
            return (
              <Pressable
                key={p.path}
                testID={`project-${p.name}`}
                accessibilityRole="button"
                accessibilityState={{ selected }}
                accessibilityLabel={time ? strings.newChat.a11y.project(p.name, p.path, time) : `${p.name}. ${p.path}.`}
                onPress={() => pickProject(p)}
                style={[styles.project, selected ? styles.projectOn : null]}
              >
                <Text style={styles.projectName}>{p.name}</Text>
                <Text style={styles.small} numberOfLines={1}>
                  {p.path}
                </Text>
                {time ? <Text style={styles.small}>{strings.newChat.usedAgo(time)}</Text> : null}
              </Pressable>
            );
          })}
        </View>
      ) : null}

      {hostKey && hostEnabled ? (
        // Shown from the start, the agent choice off until a Project is chosen: the next step is visible.
        <View style={styles.section}>
          <Text style={[styles.heading, !project ? styles.headingOff : null]}>{strings.newChat.projectLabel}</Text>
          {supported ? (
            <Pressable
              testID="chat-project"
              accessibilityRole="button"
              accessibilityLabel={`${strings.newChat.projectChange}. ${chatProject.name ?? ''}`}
              accessibilityState={{ disabled: !project || starting }}
              disabled={!project || starting}
              onPress={() => {
                if (!appLock.isLocked()) setChoosing(true);
              }}
              style={[styles.field, !project ? styles.chipOff : null]}
            >
              <View style={styles.fieldText}>
                <Text testID="chat-project-name" numberOfLines={2}>
                  {!project && chatProject.followed ? strings.newChat.needProject : chatProject.name ?? strings.newChat.projectLooking}
                </Text>
                {project && chatProject.followed && chatProject.suggested ? (
                  <Text testID="chat-project-suggested" style={styles.small}>{strings.project.suggested}</Text>
                ) : null}
              </View>
              <Icon name="chevron" size={16} color={palette.text2} />
            </Pressable>
          ) : (
            <Text testID="chat-project-old-host" style={styles.small}>{strings.project.oldHost(hostName)}</Text>
          )}
          {choosing ? (
            <BottomSheet testID="chat-project-sheet" onClose={() => setChoosing(false)}>
              <ProjectPicker
                title={strings.newChat.projectLabel}
                options={moveOptions(snapshot.projects ?? [], chatProject.suggested)}
                selected={!chatProject.choice ? chatProject.suggested?.id ?? '' : 'id' in chatProject.choice ? chatProject.choice.id : undefined}
                onPick={(id) => {
                  chatProject.choose({ id });
                  setChoosing(false);
                }}
                onCreate={(create) => {
                  chatProject.choose({ create });
                  setChoosing(false);
                }}
                onCancel={() => setChoosing(false)}
              />
            </BottomSheet>
          ) : null}

          <Text style={[styles.heading, !project ? styles.headingOff : null]}>{strings.newChat.agentLabel}</Text>
          <View style={styles.chips}>
            {newChatAgents(choice?.host).map((a) => (
              <Pressable
                key={a}
                testID={`agent-${a}`}
                accessibilityRole="button"
                accessibilityState={{ selected: !!project && a === agent, disabled: !project }}
                disabled={!project}
                onPress={() => setAgent(a)}
                style={[styles.chip, project && a === agent ? styles.chipOn : null, !project ? styles.chipOff : null]}
              >
                <Text style={project && a === agent ? styles.chipOnText : null}>{agentName(a)}</Text>
              </Pressable>
            ))}
          </View>
          {project && !project.agents.includes(agent) ? (
            <Text testID="agent-new" style={styles.small}>
              {strings.newChat.agentNew(agentName(agent))}
            </Text>
          ) : null}

          {hasRoles ? (
            <>
              <Text style={[styles.heading, !project ? styles.headingOff : null]}>{strings.role.title}</Text>
              <Pressable
                testID="chat-role"
                accessibilityRole="button"
                accessibilityLabel={`${strings.role.change}. ${role?.name ?? strings.role.none}`}
                accessibilityState={{ disabled: !project || starting }}
                disabled={!project || starting}
                onPress={() => {
                  if (!appLock.isLocked()) setChoosingRole(true);
                }}
                style={[styles.field, !project ? styles.chipOff : null]}
              >
                <View style={styles.fieldText}>
                  <Text testID="chat-role-name" numberOfLines={2}>{role?.name ?? strings.role.none}</Text>
                </View>
                <Icon name="chevron" size={16} color={palette.text2} />
              </Pressable>
            </>
          ) : null}
          {choosingRole ? (
            <BottomSheet testID="chat-role-sheet" onClose={() => setChoosingRole(false)}>
              <RolePicker
                roles={snapshot.roles ?? []}
                manager={manages}
                selected={role?.id ?? ''}
                onPick={(id) => {
                  setRoleId(id);
                  setChoosingRole(false);
                }}
                onCancel={() => setChoosingRole(false)}
              />
            </BottomSheet>
          ) : null}

          <Text style={styles.heading}>{strings.newChat.messageLabel}</Text>
          <TextInput
            testID="new-chat-message"
            placeholder={strings.newChat.messagePlaceholder}
            value={message}
            onChangeText={(m) => {
              setMessage(m);
              setUnknownStart(false);
            }}
            multiline
            style={[styles.input, styles.message]}
          />
          {invalid === 'too-long' ? (
            <Text testID="message-too-long" style={styles.error}>
              {strings.newChat.messageTooLong}
            </Text>
          ) : null}
        </View>
      ) : null}

      {error ? (
        <Text testID="new-chat-error" style={styles.error}>
          {error}
        </Text>
      ) : null}
      {unknownStart ? (
        <Text testID="new-chat-unknown" style={styles.error}>
          {strings.newChat.error.indeterminate}
        </Text>
      ) : null}
      {stale ? <Button testID="projects-reload" title={strings.newChat.retry} onPress={reload} /> : null}
      {hint ? (
        <Text testID="new-chat-start-hint" style={styles.muted}>
          {hint}
        </Text>
      ) : null}
      <Button
        testID="new-chat-start"
        title={starting ? strings.newChat.starting : strings.newChat.start}
        disabled={!canStart}
        onPress={start}
      />
    </ScrollView>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  root: { padding: 16, gap: 12 },
  section: { gap: 8 },
  block: { gap: 8 },
  heading: { fontSize: 13, fontWeight: '600', color: palette.text2, textTransform: 'uppercase' },
  chips: { flexDirection: 'row', flexWrap: 'wrap', gap: 8 },
  chipBox: { gap: 2, maxWidth: '100%' },
  chip: { alignSelf: 'flex-start', minHeight: minimumTarget(), justifyContent: 'center', paddingHorizontal: 12, paddingVertical: 12, borderRadius: 16, borderWidth: 1, borderColor: palette.text2 },
  chipOn: { backgroundColor: palette.accent, borderColor: palette.accent },
  chipOnText: { color: palette.onAccent },
  chipOff: { opacity: 0.5 },
  chipStatus: { fontSize: 12, color: palette.text2 },
  chipReason: { flexDirection: 'row', alignItems: 'center', gap: 6 },
  shrink: { flexShrink: 1 },
  headingOff: { opacity: 0.6 },
  project: { paddingVertical: 12, paddingHorizontal: 8, borderRadius: 6, gap: 2 },
  projectOn: { backgroundColor: palette.accentTint },
  projectName: { fontSize: 16 },
  field: { minHeight: minimumTarget(), flexDirection: 'row', alignItems: 'center', gap: 8, borderWidth: 1, borderColor: palette.border, borderRadius: 6, padding: 10 },
  fieldText: { flex: 1, gap: 2 },
  input: { borderWidth: 1, borderColor: palette.border, borderRadius: 6, padding: 8 },
  message: { minHeight: 96, textAlignVertical: 'top' },
  muted: { color: palette.text2 },
  small: { color: palette.text2, fontSize: 12 },
  error: { color: palette.danger },
});
