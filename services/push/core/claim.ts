// Short-lived exclusive claims with owner tokens (notification processing, reconcile leases). Pure.

export type Claim = { owner: string; until: number };

export function decideClaim(existing: Claim | null, owner: string, now: number, ttlMs: number): { next: Claim | null; won: boolean } {
  if (existing !== null && existing.until > now && existing.owner !== owner) return { next: null, won: false };
  return { next: { owner, until: now + ttlMs }, won: true };
}

/** Release deletes only the caller's own claim; an expired holder never deletes its successor's. */
export function decideRelease(existing: Claim | null, owner: string): boolean {
  return existing !== null && existing.owner === owner;
}
