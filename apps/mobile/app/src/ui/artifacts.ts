// Artifacts: pages an agent made (CONTEXT.md). Their links look like
// `https://ottiri.com/artifact/<id>`; Ottiri opens them itself and never asks that server.
import { createContext } from 'react';
import type { Artifact, Host, RingFailure } from '../ring/types';
import { strings } from '../strings';
import { ARTIFACT_LINK } from './markdownSubset';
import { reason } from './terminalActionRules';

const ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export function isArtifactId(id: string): boolean {
  return ID.test(id);
}

/**
 * The Artifact an address is meant for, or null. An agent copies the link by hand and can get it
 * wrong, but the id is right: any address with the id of one of the session (`known`) counts.
 */
export function artifactLink(url: string, known: readonly Artifact[] = []): string | null {
  const link = ARTIFACT_LINK.exec(url);
  if (link && link.index === 0 && /^\/?$/.test(url.slice(link[0].length))) return link[1].toLowerCase();
  return known.find((one) => url.includes(one.id))?.id ?? null;
}

/** The newest Artifact that the user has not seen, and how many more there are. */
export function newestUnseen(list: readonly Artifact[] | undefined): { one: Artifact; more: number } | null {
  const unseen = (list ?? []).filter((one) => one.unseen);
  if (!unseen.length) return null;
  return { one: unseen.reduce((a, b) => (b.changedAtMs > a.changedAtMs ? b : a)), more: unseen.length - 1 };
}

/** Opens an Artifact of the conversation shown. Without it, its link is plain text. */
export const OpenArtifact = createContext<{ known: readonly Artifact[]; open(id: string): void } | null>(null);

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
