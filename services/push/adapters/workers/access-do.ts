// AccessBook: the grant book (core/access.ts, ACCESS.md) in one Durable Object ("book"), in SQLite. A
// code is found by its hash and a Ring's grants by its id, each through an index; only an owner
// operation reads the whole book, because its answer is the whole list. No method awaits, and every
// change is one transaction, so read, decide, write is atomic.

import { DurableObject } from "cloudflare:workers";
import { claimOwner, decideOwner, decideRedeem, GONE_S, type GrantLine, type Owner, type OwnerOp, type OwnerResult, type RedeemResult, ringAccess, type RingAccess } from "../../core/access.ts";
import type { RedeemReq } from "../../core/store.ts";

export class AccessBook extends DurableObject {
  constructor(ctx: DurableObjectState, env: Record<string, unknown>) {
    super(ctx, env);
    ctx.storage.sql.exec(`
      CREATE TABLE IF NOT EXISTS grants (id TEXT PRIMARY KEY, code_hash TEXT NOT NULL UNIQUE, ring_id TEXT, line TEXT NOT NULL) WITHOUT ROWID;
      CREATE INDEX IF NOT EXISTS grants_ring ON grants (ring_id) WHERE ring_id IS NOT NULL;
      CREATE TABLE IF NOT EXISTS owner (one INTEGER PRIMARY KEY CHECK (one = 1), ring_id TEXT NOT NULL, at INTEGER NOT NULL);
      CREATE TABLE IF NOT EXISTS gone (id TEXT PRIMARY KEY, at INTEGER NOT NULL) WITHOUT ROWID;
    `);
  }

  /** Every statement after the schema goes through here; the test entry counts the rows it writes. */
  protected run(sql: string, ...values: (string | number | null)[]): Record<string, SqlStorageValue>[] {
    return this.ctx.storage.sql.exec(sql, ...values).toArray();
  }

  private lines(where = "", ...values: string[]): GrantLine[] {
    return this.run(`SELECT line FROM grants ${where}`, ...values).map((r) => JSON.parse(r.line as string) as GrantLine);
  }

  private ownership(): Owner | null {
    const r = this.run("SELECT ring_id, at FROM owner")[0];
    return r ? { ringId: r.ring_id as string, at: r.at as number } : null;
  }

  private owner(): string | null {
    return this.ownership()?.ringId ?? null;
  }

  private put(g: GrantLine): void {
    // Not INSERT OR REPLACE: that would silently delete another grant with the same code.
    this.run(
      "INSERT INTO grants (id, code_hash, ring_id, line) VALUES (?, ?, ?, ?) ON CONFLICT (id) DO UPDATE SET ring_id = excluded.ring_id, line = excluded.line",
      g.id,
      g.codeHash,
      g.ringId ?? null,
      JSON.stringify(g),
    );
  }

  async access(ringId: string): Promise<RingAccess | null> {
    return ringAccess(this.owner(), ringId, this.lines("WHERE ring_id = ?", ringId));
  }

  async redeem(req: RedeemReq, now: number, commit: boolean): Promise<RedeemResult> {
    return this.ctx.storage.transactionSync(() => {
      const line = this.lines("WHERE code_hash = ?", req.codeHash)[0] ?? null;
      const { change, result } = decideRedeem(this.owner(), line, this.lines("WHERE ring_id = ?", req.ringId), req.ringId, req.notBefore, now);
      if (commit) for (const g of change.put) this.put(g);
      return result;
    });
  }

  async setOwner(ringId: string, at: number, commit: boolean): Promise<boolean> {
    const r = claimOwner(this.ownership(), ringId, at);
    if (commit && r.ok && r.next) {
      this.run("INSERT INTO owner (one, ring_id, at) VALUES (1, ?, ?) ON CONFLICT (one) DO UPDATE SET ring_id = excluded.ring_id, at = excluded.at", r.next.ringId, r.next.at);
    }
    return r.ok;
  }

  async ownerOp(ringId: string, op: OwnerOp, now: number): Promise<OwnerResult> {
    return this.ctx.storage.transactionSync(() => {
      const owner = this.owner();
      // Another Ring's operation does not read the book.
      const lines = owner === ringId ? this.lines() : [];
      const gone = op.type === "create" && this.run("SELECT id FROM gone WHERE id = ? AND at > ?", op.id, now - GONE_S).length > 0;
      const { change, result } = decideOwner(owner, ringId, lines, gone, op, now);
      for (const g of change.put) this.put(g);
      for (const id of change.remove) {
        this.run("DELETE FROM grants WHERE id = ?", id);
        this.run("DELETE FROM gone WHERE at <= ?", now - GONE_S);
        this.run("INSERT INTO gone (id, at) VALUES (?, ?) ON CONFLICT (id) DO UPDATE SET at = excluded.at", id, now);
      }
      return result;
    });
  }
}
