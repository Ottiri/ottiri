import { ThemedText as Text } from './ThemedControls';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { StyleSheet, View } from 'react-native';
import type { Host, Link } from '../ring/types';
import { hostNotice } from './hostStatus';
import { StatusMark } from './StatusMark';

/**
 * At the top of a Terminal's views and in the Inbox's Computers section: why the Host cannot
 * be used now and, when it needs an update, what to update. No button: the phone never
 * updates ottiri. Renders nothing while the Host's session is Ready.
 */
export function HostNotice({ host, link, testID = 'host-notice' }: { host: Host; link?: Link; testID?: string }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const n = hostNotice(host, link);
  if (!n) {
    return null;
  }
  return (
    <View testID={testID} style={styles.root} accessible>
      <View style={styles.head}>
        <StatusMark tone={n.tone} color={palette.noticeText} testID={`${testID}-connecting`} />
        <Text testID={`${testID}-title`} style={[styles.title, styles.shrink]}>
          {n.title}
        </Text>
      </View>
      {n.detail ? (
        <Text testID={`${testID}-detail`} style={styles.detail}>
          {n.detail}
        </Text>
      ) : null}
      {n.version ? (
        <Text testID={`${testID}-version`} style={styles.version}>
          {n.version}
        </Text>
      ) : null}
    </View>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  root: { paddingHorizontal: 16, paddingVertical: 10, gap: 4, backgroundColor: palette.notice },
  head: { flexDirection: 'row', alignItems: 'center', gap: 6 },
  shrink: { flexShrink: 1 },
  title: { color: palette.noticeText, fontWeight: '600' },
  detail: { color: palette.noticeText },
  version: { color: palette.noticeText, fontSize: 12 },
});
