// An agent's pending access request in its Chat View, where the Permission
// Prompt card sits. Deliberately NOT a Permission Prompt: no prompt styling, no option
// buttons, nothing given from here. Its one action opens the Agent access screen, where each
// request is given (after a fresh confirmation of that exact change) or declined.
import { useRouter } from 'expo-router';
import { Pressable, StyleSheet, View } from 'react-native';
import type { Host, Snapshot, Terminal } from '../ring/types';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { requestView } from './access';
import { relativeTime } from './inbox';
import { accessRoute } from './routes';
import { terminalName } from './terminalName';
import { ThemedText as Text } from './ThemedControls';

export function AccessRequestCard({
  hostKey,
  host,
  terminal: t,
  snapshot,
}: {
  hostKey: string;
  host: Host;
  terminal: Terminal;
  snapshot: Snapshot;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const router = useRouter();
  const requests = t.rights?.requests ?? [];
  if (requests.length === 0 || !host.features?.rights) {
    return null;
  }
  // The newest request first; the screen lists every one.
  const newest = [...requests].sort((x, y) => y.atMs - x.atMs)[0];
  const v = requestView(newest, host, t, snapshot, (ms) => relativeTime(ms, Date.now()));
  return (
    <View testID="access-request-card" style={styles.card} accessibilityLiveRegion="polite">
      <Text testID="access-request-card-title" accessibilityRole="header" style={styles.title}>
        {strings.chat.requestCard.title(terminalName(t))}
      </Text>
      <Text testID="access-request-card-right" style={styles.body}>
        {v.title}
      </Text>
      {requests.length > 1 ? (
        <Text testID="access-request-card-count" style={styles.small}>
          {strings.access.mark.asks(requests.length)}
        </Text>
      ) : null}
      <Pressable
        testID="access-request-card-open"
        accessibilityRole="button"
        onPress={() => router.push(accessRoute(hostKey, t.id) as never)}
        style={styles.open}
      >
        <Text style={styles.link}>{strings.chat.requestCard.open}</Text>
      </Pressable>
    </View>
  );
}

const stylesFor = (palette: Palette) =>
  StyleSheet.create({
    card: {
      marginHorizontal: 12,
      marginVertical: 6,
      padding: 12,
      gap: 4,
      borderRadius: 10,
      borderWidth: StyleSheet.hairlineWidth,
      borderColor: palette.access,
      backgroundColor: palette.surface,
    },
    title: { color: palette.text, fontSize: 15, fontWeight: '600' },
    body: { color: palette.text2, fontSize: 14 },
    small: { color: palette.text2, fontSize: 13 },
    open: { minHeight: 44, justifyContent: 'center' },
    link: { color: palette.access, fontSize: 15, fontWeight: '600' },
  });
