// The Startup Parameters panel, shown in the Terminal actions sheet in place
// of its actions, like the rename form: the offered entries for this agent as check rows
// (ticked where the Terminal's spec has them), a field that adds a typed entry, and one Apply.
// The draft lives here; TerminalActions.tsx confirms and sends (startupParameters.ts holds the
// rules). Nothing here shows parameters before the computer's Terminal list carries them.
import { MONO } from '../theme/fonts';
import { useEffect, useMemo, useState } from 'react';
import { Pressable, StyleSheet, View } from 'react-native';
import type { ParamCheck } from '../ring/types';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { ThemedButton as Button, ThemedText as Text, ThemedTextInput as TextInput } from './ThemedControls';
import {
  addTyped,
  applyList,
  displayList,
  followSpec,
  initDraft,
  isDirty,
  removable,
  toggle,
  typedSent,
  type DraftError,
  type ParamsDraft,
} from './startupParameters';

export type ParamsPhase = 'idle' | 'confirming' | 'applying';

export interface StartupParametersFormProps {
  agent: string;
  agentLabel: string;
  /** The Terminal's list from the live spec. */
  spec: string[];
  /** The agent session the draft belongs to: a new one starts a new draft. */
  session: string | undefined;
  offered: string[];
  held: Map<string, Set<string>>;
  /** Why Apply cannot be used now (not connected, no session, a Relaunch in flight). */
  blocked: string | null;
  /** The agent is working: Apply interrupts it. */
  working: boolean;
  phase: ParamsPhase;
  error: { row: string | null; message: string } | null;
  check: (text: string) => ParamCheck;
  /** Apply `list` (what is sent); `typed`: the typed entries in it. */
  onApply: (list: string[], typed: string[]) => void;
  onRemove: (entry: string) => void;
  onCancel: () => void;
  /** The draft changed (a panel error no longer applies). */
  onEdit?: () => void;
}



const INPUT_ERROR: Record<DraftError, string> = {
  tooLong: strings.params.invalid.tooLong,
  control: strings.params.invalid.control,
  tooMany: strings.params.invalid.tooMany,
};

