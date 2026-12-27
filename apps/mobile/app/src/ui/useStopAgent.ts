// The Stop button of the Chat View: it ends the turn the agent works on. The computer
// checks that this turn still runs, so a late press does nothing. The button stays, off, until
// the status changes; when it does not, it says so and can be pressed again.
import { useEffect, useRef, useState } from 'react';
import { useRing } from '../ring/context';
import { RingError, type Host, type Terminal } from '../ring/types';
import { strings } from '../strings';
import { useTerminalAction } from './useTerminalAction';

/** A Stop that changed nothing can be pressed again after this long. */
export const STOP_WAIT_MS = 5000;

export interface StopAgent {
  /** A Stop is under way. */
  stopping: boolean;
  /** Why the last one did nothing. */
  note?: string;
  onPress: () => void;
}

interface Asked {
  turn: string;
  stopping: boolean;
  note?: string;
}

/** The Stop of Terminal `id`; undefined while there is nothing to stop. */
export function useStopAgent(hostKey: string, id: string, host: Host | undefined, t: Terminal | null | undefined): StopAgent | undefined {
  const { client } = useRing();
  const action = useTerminalAction(hostKey, id);
  const [asked, setAsked] = useState<Asked | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const at = t?.statusAtMs;
  const works = !!host?.features?.stop && t?.agentStatus === 'working' && !t.background && !t.prompt && at !== undefined;
  const turn = works ? `${hostKey}/${id}/${at}` : null;
  useEffect(() => () => clearTimeout(timer.current), [turn]);
  if (turn === null || at === undefined) {
    return undefined;
  }
  const mine = asked?.turn === turn ? asked : null;
  const onPress = () => {
    const seen = mine?.stopping ? undefined : action();
    if (!seen) {
      return;
    }
    // Only this press may end its own wait: an answer can come after the next press.
    const press: Asked = { turn, stopping: true };
    const failed = (note: string) => setAsked((a) => (a === press ? { turn, stopping: false, note } : a));
    setAsked(press);
    clearTimeout(timer.current);
    timer.current = setTimeout(() => failed(strings.chat.stop.stillWorks), STOP_WAIT_MS);
    client.stopAgent(hostKey, id, at, seen.sessionEpoch).then(
      (r) => {
        // That the turn is over is what the next status says too.
        if (r === 'not-now') {
          failed(strings.chat.stop.notNow);
        }
      },
      // An unknown outcome waits for the status.
      (e: unknown) => {
        if (!(e instanceof RingError && e.failure.kind === 'indeterminate')) {
          failed(strings.chat.stop.failed);
        }
      },
    );
  };
  return { stopping: !!mine?.stopping, note: mine?.note, onPress };
}
