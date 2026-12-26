import type { Host } from '../ring/types';

/**
 * Whether `host` has the Terminal View: `false` only when its Ottiri is known and lacks it
 * (`features.terminalView`). While nothing is known yet (offline, connecting), the Rust core
 * finds out on attach.
 */
export function supportsTerminalView(host: Host | undefined): boolean {
  return !host?.features || host.features.terminalView;
}
