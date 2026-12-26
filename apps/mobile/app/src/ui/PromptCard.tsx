import { ThemedText as Text } from './ThemedControls';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
// The Chat View's Permission Prompt card, pinned below the conversation: one button per
// option of the prompt the computer read from the agent's screen, or its text and the
// Terminal View when it cannot be answered with buttons. The text is the agent's: plain text
// only, never Markdown or links.
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { Pressable, ScrollView, StyleSheet, View, useWindowDimensions } from 'react-native';
import { useRing } from '../ring/context';
import { RingError, type Host, type Terminal } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { promptCard, type PromptCardModel } from './prompt';
import { daemonText } from './daemonText';

/** What became of this phone's answer to the prompt shown. */
export type AnswerState =
  | { kind: 'idle' }
  | { kind: 'sending'; option: number }
  | { kind: 'sent' }
  | { kind: 'already' }
  | { kind: 'uncertain' }
  | { kind: 'offline' }
  | { kind: 'failed'; reason: string };

/** A failed answer as the card shows it. */
export function answerFailure(e: unknown): AnswerState {
  if (!(e instanceof RingError)) {
    return { kind: 'failed', reason: String(e) };
  }
  const f = e.failure;
  switch (f.kind) {
    case 'indeterminate':
      return { kind: 'uncertain' };
    case 'host-offline':
    case 'unknown-host':
    case 'stale':
      return { kind: 'offline' };
    case 'daemon':
      return { kind: 'failed', reason: daemonText(f) };
    case 'network':
    case 'internal':
    case 'keystore':
      return { kind: 'failed', reason: f.message };
    case 'unsupported':
      return { kind: 'failed', reason: f.capability };
    default:
      return { kind: 'failed', reason: f.kind };
  }
}

/** How long "Answer sent." stands in for the waiting note when no update confirms the answer. */
export const SENT_RETAIN_MS = 30_000;
/** The share of the window the card may take; the rest stays the conversation's. */
export const CARD_MAX_SHARE = 0.6;

export function PromptCard({
  hostKey,
  host,
  terminal,
  onTerminal,
}: {
  hostKey: string;
  host: Host | undefined;
  terminal: Terminal;
  /** Opens the Terminal View; absent where there is none. */
  onTerminal?: () => void;
}) {
  const { locked } = useAppLock();
  // This phone's answer to a prompt id of this Terminal, in one Host session and one needs-you
  // episode; kept for a while when the list drops the prompt (see `retained`).
  const [answer, setAnswer] = useState<Answer | null>(null);
  const model = promptCard(host, terminal);
  const epoch = host?.sessionEpoch ?? 0;
  const episode = terminal.agentStatus === 'needs-you' ? terminal.statusAtMs : undefined;
  // Another prompt, another Host session, or another episode (a new needs-you, or out of it):
  // the answer is over.
  const shownId = model?.kind === 'buttons' || model?.kind === 'text' ? model.id : undefined;
  const over =
    !!answer &&
    (answer.epoch !== epoch ||
      answer.episode !== episode ||
      (shownId !== undefined && shownId !== answer.id));
  useEffect(() => {
    if (over) {
      setAnswer(null);
    }
  }, [over]);
  // "Answer sent." stands only until the computer confirms, at most SENT_RETAIN_MS.
  const [, tick] = useState(0);
  const sentAt = answer?.s.kind === 'sent' ? answer.at : undefined;
  useEffect(() => {
    if (sentAt === undefined) {
      return undefined;
    }
    const left = sentAt + SENT_RETAIN_MS - Date.now();
    if (left <= 0) {
      return undefined;
    }
    const t = setTimeout(() => tick((n) => n + 1), left);
    return () => clearTimeout(t);
  }, [sentAt]);
  const live = over ? null : answer;
  const record = (id: number, s: AnswerState) =>
    setAnswer({ id, epoch, episode, s, at: Date.now() });
  // Nothing of the agent's screen under the App lock's cover (not even for a screen reader).
  if (!model || locked) {
    return null;
  }
  if (model.kind === 'buttons') {
    return (
      <Buttons
        hostKey={hostKey}
        terminalId={terminal.id}
        host={host}
        model={model}
        answer={live}
        record={record}
      />
    );
  }
  // Answered from here in this session and episode, and the agent has not reported back yet:
  // say so for a while, not "not available".
  const sent =
    model.kind === 'waiting' &&
    live?.s.kind === 'sent' &&
    Date.now() - live.at < SENT_RETAIN_MS;
  return <Note model={model} sent={sent} onTerminal={model.toTerminal ? onTerminal : undefined} />;
}

/**
 * This phone's answer to prompt `id`, given in Host session `epoch` during the needs-you
 * episode that began at `episode` (the Terminal's statusAtMs); `at`: this phone's clock.
 */
type Answer = { id: number; epoch: number; episode: number | undefined; s: AnswerState; at: number };

