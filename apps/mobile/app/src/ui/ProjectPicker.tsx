// Choosing a Project, and naming one. The names' rules are the Rust core's.
import { useState } from 'react';
import { Pressable, StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import { RingError, type NamedProject, type RingFailure } from '../ring/types';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { Icon, type IconName } from './Icon';
import { nameProblem } from './renameRules';
import { reason } from './terminalActionRules';
import { minimumTarget, ThemedButton as Button, ThemedText as Text, ThemedTextInput as TextInput } from './ThemedControls';

const p = strings.project;

/** Why a change of a Project, or of a role, was not made. */
export function projectError(e: unknown, host: string, oldHost = p.oldHost): string {
  const f: RingFailure = e instanceof RingError ? e.failure : { kind: 'internal', message: String(e) };
  switch (f.kind) {
    case 'unsupported':
      return oldHost(host);
    case 'host-offline':
    case 'unknown-host':
    case 'stale':
      return p.offline(host);
    default:
      return p.failed(reason(f));
  }
}

export function ProjectNameForm({ title, hint, initial = '', save, busy = false, error = null, onSave, onCancel }: {
  title: string;
  hint?: string;
  initial?: string;
  save: string;
  busy?: boolean;
  error?: string | null;
  onSave: (name: string) => void;
  onCancel: () => void;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { client } = useRing();
  const [text, setText] = useState(initial);
  const [typed, setTyped] = useState(false);
  const check = client.checkProjectName(text);
  const problem = typed ? nameProblem(check) : null;
  const submit = () => { if (check.ok && !busy) onSave(check.name); };
  return (
    <View testID="project-name-form" style={styles.form}>
      <Text accessibilityRole="header" style={styles.title}>{title}</Text>
      {hint ? <Text style={styles.hint}>{hint}</Text> : null}
      <TextInput testID="project-name-input" accessibilityLabel={p.nameLabel} placeholder={p.nameLabel} value={text}
        onChangeText={(v) => { setText(v); setTyped(true); }} editable={!busy} autoFocus selectTextOnFocus autoCorrect={false}
        returnKeyType="done" onSubmitEditing={submit} style={styles.input} />
      {problem ? <Text testID="project-name-problem" accessibilityLiveRegion="polite" style={styles.error}>{problem}</Text> : null}
      {error ? <Text testID="project-error" accessibilityLiveRegion="assertive" style={styles.error}>{error}</Text> : null}
      <View style={styles.buttons}>
        <View style={styles.button}><Button testID="project-name-cancel" variant="secondary" title={p.cancel} onPress={onCancel} /></View>
        <View style={styles.button}>
          <Button testID="project-name-save" title={busy ? p.saving : save} disabled={!check.ok || busy} accessibilityState={{ busy }} onPress={submit} />
        </View>
      </View>
    </View>
  );
}

export interface PickerOption extends NamedProject {
  detail?: string;
}

/** A list of Projects to choose one from; with `onCreate` also none and a new one. Also of roles (RoleForm.tsx). */
export function ProjectPicker({ title, hint, icon = 'folder', options, selected, busy = false, error = null, empty, onPick, onCreate, onCancel }: {
  title: string;
  hint?: string;
  icon?: IconName;
  options: PickerOption[];
  /** An id, empty for none. */
  selected?: string;
  busy?: boolean;
  error?: string | null;
  /** Shown when there is nothing to choose from. */
  empty?: string;
  onPick: (id: string) => void;
  onCreate?: (name: string) => void;
  onCancel: () => void;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const [naming, setNaming] = useState(false);
  if (naming && onCreate) {
    return <ProjectNameForm title={p.createTitle} save={p.createSave} busy={busy} error={error} onSave={onCreate} onCancel={() => setNaming(false)} />;
  }
  const row = (testID: string, icon: IconName, name: string, on: boolean, onPress: () => void, detail?: string) => (
    <Pressable key={testID} testID={testID} accessibilityRole="button" accessibilityLabel={detail ? `${name}. ${detail}` : name}
      accessibilityState={{ selected: on, disabled: busy }} disabled={busy} onPress={onPress}
      style={({ pressed }) => [styles.pick, on && styles.picked, (pressed || busy) && styles.dim]}>
      <Icon name={icon} size={18} color={palette.accentText} />
      <View style={styles.pickText}>
        <Text style={styles.pickName} numberOfLines={2}>{name}</Text>
        {detail ? <Text style={styles.hint} numberOfLines={2}>{detail}</Text> : null}
      </View>
      {on ? <Icon name="check" size={16} color={palette.accentText} /> : null}
    </Pressable>
  );
  return (
    <View style={styles.form}>
      <Text accessibilityRole="header" style={styles.title}>{title}</Text>
      {hint ? <Text style={styles.hint}>{hint}</Text> : null}
      {options.map((o) => row(`pick-${o.id || 'none'}`, o.id ? icon : 'cross', o.name, o.id === selected, () => onPick(o.id), o.detail))}
      {empty && options.length === 0 ? <Text testID="pick-empty" style={styles.hint}>{empty}</Text> : null}
      {onCreate ? row('pick-none', 'cross', p.none, selected === '', () => onPick('')) : null}
      {onCreate ? row('pick-new', 'plus', p.create, false, () => setNaming(true)) : null}
      {error ? <Text testID="project-error" accessibilityLiveRegion="assertive" style={styles.error}>{error}</Text> : null}
      <Pressable testID="pick-cancel" accessibilityRole="button" onPress={onCancel} style={styles.cancel}>
        <Text style={styles.cancelText}>{p.cancel}</Text>
      </Pressable>
    </View>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  form: { gap: 10 },
  title: { fontSize: 18, fontWeight: '600', color: palette.text },
  hint: { color: palette.text2, fontSize: 13, lineHeight: 18 },
  input: { borderWidth: 1, borderRadius: 8, fontSize: 16 },
  error: { color: palette.danger },
  buttons: { flexDirection: 'row', flexWrap: 'wrap', gap: 10, justifyContent: 'flex-end' },
  button: { flexGrow: 1, minWidth: 120 },
  pick: { minHeight: minimumTarget(), flexDirection: 'row', alignItems: 'center', gap: 12, padding: 12, borderRadius: 11,
    borderWidth: 1, borderColor: palette.border, backgroundColor: palette.surface2 },
  picked: { backgroundColor: palette.accentTint, borderColor: palette.accentText },
  dim: { opacity: 0.65 },
  pickText: { flex: 1, gap: 2 },
  pickName: { fontSize: 15, fontWeight: '600' },
  cancel: { minHeight: minimumTarget(), alignItems: 'center', justifyContent: 'center' },
  cancelText: { color: palette.accentText, fontSize: 16 },
});
