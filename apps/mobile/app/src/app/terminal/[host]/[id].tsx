import { useTerminalAction, useAcknowledgeInsertion } from '../../../ui/useTerminalAction';
import { MONO } from '../../../theme/fonts';
import { ThemedText as Text } from '../../../ui/ThemedControls';
import { useAppearance } from '../../../theme/AppearanceProvider';
import type { Palette } from '../../../theme/palette';
import { promptCard } from '../../../ui/prompt';
import { useChatPreferences } from '../../../theme/ChatPreferencesProvider';
import { Stack, useFocusEffect, useLocalSearchParams, useNavigation, useRouter } from 'expo-router';
import { memo, useCallback, useEffect, useMemo, useReducer, useRef, useState } from 'react';
import { FlatList, Image, Pressable, StyleSheet, View, type NativeScrollEvent, type NativeSyntheticEvent } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useRing } from '../../../ring/context';
import { useAppLock } from '../../../security/AppLockProvider';
import { useReadWhileOpen } from '../../../ui/useReadWhileOpen';
import type { ChatSubscription, Host, Snapshot, Terminal } from '../../../ring/types';
import { strings } from '../../../strings';
import {
  canLoadOlder,
  chatMode,
  chatReducer,
  chatRows,
  collapsed,
  displayText,
  failureSaysNotSent,
  initialChat,
  replyFailureText,
  replyGate,
  senderA11y,
  senderLabel,
  wantsMore,
  type ChatModel,
  type ChatRow,
  type PendingReply,
} from '../../../ui/chat';
import { agentName, findTerminal } from '../../../ui/inbox';
import { Icon, type IconName } from '../../../ui/Icon';
import { Markdown } from '../../../ui/Markdown';
import type { AgentNow } from '../../../ui/steps';
import { StepsCard } from '../../../ui/StepsCard';
import { artifactRoute, terminalViewAvailable, terminalViewRoute } from '../../../ui/routes';
import { OpenArtifact } from '../../../ui/artifacts';
import { NewArtifact } from '../../../ui/NewArtifact';
import { Told } from '../../../ui/Told';
import { terminalName } from '../../../ui/terminalName';
import { TerminalHeader, TerminalTitle } from '../../../ui/TerminalHeader';
import { AccessMarks } from '../../../ui/AccessMarks';
import { AccessRequestCard } from '../../../ui/AccessRequestCard';
import { LeftInInputNotice } from '../../../ui/LeftInInputNotice';
import { HostNotice } from '../../../ui/HostNotice';
import { StatusMark } from '../../../ui/StatusMark';
import { PromptCard } from '../../../ui/PromptCard';
import { ParamsBadge, SkipBadge, TerminalActions } from '../../../ui/TerminalActions';
import { TerminalFallback } from '../../../ui/TerminalFallback';
import { ReplyComposer } from '../../../ui/ReplyComposer';
import { cancelReply, editReply, noteChat, noteWorking, retryReply, sendDraft, useReplies } from '../../../ui/replyStore';
import { useStopAgent } from '../../../ui/useStopAgent';
import { useAgentCommands } from '../../../ui/useAgentCommands';
import { useKeyboardHeight } from '../../../ui/useKeyboardHeight';

const one = (v: string | string[] | undefined): string => (Array.isArray(v) ? (v[0] ?? '') : (v ?? ''));

/** Scrolled this far from the newest entry, new entries show "Jump to latest". */
const SCROLLED_UP = 200;

/** A command that was sent this long ago is not why the agent shows a screen now. */
const CALLED_MS = 30_000;

/** An opened agent Terminal: its Chat View. */
export default function TerminalScreen() {
  const params = useLocalSearchParams<{ host: string; id: string }>();
  const hostKey = one(params.host);
  const id = one(params.id);
  const router = useRouter();
  const known = findTerminal(useRing().snapshot, hostKey, id)?.terminal.artifacts;
  const artifacts = useMemo(() => ({
    known: known ?? [],
    open: (artifact: string) => router.push(artifactRoute(hostKey, id, artifact) as never),
  }), [known, router, hostKey, id]);
  // Another Terminal is another conversation: nothing carries over.
  return (
    <OpenArtifact.Provider value={artifacts}>
      <ChatView key={`${hostKey}/${id}`} hostKey={hostKey} id={id} />
    </OpenArtifact.Provider>
  );
}

