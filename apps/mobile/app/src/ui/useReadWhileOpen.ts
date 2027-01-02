import { useFocusEffect, useNavigation } from 'expo-router';
import { useCallback, useEffect, useState } from 'react';
import { AppState } from 'react-native';
import { useRing } from '../ring/context';
import type { Terminal } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';

/** Local only, including offline viewing. Core compares the exact observed completion. */
export function useReadWhileOpen(hostKey: string, id: string, t: Terminal | null | undefined): void {
  const { client } = useRing();
  const { locked, isLocked } = useAppLock();
  const navigation = useNavigation();
  const [active, setActive] = useState(AppState.currentState === 'active');
  useEffect(() => {
    const sub = AppState.addEventListener('change', (s) => setActive(s === 'active'));
    return () => sub.remove();
  }, []);
  const unread = !!t?.unread && t.agentStatus === 'finished';
  const at = t?.statusAtMs ?? 0;
  const completionId = t?.completionAttention?.completionId;
  // The Host says what there is to see, and tells the other devices.
  const unseen = (t?.notices ?? []).filter((n) => !n.seen).map((n) => n.id).join(' ');
  useFocusEffect(useCallback(() => {
    if (locked || !active || isLocked() || AppState.currentState !== 'active' || !navigation.isFocused()) {
      return;
    }
    if (unread) {
      client.markRead(hostKey, id, at, completionId);
    }
    for (const notice of unseen.split(' ').filter(Boolean)) {
      client.noticeSeen(hostKey, id, notice, false);
    }
  }, [client, hostKey, id, unread, unseen, at, completionId, locked, active, isLocked, navigation]));
}
