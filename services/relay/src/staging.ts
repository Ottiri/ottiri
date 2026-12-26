// The staged auth.chain candidate (RELAY.md section 7). A socket can hibernate between
// auth.chain and auth, so the tokens live in storage as physical chunks (JSON arrays of whole
// tokens, at most 96 KiB serialized), and the socket's attachment holds only the manifest that
// reconstruction must match.

import { utf8Len } from "./json.ts";
import type { Kv } from "./kv.ts";
import { MAX_CANDIDATE_BYTES, MAX_STAGE_BYTES, MAX_STAGE_CHUNK, MAX_STAGE_CHUNKS } from "./wire.ts";
import { MAX_CHAIN_LEN } from "./chain.ts";

export type Manifest = {
  /** auth.chain frames received. */
  frames: number;
  /** Physical chunks stored, indexed 0..chunks. */
  chunks: number;
  /** Tokens, and their bytes, in all. */
  versions: number;
  bytes: number;
  /** Serialized chunk bytes in all. */
  stored: number;
};

export type StageChunk = { at: number; data: string };

export type StageLimits = { chunks: number; stored: number };

export const DEFAULT_LIMITS: StageLimits = { chunks: MAX_STAGE_CHUNKS, stored: MAX_STAGE_BYTES };

export function emptyManifest(): Manifest {
  return { frames: 0, chunks: 0, versions: 0, bytes: 0, stored: 0 };
}

/** Splits one frame's tokens into serialized chunks of at most MAX_STAGE_CHUNK bytes each. */
export function chunkTokens(tokens: string[], max = MAX_STAGE_CHUNK): string[] {
  const out: string[] = [];
  let cur: string[] = [];
  let size = 2;
  for (const t of tokens) {
    const n = utf8Len(t) + 3;
    if (cur.length > 0 && size + n > max) {
      out.push(JSON.stringify(cur));
      cur = [];
      size = 2;
    }
    cur.push(t);
    size += n;
  }
  if (cur.length > 0) out.push(JSON.stringify(cur));
  return out;
}

export function chunkKey(cid: string, n: number): string {
  return `stage/${cid}/${String(n).padStart(8, "0")}`;
}

/** The manifest after one more frame, or null when a cap is exceeded (detail too_large). */
export function addFrame(m: Manifest, tokens: string[], chunks: string[], limits: StageLimits = DEFAULT_LIMITS): Manifest | null {
  const next: Manifest = {
    frames: m.frames + 1,
    chunks: m.chunks + chunks.length,
    versions: m.versions + tokens.length,
    bytes: m.bytes + tokens.reduce((n, t) => n + utf8Len(t), 0),
    stored: m.stored + chunks.reduce((n, c) => n + utf8Len(c), 0),
  };
  if (next.versions > MAX_CHAIN_LEN || next.bytes > MAX_CANDIDATE_BYTES || next.chunks > limits.chunks || next.stored > limits.stored) {
    return null;
  }
  return next;
}

/** Stores one frame's chunks, indices following the manifest's earlier ones. */
export function storeChunks(kv: Kv, cid: string, first: number, chunks: string[], now: number): void {
  if (kv.get(`stagecid:${cid}`) === undefined) kv.put(`stagecid:${cid}`, now);
  chunks.forEach((data, i) => kv.put<StageChunk>(chunkKey(cid, first + i), { at: now, data }));
}

/** Deletes a candidate's chunks. */
export function dropStage(kv: Kv, cid: string): void {
  const keys = [...kv.list({ prefix: `stage/${cid}/` })].map(([k]) => k);
  for (const k of keys) kv.delete(k);
  kv.delete(`stagecid:${cid}`);
}

/**
 * Reads a candidate's chunks in key order and deletes them, whatever the outcome. The tokens,
 * or null when they are not exactly chunks 0..chunks-1, each within the chunk limit and a
 * non-empty array of tokens, adding up to the manifest's totals.
 */
export function takeStage(kv: Kv, cid: string, m: Manifest): string[] | null {
  const prefix = `stage/${cid}/`;
  const entries = [...kv.list<StageChunk>({ prefix })];
  for (const [k] of entries) kv.delete(k);
  kv.delete(`stagecid:${cid}`);
  if (entries.length !== m.chunks) return null;
  let versions = 0;
  let bytes = 0;
  let stored = 0;
  const out: string[] = [];
  for (let i = 0; i < entries.length; i++) {
    const [k, v] = entries[i]!;
    if (k !== chunkKey(cid, i) || typeof v?.data !== "string") return null;
    const len = utf8Len(v.data);
    if (len > MAX_STAGE_CHUNK) return null;
    stored += len;
    let tokens: unknown;
    try {
      tokens = JSON.parse(v.data);
    } catch {
      return null;
    }
    if (!Array.isArray(tokens) || tokens.length === 0) return null;
    for (const t of tokens) {
      if (typeof t !== "string") return null;
      versions++;
      bytes += utf8Len(t);
      out.push(t);
    }
  }
  if (versions !== m.versions || bytes !== m.bytes || stored !== m.stored) return null;
  return out;
}

/** Deletes candidates created at or before `now - ttl`; the creation times of the others. */
export function sweepStage(kv: Kv, now: number, ttl: number): number[] {
  const live: number[] = [];
  const expired: string[] = [];
  for (const [k, at] of kv.list<number>({ prefix: "stagecid:" })) {
    if (at + ttl <= now) expired.push(k.slice("stagecid:".length));
    else live.push(at);
  }
  for (const cid of expired) dropStage(kv, cid);
  return live;
}