/** The banner above the conversation; `null` while the Host's session is up. */
export function hostBanner(snapshot: Snapshot, host: Host | undefined): string | null {
  if (!host || host.session.kind === 'ready') {
    return null;
  }
  // A refusal or a failure is said as such: never "Connecting…" for good.
  if (host.session.kind === 'refused') {
    return strings.chat.refused(host.member.name);
  }
  if (host.session.kind === 'failed') {
    return strings.chat.failed(host.member.name);
  }
  if (snapshot.link.kind !== 'connected' || host.member.presence.kind === 'online') {
    return strings.chat.connecting;
  }
  return strings.chat.offline(host.member.name);
}

function ChatView({ hostKey, id }: { hostKey: string; id: string }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { client, snapshot } = useRing();
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const found = findTerminal(snapshot, hostKey, id);
  const host = snapshot.hosts.find((h) => h.member.signKey === hostKey);
  // A Terminal that left the list (closed) keeps showing what it showed.
  const last = useRef<Terminal | null>(null);
  if (found) {
    last.current = found.terminal;
  }
  const t = found?.terminal ?? last.current;
  const listedAway = !found && !!host && host.session.kind === 'ready' && !host.stale;
  const mode = t ? chatMode(host, t) : 'chat';
  // A Host that refused this phone: nothing it showed is this phone's to keep.
  const refused = host?.session.kind === 'refused';
  const follow = !!t && mode === 'chat' && !refused;

  const [model, dispatch] = useReducer(chatReducer, initialChat);
  const sub = useRef<ChatSubscription | null>(null);

  const { works, asks, cwd } = {
    // The turn is over while it only waits for its own background work.
    works: t?.agentStatus === 'working' && !t.background,
    asks: t?.agentStatus === 'needs-you' || !!t?.prompt,
    cwd: t?.cwd ?? '',
  };
  const now = useMemo<AgentNow>(() => ({ works, asks, cwd }), [works, asks, cwd]);

  // Following only while this screen has the focus; what it showed stays.
  useFocusEffect(
    useCallback(() => {
      if (!follow) {
        return undefined;
      }
      // The reply store hears the conversation too: its replies go once they show in it.
      const s = client.openChat(hostKey, id, (e) => {
        dispatch(e);
        noteChat(hostKey, id, e);
      });
      sub.current = s;
      return () => {
        s.close();
        if (sub.current === s) {
          sub.current = null;
        }
      };
    }, [client, hostKey, id, follow]),
  );

  const { isLocked } = useAppLock();
  useReadWhileOpen(hostKey, id, t);

  const loadOlder = useCallback(
    (retry = false) => {
      if (canLoadOlder(model, retry) && sub.current) {
        dispatch({ kind: 'request-older' });
        sub.current.loadOlder();
      }
    },
    [model],
  );

  const agent = agentName(t?.agent);
  const title = t ? terminalName(t) : '';
  const toTerminal =
    terminalViewAvailable && t ? () => router.replace(terminalViewRoute(hostKey, id) as never) : undefined;

  // No Chat View here (another agent, an older Ottiri) but a Terminal View: show that.
  const fallback = !!t && !refused && (mode !== 'chat' || model.state.kind === 'unsupported');
  const toTerminalView = fallback && terminalViewAvailable && !!host?.features?.terminalView;
  useEffect(() => {
    if (toTerminalView) {
      router.replace(terminalViewRoute(hostKey, id) as never);
    }
  }, [toTerminalView, router, hostKey, id]);

  const gone = model.state.kind === 'gone' || listedAway;
  // No common protocol version: the notice says what to update instead of "connecting".
  const needsUpdate = host?.session.kind === 'needs-update';
  const banner = gone ? strings.chat.gone : needsUpdate ? null : hostBanner(snapshot, host);

  // ---- Replies -----------------------------------------------------------------------
  const keyboard = useKeyboardHeight();
  const { draft, pending, notice } = useReplies(hostKey, id);
  // Whether the agent works now, for a reply typed meanwhile ("sent while it was working");
  // not known once this screen is gone.
  noteWorking(hostKey, id, t ? t.agentStatus === 'working' : undefined);
  useEffect(() => () => noteWorking(hostKey, id, undefined), [hostKey, id]);
  const gate = t ? replyGate(host, t, gone) : 'gone';
  const promptHasTerminalAction = t ? promptCard(host, t)?.kind !== 'buttons' && gate === 'needs-you' : false;
  const hostName = host?.member.name ?? '';
  // The session the user sees now; the store owns the reply from here on (it outlives this
  // screen, and a second press before the next render finds nothing left to send).
  const action = useTerminalAction(hostKey, id);
  const acknowledge = useAcknowledgeInsertion(hostKey, id);
  const stop = useStopAgent(hostKey, id, host, t);
  const commands = useAgentCommands(hostKey, id, host, draft);
  // A command can open a screen of the agent's own. Only the Terminal View can show that.
  // Not in place of a page that was opened over this one.
  const navigation = useNavigation();
  const called = useRef(0);
  const opened = gate === 'screen';
  useEffect(() => {
    if (opened && called.current !== 0 && Date.now() - called.current < CALLED_MS && terminalViewAvailable && navigation.isFocused()) {
      called.current = 0;
      router.replace(terminalViewRoute(hostKey, id) as never);
    }
  }, [opened, router, navigation, hostKey, id]);
  const target = () => {
    const observation = action();
    return observation ? { client, hostKey, terminalId: id, ...observation } : undefined;
  };
  const send = () => {
    if (!isLocked() && gate === 'ok') {
      const t = target();
      if (t) {
        called.current = draft.startsWith('/') ? Date.now() : 0;
        sendDraft(t);
      }
    }
  };
  const retry = (p: PendingReply) => {
    if (!isLocked() && gate === 'ok') {
      const t = target();
      if (t) retryReply(t, p.key);
    }
  };
  const edit = (p: PendingReply) => editReply(hostKey, id, p.key, client);
  // Taking a waiting reply back sends a request: not under the App lock.
  const cancel = (p: PendingReply) => {
    if (!isLocked()) {
      cancelReply(client, hostKey, id, p.key);
    }
  };
  // The composer shows this reply's reason (only while it shows its notice): not its row.
  const noticeKey = gate === 'ok' ? notice?.key : undefined;
  const replies = { agent, hostName, canRetry: gate === 'ok', noticeKey, onRetry: retry, onEdit: edit, onCancel: cancel };

  let body: React.ReactNode;
  if (refused) {
    body = <Note testID="chat-unavailable" text={strings.chat.unavailable} />;
  } else if (!t) {
    body = needsUpdate ? null : (
      <Note testID="chat-loading" text={listedAway ? strings.chat.gone : strings.chat.loading} />
    );
  } else if (mode === 'fallback-agent') {
    body = <TerminalFallback message={strings.chat.fallbackAgent(agent)} onTerminal={toTerminal} />;
  } else if (mode === 'fallback-daemon' || model.state.kind === 'unsupported') {
    body = (
      <TerminalFallback message={strings.chat.fallbackDaemon(host?.member.name ?? '')} onTerminal={toTerminal} />
    );
  } else if (pending.length > 0) {
    // This phone's replies show at once, whatever else the conversation shows.
    body = (
      <Conversation
        model={model}
        pending={pending}
        agent={agent}
        now={now}
        onOlder={loadOlder}
        replies={replies}
      />
    );
  } else if (!model.loaded) {
    body =
      model.state.kind === 'unavailable' ? (
        <Note testID="chat-unavailable" text={strings.chat.unavailable} />
      ) : gone || needsUpdate ? null : (
        <Note testID="chat-loading" text={strings.chat.loading} />
      );
  } else if (model.entries.length === 0 && !model.hasOlder) {
    body = (
      <Note
        testID={model.session ? 'chat-empty' : 'chat-no-session'}
        text={model.session ? strings.chat.empty : strings.chat.noSession}
      />
    );
  } else {
    body = (
      <Conversation
        model={model}
        pending={pending}
        agent={agent}
        now={now}
        onOlder={loadOlder}
        replies={replies}
      />
    );
  }

  return (
    // The soft keyboard covers the screen's bottom (edge to edge): the composer sits above it.
    <View style={[styles.root, { paddingBottom: Math.max(insets.bottom, keyboard) }]}>
      <Stack.Screen
        options={{
          title,
          headerTitle: ({ children }) => <TerminalTitle>{children}</TerminalTitle>,
          headerRight: () => (
            <View style={styles.headerRight}>
              {toTerminal && !promptHasTerminalAction && !fallback ? (
                <Pressable testID="chat-to-terminal" style={styles.headerButton} accessibilityRole="button" onPress={toTerminal}>
                  <Text style={styles.headerButtonText}>{strings.chat.toTerminal}</Text>
                </Pressable>
              ) : null}
              <TerminalActions hostKey={hostKey} terminalId={id} />
            </View>
          ),
        }}
      />
      {t && host ? (
        <TerminalHeader terminal={t} host={host.member.name}>
          <SkipBadge terminal={t} />
          <ParamsBadge terminal={t} />
          <AccessMarks terminal={t} />
        </TerminalHeader>
      ) : null}
      {needsUpdate && host ? <HostNotice host={host} link={snapshot.link} /> : null}
      {banner ? (
        <View style={styles.bannerRow}>
          {/* The Host is being connected: a turning ring before the text. */}
          {!gone && banner === strings.chat.connecting
            ? <StatusMark tone="busy" color={palette.accentText} testID="chat-banner-connecting" /> : null}
          <Text testID="chat-banner" style={styles.bannerText}>
            {banner}
          </Text>
        </View>
      ) : null}
      {model.loaded && model.state.kind === 'unavailable' ? (
        <Text testID="chat-banner-unavailable" style={styles.banner}>
          {strings.chat.unavailable}
        </Text>
      ) : null}
      {t && !refused && !gone ? <Told hostKey={hostKey} terminal={t} /> : null}
      {refused || gone ? null : <NewArtifact hostKey={hostKey} id={id} list={t?.artifacts} />}
      {/* The conversation takes the space; the prompt card sits at the bottom. */}
      <View style={styles.flex}>{body}</View>
      {/* Not for a Terminal that is gone (closed, or no longer listed by a current session). */}
      {t && mode === 'chat' && !refused && !gone ? (
        <PromptCard hostKey={hostKey} host={host} terminal={t} onTerminal={toTerminal} />
      ) : null}
      {t && host && !refused && !gone ? (
        <AccessRequestCard hostKey={hostKey} host={host} terminal={t} snapshot={snapshot} />
      ) : null}
      {model.leftInInput && !gone ? (
        <LeftInInputNotice onTerminal={toTerminal} onDismiss={() => {
            // The core keeps the notice per Terminal and session: it forgets it too.
            sub.current?.dismissLeftInInput();
            dispatch({ kind: 'dismiss-left-in-input' });
          }} />
      ) : null}
      {t && mode === 'chat' && !refused && model.state.kind !== 'unsupported' && gate !== 'needs-you' ? (
        <ReplyComposer
          hostKey={hostKey}
          terminalId={id}
          gate={gate}
          agent={agent}
          hostName={hostName}
          photos={!!host?.features?.photo}
          onSend={send}
          stop={stop}
          commands={commands}
          onInsertion={acknowledge}
          onTerminal={toTerminal}
          // Each of these says why the Host can't take a reply (connecting, offline, refused,
          // failed, needs an update); "terminal closed" is not about the Host.
          hostNoticeShown={(banner !== null && !gone) || needsUpdate}
        />
      ) : null}
    </View>
  );
}