export function StartupParametersForm(p: StartupParametersFormProps) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const [draft, setDraft] = useState<ParamsDraft>(() => initDraft(p.spec));
  const [session, setSession] = useState(p.session);
  const [text, setText] = useState('');
  const [inputError, setInputError] = useState<string | null>(null);
  const specKey = p.spec.join('\n');

  // Another agent session in this Terminal: the draft was for the one before.
  useEffect(() => {
    if (p.session !== session) {
      setSession(p.session);
      setDraft(initDraft(p.spec));
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [p.session]);
  // The spec changed: an untouched draft follows, a touched one says so.
  useEffect(() => {
    setDraft((d) => followSpec(d, p.spec));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [specKey]);

  const rows = useMemo(() => displayList(p.offered, p.spec, draft), [p.offered, p.spec, draft]);
  const dirty = isDirty(draft, p.spec, rows);
  const busy = p.phase !== 'idle';
  const canApply = dirty && !p.blocked && !busy;
  // Empty text: Add is off (no message); other refused text says why when added.
  const canAdd = text.trim() !== '' && !busy;

  const edit = (d: ParamsDraft) => {
    setDraft(d);
    setInputError(null);
    p.onEdit?.();
  };

  const onToggle = (entry: string) => {
    if (busy) {
      return;
    }
    const r = toggle(draft, entry);
    if ('error' in r) {
      setInputError(INPUT_ERROR.tooMany);
      return;
    }
    edit(r);
  };

  const onAdd = () => {
    if (busy) {
      return;
    }
    const r = addTyped(draft, p.check(text), rows);
    if ('error' in r) {
      setInputError(r.error ? INPUT_ERROR[r.error] : null);
      return;
    }
    edit(r.draft);
    setText('');
  };

  const apply = () => {
    if (!canApply) {
      return;
    }
    const list = applyList(draft, p.spec, rows);
    p.onApply(list, typedSent(draft, list));
  };

  const applyLabel =
    busy ? strings.params.popover.applying(p.agentLabel) : p.working ? strings.params.popover.applyInterrupts : strings.params.popover.apply(p.agentLabel);

  return (
    <View testID="params-form" style={styles.form}>
      <Text accessibilityRole="header" style={styles.title}>
        {strings.params.popover.title}
      </Text>
      <Text style={styles.hint}>{strings.params.popover.body(p.agentLabel)}</Text>
      {rows.length === 0 ? (
        <Text testID="params-empty" style={styles.hint}>
          {strings.params.popover.empty}
        </Text>
      ) : null}
      {rows.map((entry) => {
        const checked = draft.ticked.includes(entry);
        const refused = p.error?.row === entry;
        const canRemove = p.offered.includes(entry) && removable(entry, p.agent, p.held);
        return (
          <View key={entry} style={styles.rowWrap}>
            <View style={styles.row}>
              <Pressable
                testID={`params-row-${entry}`}
                accessibilityRole="checkbox"
                accessibilityState={{ checked, disabled: busy }}
                accessibilityLabel={entry}
                accessibilityHint={canRemove ? undefined : strings.params.popover.held}
                disabled={busy}
                onPress={() => onToggle(entry)}
                style={styles.check}
              >
                <View style={[styles.box, checked ? styles.boxOn : null, refused ? styles.boxError : null]}>
                  {checked ? <Text style={styles.tick}>✓</Text> : null}
                </View>
                <Text style={[styles.entry, refused ? styles.error : null]}>{entry}</Text>
              </Pressable>
              {canRemove ? (
                <Pressable
                  testID={`params-remove-${entry}`}
                  accessibilityRole="button"
                  accessibilityLabel={strings.params.popover.remove(entry)}
                  hitSlop={8}
                  disabled={busy}
                  onPress={() => p.onRemove(entry)}
                  style={styles.remove}
                >
                  <Text style={styles.removeText}>✕</Text>
                </Pressable>
              ) : null}
            </View>
            {refused && p.error ? (
              <Text testID="params-row-error" accessibilityLiveRegion="assertive" style={styles.error}>
                {p.error.message}
              </Text>
            ) : null}
          </View>
        );
      })}
      <View style={styles.addRow}>
        <TextInput
          testID="params-input"
          accessibilityLabel={strings.params.popover.inputLabel}
          placeholder={strings.params.popover.inputPlaceholder}
          value={text}
          onChangeText={(v) => {
            setText(v);
            setInputError(null);
          }}
          editable={!busy}
          autoCapitalize="none"
          autoCorrect={false}
          spellCheck={false}
          returnKeyType="done"
          onSubmitEditing={onAdd}
          style={styles.input}
        />
        <View style={styles.addButton}>
          <Button testID="params-add" variant="secondary" title={strings.params.popover.add} disabled={!canAdd} onPress={onAdd} />
        </View>
      </View>
      {inputError ? (
        <Text testID="params-input-error" accessibilityLiveRegion="polite" style={styles.error}>
          {inputError}
        </Text>
      ) : null}
      {draft.changedElsewhere ? (
        <Text testID="params-changed" accessibilityLiveRegion="polite" style={styles.note}>
          {strings.params.popover.changedElsewhere}
        </Text>
      ) : null}
      {p.blocked ? (
        <Text testID="params-blocked" accessibilityLiveRegion="polite" style={styles.note}>
          {p.blocked}
        </Text>
      ) : null}
      {p.error && p.error.row === null ? (
        <Text testID="params-error" accessibilityLiveRegion="assertive" style={styles.error}>
          {p.error.message}
        </Text>
      ) : null}
      <View style={styles.buttons}>
        <View style={styles.button}>
          <Button
            testID="params-cancel"
            variant="secondary"
            title={strings.params.popover.cancel}
            disabled={p.phase === 'applying'}
            onPress={p.onCancel}
          />
        </View>
        <View style={styles.button}>
          <Button
            testID="params-apply"
            title={applyLabel}
            disabled={!canApply}
            accessibilityHint={!dirty ? strings.params.popover.noChanges : undefined}
            accessibilityState={{ busy }}
            onPress={apply}
          />
        </View>
      </View>
      {!dirty && !busy ? (
        <Text testID="params-no-changes" style={styles.small}>
          {strings.params.popover.noChanges}
        </Text>
      ) : null}
    </View>
  );
}

const stylesFor = (palette: Palette) =>
  StyleSheet.create({
    form: { gap: 10 },
    title: { fontSize: 18, fontWeight: '600', color: palette.text },
    hint: { color: palette.text2, fontSize: 13, lineHeight: 18 },
    rowWrap: { gap: 4 },
    row: { flexDirection: 'row', alignItems: 'center', gap: 8 },
    check: { flex: 1, flexDirection: 'row', alignItems: 'center', gap: 10, minHeight: 44 },
    box: {
      width: 22,
      height: 22,
      borderRadius: 4,
      borderWidth: 2,
      borderColor: palette.text2,
      alignItems: 'center',
      justifyContent: 'center',
    },
    boxOn: { backgroundColor: palette.accent, borderColor: palette.accent },
    boxError: { borderColor: palette.danger },
    tick: { color: palette.surface, fontSize: 14, fontWeight: '700' },
    entry: { flex: 1, fontFamily: MONO, fontSize: 14, color: palette.text },
    remove: { minWidth: 44, minHeight: 44, alignItems: 'center', justifyContent: 'center' },
    removeText: { color: palette.text2, fontSize: 16 },
    addRow: { flexDirection: 'row', alignItems: 'center', gap: 8 },
    input: { flex: 1, borderWidth: 1, borderRadius: 8, fontSize: 15, fontFamily: MONO },
    addButton: { minWidth: 80 },
    note: { color: palette.accentText, backgroundColor: palette.accentTint, padding: 8, borderRadius: 6 },
    error: { color: palette.danger },
    small: { color: palette.text2, fontSize: 12 },
    buttons: { flexDirection: 'row', flexWrap: 'wrap', gap: 10, justifyContent: 'flex-end' },
    button: { flexGrow: 1, minWidth: 120 },
  });
