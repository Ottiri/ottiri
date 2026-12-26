// Add a machine: type the eight Device Code words a machine shows; this phone approves it
// into the Ring (the machine confirms nothing). Typing only in Stage 1 (no device-code QR).
// The words stay in this screen's state only: never logged, stored or sent anywhere but the
// Rust core, and cleared on submit and when the screen goes.
import { useEffect, useMemo, useRef, useState } from 'react';
import { ActivityIndicator, ScrollView, StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import { useAppLock } from '../security/AppLockProvider';
import { confirmFresh } from '../security/biometric';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { minimumTarget, ThemedButton as Button, ThemedText as Text, ThemedTextInput as TextInput } from '../ui/ThemedControls';
import { outcomeText, runAdd, wordsError } from '../ui/addMachine';
import { useBottomInset } from '../ui/useBottomInset';
import { useRingOutcome } from '../ui/useRingOutcome';

type Phase =
  | { kind: 'input' }
  | { kind: 'adding' }
  | { kind: 'added'; text: string }
  | { kind: 'failed'; text: string };

export default function AddMachine() {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const bottom = useBottomInset();
  const { client, snapshot } = useRing();
  const lock = useAppLock();
  const a = strings.addMachine;
  const [words, setWords] = useState('');
  const [phase, setPhase] = useState<Phase>({ kind: 'input' });
  const op = useRef<AbortController | null>(null);
  const outcome = useRingOutcome(snapshot, client);
  const outcomeLine = outcome && outcome.op === 'approve' ? outcomeText(outcome) : null;

  const check = useMemo(() => (words.trim() ? client.checkDeviceCode(words) : { ok: false as const, code: 'invalid_code' }), [client, words]);
  const error = wordsError(words, check);

  // Locking or leaving cancels an approval that has not published yet.
  const cancel = () => {
    const ctl = op.current;
    if (!ctl) return;
    op.current = null;
    ctl.abort();
    client.cancelApproval();
  };
  useEffect(() => {
    if (lock.locked) cancel();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [lock.locked]);
  // The words die with the screen's state.
  useEffect(() => () => {
    cancel();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const add = async () => {
    if (op.current || !check.ok || lock.isLocked()) return;
    const code = words;
    // The field no longer holds the words once they are submitted.
    setWords('');
    const ctl = new AbortController();
    op.current = ctl;
    setPhase({ kind: 'adding' });
    const result = await runAdd({
      connected: () => client.snapshot().link.kind === 'connected',
      confirm: (signal) => confirmFresh(strings.biometric.promptAdd, signal),
      isLocked: () => lock.isLocked(),
      approve: () => client.approveDeviceCode(code),
    }, ctl.signal);
    if (op.current === ctl) op.current = null;
    if (result.kind === 'added') setPhase({ kind: 'added', text: result.text });
    else if (result.kind === 'message') setPhase({ kind: 'failed', text: result.text });
    else setPhase({ kind: 'input' });
  };

  return (
    <ScrollView style={{ backgroundColor: palette.bg }} contentContainerStyle={[styles.root, bottom]} keyboardShouldPersistTaps="handled">
      {outcomeLine ? <Text testID="add-machine-outcome" accessibilityRole="alert">{outcomeLine}</Text> : null}
      {phase.kind === 'adding' ? <View style={styles.block}>
        <ActivityIndicator />
        <Text testID="add-machine-adding" style={styles.center}>{a.adding}</Text>
        <Button title={a.cancel} testID="add-machine-cancel" variant="secondary" onPress={cancel} />
      </View> : phase.kind === 'added' ? <View style={styles.block}>
        <Text testID="add-machine-result">{phase.text}</Text>
      </View> : <View style={styles.block}>
        <Text testID="add-machine-intro">{a.intro}</Text>
        {phase.kind === 'failed' ? <Text testID="add-machine-error" accessibilityRole="alert" style={styles.error}>{phase.text}</Text> : null}
        <Text>{a.wordsLabel}</Text>
        <TextInput
          testID="add-machine-words"
          accessibilityLabel={a.wordsLabel}
          style={styles.input}
          value={words}
          onChangeText={(t) => {
            setWords(t);
            if (phase.kind === 'failed') setPhase({ kind: 'input' });
          }}
          placeholder={a.wordsPlaceholder}
          autoCapitalize="none"
          autoCorrect={false}
          autoComplete="off"
          spellCheck={false}
          secureTextEntry={false}
          importantForAutofill="no"
        />
        {error ? <Text testID="add-machine-words-error" style={styles.error}>{error}</Text> : null}
        <Button title={a.add} testID="add-machine-submit" disabled={!check.ok} onPress={() => void add()} />
      </View>}
    </ScrollView>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  root: { flexGrow: 1, padding: 20, gap: 16 },
  block: { gap: 12 },
  input: { borderWidth: 1, borderColor: palette.text2, borderRadius: 6, padding: 8, minHeight: minimumTarget() },
  center: { textAlign: 'center' },
  error: { color: palette.danger, fontSize: 16 },
});
