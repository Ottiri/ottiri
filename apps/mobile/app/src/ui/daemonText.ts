import type { RingFailure } from '../ring/types';
import { strings } from '../strings';

const d = strings.daemonErrors;

/** Codes whose message is not for the screen (a file error, a Desktop-only state). */
const CODE_TEXT: Record<string, string> = {
  save_failed: d.saveFailed,
  busy: d.busy,
  reply_lost: d.replyLost,
  shutting_down: d.shuttingDown,
};

/**
 * What the screen says for a computer's refusal: the text of its code when it has one, else
 * its English message (the code itself is never shown).
 */
export function daemonText(f: Extract<RingFailure, { kind: 'daemon' }>): string {
  return (f.code && CODE_TEXT[f.code]) || f.message;
}
