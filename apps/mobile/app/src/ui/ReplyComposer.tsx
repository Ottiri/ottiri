import { useNativeInsertion } from './useNativeInsertion';
import { minimumTarget } from './ThemedControls';
import { ThemedText as Text, ThemedTextInput as TextInput } from './ThemedControls';
import type { TextInput as NativeTextInput } from 'react-native';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
// The Chat View's reply composer: a multiline field (Return inserts a newline) and Send.
// What it offers follows the reply gate: the field and Send when the agent can take a reply;
// while a Permission Prompt is current only a hint (the prompt card above answers it, and
// Enter would answer it too); a note when the Host has no replies. The draft lives in the
// reply store (memory, per Terminal), so switching to the Terminal View and back keeps it.
//
// A photo, when the Host takes photos: the photo button opens a sheet (take or choose
// one), the photo is re-encoded within the limit ("Preparing photo…"), and shows as a chip
// with a thumbnail and a remove button. Send then goes with or without text. The camera asks
// for its permission on first use; when it is off, a hint says so, with a button to the
// phone's settings when only they can turn it on.
import { useEffect, useRef, useState } from 'react';
import { Image, Keyboard, Linking, Modal, Pressable, ScrollView, StyleSheet, View } from 'react-native';
import { pickPhoto, preparePhoto } from '../photo/pick';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { replyFailureText, type ReplyGate } from './chat';
import type { AgentCommand } from '../ring/types';
import type { StopAgent } from './useStopAgent';
import { replyGeneration, setDraft, setDraftPhoto, useReplies, type ReplyNotice } from './replyStore';

/** A line about the photo: why it could not be attached. */
interface PhotoHint {
  text: string;
  /** Offer the phone's settings (the camera permission can only be turned on there). */
  settings: boolean;
}

