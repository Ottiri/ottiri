// Rename and Use automatic name, shown in the Terminal actions sheet. The name is the
// Daemon's: nothing here shows a new name before the computer's Terminal list carries it (no
// optimistic name). A failure is shown and the form stays, with the text as typed.
import { useCallback, useEffect, useRef, useState } from 'react';
import { StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import { RingError, type RingFailure } from '../ring/types';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { ThemedButton as Button, ThemedText as Text, ThemedTextInput as TextInput } from './ThemedControls';
import { nameConfirmed, nameProblem, renameError, renameOffered } from './renameRules';

export type RenamePhase = 'idle' | 'saving' | 'waiting';

/**
 * How long an accepted rename waits for the Terminal list to show it. The computer saved it
 * durably (`Ok`); after this the form is usable again and says the name is not shown yet (a
 * retry is an equal-value save, harmless).
 */
export const CONFIRM_WAIT_MS = 10_000;

function failureOf(e: unknown): RingFailure {
  return e instanceof RingError ? e.failure : { kind: 'internal', message: String(e) };
}

/**
 * One rename at a time for one Terminal: `run(name)` renames (`null`: the automatic name),
 * then waits (`waiting`) until the Terminal list shows the outcome and calls `onConfirmed`,
 * at most CONFIRM_WAIT_MS (then `notice` says so). `reset()` forgets everything: a request
 * still in flight then changes nothing here.
 */
export function useRename(hostKey: string, terminalId: string, onConfirmed: () => void) {
  const { client, snapshot } = useRing();
  const host = snapshot.hosts.find((h) => h.member.signKey === hostKey);
  const t = host?.terminals.find((x) => x.id === terminalId);
  const latest = useRef({ host, t });
  latest.current = { host, t };
  const [phase, setPhase] = useState<RenamePhase>('idle');
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const busy = useRef(false);
  // Bumped by reset(): an answer for an older generation is ignored.
  const generation = useRef(0);
  const want = useRef<string | null>(null);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const confirmed = useRef(onConfirmed);
  confirmed.current = onConfirmed;

  useEffect(() => {
    if (phase === 'waiting' && nameConfirmed(t, want.current)) {
      busy.current = false;
      setPhase('idle');
      confirmed.current();
    }
  }, [phase, t]);

  // The list never came: the save stands, the form is usable again.
  useEffect(() => {
    if (phase !== 'waiting') {
      return undefined;
    }
    const timer = setTimeout(() => {
      busy.current = false;
      setPhase('idle');
      setNotice(strings.rename.savedNotShown);
    }, CONFIRM_WAIT_MS);
    return () => clearTimeout(timer);
  }, [phase]);

  const run = useCallback(
    async (name: string | null) => {
      if (busy.current) {
        return;
      }
      const { host: h, t: now } = latest.current;
      const hostName = h?.member.name ?? '';
      if (!renameOffered(h, now)) {
        setError(h?.features && !h.features.rename ? strings.rename.oldDaemon(hostName) : strings.rename.notConnected(hostName));
        return;
      }
      busy.current = true;
      const gen = generation.current;
      setError(null);
      setNotice(null);
      setPhase('saving');
      try {
        await client.renameTerminal(hostKey, terminalId, name, h?.sessionEpoch ?? 0);
        if (!mounted.current || gen !== generation.current) return;
        want.current = name;
        setPhase('waiting');
      } catch (e) {
        if (!mounted.current || gen !== generation.current) return;
        busy.current = false;
        setError(renameError(failureOf(e), latest.current.host?.member.name ?? hostName, name === null));
        setPhase('idle');
      }
    },
    [client, hostKey, terminalId],
  );

  const clearError = useCallback(() => {
    setError(null);
    setNotice(null);
  }, []);
  const reset = useCallback(() => {
    generation.current += 1;
    busy.current = false;
    want.current = null;
    setPhase('idle');
    setError(null);
    setNotice(null);
  }, []);
  return { phase, error, notice, run, clearError, reset };
}

/** The rename form: a text field with the current name, Save and Cancel. */
export function RenameForm({
  hostKey,
  terminalId,
  initial,
  onDone,
  onCancel,
}: {
  hostKey: string;
  terminalId: string;
  /** The Terminal's current name (what its header shows). */
  initial: string;
  /** The list shows the saved name. */
  onDone: () => void;
  onCancel: () => void;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { client, snapshot } = useRing();
  const host = snapshot.hosts.find((h) => h.member.signKey === hostKey);
  const t = host?.terminals.find((x) => x.id === terminalId);
  const [text, setText] = useState(initial);
  const { phase, error, notice, run, clearError } = useRename(hostKey, terminalId, onDone);
  const check = client.checkTerminalName(text);
  const problem = nameProblem(check);
  const offered = renameOffered(host, t);
  const hostName = host?.member.name ?? '';
  const note = offered
    ? null
    : host?.features && !host.features.rename
      ? strings.rename.oldDaemon(hostName)
      : strings.rename.notConnected(hostName);
  const working = phase !== 'idle';
  const canSave = check.ok && offered && !working;

  const save = () => {
    if (!canSave || !check.ok) {
      return;
    }
    void run(check.name);
  };

  return (
    <View testID="rename-form" style={styles.form}>
      <Text accessibilityRole="header" style={styles.title}>
        {strings.rename.title}
      </Text>
      <Text style={styles.hint}>{strings.rename.hint}</Text>
      <TextInput
        testID="rename-input"
        accessibilityLabel={strings.rename.fieldLabel}
        value={text}
        onChangeText={(v) => {
          setText(v);
          clearError();
        }}
        editable={!working}
        autoFocus
        selectTextOnFocus
        autoCorrect={false}
        returnKeyType="done"
        onSubmitEditing={save}
        style={styles.input}
      />
      {problem ? (
        <Text testID="rename-problem" accessibilityLiveRegion="polite" style={styles.error}>
          {problem}
        </Text>
      ) : null}
      {note ? (
        <Text testID="rename-note" accessibilityLiveRegion="polite" style={styles.note}>
          {note}
        </Text>
      ) : null}
      {working ? (
        <Text testID="rename-progress" accessibilityLiveRegion="polite" style={styles.note}>
          {phase === 'saving' ? strings.rename.saving : strings.rename.waiting}
        </Text>
      ) : null}
      {notice ? (
        <Text testID="rename-notice" accessibilityLiveRegion="polite" style={styles.note}>
          {notice}
        </Text>
      ) : null}
      {error ? (
        <Text testID="rename-error" accessibilityLiveRegion="assertive" style={styles.error}>
          {error}
        </Text>
      ) : null}
      <View style={styles.buttons}>
        <View style={styles.button}>
          <Button
            testID="rename-cancel"
            variant="secondary"
            title={phase === 'waiting' ? strings.rename.close : strings.rename.cancel}
            onPress={onCancel}
          />
        </View>
        <View style={styles.button}>
          <Button
            testID="rename-save"
            title={strings.rename.save}
            disabled={!canSave}
            accessibilityState={{ busy: working }}
            onPress={save}
          />
        </View>
      </View>
    </View>
  );
}

const stylesFor = (palette: Palette) =>
  StyleSheet.create({
    form: { gap: 10 },
    title: { fontSize: 18, fontWeight: '600', color: palette.text },
    hint: { color: palette.text2, fontSize: 13, lineHeight: 18 },
    input: { borderWidth: 1, borderRadius: 8, fontSize: 16 },
    note: { color: palette.accentText, backgroundColor: palette.accentTint, padding: 8, borderRadius: 6 },
    error: { color: palette.danger },
    buttons: { flexDirection: 'row', flexWrap: 'wrap', gap: 10, justifyContent: 'flex-end' },
    button: { flexGrow: 1, minWidth: 120 },
  });
