// Artifacts: pages an agent made (CONTEXT.md). Their links look like `ottiri://artifact/<id>`
// and open only inside Ottiri.
import { createContext } from 'react';
import type { Host, RingFailure } from '../ring/types';
import { strings } from '../strings';
import { reason } from './terminalActionRules';

const ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const LINK = 'ottiri://artifact/';

export function isArtifactId(id: string): boolean {
  return ID.test(id);
}

/** The id in the link of an Artifact, or null for any other address. */
export function artifactLink(url: string): string | null {
  const id = url.startsWith(LINK) ? url.slice(LINK.length) : '';
  return isArtifactId(id) ? id.toLowerCase() : null;
}

/** Opens an Artifact of the conversation shown. Without it, its link is plain text. */
export const OpenArtifact = createContext<((id: string) => void) | null>(null);

/** What the page screen says instead of the page. */
export function openError(f: RingFailure, host: Host | undefined): string {
  const name = host?.member.name ?? '';
  switch (f.kind) {
    case 'unsupported':
      return strings.artifacts.old(name);
    case 'host-offline':
    case 'indeterminate':
      return strings.artifacts.offline(name);
    default:
      return strings.artifacts.failed(reason(f));
  }
}

/**
 * What a WebView that shows the Artifact at `base` may do with an address: stay on the server
 * of this phone, hand a web page to the browser, or nothing. Only Ottiri's own bar can move the
 * whole view (the page inside is sandboxed), and it does so for a link the user confirmed.
 */
export function pageLoad(base: string, req: { url: string; isTopFrame?: boolean }): 'load' | 'browser' | 'refuse' {
  if (req.url === 'about:blank' || req.url.startsWith(`${new URL(base).origin}/`)) return 'load';
  return req.isTopFrame !== false && /^https?:\/\//i.test(req.url) ? 'browser' : 'refuse';
}
