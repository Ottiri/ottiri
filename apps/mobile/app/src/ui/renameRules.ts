// Rename and Use automatic name: when the Terminal actions sheet offers them and what
// they say. Pure: TerminalActions.tsx and RenameForm.tsx render it. The name rules themselves
// are the Rust core's (ottiri-protocol, `RingClient.checkTerminalName`), never repeated here.
import type { Host, NameCheck, RingFailure, Terminal } from '../ring/types';
import { strings } from '../strings';
import { daemonText } from './daemonText';

/**
 * Rename is offered: the Host is connected with a current list that has the Terminal, and
 * its Ottiri lets a phone rename (`features.rename`). An older computer: not offered.
 */
export function renameOffered(host: Host | undefined, t: Terminal | undefined): boolean {
  return (
    !!host &&
    !!t &&
    host.session.kind === 'ready' &&
    !host.stale &&
    host.terminals.some((x) => x.id === t.id) &&
    host.features?.rename === true
  );
}

/** Use automatic name is offered: Rename is, and the Terminal has a custom name. */
export function useAutomaticOffered(host: Host | undefined, t: Terminal | undefined): boolean {
  return renameOffered(host, t) && !!t?.customTitle;
}

/** What the form says about a name the rules refuse; `null` when it can be saved. */
export function nameProblem(check: NameCheck): string | null {
  if (check.ok) {
    return null;
  }
  return invalidNameText(check.reason, check.maxChars);
}

function invalidNameText(reason: string, maxChars: number): string {
  switch (reason) {
    case 'blank':
      return strings.rename.blank;
    case 'too-long':
      return strings.rename.tooLong(maxChars);
    case 'controls':
      return strings.rename.controls;
    default:
      return strings.rename.invalid;
  }
}

/** The list shows the outcome a rename asked for (`null`: the automatic name). */
export function nameConfirmed(t: Terminal | undefined, want: string | null): boolean {
  return !!t && (t.customTitle ?? null) === want;
}

/** What a failed rename (`restore`: Use automatic name) says. */
export function renameError(f: RingFailure, hostName: string, restore = false): string {
  switch (f.kind) {
    case 'invalid-name':
      return invalidNameText(f.reason, f.maxChars);
    case 'host-offline':
    case 'unknown-host':
      return strings.rename.notConnected(hostName);
    case 'stale':
      return strings.rename.stale(hostName);
    case 'busy':
      return strings.rename.busy;
    case 'unsupported':
      return strings.rename.oldDaemon(hostName);
    case 'indeterminate':
      return f.reason === 'not-durable' ? strings.rename.notDurable(hostName) : strings.rename.unknownOutcome;
    case 'daemon':
      if (f.forbidden) {
        return strings.rename.refused(hostName);
      }
      return (restore ? strings.rename.restoreFailed : strings.rename.failed)(daemonText(f));
    case 'network':
    case 'internal':
    case 'keystore':
      return (restore ? strings.rename.restoreFailed : strings.rename.failed)(f.message);
    default:
      return restore ? strings.rename.restoreFailedOther : strings.rename.failedOther;
  }
}
