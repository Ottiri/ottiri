// The pages an agent made in one session, the newest change first (CONTEXT.md, Artifact).
import { Stack, useRouter } from 'expo-router';
import { useState } from 'react';
import { Pressable, ScrollView, StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import { RingError, type Artifact } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { relativeTime } from '../ui/inbox';
import { artifactRoute } from '../ui/routes';
import { reason } from '../ui/terminalActionRules';
import { minimumTarget, ThemedButton, ThemedText as Text } from '../ui/ThemedControls';
import { useNow } from '../ui/useNow';
import { usePull } from '../ui/usePull';

const a = strings.artifacts;

export function ArtifactsScreen({ hostKey, id }: { hostKey: string; id: string }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { client, snapshot } = useRing();
  const { isLocked } = useAppLock();
  const router = useRouter();
  const now = useNow();
  const { refreshControl } = usePull();
  const [error, setError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);
  const host = snapshot.hosts.find((h) => h.member.signKey === hostKey);
  const list = host?.terminals.find((t) => t.id === id)?.artifacts ?? [];
  const remove = async (one: Artifact) => {
    if (isLocked()) return;
    setDeleting(one.id);
    setError(null);
    try {
      await client.deleteArtifact(hostKey, one.id);
    } catch (e) {
      setError(a.deleteFailed(e instanceof RingError ? reason(e.failure) : String(e)));
    } finally {
      setDeleting(null);
    }
  };
  return (
    <ScrollView testID="artifacts" style={styles.screen} contentContainerStyle={styles.content} refreshControl={refreshControl}>
      <Stack.Screen options={{ title: a.title }} />
      {error ? <Text testID="artifacts-error" accessibilityLiveRegion="polite" style={styles.error}>{error}</Text> : null}
      {list.map((one) => (
        <View key={one.id} style={styles.row}>
          <Pressable
            testID={`artifact-${one.id}`}
            accessibilityRole="button"
            accessibilityLabel={`${a.open(one.title)}, ${relativeTime(one.changedAtMs, now)}`}
            onPress={() => router.push(artifactRoute(hostKey, id, one.id) as never)}
            style={styles.open}
          >
            <Text numberOfLines={2} style={styles.title}>{one.title}</Text>
            <Text style={styles.muted}>{relativeTime(one.changedAtMs, now)}</Text>
          </Pressable>
          <ThemedButton
            testID={`artifact-delete-${one.id}`}
            title={a.delete}
            variant="secondary"
            accessibilityLabel={a.deleteOne(one.title)}
            disabled={deleting === one.id}
            onPress={() => void remove(one)}
          />
        </View>
      ))}
      <Text style={styles.muted}>{list.length ? a.kept : a.empty}</Text>
    </ScrollView>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  screen: { flex: 1, backgroundColor: palette.bg },
  content: { padding: 16, gap: 12 },
  row: { flexDirection: 'row', alignItems: 'center', gap: 12, padding: 12, borderRadius: 12, backgroundColor: palette.surface },
  open: { flex: 1, minHeight: minimumTarget(), justifyContent: 'center', gap: 2 },
  title: { fontSize: 16, fontWeight: '600' },
  muted: { color: palette.text2, fontSize: 13 },
  error: { color: palette.danger },
});