export function ReplyComposer({
  hostKey,
  terminalId,
  gate,
  agent,
  hostName,
  photos = false,
  onSend,
  stop,
  commands = [],
  onInsertion,
  onTerminal,
  hostNoticeShown = false,
}: {
  hostKey: string;
  terminalId: string;
  gate: ReplyGate;
  agent: string;
  hostName: string;
  /** The Host takes photos with a reply (`features.photo`). */
  photos?: boolean;
  /** Send pressed: the screen takes the draft from the reply store. */
  onSend: () => void;
  /** Stops the agent; absent while it does not work. */
  stop?: StopAgent;
  /** What completes the draft: skills and own commands. */
  commands?: AgentCommand[];
  onInsertion?: () => void;
  /** Opens the Terminal View; absent where there is none. */
  onTerminal?: () => void;
  /**
   * The screen already says the Host is not connected: the composer adds only that a draft
   * is kept, and only when there is one (never a second "isn't connected").
   */
  hostNoticeShown?: boolean;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const appLock = useAppLock();
  const { draft, photo, notice } = useReplies(hostKey, terminalId);
  const input = useRef<NativeTextInput>(null);
  const onNativeChange = useNativeInsertion(draft, input, (text) => setDraft(hostKey, terminalId, text),
    () => { if (gate === 'ok' && !appLock.isLocked()) onInsertion?.(); });
  const [sheet, setSheet] = useState(false);
  const [preparing, setPreparing] = useState(false);
  const [photoHint, setPhotoHint] = useState<PhotoHint | null>(null);
  const mounted = useRef(true);
  useEffect(
    () => () => {
      mounted.current = false;
    },
    [],
  );
  // Under the App lock's cover nothing is typed: the field lets go of the keyboard, and the
  // photo sheet (a window of its own) closes.
  useEffect(() => {
    if (appLock.locked) {
      input.current?.blur();
      Keyboard.dismiss();
      setSheet(false);
    }
  }, [appLock.locked]);
  const r = strings.chat.reply;
  const p = strings.chat.photo;

  if (gate === 'gone') {
    return null;
  }
  if (gate === 'unsupported') {
    return <Text testID="chat-reply-unsupported" style={styles.note}>{r.unsupported(hostName)}</Text>;
  }
  if (gate === 'ended') {
    return (
      <Text testID="chat-compose-hint" style={styles.note}>
        {r.ended}
      </Text>
    );
  }
  if (gate === 'needs-you') {
    // The prompt card is the answer; the field would only be in its way.
    return (
      <View style={styles.hintRow}>
        <Text testID="chat-compose-hint" style={styles.hint}>
          {r.needsYou(agent)}
        </Text>
        {onTerminal ? <ToTerminal onPress={onTerminal} /> : null}
      </View>
    );
  }
  const ready = gate === 'ok';
  const off = !ready || appLock.locked || preparing || (draft.trim() === '' && !photo);
  const send = () => {
    if (off || appLock.isLocked()) {
      return;
    }
    setPhotoHint(null);
    onSend();
  };
  // A photo is offered only where the Host takes one; the photo kept in the box stays shown.
  const photoOff = !ready || appLock.locked || preparing;
  const choose = async (source: 'camera' | 'library') => {
    setSheet(false);
    if (photoOff || appLock.isLocked()) {
      return;
    }
    setPhotoHint(null);
    // A Forget meanwhile: the photo is not attached to anything (and is deleted).
    const gen = replyGeneration();
    const failed = { text: p.failed, settings: false };
    let picked;
    try {
      picked = await pickPhoto(source);
    } catch {
      if (mounted.current) {
        setPhotoHint(failed);
      }
      return;
    }
    if (picked.kind === 'cancelled') {
      return;
    }
    if (picked.kind === 'denied') {
      if (mounted.current) {
        setPhotoHint({ text: p.cameraDenied, settings: !picked.canAskAgain });
      }
      return;
    }
    if (mounted.current) {
      setPreparing(true);
    }
    const prepared = await preparePhoto(picked.photo);
    if (prepared.kind === 'ok') {
      setDraftPhoto(hostKey, terminalId, prepared.photo, gen);
    }
    if (mounted.current) {
      setPreparing(false);
      if (prepared.kind !== 'ok') {
        setPhotoHint(prepared.kind === 'too-large' ? { text: p.tooLarge, settings: false } : failed);
      }
    }
  };
  const hasDraft = draft.trim() !== '' || !!photo;
  // A waiting reply that came back not ready: why, and the Terminal View, together here
  // (always in sight); its row does not say it again.
  const held = gate === 'held' || gate === 'screen';
  const toTerminal = (held || (ready && !!notice?.toTerminal)) && !!onTerminal;
  const hint = held
    ? gate === 'screen' ? r.screen : r.held
    : !ready
    ? hostNoticeShown ? (hasDraft ? r.draftKept : null) : r.offline(hostName)
    : notice ? replyFailureText(notice.failure, agent, hostName) : null;
  return (
    <View style={styles.wrap}>
      {hint || toTerminal ? (
        <View style={styles.hintRow}>
          {hint ? (
            <Text testID={ready ? 'chat-compose-notice' : 'chat-compose-hint'} style={styles.hint} accessibilityLiveRegion="polite">
              {hint}
            </Text>
          ) : null}
          {toTerminal && onTerminal ? <ToTerminal onPress={onTerminal} /> : null}
        </View>
      ) : null}
      {(ready || held) && stop?.note ? (
        <View style={styles.hintRow}>
          <Text testID="chat-stop-note" style={styles.hint} accessibilityLiveRegion="polite">
            {stop.note}
          </Text>
          {onTerminal ? <ToTerminal onPress={onTerminal} /> : null}
        </View>
      ) : null}
      {photoHint ? (
        <View style={styles.hintRow}>
          <Text testID="chat-photo-hint" style={styles.hint} accessibilityLiveRegion="polite">
            {photoHint.text}
          </Text>
          {photoHint.settings ? (
            <Pressable
              testID="chat-photo-settings"
              accessibilityRole="button"
              onPress={() => void Linking.openSettings()}
              style={styles.secondary}
            >
              <Text style={styles.secondaryText}>{p.openSettings}</Text>
            </Pressable>
          ) : null}
        </View>
      ) : null}
      {preparing ? (
        <Text testID="chat-photo-preparing" style={styles.preparing} accessibilityLiveRegion="polite">
          {p.preparing}
        </Text>
      ) : null}
      {photo ? (
        <View testID="chat-photo-chip" style={styles.chip}>
          <Image source={{ uri: photo.uri }} style={styles.thumb} accessible accessibilityLabel={p.thumbA11y} />
          <Pressable
            testID="chat-photo-remove"
            accessibilityRole="button"
            accessibilityLabel={p.remove}
            hitSlop={8}
            onPress={() => setDraftPhoto(hostKey, terminalId, undefined)}
            style={styles.remove}
          >
            <Text style={styles.removeText}>×</Text>
          </Pressable>
        </View>
      ) : null}
      {commands.length > 0 && !appLock.locked ? (
        <ScrollView testID="chat-commands" style={styles.commands} keyboardShouldPersistTaps="always">
          {commands.map((c) => (
            <Pressable
              key={c.text}
              testID={`chat-command-${c.name}`}
              accessibilityRole="button"
              accessibilityLabel={c.about ? `${c.text}, ${c.about}` : c.text}
              // What it is about comes after it.
              onPress={() => setDraft(hostKey, terminalId, `${c.text} `)}
              style={styles.command}
            >
              <Text style={styles.commandName} numberOfLines={1}>{c.text}</Text>
              {c.about ? <Text style={styles.commandAbout} numberOfLines={1}>{c.about}</Text> : null}
            </Pressable>
          ))}
        </ScrollView>
      ) : null}
      <View style={styles.row}>
        {photos ? (
          <Pressable
            testID="chat-photo"
            accessibilityRole="button"
            accessibilityLabel={p.attach}
            accessibilityState={{ disabled: photoOff }}
            disabled={photoOff}
            onPress={() => setSheet(true)}
            style={[styles.attach, photoOff ? styles.sendOff : null]}
          >
            <Text style={styles.attachText}>＋</Text>
          </Pressable>
        ) : null}
        <TextInput
          ref={input}
          testID="chat-compose"
          style={styles.input}
          multiline
          editable={!appLock.locked}
          value={draft}
          onChange={onNativeChange.onChange}
          onChangeText={onNativeChange.onChangeText}
          placeholder={r.placeholder(agent)}
          placeholderTextColor={palette.text2}
          accessibilityLabel={r.a11y}
        />
        {(ready || held) && stop ? (
          <Pressable
            testID="chat-stop"
            accessibilityRole="button"
            accessibilityLabel={stop.stopping ? strings.chat.stop.stopping(agent) : strings.chat.stop.a11y(agent)}
            accessibilityState={{ disabled: stop.stopping || appLock.locked }}
            disabled={stop.stopping || appLock.locked}
            onPress={stop.onPress}
            style={[styles.stop, stop.stopping ? styles.sendOff : null]}
          >
            <View style={styles.stopMark} />
          </Pressable>
        ) : null}
        <Pressable
          testID="chat-send"
          accessibilityRole="button"
          accessibilityLabel={r.send}
          accessibilityState={{ disabled: off }}
          disabled={off}
          onPress={send}
          style={[styles.send, off ? styles.sendOff : null]}
        >
          <Text style={styles.sendText}>{r.send}</Text>
        </Pressable>
      </View>
      <Modal visible={sheet && !appLock.locked} transparent animationType="fade" onRequestClose={() => setSheet(false)}>
        <Pressable testID="chat-photo-backdrop" style={styles.backdrop} onPress={() => setSheet(false)} />
        <View testID="chat-photo-sheet" style={styles.sheet}>
          <SheetButton testID="chat-photo-camera" label={p.camera} onPress={() => void choose('camera')} />
          <SheetButton testID="chat-photo-library" label={p.library} onPress={() => void choose('library')} />
          <SheetButton testID="chat-photo-cancel" label={p.cancel} onPress={() => setSheet(false)} muted />
        </View>
      </Modal>
    </View>
  );
}

function SheetButton({
  testID,
  label,
  onPress,
  muted = false,
}: {
  testID: string;
  label: string;
  onPress: () => void;
  muted?: boolean;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  return (
    <Pressable testID={testID} accessibilityRole="button" onPress={onPress} style={styles.sheetButton}>
      <Text style={muted ? styles.sheetMuted : styles.sheetText}>{label}</Text>
    </Pressable>
  );
}

function ToTerminal({ onPress }: { onPress: () => void }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  return (
    <Pressable testID="chat-compose-to-terminal" accessibilityRole="button" onPress={onPress} style={styles.secondary}>
      <Text style={styles.secondaryText}>{strings.chat.reply.toTerminal}</Text>
    </Pressable>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  wrap: {
    borderTopWidth: StyleSheet.hairlineWidth,
    borderTopColor: palette.border,
    backgroundColor: palette.bg,
    paddingHorizontal: 8,
    paddingVertical: 6,
    gap: 4,
  },
  row: { flexDirection: 'row', alignItems: 'flex-end', gap: 6 },
  commands: { maxHeight: 220, flexGrow: 0, borderRadius: 14, backgroundColor: palette.surface },
  command: { minHeight: minimumTarget(), justifyContent: 'center', paddingHorizontal: 12, paddingVertical: 6 },
  commandName: { color: palette.text, fontSize: 15, fontWeight: '600' },
  commandAbout: { color: palette.text2, fontSize: 13 },
  input: {
    flex: 1,
    minHeight: minimumTarget(),
    maxHeight: 140,
    paddingHorizontal: 12,
    paddingVertical: 12,
    borderRadius: 18,
    backgroundColor: palette.surface,
    color: palette.text,
    fontSize: 15,
  },
  send: { minHeight: minimumTarget(), paddingHorizontal: 14, justifyContent: 'center', borderRadius: 18, backgroundColor: palette.accent },
  sendOff: { opacity: 0.4 },
  stop: {
    minWidth: minimumTarget(),
    minHeight: minimumTarget(),
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: 18,
    borderWidth: 1,
    borderColor: palette.border,
    backgroundColor: palette.surface,
  },
  stopMark: { width: 14, height: 14, borderRadius: 3, backgroundColor: palette.text },
  sendText: { color: palette.onAccent, fontWeight: '600' },
  attach: {
    minWidth: minimumTarget(),
    minHeight: minimumTarget(),
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: 20,
    backgroundColor: palette.accentTint,
  },
  attachText: { color: palette.accent, fontSize: 20, fontWeight: '600' },
  chip: { alignSelf: 'flex-start', marginLeft: 46, flexDirection: 'row', alignItems: 'flex-start' },
  thumb: { width: 64, height: 64, borderRadius: 8, backgroundColor: palette.surface2 },
  remove: {
    marginLeft: -12,
    marginTop: -6,
    minWidth: minimumTarget(),
    minHeight: minimumTarget(),
    borderRadius: 11,
    alignItems: 'center',
    justifyContent: 'center',
    backgroundColor: palette.text,
  },
  removeText: { color: palette.bg, fontSize: 14, lineHeight: 16 },
  preparing: { paddingHorizontal: 8, color: palette.text2, fontSize: 13 },
  hintRow: {
    flexDirection: 'row',
    alignItems: 'center',
    flexWrap: 'wrap',
    gap: 8,
    paddingHorizontal: 8,
    paddingVertical: 12,
  },
  hint: { flexShrink: 1, color: palette.accentText, fontSize: 13 },
  note: {
    paddingHorizontal: 16,
    paddingVertical: 12,
    color: palette.text2,
    fontSize: 13,
    borderTopWidth: StyleSheet.hairlineWidth,
    borderTopColor: palette.border,
  },
  secondary: { minHeight: 48, justifyContent: 'center', paddingVertical: 6, paddingHorizontal: 10, borderRadius: 6, backgroundColor: palette.accentTint },
  secondaryText: { color: palette.accent, fontWeight: '600' },
  backdrop: { flex: 1, backgroundColor: palette.scrim },
  sheet: { backgroundColor: palette.surface, padding: 16, gap: 4, borderTopLeftRadius: 14, borderTopRightRadius: 14 },
  sheetButton: { paddingVertical: 14 },
  sheetText: { fontSize: 17, color: palette.accent },
  sheetMuted: { fontSize: 17, color: palette.text2 },
});
