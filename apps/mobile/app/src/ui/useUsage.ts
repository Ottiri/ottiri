// The usage readings this phone holds, in memory only (never written to its disk), and the
// hook the Usage screen and the Settings row read them with. A reading is three reads from
// the Host's Daemon at once; one refresh per Host is on its way at a time. Another Ring (a
// Forget, pairing again) drops every reading and what is still on its way.
//
// Reads run only while a screen that shows them is focused, the app is in the foreground and
// the App lock is open: no background polling, nothing sent under the lock's cover.
import { useFocusEffect } from 'expo-router';
import { useCallback, useEffect, useReducer, useState } from 'react';
import { AppState } from 'react-native';
import { useRing } from '../ring/context';
import { useAppLock } from '../security/AppLockProvider';
import { RingError, type RingClient, type RingFailure, type UsageRead } from '../ring/types';
import {
  parseClaudeLimits,
  parseCodexUsage,
  parseStatusline,
  readOf,
  type HostReading,
  type Read,
} from './usage';

/** How often the Usage screen reads again while it is shown. */
export const USAGE_POLL_MS = 30_000;

const failureOf = (e: unknown): RingFailure =>
  e instanceof RingError ? e.failure : { kind: 'internal', message: String(e) };

async function read<T>(
  client: RingClient,
  hostKey: string,
  which: UsageRead,
  parse: (t: string) => T | null,
): Promise<Read<T>> {
  try {
    return readOf(await client.readUsage(hostKey, which), parse);
  } catch (e) {
    return { ok: false, failure: failureOf(e) };
  }
}

/** The readings by Host, for one Ring. */
export class UsageStore {
  private ring: string | null = null;
  private readings = new Map<string, HostReading>();
  /** The refresh on its way per Host, and its number. */
  private inflight = new Map<string, { seq: number; done: Promise<void> }>();
  private seq = 0;
  private subs = new Set<() => void>();

  /** Drops everything when the Ring is another one. */
  useRing(ringId: string | null) {
    if (ringId === this.ring) {
      return;
    }
    this.ring = ringId;
    this.readings.clear();
    this.inflight.clear();
    // No notice: called while rendering, and every screen renders again for another Ring.
  }

  get(hostKey: string): HostReading | undefined {
    return this.readings.get(hostKey);
  }

  loading(hostKey: string): boolean {
    return this.inflight.has(hostKey);
  }

  subscribe(cb: () => void): () => void {
    this.subs.add(cb);
    return () => {
      this.subs.delete(cb);
    };
  }

  private emit() {
    this.subs.forEach((cb) => cb());
  }

  /**
   * Reads Host `hostKey` again, unless its reading is younger than `maxAgeMs`; joins the
   * refresh already on its way.
   */
  refresh(client: RingClient, hostKey: string, maxAgeMs: number, now: () => number = Date.now): Promise<void> {
    const on = this.inflight.get(hostKey);
    if (on) {
      return on.done;
    }
    const r = this.readings.get(hostKey);
    if (r && now() - r.readAtMs < maxAgeMs) {
      return Promise.resolve();
    }
    const seq = ++this.seq;
    const done = (async () => {
      const [statusline, claude, codex] = await Promise.all([
        read(client, hostKey, 'statusline', parseStatusline),
        read(client, hostKey, 'claude', parseClaudeLimits),
        read(client, hostKey, 'codex', parseCodexUsage),
      ]);
      // Dropped (another Ring) while on its way.
      if (this.inflight.get(hostKey)?.seq !== seq) {
        return;
      }
      this.inflight.delete(hostKey);
      const failed = [statusline, claude, codex].filter((x) => !x.ok) as { ok: false; failure: RingFailure | 'malformed' }[];
      const unreachable =
        failed.length === 3 &&
        failed.every((x) => x.failure !== 'malformed' && ['host-offline', 'unknown-host', 'network', 'busy'].includes(x.failure.kind));
      // A Host that went away mid-read keeps its last reading, marked as not refreshed.
      const last = this.readings.get(hostKey);
      if (unreachable && last) {
        this.readings.set(hostKey, { ...last, refreshFailed: true });
      } else {
        this.readings.set(hostKey, { statusline, claude, codex, readAtMs: now() });
      }
      this.emit();
    })();
    this.inflight.set(hostKey, { seq, done });
    this.emit();
    return done;
  }
}

/** The app's readings (one Ring at a time). */
export const usageStore = new UsageStore();

/** Whether the app is in the foreground. */
export function useAppActive(): boolean {
  const [active, setActive] = useState(() => AppState.currentState === 'active');
  useEffect(() => {
    const sub = AppState.addEventListener('change', (s) => setActive(s === 'active'));
    return () => sub.remove();
  }, []);
  return active;
}

/** Whether the screen is focused. */
export function useFocused(): boolean {
  const [focused, setFocused] = useState(false);
  useFocusEffect(
    useCallback(() => {
      setFocused(true);
      return () => setFocused(false);
    }, []),
  );
  return focused;
}

export interface UsageOptions {
  /** Read while true (the screen is focused and the app in the foreground) and unlocked. */
  active: boolean;
  /** Reads again this often while active; null: only when it becomes active. */
  pollMs: number | null;
  /** On becoming active, a reading younger than this is kept. */
  maxAgeMs: number;
  store?: UsageStore;
}

/**
 * The readings of the Ring's Hosts, refreshed while `active`. `refresh()` reads every
 * connected Host again now (pull to refresh) and resolves when all are done.
 */
export function useUsage({ active: shown, pollMs, maxAgeMs, store = usageStore }: UsageOptions) {
  const { client, snapshot, status } = useRing();
  const { locked } = useAppLock();
  const active = shown && !locked;
  const ringId = status.kind === 'paired' ? status.ring.ringId : null;
  const [, bump] = useReducer((x: number) => x + 1, 0);
  store.useRing(ringId);
  useEffect(() => store.subscribe(bump), [store]);

  const ready = snapshot.hosts.filter((h) => h.session.kind === 'ready').map((h) => h.member.signKey);
  const readyKey = ready.join('\n');
  const readAll = useCallback(
    (age: number) => Promise.all(readyKey === '' ? [] : readyKey.split('\n').map((k) => store.refresh(client, k, age))),
    [client, readyKey, store],
  );

  useEffect(() => {
    if (!active) {
      return;
    }
    void readAll(maxAgeMs);
    if (pollMs === null) {
      return;
    }
    const t = setInterval(() => void readAll(0), pollMs);
    return () => clearInterval(t);
  }, [active, readAll, maxAgeMs, pollMs]);

  const refresh = useCallback(async () => {
    await readAll(0);
  }, [readAll]);

  const readings = new Map(snapshot.hosts.map((h) => [h.member.signKey, store.get(h.member.signKey)] as const));
  return { snapshot, readings, refresh, loading: (k: string) => store.loading(k) };
}
