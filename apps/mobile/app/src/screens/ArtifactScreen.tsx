// One page an agent made. The core gets it from the computer and serves it on this phone, with
// Ottiri's own bar around the sandboxed page (crates/artifact-view, ADR-0016). This view only
// shows that address: it hears no messages from the page.
import { Stack, useRouter } from 'expo-router';
import { useCallback, useEffect, useRef, useState } from 'react';
import { ActivityIndicator, Linking, StyleSheet, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { WebView } from 'react-native-webview';
import { useRing } from '../ring/context';
import { RingError } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import { openError, pageLoad } from '../ui/artifacts';
import { ThemedButton, ThemedText as Text } from '../ui/ThemedControls';

const a = strings.artifacts;

export function ArtifactScreen({ hostKey, artifact }: { hostKey: string; artifact: string }) {
  const { palette } = useAppearance();
  const { client, snapshot } = useRing();
  const { isLocked, locked } = useAppLock();
  const insets = useSafeAreaInsets();
  const host = snapshot.hosts.find((h) => h.member.signKey === hostKey);
  const [page, setPage] = useState<{ url: string } | { error: string } | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const [far, setFar] = useState<{ words: string; part: number | null } | null>(null);
  const router = useRouter();
  const attempt = useRef(0);
  const place = useRef(host);
  place.current = host;

  const open = useCallback(async () => {
    const mine = ++attempt.current;
    setPage(null);
    try {
      const url = await client.openArtifact(hostKey, artifact);
      if (mine === attempt.current) setPage({ url });
    } catch (e) {
      if (mine === attempt.current) {
        setPage({ error: e instanceof RingError ? openError(e.failure, place.current) : a.failed(String(e)) });
      }
    }
  }, [client, hostKey, artifact]);
  // An address works once, so a page the system threw away is opened again. Nothing is asked
  // under the App lock.
  const waits = page === null && !locked;
  const opening = useRef(false);
  useEffect(() => {
    if (!waits || opening.current) return;
    opening.current = true;
    void open().finally(() => { opening.current = false; });
  }, [waits, open]);
  // Leaving the screen, also with Cancel, stops what is still on its way: the page itself, or a
  // new version that its Reload gets.
  useEffect(() => () => {
    attempt.current++;
    client.stopArtifact(hostKey, artifact);
  }, [client, hostKey, artifact]);
  const loading = page === null;
  useEffect(() => {
    if (!loading) return;
    const timer = setInterval(() => {
      setFar(client.artifactProgress(hostKey, artifact, place.current?.member.name ?? ''));
    }, 300);
    return () => { clearInterval(timer); setFar(null); };
  }, [loading, client, hostKey, artifact]);

  return (
    <View style={[styles.screen, { backgroundColor: palette.bg, paddingBottom: insets.bottom }]}>
      <Stack.Screen options={{ title: a.one }} />
      {note ? <Text testID="artifact-note" accessibilityLiveRegion="polite" style={{ padding: 12, color: palette.danger }}>{note}</Text> : null}
      {page === null ? (
        <View style={styles.middle}>
          {far?.part == null ? <ActivityIndicator color={palette.accent} /> : (
            <View
              testID="artifact-progress"
              accessibilityRole="progressbar"
              accessibilityValue={{ min: 0, max: 100, now: Math.round(far.part * 100) }}
              style={[styles.track, { backgroundColor: palette.border }]}
            >
              <View style={{ height: 6, width: `${far.part * 100}%`, backgroundColor: palette.accent }} />
            </View>
          )}
          <Text style={{ color: palette.text2 }}>{a.loading}</Text>
          <Text testID="artifact-far" style={{ color: palette.text2, fontVariant: ['tabular-nums'] }}>{far?.words ?? ' '}</Text>
          <ThemedButton testID="artifact-cancel" title={a.cancel} onPress={() => router.back()} />
        </View>
      ) : 'error' in page ? (
        <View style={styles.middle}>
          <Text testID="artifact-error" style={styles.text}>{page.error}</Text>
          <ThemedButton testID="artifact-retry" title={a.retry} onPress={() => setPage(null)} />
        </View>
      ) : (
        <WebView
          key={page.url}
          testID="artifact-webview"
          source={{ uri: page.url }}
          originWhitelist={['*']}
          onShouldStartLoadWithRequest={(req) => {
            const what = pageLoad(page.url, req);
            if (what === 'browser' && !isLocked()) {
              Linking.openURL(req.url).then(() => setNote(null), () => setNote(a.linkFailed));
            }
            return what === 'load';
          }}
          onContentProcessDidTerminate={() => setPage(null)}
          onRenderProcessGone={() => setPage(null)}
          setSupportMultipleWindows={false}
          javaScriptCanOpenWindowsAutomatically={false}
          allowFileAccess={false}
          allowFileAccessFromFileURLs={false}
          allowUniversalAccessFromFileURLs={false}
          incognito
          cacheEnabled={false}
          thirdPartyCookiesEnabled={false}
          setBuiltInZoomControls={false}
          style={{ flex: 1, backgroundColor: palette.bg }}
        />
      )}
    </View>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1 },
  middle: { flex: 1, alignItems: 'center', justifyContent: 'center', gap: 16, padding: 24 },
  track: { width: '80%', maxWidth: 320, height: 6, borderRadius: 3, overflow: 'hidden' },
  text: { textAlign: 'center', fontSize: 16 },
});
