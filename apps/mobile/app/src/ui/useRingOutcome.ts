import { useEffect, useState } from 'react';
import type { OpOutcome, RingClient, Snapshot } from '../ring/types';

/**
 * A settled pending Ring change, shown once: taken from the snapshot and dismissed in the core
 * at once, so it is never shown again by another screen or after a restart.
 */
export function useRingOutcome(snapshot: Snapshot, client: RingClient): OpOutcome | null {
  const [shown, setShown] = useState<OpOutcome | null>(null);
  const outcome = snapshot.outcome;
  useEffect(() => {
    if (outcome) {
      setShown(outcome);
      client.dismissOutcome();
    }
  }, [outcome, client]);
  return shown;
}
