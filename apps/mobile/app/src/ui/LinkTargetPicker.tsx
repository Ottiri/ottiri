// The picker of a Link's target: agent Terminals by Host, the holder's own
// Host first, searchable. Terminals on another Host are listed but disabled (Links between
// Hosts come later); so are offline ones, ones on an older Ottiri, and, when adding, ones the
// holder already has a Link to. Picking one only chooses: the change is confirmed afterwards.
import { useState } from 'react';
import { Modal, Pressable, ScrollView, StyleSheet, View } from 'react-native';
import type { Host, Snapshot, Terminal } from '../ring/types';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { disabledNote, linkCandidates, type Candidate } from './access';
import { agentAndRole, projectLabel } from './terminalName';
import { ThemedText as Text, ThemedTextInput as TextInput } from './ThemedControls';

export function LinkTargetPicker({
  visible,
  mode,
  holderHost,
  holder,
  snapshot,
  onPick,
  onClose,
}: {
  visible: boolean;
  mode: 'add' | 'grant';
  holderHost: Host;
  holder: Terminal;
  snapshot: Snapshot;
  onPick: (c: Candidate) => void;
  onClose: () => void;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const [query, setQuery] = useState('');
  const groups = linkCandidates(holderHost, holder, snapshot, mode, query);
  const p = strings.access.picker;
  return (
    <Modal visible={visible} animationType="slide" transparent onRequestClose={onClose}>
      <View style={styles.scrim}>
        <View testID="link-picker" style={styles.sheet}>
          <Text accessibilityRole="header" style={styles.title}>
            {mode === 'add' ? p.title.add : p.title.grant}
          </Text>
          <TextInput
            testID="link-picker-search"
            value={query}
            onChangeText={setQuery}
            placeholder={p.search}
            accessibilityLabel={p.search}
            autoCorrect={false}
            autoCapitalize="none"
            style={styles.search}
          />
          <ScrollView style={styles.list} keyboardShouldPersistTaps="handled">
            {groups.length === 0 ? (
              <Text testID="link-picker-empty" style={styles.muted}>
                {p.empty}
              </Text>
            ) : null}
            {groups.map((g) => (
              <View key={g.hostKey} style={styles.group}>
                <Text accessibilityRole="header" style={styles.heading}>
                  {p.hostHeading(g.hostName)}
                </Text>
                {g.rows.map((c) => {
                  const note = c.disabled ? disabledNote(c.disabled) : null;
                  return (
                    <Pressable
                      key={`${c.hostKey}/${c.terminal.id}`}
                      testID={`link-picker-row-${c.terminal.id}`}
                      accessibilityRole="button"
                      accessibilityState={{ disabled: !!c.disabled }}
                      accessibilityHint={note ?? undefined}
                      disabled={!!c.disabled}
                      onPress={() => onPick(c)}
                      style={({ pressed }) => [styles.row, c.disabled ? styles.disabled : null, pressed ? styles.pressed : null]}
                    >
                      <Text style={styles.name} numberOfLines={1} ellipsizeMode="tail">
                        {c.name}
                      </Text>
                      <Text style={styles.small} numberOfLines={1} ellipsizeMode="tail">
                        {agentAndRole(c.terminal)} · {projectLabel(c.terminal)}
                      </Text>
                      {c.existing ? <Text style={styles.mark}>{p.existing}</Text> : null}
                      {note ? (
                        <Text testID={`link-picker-note-${c.terminal.id}`} style={styles.small}>
                          {note}
                        </Text>
                      ) : null}
                    </Pressable>
                  );
                })}
              </View>
            ))}
          </ScrollView>
          <Pressable testID="link-picker-cancel" accessibilityRole="button" onPress={onClose} style={styles.cancel}>
            <Text style={styles.link}>{strings.biometric.cancel}</Text>
          </Pressable>
        </View>
      </View>
    </Modal>
  );
}

const stylesFor = (palette: Palette) =>
  StyleSheet.create({
    scrim: { flex: 1, justifyContent: 'flex-end', backgroundColor: palette.scrim },
    sheet: { maxHeight: '85%', backgroundColor: palette.surface, borderTopLeftRadius: 16, borderTopRightRadius: 16, padding: 16, gap: 8 },
    title: { color: palette.text, fontSize: 17, fontWeight: '600' },
    search: { borderWidth: StyleSheet.hairlineWidth, borderColor: palette.border, borderRadius: 8, paddingHorizontal: 10, minHeight: 44, color: palette.text },
    list: { flexGrow: 0 },
    group: { gap: 2, marginTop: 8 },
    heading: { color: palette.text2, fontSize: 13, fontWeight: '600' },
    row: { paddingVertical: 10, gap: 2, minHeight: 48 },
    disabled: { opacity: 0.5 },
    pressed: { opacity: 0.6 },
    name: { color: palette.text, fontSize: 15 },
    small: { color: palette.text2, fontSize: 13 },
    mark: { color: palette.access, fontSize: 12, fontWeight: '600' },
    muted: { color: palette.text2, fontSize: 14, paddingVertical: 12 },
    cancel: { minHeight: 48, alignItems: 'center', justifyContent: 'center' },
    link: { color: palette.accent, fontSize: 16 },
  });
