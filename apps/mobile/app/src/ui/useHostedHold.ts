// Whether the Ring is on hold on the Hosted Relay right now (`hostedHold`),
// kept current without a new snapshot: re-evaluated just after the covering Hosted token
// expires and whenever the app comes to the foreground.
import { useEffect, useReducer } from 'react';
import { AppState } from 'react-native';
import type { Snapshot } from '../ring/types';
import { holdChangesAt, hostedHold } from './ringAccess';

/** Past the expiry instant, so the re-evaluation sees it. */
const AFTER_MS = 500;
/** The longest single wait (timers far ahead are re-armed). */
const MAX_WAIT_MS = 3600_000;

export function useHostedHold(snapshot: Snapshot): boolean {
  const [tick, bump] = useReducer((n: number) => n + 1, 0);
  const hold = hostedHold(snapshot, Date.now());

  useEffect(() => {
    const now = Date.now();
    // The expiry passed between the render and this effect: render again now.
    if (hostedHold(snapshot, now) !== hold) {
      bump();
      return;
    }
    const at = holdChangesAt(snapshot, now);
    if (at === null) {
      return;
    }
    const t = setTimeout(bump, Math.min(at + AFTER_MS - now, MAX_WAIT_MS));
    return () => clearTimeout(t);
  }, [snapshot, tick, hold]);

  useEffect(() => {
    const sub = AppState.addEventListener('change', (s) => {
      if (s === 'active') {
        bump();
      }
    });
    return () => sub.remove();
  }, []);

  return hold;
}