function Note({ text, testID }: { text: string; testID: string }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  return (
    <Text testID={testID} style={styles.note}>
      {text}
    </Text>
  );
}

/** What a pending reply's bubble needs from the screen. */
interface Replies {
  agent: string;
  hostName: string;
  /** Retry is offered (the composer could send now). */
  canRetry: boolean;
  /** The reply whose reason the composer's notice shows. */
  noticeKey?: string;
  onRetry: (p: PendingReply) => void;
  onEdit: (p: PendingReply) => void;
  /** Takes a reply the computer holds back. */
  onCancel: (p: PendingReply) => void;
}

type Item = ChatRow | { kind: 'pending'; key: string; p: PendingReply };

function Conversation({
  model,
  pending,
  agent,
  now,
  onOlder,
  replies,
}: {
  model: ChatModel;
  pending: PendingReply[];
  agent: string;
  now: AgentNow;
  onOlder: (retry?: boolean) => void;
  replies: Replies;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const conv = useMemo(() => chatRows(model.entries, now, model.hasOlder), [model.entries, now, model.hasOlder]);
  // This phone's replies after the conversation, the newest first (an inverted list).
  const rows = useMemo<Item[]>(
    () => [...pending.map((p) => ({ kind: 'pending' as const, key: `pending-${p.key}`, p })).reverse(), ...conv],
    [pending, conv],
  );
  // A page can fold into a few lines, or show nothing at all: a list that does not grow never
  // reaches its end again, so ask for the older page right away.
  const more = wantsMore(model, conv);
  useEffect(() => {
    if (more) {
      // Stops by itself after a failure (canLoadOlder): only a successful page continues.
      onOlder();
    }
  }, [more, model.entries, onOlder]);
  const list = useRef<FlatList<Item>>(null);
  // The newest row when the user scrolled away from it; a newer one shows the button.
  const [seenNewest, setSeenNewest] = useState<string | null>(null);
  // More steps come into the card that is there: the last entry says that something is new.
  const newest = pending.at(-1)?.key ?? model.entries.at(-1)?.id ?? null;
  // What is open, by name. It outlives a row that scrolled away.
  const { preferences } = useChatPreferences();
  const [flipped, setFlipped] = useState<ReadonlyMap<string, boolean>>(new Map());
  const said = useCallback((id: string) => flipped.get(id), [flipped]);
  const expand = preferences.expandTools;
  // The list counts from its newest end, so what opens in a card would push the pressed line
  // up. The list moves by as much as the card grew.
  const offset = useRef(0);
  const seen = useRef(0);
  const goal = useRef<number | null>(null);
  const heights = useRef(new Map<string, number>());
  const pressed = useRef<string | null>(null);
  const flip = useCallback((key: string, ids: string[], open: boolean, below: boolean) => {
    pressed.current = below ? key : null;
    setFlipped((cur) => new Map([...cur, ...ids.map((id) => [id, open] as const)]));
  }, []);
  const measured = useCallback((key: string, height: number) => {
    const grown = height - (heights.current.get(key) ?? height);
    heights.current.set(key, height);
    if (pressed.current === key && grown !== 0) {
      pressed.current = null;
      const to = Math.max(0, offset.current + grown);
      offset.current = to;
      goal.current = to;
      // The first can come before the taller card is on the screen, and then ends at the old
      // length of the list: again until the list is there.
      const move = (tries: number) => {
        if (goal.current !== to) {
          return;
        }
        list.current?.scrollToOffset({ offset: to, animated: false });
        if (tries > 0 && Math.abs(seen.current - to) > 1) {
          requestAnimationFrame(() => move(tries - 1));
        } else {
          goal.current = null;
        }
      };
      move(30);
    }
  }, []);
  const onScroll = useCallback(
    (e: NativeSyntheticEvent<NativeScrollEvent>) => {
      seen.current = e.nativeEvent.contentOffset.y;
      offset.current = goal.current ?? seen.current;
      const up = e.nativeEvent.contentOffset.y > SCROLLED_UP;
      setSeenNewest((cur) => (up ? (cur ?? newest) : null));
    },
    [newest],
  );
  const jump = seenNewest !== null && newest !== seenNewest;
  const renderItem = useCallback(
    ({ item }: { item: Item }) =>
      item.kind === 'pending' ? (
        <PendingRow p={item.p} replies={replies} />
      ) : item.kind === 'steps' ? (
        <View testID={`chat-card-${item.key}`} onLayout={(e) => measured(item.key, e.nativeEvent.layout.height)}>
          <StepsCard
            steps={item.steps}
            cwd={now.cwd}
            said={said}
            expand={expand}
            flip={(ids, open, below) => flip(item.key, ids, open, below)}
          />
        </View>
      ) : item.kind === 'compacted' ? (
        <View onLayout={(e) => measured(item.key, e.nativeEvent.layout.height)}>
          <CompactedRow
            row={item}
            open={said(item.key) ?? false}
            onFlip={(open) => flip(item.key, [item.key], open, true)}
          />
        </View>
      ) : (
        <Row row={item} agent={agent} />
      ),
    [agent, now.cwd, replies, said, expand, flip, measured],
  );
  const footer = model.loadingOlder ? (
    <Note testID="chat-loading-older" text={strings.chat.loadingOlder} />
  ) : model.olderFailed && model.hasOlder ? (
    <Pressable testID="chat-older-failed" accessibilityRole="button" onPress={() => onOlder(true)}>
      <Text style={styles.start}>{strings.chat.olderFailed}</Text>
    </Pressable>
  ) : !model.hasOlder ? (
    <Text testID="chat-start" style={styles.start}>
      {strings.chat.start}
    </Text>
  ) : null;
  return (
    <View style={styles.flex}>
      <FlatList
        testID="chat-list"
        ref={list}
        inverted
        data={rows}
        keyExtractor={(r) => r.key}
        renderItem={renderItem}
        onEndReached={() => onOlder()}
        onEndReachedThreshold={0.5}
        onScroll={onScroll}
        scrollEventThrottle={16}
        // The finger decides.
        onScrollBeginDrag={() => {
          goal.current = null;
        }}
        ListFooterComponent={footer}
        contentContainerStyle={styles.list}
        // With the keyboard open, a tap on a reply's Cancel, Edit or Try again acts at once
        // (the default spends the first tap on closing the keyboard).
        keyboardShouldPersistTaps="handled"
      />
      {jump ? (
        <Pressable
          testID="chat-jump"
          accessibilityRole="button"
          style={styles.jump}
          onPress={() => {
            list.current?.scrollToOffset({ offset: 0, animated: true });
            setSeenNewest(null);
          }}
        >
          <Text style={styles.jumpText}>{strings.chat.jumpToLatest}</Text>
        </Pressable>
      ) : null}
    </View>
  );
}

const Row = memo(function Row({ row, agent }: { row: Exclude<ChatRow, { kind: 'steps' | 'compacted' }>; agent: string }) {
  switch (row.kind) {
    case 'user':
      return <UserRow row={row} />;
    case 'agent':
      return <AgentRow row={row} agent={agent} />;
    case 'stopped':
      return <StoppedRow />;
  }
});

function StoppedRow() {
  const { palette } = useAppearance();
  return (
    <Text testID="chat-stopped" style={{ alignSelf: 'center', paddingVertical: 6, color: palette.text2, fontSize: 13 }}>
      {strings.chat.stopped}
    </Text>
  );
}

/** The agent made room; its summary opens on a tap. */
function CompactedRow({ row, open, onFlip }: {
  row: Extract<ChatRow, { kind: 'compacted' }>;
  open: boolean;
  onFlip: (open: boolean) => void;
}) {
  const { palette } = useAppearance();
  const line = <Text style={{ color: palette.text2, fontSize: 13 }}>{strings.chat.compacted}</Text>;
  if (row.summary === '') {
    return (
      <View testID={`chat-compacted-${row.key}`} style={{ alignSelf: 'center', paddingVertical: 6 }}>
        {line}
      </View>
    );
  }
  return (
    <View>
      <Pressable
        testID={`chat-compacted-${row.key}`}
        accessibilityRole="button"
        accessibilityState={{ expanded: open }}
        accessibilityLabel={strings.chat.compacted}
        onPress={() => onFlip(!open)}
        style={{ alignSelf: 'center', flexDirection: 'row', alignItems: 'center', gap: 6, minHeight: 44, paddingHorizontal: 12 }}
      >
        <Icon name={open ? 'chevron' : 'closed'} size={14} color={palette.text2} />
        {line}
      </Pressable>
      {open ? (
        <View testID={`chat-compacted-summary-${row.key}`}>
          <Markdown text={row.summary} />
          {row.truncated ? <Truncated id={row.key} /> : null}
        </View>
      ) : null}
    </View>
  );
}

function PendingRow({ p, replies }: { p: PendingReply; replies: Replies }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const r = strings.chat.reply;
  const why = replyFailureText(p.failure, replies.agent, replies.hostName, !!p.photo);
  const state =
    p.state === 'sending'
      ? p.photo
        ? strings.chat.photo.uploading
        : r.sending
      : p.state === 'queued'
        ? r.waiting(replies.agent)
      : p.state === 'sent'
        ? p.whileWorking
          ? r.sentWhileWorking(replies.agent)
          : r.sent
        : p.state === 'unknown'
          ? (why ?? r.unknown)
          : r.notSent;
  const text = displayText(p.text);
  // Said once: the composer's notice says it for its reply; otherwise a reason that itself
  // says the reply wasn't sent is the only line.
  const inNotice = p.state === 'not-sent' && replies.noticeKey === p.key;
  const stateShown = !inNotice && !(p.state === 'not-sent' && why && failureSaysNotSent(p.failure));
  return (
    <View testID={`chat-pending-${p.key}`} style={styles.userWrap} accessibilityLiveRegion="polite">
      {p.photo ? (
        <Image
          testID={`chat-pending-photo-${p.key}`}
          source={{ uri: p.photo.uri }}
          accessible
          accessibilityLabel={strings.chat.photo.thumbA11y}
          style={[styles.pendingPhoto, styles.pending]}
        />
      ) : null}
      {text !== '' || !p.photo ? (
        <View accessible accessibilityLabel={strings.chat.a11y.user(text)} style={[styles.user, styles.pending]}>
          <Text selectable style={styles.userText}>
            {text}
          </Text>
        </View>
      ) : null}
      {stateShown ? (
        <Text testID={`chat-pending-state-${p.key}`} style={p.state === 'not-sent' || p.state === 'unknown' ? styles.pendingWarn : styles.pendingState}>
          {state}
        </Text>
      ) : null}
      {p.state === 'not-sent' && why && !inNotice ? (
        <Text testID={`chat-pending-why-${p.key}`} style={styles.pendingWarn}>
          {why}
        </Text>
      ) : null}
      {p.state === 'queued' ? (
        <View style={styles.pendingActions}>
          <Pressable
            testID={`chat-pending-cancel-${p.key}`}
            accessibilityRole="button"
            accessibilityLabel={r.cancelA11y}
            onPress={() => replies.onCancel(p)}
          >
            <Text style={styles.link}>{r.cancel}</Text>
          </Pressable>
        </View>
      ) : null}
      {p.state === 'not-sent' || p.state === 'unknown' ? (
        <View style={styles.pendingActions}>
          {p.state === 'not-sent' && replies.canRetry ? (
            <Pressable testID={`chat-pending-retry-${p.key}`} accessibilityRole="button" onPress={() => replies.onRetry(p)}>
              <Text style={styles.link}>{r.retry}</Text>
            </Pressable>
          ) : null}
          <Pressable testID={`chat-pending-edit-${p.key}`} accessibilityRole="button" onPress={() => replies.onEdit(p)}>
            <Text style={styles.link}>{r.edit}</Text>
          </Pressable>
        </View>
      ) : null}
    </View>
  );
}

function Truncated({ id }: { id: string }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  return (
    <Text testID={`chat-truncated-${id}`} style={styles.truncated}>
      {strings.chat.truncated}
    </Text>
  );
}

/** Who said it, and when. */
function Byline({ icon, name, color, atMs }: { icon: IconName; name: string; color: string; atMs?: number }) {
  const { palette } = useAppearance();
  return (
    <View style={{ flexDirection: 'row', alignItems: 'center', gap: 8 }}>
      <Icon name={icon} size={15} color={color} />
      <Text style={{ flex: 1, fontSize: 13, fontWeight: '600', color }}>{name}</Text>
      {atMs !== undefined ? (
        <Text style={{ fontSize: 13, color: palette.text2 }}>
          {new Date(atMs).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}
        </Text>
      ) : null}
    </View>
  );
}

function UserRow({ row }: { row: Extract<ChatRow, { kind: 'user' }> }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const text = displayText(row.text);
  if (row.from) {
    // A message the Host typed for another agent (or `ottirid mcp`): who sent it, not "You".
    return (
      <View
        testID={`chat-agent-message-${row.key}`}
        accessible
        accessibilityLabel={`${senderA11y(row.from, agentName)} ${text}`}
        style={styles.userWrap}
      >
        <View style={styles.fromBubble}>
          <Text testID={`chat-agent-message-label-${row.key}`} style={styles.fromLabel} numberOfLines={1} ellipsizeMode="tail">
            {senderLabel(row.from, agentName)}
          </Text>
          <Text selectable style={styles.fromText}>
            {text}
          </Text>
        </View>
        {row.truncated ? <Truncated id={row.key} /> : null}
      </View>
    );
  }
  return (
    <View testID={`chat-user-${row.key}`} accessible accessibilityLabel={strings.chat.a11y.user(text)} style={styles.userWrap}>
      <View style={styles.user}>
        <Byline icon="person" name={strings.chat.you} color={palette.accentText} atMs={row.atMs} />
        <Text selectable style={styles.userText}>
          {text}
        </Text>
      </View>
      {row.truncated ? <Truncated id={row.key} /> : null}
    </View>
  );
}

function AgentRow({ row, agent }: { row: Extract<ChatRow, { kind: 'agent' }>; agent: string }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const [open, setOpen] = useState(false);
  const head = useMemo(() => collapsed(row.text), [row.text]);
  const text = head !== null && !open ? head : row.text;
  return (
    <View
      testID={`chat-agent-${row.key}`}
      accessibilityLabel={strings.chat.a11y.agent(agent, row.text)}
      style={[styles.agent, row.answer ? styles.answer : null, row.answer === 'latest' ? { borderLeftColor: palette.accent } : null]}
    >
      {row.answer ? (
        <Byline icon="agent" name={strings.chat.answer(agent)} color={row.answer === 'latest' ? palette.accentText : palette.text2} />
      ) : null}
      <Markdown text={text} />
      {head !== null ? (
        <Pressable testID={`chat-more-${row.key}`} accessibilityRole="button" onPress={() => setOpen(!open)}>
          <Text style={styles.link}>{open ? strings.chat.showLess : strings.chat.showMore}</Text>
        </Pressable>
      ) : null}
      {row.truncated ? <Truncated id={row.key} /> : null}
    </View>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  root: { flex: 1, backgroundColor: palette.bg },
  flex: { flex: 1 },
  header: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 8,
    paddingHorizontal: 16,
    paddingVertical: 6,
    borderBottomWidth: StyleSheet.hairlineWidth,
    borderBottomColor: palette.border,
  },
  headerRight: { flexDirection: 'row', alignItems: 'center' },
  headerButton: { minHeight: 48, paddingHorizontal: 8, justifyContent: 'center', alignItems: 'center' },
  headerButtonText: { color: palette.accent, fontSize: 16 },
  muted: { color: palette.text2, flexShrink: 1 },
  bannerRow: { flexDirection: 'row', alignItems: 'center', gap: 8, paddingHorizontal: 16, paddingVertical: 12, backgroundColor: palette.accentTint },
  bannerText: { flexShrink: 1, color: palette.accentText },
  banner: { paddingHorizontal: 16, paddingVertical: 12, backgroundColor: palette.accentTint, color: palette.accentText },
  note: { padding: 16, color: palette.text2, textAlign: 'center' },
  start: { paddingVertical: 12, color: palette.text2, textAlign: 'center', fontSize: 12 },
  list: { padding: 12, gap: 10 },
  userWrap: { alignItems: 'flex-end', gap: 2 },
  user: { width: '85%', gap: 4, backgroundColor: palette.userBubble, borderRadius: 12, paddingHorizontal: 12, paddingVertical: 12 },
  userText: { color: palette.userText, fontSize: 16, lineHeight: 24 },
  fromBubble: {
    maxWidth: '85%',
    gap: 4,
    backgroundColor: palette.surface2,
    borderColor: palette.access,
    borderWidth: StyleSheet.hairlineWidth,
    borderRadius: 14,
    paddingHorizontal: 12,
    paddingVertical: 10,
  },
  fromLabel: { color: palette.access, fontSize: 12, fontWeight: '600' },
  fromText: { color: palette.text, fontSize: 16, lineHeight: 24 },
  pending: { opacity: 0.75 },
  pendingPhoto: { width: 120, height: 120, borderRadius: 12, backgroundColor: palette.surface2 },
  pendingState: { color: palette.text2, fontSize: 12, textAlign: 'right', maxWidth: '85%' },
  pendingWarn: { color: palette.accentText, fontSize: 12, textAlign: 'right', maxWidth: '85%' },
  pendingActions: { flexDirection: 'row', gap: 16 },
  agent: { gap: 4 },
  answer: { borderLeftWidth: 3, borderLeftColor: palette.border, paddingLeft: 12 },
  link: { minHeight: 48, color: palette.accent, paddingVertical: 12 },
  truncated: { color: palette.accentText, fontSize: 12 },
  jump: {
    position: 'absolute',
    bottom: 16,
    alignSelf: 'center',
    backgroundColor: palette.accent,
    borderRadius: 16,
    paddingHorizontal: 14,
    paddingVertical: 12,
  },
  jumpText: { color: palette.onAccent, fontWeight: '600' },
});
