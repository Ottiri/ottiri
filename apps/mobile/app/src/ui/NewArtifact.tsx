// Says in a session that its agent made or changed an Artifact. Title and id come from the Host,
// so it does not matter what the agent wrote. Opening or dismissing it counts on every device.
import { useRouter } from 'expo-router';
import { useState } from 'react';
import { Pressable, StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import { RingError, type Artifact } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { newestUnseen } from './artifacts';
import { artifactRoute } from './routes';
import { reason } from './terminalActionRules';
import { minimumTarget, ThemedButton, ThemedText as Text } from './ThemedControls';

const a = strings.artifacts;

export function NewArtifact({ hostKey, id, list }: { hostKey: string; id: string; list: Artifact[] | undefined }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { client } = useRing();
  const { isLocked } = useAppLock();
  const router = useRouter();
  const [error, setError] = useState<{ of: string; text: string } | null>(null);
  const found = newestUnseen(list);
  if (!found) return null;
  const { one, more } = found;
  const of = `${one.id}/${one.version}`;
  const dismiss = async () => {
    if (isLocked()) return;
    setError(null);
    try {
      await client.dismissArtifact(hostKey, one.id, one.version);
    } catch (e) {
      setError({ of, text: a.dismissFailed(e instanceof RingError ? reason(e.failure) : String(e)) });
    }
  };
  return (
    <View testID="new-artifact" style={styles.bar}>
      <View style={styles.row}>
        <Text numberOfLines={1} style={styles.title}>{one.title}</Text>
        {more ? <Text style={styles.muted}>{a.more(more)}</Text> : null}
        <ThemedButton
          testID="new-artifact-open"
          title={a.openNew}
          accessibilityLabel={a.open(one.title)}
          onPress={() => { if (!isLocked()) router.push(artifactRoute(hostKey, id, one.id) as never); }}
        />
        <Pressable testID="new-artifact-dismiss" accessibilityRole="button" accessibilityLabel={a.dismiss(one.title)}
          onPress={() => void dismiss()} style={styles.dismiss}>
          <Text style={styles.cross}>✕</Text>
        </Pressable>
      </View>
      {error?.of === of ? <Text accessibilityLiveRegion="polite" style={styles.error}>{error.text}</Text> : null}
    </View>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  bar: { paddingLeft: 16, paddingRight: 4, paddingVertical: 4, backgroundColor: palette.surface },
  row: { flexDirection: 'row', alignItems: 'center', gap: 8 },
  title: { flex: 1, fontSize: 15, fontWeight: '600' },
  muted: { color: palette.text2, fontSize: 13 },
  dismiss: { minWidth: minimumTarget(), minHeight: minimumTarget(), alignItems: 'center', justifyContent: 'center' },
  cross: { color: palette.text2, fontSize: 16 },
  error: { color: palette.danger, paddingBottom: 6 },
});
