// The app's debug logger: development builds only, and only identifiers that are safe to
// show (a failure's kind and code). Never messages, offers, words, keys or names: every
// field is reduced to [a-z0-9_.-] and cut short, so nothing secret can pass through.
const safe = (v: unknown): string =>
  typeof v === 'string' || typeof v === 'number' ? String(v).toLowerCase().replace(/[^a-z0-9_.-]/g, '').slice(0, 40) : '';

export function debugLog(event: string, fields: Record<string, unknown> = {}): void {
  if (typeof __DEV__ === 'undefined' || !__DEV__) return;
  const parts = Object.entries(fields).map(([k, v]) => `${safe(k)}=${safe(v)}`);
  // eslint-disable-next-line no-console
  console.log(`[ottiri] ${safe(event)} ${parts.join(' ')}`.trim());
}

/** A RingError's kind and its code or reason (never its message). */
export function failureFields(e: unknown): Record<string, unknown> {
  const f = (e as { failure?: Record<string, unknown> } | null)?.failure;
  if (!f || typeof f !== 'object') return { kind: 'non-ring-error' };
  return { kind: f.kind, code: f.code ?? f.reason ?? f.capability ?? '' };
}
