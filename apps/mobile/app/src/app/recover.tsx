import { ThemedText as Text, ThemedButton as Button } from '../ui/ThemedControls';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { useRouter } from 'expo-router';
import { useState } from 'react';
import { StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import { strings } from '../strings';

/** The keys cannot be unwrapped any more: reset this phone, then pair again. */
export default function Recover() {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { client, refresh } = useRing();
  const router = useRouter();
  const [busy, setBusy] = useState(false);
  const reset = async () => {
    setBusy(true);
    try {
      await client.forget();
    } finally {
      setBusy(false);
      refresh();
      router.replace('/pair');
    }
  };
  return (
    <View style={styles.root}>
      <Text style={styles.body}>{strings.recover.body}</Text>
      <Button title={strings.recover.reset} onPress={reset} disabled={busy} />
    </View>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  root: { flex: 1, padding: 24, gap: 16 },
  body: { fontSize: 16 },
});
