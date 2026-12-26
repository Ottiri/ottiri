import type { Snapshot } from '../ring/types';

/** Deliberately excludes identifiers, URLs, names, errors, tokens and conversation data. */
export function diagnosticText(snapshot: Snapshot, version: string, build: string): string {
  const safeVersion = /^[\d.]+$/.test(version) ? version : 'unavailable';
  const safeBuild = /^[\d.]+$/.test(build) ? build : 'unavailable';
  return [
    'Ottiri diagnostics', `Version: ${safeVersion}`, `Build: ${safeBuild}`,
    `Relay connection: ${snapshot.link.kind}`, `Known Hosts: ${snapshot.hosts.length}`,
    `Ready Hosts: ${snapshot.hosts.filter(h => h.session.kind === 'ready').length}`,
    `Stale Hosts: ${snapshot.hosts.filter(h => h.stale).length}`,
    `Host protocol versions: ${[...new Set(snapshot.hosts.flatMap(h => h.daemon ? [h.daemon.protocol] : []))].filter(Number.isSafeInteger).join(', ') || 'unavailable'}`,
  ].join('\n');
}
