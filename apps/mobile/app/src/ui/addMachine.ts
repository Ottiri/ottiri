// Adding a machine by its eight Device Code words: the rules, apart from the screen
// (src/app/add-machine.tsx). The words are checked by the Rust core (ottiri-protocol) and never
// echoed, logged or stored here.
import type { Confirmation } from '../security/biometric';
import { strings } from '../strings';
import { RingError, type ApprovedMachine, type DeviceCodeCheck, type OpOutcome } from '../ring/types';

/** The text for a words check; null while the field is empty or the words are valid. */
export function wordsError(text: string, check: DeviceCodeCheck): string | null {
  if (!text.trim() || check.ok) {
    return null;
  }
  return check.code === 'unknown_word' ? strings.addMachine.errors.unknown_word : strings.addMachine.errors.invalid_code;
}

/** Machine names as one list (a computer's Desktop and Daemon usually share one name). */
export function formatNames(names: string[]): string {
  return [...new Set(names.filter((n) => n.trim()))].join(', ');
}

export function addedText(a: Pick<ApprovedMachine, 'names'>): string {
  return strings.addMachine.added(formatNames(a.names));
}

/** The text for a failed approval; null: show nothing (locked, already unpaired). */
export function addErrorText(e: unknown): string | null {
  const errors = strings.addMachine.errors;
  if (!(e instanceof RingError)) {
    return errors.generic;
  }
  const f = e.failure;
  if (f.kind === 'stale' || f.kind === 'not-paired') {
    return null;
  }
  if (f.kind === 'busy') {
    return errors.busy;
  }
  if (f.kind !== 'ring-change') {
    return errors.generic;
  }
  switch (f.code) {
    case 'invalid_code':
    case 'unknown_word':
    case 'not_found':
    case 'expired':
    case 'already_used':
    case 'not_approver':
    case 'offline':
    case 'cancelled':
    case 'refused':
    case 'uncertain':
    case 'busy':
      return errors[f.code];
    case 'not_authorized':
      // Same meaning as not_approver for an approval.
      return errors.not_approver;
    case 'closed':
      return errors.closed;
    case 'conflict':
      // A proven conflict only; the core retries the rest.
      return errors.conflict;
    case 'not_done_standalone':
      return strings.addMachine.notDoneStandalone;
    default:
      return errors.generic;
  }
}

/** A settled pending change's text (shown once): only approvals have one, and a not-done removal. */
export function outcomeText(o: OpOutcome): string | null {
  if (o.op === 'approve') {
    if (o.kind === 'done') {
      return strings.addMachine.added(formatNames(o.names));
    }
    return o.standaloneRemoved ? strings.addMachine.notDoneStandalone : strings.addMachine.notDone;
  }
  // A removal confirmed not done.
  return o.kind === 'not-done' ? strings.devices.removeFailed : null;
}

export interface AddDeps {
  connected: () => boolean;
  confirm: (signal?: AbortSignal) => Promise<Confirmation>;
  isLocked: () => boolean;
  approve: () => Promise<ApprovedMachine>;
}

export type AddResult =
  | { kind: 'added'; text: string }
  | { kind: 'nothing' }
  | { kind: 'message'; text: string; uncertain: boolean };

/**
 * Connected check (offline: the text, no prompt) → a fresh confirmation by the owner → the
 * lock checked again → the approval.
 */
export async function runAdd(deps: AddDeps, signal?: AbortSignal): Promise<AddResult> {
  if (!deps.connected()) {
    return { kind: 'message', text: strings.addMachine.errors.offline, uncertain: false };
  }
  if (deps.isLocked() || signal?.aborted) {
    return { kind: 'nothing' };
  }
  const c = await deps.confirm(signal);
  if (c === 'cancelled' || c === 'expired') {
    return { kind: 'nothing' };
  }
  if (c !== 'confirmed') {
    // No Ring change was sent (the text is shared with removing).
    return { kind: 'message', text: strings.devices.confirmUnavailable, uncertain: false };
  }
  if (deps.isLocked() || signal?.aborted) {
    return { kind: 'nothing' };
  }
  try {
    return { kind: 'added', text: addedText(await deps.approve()) };
  } catch (e) {
    const text = addErrorText(e);
    const uncertain = e instanceof RingError && e.failure.kind === 'ring-change' && e.failure.code === 'uncertain';
    return text ? { kind: 'message', text, uncertain } : { kind: 'nothing' };
  }
}