function Buttons({
  hostKey,
  terminalId,
  host,
  model,
  answer: st,
  record,
}: {
  hostKey: string;
  terminalId: string;
  host: Host | undefined;
  model: Extract<PromptCardModel, { kind: 'buttons' }>;
  answer: Answer | null;
  record: (id: number, s: AnswerState) => void;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { client } = useRing();
  const { isLocked } = useAppLock();
  // The answer state belongs to one prompt id: a new prompt starts idle.
  const shown = useRef(model.id);
  useEffect(() => {
    shown.current = model.id;
  }, [model.id]);
  const s: AnswerState = st?.id === model.id ? st.s : { kind: 'idle' };
  // While sending, and once it is typed or refused as answered: the list clears or replaces it.
  const disabled = s.kind === 'sending' || s.kind === 'sent' || s.kind === 'already';

  const answer = async (option: number) => {
    if (disabled || isLocked()) {
      return;
    }
    const id = model.id;
    const set = (next: AnswerState) => {
      if (shown.current === id) {
        record(id, next);
      }
    };
    set({ kind: 'sending', option });
    try {
      const r = await client.answerPrompt(hostKey, terminalId, id, option, host?.sessionEpoch ?? 0);
      set(r === 'answered' ? { kind: 'sent' } : { kind: 'already' });
    } catch (e) {
      set(answerFailure(e));
    }
  };

  const n = model.options.length;
  return (
    <Frame testID="prompt-card">
      <Heading text={model.text} />
      <View style={styles.options}>
        {model.options.map((label, i) => {
          const sending = s.kind === 'sending' && s.option === i;
          return (
            <Pressable
              key={`${model.id}-${i}`}
              testID={`prompt-option-${i}`}
              accessibilityRole="button"
              accessibilityLabel={strings.prompt.a11y.option(label, i + 1, n)}
              accessibilityState={{ disabled, busy: sending }}
              disabled={disabled}
              onPress={() => void answer(i)}
              style={[styles.option, disabled ? styles.optionDisabled : null]}
            >
              <Text style={[styles.optionText, disabled ? styles.optionTextDisabled : null]}>{sending ? strings.prompt.sending : label}</Text>
            </Pressable>
          );
        })}
      </View>
      <Status s={s} />
    </Frame>
  );
}

/**
 * The card's frame: at most CARD_MAX_SHARE of the window, its whole content (text, options,
 * notes) scrolling inside, so every option stays reachable at any font size.
 */
function Frame({ testID, children }: { testID: string; children: ReactNode }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { height } = useWindowDimensions();
  return (
    <View testID={testID} style={[styles.card, { maxHeight: Math.floor(height * CARD_MAX_SHARE) }]} accessibilityLiveRegion="polite">
      <ScrollView testID="prompt-scroll" style={styles.scroll} contentContainerStyle={styles.content} nestedScrollEnabled>
        {children}
      </ScrollView>
    </View>
  );
}

function Status({ s }: { s: AnswerState }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const text =
    s.kind === 'sent'
      ? strings.prompt.sent
      : s.kind === 'already'
        ? strings.prompt.alreadyAnswered
        : s.kind === 'uncertain'
          ? strings.prompt.uncertain
          : s.kind === 'offline'
            ? strings.prompt.offline
            : s.kind === 'failed'
              ? strings.prompt.failed(s.reason)
              : null;
  if (!text) {
    return null;
  }
  return (
    <Text testID={`prompt-status-${s.kind}`} style={s.kind === 'sent' ? styles.muted : styles.warn} accessibilityLiveRegion="polite">
      {text}
    </Text>
  );
}

function Heading({ text }: { text: string }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  return (
    <View accessible accessibilityLabel={strings.prompt.a11y.card(text)}>
      <Text style={styles.heading}>{strings.prompt.heading}</Text>
      <Text testID="prompt-text" selectable style={styles.text}>
        {text}
      </Text>
    </View>
  );
}

function Note({
  model,
  sent,
  onTerminal,
}: {
  model: Exclude<PromptCardModel, { kind: 'buttons' }>;
  /** This phone's answer was typed (waiting only). */
  sent: boolean;
  onTerminal?: () => void;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  return (
    <Frame testID={`prompt-card-${model.kind}`}>
      {model.kind === 'text' ? (
        <>
          <Heading text={model.text} />
          <Text testID="prompt-why" style={styles.warn}>
            {model.why === 'offline' ? strings.prompt.offline : strings.prompt.unrecognised}
          </Text>
        </>
      ) : (
        <Text testID={sent ? 'prompt-waiting-sent' : 'prompt-waiting'} style={styles.text}>
          {sent ? strings.prompt.sent : strings.prompt.waiting}
        </Text>
      )}
      {onTerminal ? (
        <Pressable testID="prompt-open-terminal" accessibilityRole="button" onPress={onTerminal} style={styles.secondary}>
          <Text style={styles.secondaryText}>{strings.prompt.openTerminal}</Text>
        </Pressable>
      ) : (
        <Text testID="prompt-on-computer" style={styles.muted}>
          {strings.prompt.answerOnComputer}
        </Text>
      )}
    </Frame>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  card: {
    borderTopWidth: 1,
    borderTopColor: palette.noticeBorder,
    backgroundColor: palette.surface,
  },
  heading: { fontSize: 13, fontWeight: '600', color: palette.attention, marginBottom: 4 },
  scroll: { flexGrow: 0, flexShrink: 1 },
  content: { gap: 8, paddingHorizontal: 16, paddingVertical: 12 },
  text: { fontSize: 15, lineHeight: 21, color: palette.text },
  options: { gap: 8 },
  option: { minHeight: 48, borderRadius: 8, paddingVertical: 12, paddingHorizontal: 14, backgroundColor: palette.surface2, borderWidth: 1, borderColor: palette.border },
  optionDisabled: { backgroundColor: palette.surface2, borderColor: palette.surface2 },
  optionText: { color: palette.text, fontSize: 15, fontWeight: '600' },
  optionTextDisabled: { color: palette.text2 },
  muted: { color: palette.text2 },
  warn: { color: palette.accentText },
  secondary: { minHeight: 48, alignSelf: 'flex-start', paddingVertical: 12, paddingHorizontal: 12, borderRadius: 6, backgroundColor: palette.accentTint },
  secondaryText: { color: palette.accent, fontWeight: '600' },
});
