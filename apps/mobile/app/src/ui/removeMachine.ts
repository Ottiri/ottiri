// Removing one enrollment unit (a machine, a phone, this phone itself) from the Ring: the
// rules, apart from the screen (src/app/devices.tsx). Nothing is queued: offline sends nothing,
// and Try again only checks a pending change, it never sends one again.
import type { Confirmation } from '../security/biometric';
import { strings } from '../strings';
import { RingError, type Link, type Machine, type PendingOp } from '../ring/types';

/** Before the confirm sheet: the text that stops a removal at once (not connected), or null. */
export function removeBlocked(link: Link): string | null {
  return link.kind === 'connected' ? null : strings.devices.removeOffline;
}

/** The confirm sheet's body: this phone's own row has its own text. */
export function removeConfirmBody(m: Machine): string {
  return m.isMe ? strings.devices.removeSelfConfirmBody : strings.devices.removeConfirmBody(m.name);
}

/** What a confirmation answer means for a removal: go on, stop silently, or a refusal text. */
export function confirmationStop(c: Confirmation): { stop: false } | { stop: true; text: string | null } {
  switch (c) {
    case 'confirmed':
      return { stop: false };
    case 'cancelled':
    case 'expired':
      return { stop: true, text: null };
    default:
      // no-credential, unavailable, failed: no Ring change was sent.
      return { stop: true, text: strings.devices.confirmUnavailable };
  }
}

/** The text for a failed removal; null: show nothing (cancelled, locked, already unpaired). */
export function removeErrorText(e: unknown): string | null {
  if (!(e instanceof RingError)) {
    return strings.devices.removeFailed;
  }
  const f = e.failure;
  if (f.kind === 'stale' || f.kind === 'not-paired') {
    return null;
  }
  if (f.kind === 'busy') {
    return strings.devices.removeBusy;
  }
  if (f.kind !== 'ring-change') {
    return strings.devices.removeFailed;
  }
  switch (f.code) {
    case 'offline':
      return strings.devices.removeOffline;
    case 'uncertain':
      return strings.devices.removeUncertain;
    case 'refused':
    case 'not_authorized':
      return strings.devices.removeRefused;
    case 'busy':
      return strings.devices.removeBusy;
    case 'conflict':
      // A proven conflict: nothing was removed.
      return strings.devices.removeFailed;
    case 'cancelled':
      return null;
    default:
      return strings.devices.removeFailed;
  }
}

export interface RemoveDeps {
  connected: () => boolean;
  confirm: (signal?: AbortSignal) => Promise<Confirmation>;
  isLocked: () => boolean;
  remove: () => Promise<void>;
}

export type RemoveResult = { kind: 'removed' } | { kind: 'nothing' } | { kind: 'message'; text: string };

/**
 * After the confirm sheet: a fresh confirmation by the owner every time, the lock checked
 * again, then the removal. Offline: the text, no prompt, no call.
 */
export async function runRemove(deps: RemoveDeps, signal?: AbortSignal): Promise<RemoveResult> {
  if (!deps.connected()) {
    return { kind: 'message', text: strings.devices.removeOffline };
  }
  if (deps.isLocked() || signal?.aborted) {
    return { kind: 'nothing' };
  }
  const answer = confirmationStop(await deps.confirm(signal));
  if (answer.stop) {
    return answer.text ? { kind: 'message', text: answer.text } : { kind: 'nothing' };
  }
  if (deps.isLocked() || signal?.aborted) {
    return { kind: 'nothing' };
  }
  try {
    await deps.remove();
    return { kind: 'removed' };
  } catch (e) {
    const text = removeErrorText(e);
    return text ? { kind: 'message', text } : { kind: 'nothing' };
  }
}

/** The Finishing line of a pending Ring change. */
export function pendingText(p: PendingOp): string {
  if (p.targetName) {
    return strings.devices.finishing(p.targetName);
  }
  return p.kind === 'approve' ? strings.devices.finishingUnknownApprove : strings.devices.finishingUnknownRemove;
}
