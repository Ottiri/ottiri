// What stands above the sessions in every view: no screen lock, the connection, no access to
// the Relay, the daily limit. And why there are no sessions.
import { useRouter } from 'expo-router';
import { StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { linkBanner } from './hostStatus';
import { inboxEmpty } from './inbox';
import { quotaBanner } from './ringAccess';
import { ThemedButton, ThemedText as Text } from './ThemedControls';
import { useHostedHold } from './useHostedHold';

export function OverviewNotices() {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { snapshot, status } = useRing();
  const { noScreenLock } = useAppLock();
  // No access known to cover the Ring: on hold before the Relay refuses.
  const hold = useHostedHold(snapshot);
  const connection = linkBanner(snapshot.link, hold);
  const relay = status.kind === 'paired' ? status.ring.relayUrl : null;
  const banner = connection && snapshot.link.kind !== 'connected' && relay ? `${connection} · ${relay}` : connection;
  const quota = quotaBanner(snapshot, Date.now());
  if (!noScreenLock && !banner && !quota) return null;
  return (
    <View style={styles.notices}>
      {noScreenLock ? <Text testID="no-screen-lock-banner" style={styles.banner}>{strings.appLock.noScreenLockBanner}</Text> : null}
      {banner ? <Text testID="link-banner" style={styles.banner}>{banner}</Text> : null}
      {quota ? <Text testID="quota-banner" style={styles.banner}>{quota}</Text> : null}
    </View>
  );
}

/** Why there is no session to show, from the computers that can answer; the others are named. */
export function EmptyNotice() {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { snapshot } = useRing();
  const { isLocked } = useAppLock();
  const router = useRouter();
  const e = inboxEmpty(snapshot);
  const i = strings.inbox;
  // The banner says that the Ring has no access: nothing is on its way.
  if (e.kind === 'waiting-hosts' && snapshot.link.kind === 'connected' && snapshot.link.limited) return null;
  const text = e.kind === 'waiting-relay' ? i.waitingRelay : e.kind === 'no-hosts' ? i.noHosts
    : e.kind === 'waiting-hosts' ? i.waitingHosts : e.kind === 'no-agents' ? i.noAgents
    : e.kind === 'none-usable' ? i.noneUsable : i.noneConnected;
  const offline = 'offline' in e && e.offline.length > 0 ? e.offline : null;
  // Named in the main line already when none of them can be used.
  const unusable = 'unusable' in e && e.unusable.length > 0 && e.kind !== 'none-usable' ? e.unusable : null;
  return (
    <View style={styles.empty}>
      <Text testID="inbox-empty" style={styles.muted}>{text}</Text>
      {offline ? <Text testID="inbox-empty-offline" style={styles.muted}>{i.offlineHosts(offline.join(', '))}</Text> : null}
      {unusable ? <Text testID="inbox-empty-unusable" style={styles.muted}>{i.unusableHosts(unusable.join(', '))}</Text> : null}
      {e.kind === 'no-hosts' ? (
        <ThemedButton testID="inbox-add-machine" title={i.addMachine} variant="secondary"
          onPress={() => { if (!isLocked()) router.push('/add-machine'); }} />
      ) : null}
    </View>
  );
}

/** The search or the chosen Project hides every session. */
export function NoMatches() {
  const { palette } = useAppearance();
  return <Text testID="inbox-no-matches" style={{ color: palette.text2, padding: 17, fontSize: 14 }}
    accessibilityLiveRegion="polite">{strings.inbox.noMatches}</Text>;
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  notices: { gap: 8, paddingHorizontal: 14, paddingTop: 12 },
  banner: { backgroundColor: palette.notice, borderColor: palette.noticeBorder, borderWidth: 1, color: palette.noticeText,
    paddingVertical: 9, paddingHorizontal: 11, borderRadius: 9, fontSize: 13, lineHeight: 19 },
  empty: { gap: 10, padding: 17 },
  muted: { color: palette.text2, fontSize: 14, lineHeight: 21 },
});
