// The messages between the app and the terminal page in the WebView (page.js), and how
// they cross: the page posts JSON strings, the app injects a call to `window.ottiriRecv`.

import { isArtifactId } from '../ui/artifacts';

export type DisplayOptions = { fontSize: 13 | 16 | 19; fitWidth: boolean };
export type TerminalHistory = { older: boolean; newer: boolean; alternate: boolean };
export type HistoryAction = 'older' | 'newer' | 'live';

/** Page to app. The page is display only: it never sends input. */
export type PageMsg =
  | { t: 'ready' }
  | ({ t: 'history' } & TerminalHistory)
  | { t: 'fit'; cols: number; rows: number; request?: number }
  | { t: 'modes'; appCursor: boolean }
  /** The user tapped the terminal (the app focuses its compose field). */
  | { t: 'tap' }
  /** The user tapped the link of an Artifact; `guess`: another address, with an id in it. */
  | { t: 'artifact'; id: string; guess?: true };

/** App to page. */
export type HostMsg =
  | { t: 'out'; b64: string }
  | { t: 'size'; cols: number; rows: number }
  | { t: 'reset' }
  | { t: 'typing'; active: boolean }
  | { t: 'measure'; request: number }
  | ({ t: 'display' } & DisplayOptions)
  | { t: 'history'; action: HistoryAction }
  | { t: 'theme'; background: string; foreground: string; cursor: string };

/** The largest base64 piece of output sent to the page in one injection. */
export const CHUNK = 256 * 1024;

const isDim = (v: unknown): v is number =>
  typeof v === 'number' && Number.isInteger(v) && v >= 1 && v <= 1000;

/** A message from the page, or null when it is unknown or malformed. Never throws. */
export function decodePageMsg(raw: string): PageMsg | null {
  let v: unknown;
  try {
    v = JSON.parse(raw);
  } catch {
    return null;
  }
  if (typeof v !== 'object' || v === null || Array.isArray(v)) return null;
  const m = v as Record<string, unknown>;
  switch (m.t) {
    case 'ready':
      return { t: 'ready' };
    case 'history': {
      const { older, newer, alternate } = m;
      return typeof older === 'boolean' && typeof newer === 'boolean' && typeof alternate === 'boolean'
        ? { t: 'history', older, newer, alternate } : null;
    }
    case 'fit':
      if (!isDim(m.cols) || !isDim(m.rows)) return null;
      if (m.request === undefined) return { t: 'fit', cols: m.cols, rows: m.rows };
      return typeof m.request === 'number' && Number.isSafeInteger(m.request) && m.request > 0
        ? { t: 'fit', cols: m.cols, rows: m.rows, request: m.request } : null;
    case 'tap':
      return { t: 'tap' };
    case 'artifact':
      return typeof m.id === 'string' && isArtifactId(m.id)
        ? { t: 'artifact', id: m.id, ...(m.guess === true ? { guess: true as const } : {}) } : null;
    case 'modes':
      return typeof m.appCursor === 'boolean' ? { t: 'modes', appCursor: m.appCursor } : null;
    default:
      return null;
  }
}

/**
 * The script for `WebView.injectJavaScript` that hands a message to the page. The message is
 * JSON-encoded twice: the page gets the JSON text as a string literal, so no part of it can
 * run as code. U+2028 and U+2029 are escaped for older engines.
 */
export function injection(m: HostMsg): string {
  const literal = JSON.stringify(JSON.stringify(m))
    .replace(/\u2028/g, '\\u2028')
    .replace(/\u2029/g, '\\u2029')
    .replace(/</g, '\\u003c');
  return `(function(){if(typeof window.ottiriRecv==='function'){window.ottiriRecv(${literal});}})();true;`;
}

/**
 * Splits base64 into pieces of at most `max` characters, each a multiple of 4 long, so that
 * each piece decodes on its own.
 */
export function chunk(b64: string, max: number = CHUNK): string[] {
  const size = Math.max(4, max - (max % 4));
  const out: string[] = [];
  for (let i = 0; i < b64.length; i += size) out.push(b64.slice(i, i + size));
  return out;
}
