// The Durable Object's synchronous key-value storage (ctx.storage.kv on a SQLite-backed
// object), as an interface so tests can use a Map. The keys (RELAY.md section 19):
//
//   head                     the head version (number), written when the chain grows
//   roster:<version>         the exact token of each stored version
//   presence:<signKey>       PresenceRecord: how the member's last socket ended. Written when
//                            a key first connects and when its socket ends, never on a later
//                            connect. Who is online is in the sockets' attachments.
//   entitlement              StoredEntitlement
//   stage/<cid>/<n:08>       StageChunk, a staged auth.chain chunk (only a device that brings
//                            versions the Relay lacks stages any)
//   stagecid:<cid>           creation time (ms) of a staged candidate, so the alarm can sweep
//                            candidates without reading their chunks
//   quota:<YYYYMMDD>         QuotaRecord: client frames counted on that UTC day by sockets that
//                            have closed, and the whole count at the last write; an open
//                            socket's count is in its attachment
//   proposal:<grant>, proposal-data/<grant>/…   a live proposal
//
// Storage rows written are the scarce resource (Cloudflare counts every put, delete and
// setAlarm): nothing is written to connect, to authenticate or to relay a frame.

export interface Kv {
  get<T = unknown>(key: string): T | undefined;
  put<T>(key: string, value: T): void;
  delete(key: string): boolean;
  list<T = unknown>(options?: { prefix?: string; start?: string; end?: string; limit?: number }): Iterable<[string, T]>;
}

/** An in-memory Kv with the same ordering (keys sorted as strings). */
export class MemoryKv implements Kv {
  readonly m = new Map<string, unknown>();
  /** How many put and delete calls there were: the rows a Durable Object would have written. */
  writes = 0;
  /** The keys written, in order. */
  readonly log: string[] = [];
  get<T>(key: string): T | undefined {
    const v = this.m.get(key);
    return v === undefined ? undefined : (structuredClone(v) as T);
  }
  put<T>(key: string, value: T): void {
    this.writes++;
    this.log.push(key);
    this.m.set(key, structuredClone(value));
  }
  delete(key: string): boolean {
    this.writes++;
    this.log.push(`-${key}`);
    return this.m.delete(key);
  }
  *list<T>(options: { prefix?: string; start?: string; end?: string; limit?: number } = {}): Iterable<[string, T]> {
    const keys = [...this.m.keys()].sort();
    let n = 0;
    for (const k of keys) {
      if (options.prefix !== undefined && !k.startsWith(options.prefix)) continue;
      if (options.start !== undefined && k < options.start) continue;
      if (options.end !== undefined && k >= options.end) continue;
      if (options.limit !== undefined && n >= options.limit) return;
      n++;
      yield [k, structuredClone(this.m.get(k)) as T];
    }
  }
}
