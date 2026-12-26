// Where a notification tap goes. A tap carries only an opaque handle; the Rust core
// resolves it from the opener's tap table (bound to the enrollment). The result is checked
// against the Ring once more here.
import type { DeviceStatus, PushTap, Snapshot } from '../ring/types';

export type TapTarget =
  /** The Chat View of that Terminal (on top of the Inbox). */
  | { kind: 'chat'; hostKey: string; terminalId: string }
  /** An agent asks for access: that Terminal's Agent access (on top of the Inbox). */
  | { kind: 'access'; hostKey: string; terminalId: string }
  /** A Host this phone no longer knows: the Inbox. */
  | { kind: 'inbox' };

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/** `null`: nothing to open (unpaired, a forged or spent handle, a malformed Terminal id). */
export function tapTarget(tap: PushTap | undefined, status: DeviceStatus, snapshot: Snapshot): TapTarget | null {
  if (status.kind !== 'paired' || !tap) {
    return null;
  }
  if (!UUID.test(tap.terminalId)) {
    return null;
  }
  const host = snapshot.hosts.find((h) => h.member.signKey === tap.hostKey && h.member.role === 'daemon');
  if (!host) {
    return { kind: 'inbox' };
  }
  if (tap.status === 'asks-access') {
    return { kind: 'access', hostKey: tap.hostKey, terminalId: tap.terminalId };
  }
  return { kind: 'chat', hostKey: tap.hostKey, terminalId: tap.terminalId };
}
