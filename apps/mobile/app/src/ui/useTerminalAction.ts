import { useNavigation } from 'expo-router';
import { useEffect, useRef } from 'react';
import { AppState } from 'react-native';
import { useRing } from '../ring/context';
import { useAppLock } from '../security/AppLockProvider';

/** Capture the rendered observation, then validate its route/session at the actual action. Typing
 *  also waits for a computer that is away (`typing`), or that is just back (`keeping`). */
export function useTerminalAction(hostKey: string, id: string) {
  const { client, snapshot } = useRing();
  const { isLocked } = useAppLock();
  const navigation = useNavigation();
  const host = snapshot.hosts.find((h) => h.member.signKey === hostKey);
  const terminal = host?.terminals.find((t) => t.id === id);
  const epoch = host?.sessionEpoch;
  const completionId = host?.features?.completionAttention ? terminal?.completionAttention?.completionId : undefined;
  const ringId = snapshot.ringId;
  const identity = `${ringId}/${hostKey}/${id}/${epoch}`;
  const currentIdentity = useRef(identity);
  currentIdentity.current = identity;
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  return (when?: 'typing' | 'keeping') => {
    if ((!when && currentIdentity.current !== identity) || !mounted.current || isLocked() || AppState.currentState !== 'active' || !navigation.isFocused()) return undefined;
    const now = client.snapshot();
    if (now.ringId !== ringId) return undefined;
    const current = now.hosts.find((h) => h.member.signKey === hostKey);
    const t = current?.terminals.find((t) => t.id === id);
    if (!current || current.member.role !== 'daemon' || epoch === undefined || !t || t.exitCode !== undefined) return undefined;
    if (when === 'keeping' || (when && current.session.kind !== 'ready')) return { sessionEpoch: epoch, handledCompletionId: undefined };
    if (currentIdentity.current !== identity || current.session.kind !== 'ready' || current.stale || current.sessionEpoch !== epoch) return undefined;
    return { sessionEpoch: epoch, handledCompletionId: current.features?.completionAttention ? completionId : undefined };
  };
}

/** Dedup pending/accepted observations. A failed attempt permits a later genuine insertion,
 * never an automatic retry or a foreground/reconnect flush. */
export function useAcknowledgeInsertion(hostKey: string, id: string) {
  const { client } = useRing();
  const action = useTerminalAction(hostKey, id);
  const sent = useRef<{ key: string } | null>(null);
  return () => {
    const observation = action();
    if (!observation?.handledCompletionId) return;
    const key = `${hostKey}/${id}/${observation.sessionEpoch}/${observation.handledCompletionId}`;
    if (sent.current?.key === key) return;
    const attempt = { key };
    sent.current = attempt;
    const failed = () => {
      // An older failure must not undo a newer token's pending/accepted deduplication.
      if (sent.current === attempt) sent.current = null;
    };
    try {
      void client.acknowledgeInput(hostKey, id, observation.handledCompletionId, observation.sessionEpoch).catch(failed);
    } catch { failed(); /* Attention never blocks typing or changes draft delivery. */ }
  };
}
