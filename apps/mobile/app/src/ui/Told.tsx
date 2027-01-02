// What the user is told about an open session: each thing that its agent needs, until that is done, and
// how the work ended or why it has not. What the header says already is not said again.
import { StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import type { Notice, Terminal } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { neededOf } from './inbox';
import { ThemedButton, ThemedText as Text } from './ThemedControls';

const SAID = ['stopped', 'no-news', 'still-going'];

export function Told({ hostKey, terminal: t }: { hostKey: string; terminal: Terminal }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { client } = useRing();
  const { isLocked } = useAppLock();
  const ownWords = client.pushState().agentWords !== false;
  const over = (n: Notice) => n.kind === 'finished' && (n.gap || (ownWords && n.below.length > 0));
  const last = t.notices?.filter((n) => SAID.includes(n.kind) || over(n)).pop();
  const shown = [...neededOf(t), ...(last ? [last] : [])];
  if (shown.length === 0) return null;
  const done = (n: Notice) => {
    if (!isLocked()) client.noticeSeen(hostKey, t.id, n.id, true);
  };
  return (
    <View testID="told" accessibilityLiveRegion="polite">
      {shown.map((n) => {
        const below = n.kind === 'finished' && !ownWords ? [] : n.below;
        // The header says already that it needs the user, stopped or finished.
        const known = below.length > 0 && (n.kind === 'needed' || n.kind === 'stopped' || (n.kind === 'finished' && !n.gap));
        return (
          <View key={n.id} style={styles.bar}>
            <View style={styles.words}>
              {known ? null : <Text style={styles.title}>{n.title}</Text>}
              {below.map((line, i) => <Text key={i} style={[styles.line, known ? styles.only : null]}>{line}</Text>)}
            </View>
            {n.kind === 'needed' ? <ThemedButton testID="told-done" title={strings.told.done} onPress={() => done(n)} /> : null}
          </View>
        );
      })}
    </View>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  bar: { flexDirection: 'row', alignItems: 'center', gap: 12, paddingHorizontal: 16, paddingVertical: 8, backgroundColor: palette.surface,
    borderBottomWidth: StyleSheet.hairlineWidth, borderBottomColor: palette.border },
  words: { flex: 1, gap: 2 },
  title: { fontSize: 14, fontWeight: '600' },
  line: { fontSize: 14, lineHeight: 19, color: palette.text2 },
  only: { color: palette.text },
});
