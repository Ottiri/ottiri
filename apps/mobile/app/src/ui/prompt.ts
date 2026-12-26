// What the Chat View's prompt card shows for an agent Terminal: buttons for a
// Permission Prompt the computer read, its text when it cannot be answered from here, or a
// note that the agent is waiting. Pure, so the table is testable.
import type { Host, Terminal } from '../ring/types';
import { terminalViewAvailable } from './routes';

export type PromptCardModel =
  /** One button per option; an answer names `id`. */
  | { kind: 'buttons'; id: number; text: string; options: string[] }
  /**
   * The prompt's text without buttons: `unrecognised`, the computer could not read options
   * it could answer safely (or this Ottiri cannot take answers); `offline`, the Host is not
   * connected or the list is from an earlier session.
   */
  | { kind: 'text'; id: number; text: string; why: 'unrecognised' | 'offline'; toTerminal: boolean }
  /** Needs you, but no prompt details: an older Ottiri, or the computer is still reading it. */
  | { kind: 'waiting'; toTerminal: boolean };

/** The card for Terminal `t` of `host`; `null` when the agent is not waiting on a prompt. */
export function promptCard(host: Host | undefined, t: Terminal): PromptCardModel | null {
  const p = t.prompt;
  if (t.agentStatus !== 'needs-you' && !p) {
    return null;
  }
  const toTerminal = terminalViewAvailable && !!host?.features?.terminalView;
  if (!p) {
    return { kind: 'waiting', toTerminal };
  }
  const current = !!host && host.session.kind === 'ready' && !host.stale;
  if (!current) {
    return { kind: 'text', id: p.id, text: p.text, why: 'offline', toTerminal };
  }
  if (p.options.length === 0 || !host.features?.promptButtons) {
    return { kind: 'text', id: p.id, text: p.text, why: 'unrecognised', toTerminal };
  }
  return { kind: 'buttons', id: p.id, text: p.text, options: p.options };
}
