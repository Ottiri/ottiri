import { useNavigation, useRouter } from 'expo-router';
import { AppState, Keyboard } from 'react-native';
import { useRing } from '../ring/context';
import { useAppLock } from '../security/AppLockProvider';
import { accessAvailability } from './access';
import type { InboxRow } from './inbox';
import { accessRoute, chatRoute } from './routes';

/** Opens a session, or its Agent access; the same from the Inbox, the Board and the Terminals. */
export function useOpenSession() {
  const { client, snapshot } = useRing();
  const { isLocked } = useAppLock();
  const navigation = useNavigation();
  const router = useRouter();
  const canReviewAccess = (row: InboxRow) => !row.stale && row.group === 'asks-access' &&
    accessAvailability(snapshot.hosts.find((h) => h.member.signKey === row.hostKey), row.terminal) === 'enabled';
  const open = (row: InboxRow, destination: 'conversation' | 'access') => {
    if (isLocked() || AppState.currentState !== 'active' || !navigation.isFocused()) return;
    Keyboard.dismiss();
    if (destination === 'access') {
      if (canReviewAccess(row)) router.push(accessRoute(row.hostKey, row.terminal.id));
      return;
    }
    client.markRead(row.hostKey, row.terminal.id, row.terminal.statusAtMs ?? 0, row.terminal.completionAttention?.completionId);
    router.push(chatRoute(row.hostKey, row.terminal.id));
  };
  return { open, canReviewAccess };
}
