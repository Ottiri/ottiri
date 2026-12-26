// Per-Ring daily counters. Pure; every store runs them atomically.
//
// - deliveries: pushes the provider accepted (2xx). Consumed before the send, refunded once on failure.
// - attempts:   every push that passed the binding check. Never refunded; bounds gateway and provider work.

import type { QuotaLimits, QuotaResult } from "./store.ts";

export type QuotaDay = { day: string; delivered: number; attempts: number; pending: string[] };

export function utcDay(nowMs: number): string {
  return new Date(nowMs).toISOString().slice(0, 10);
}

export function nextUtcMidnight(nowMs: number): number {
  const d = new Date(nowMs);
  return Date.UTC(d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate() + 1);
}

function current(state: QuotaDay | null, day: string): QuotaDay {
  return state && state.day === day ? state : { day, delivered: 0, attempts: 0, pending: [] };
}

export function decideConsume(
  state: QuotaDay | null,
  day: string,
  limits: QuotaLimits,
  attemptId: string,
): { next: QuotaDay | null; result: QuotaResult } {
  const s = current(state, day);
  if (s.attempts >= limits.attempts) return { next: null, result: { ok: false, reason: "attempts" } };
  if (s.delivered >= limits.deliveries) {
    return { next: { ...s, attempts: s.attempts + 1 }, result: { ok: false, reason: "quota" } };
  }
  return {
    next: { day, attempts: s.attempts + 1, delivered: s.delivered + 1, pending: [...s.pending, attemptId] },
    result: { ok: true },
  };
}

export function decideRefund(state: QuotaDay | null, day: string, attemptId: string): { next: QuotaDay | null; refunded: boolean } {
  if (!state || state.day !== day || !state.pending.includes(attemptId)) return { next: null, refunded: false };
  return {
    next: { ...state, delivered: state.delivered - 1, pending: state.pending.filter((p) => p !== attemptId) },
    refunded: true,
  };
}

export function decideSettle(state: QuotaDay | null, day: string, attemptId: string): QuotaDay | null {
  if (!state || state.day !== day || !state.pending.includes(attemptId)) return null;
  return { ...state, pending: state.pending.filter((p) => p !== attemptId) };
}
