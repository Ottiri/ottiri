// Push for the screens: runs the enrollment sync (manager.ts) while paired, whenever the
// app becomes active, when the token changes, when this phone's own entitlement changes and
// when Settings asks; and cleans up after Forget. Outside the App lock (a sync shows nothing
// and sends nothing to a Host; decrypting a push never runs here). The registration itself
// is the gateway controller's (`registerDevice`): one path for both (ADR-0010).
//
// Every native token operation goes through one queue, so a token deletion that Forget
// started finishes before the next sync asks for a token. A sync started for an earlier
// Ring, identity or Forget is dropped (`epoch`); the core refuses its commit too.
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { AppState, Platform } from 'react-native';
import { OttiriPush, type PushPermission, type OttiriPushModule } from '../../modules/ottiri-push/src';
import { useRing } from '../ring/context';
import { useGateway } from '../gateway/GatewayProvider';
import { PUSH_OFFERED } from '../gateway/config';
import type { DeviceRegistration, PushDevice } from '../gateway/controller';
import { syncPush, type PushStatus } from './manager';
import { pushTexts } from './texts';

export interface PushContextValue {
  /** `null` until the first sync finished. */
  status: PushStatus | null;
  /** Runs a sync now (`force`: register even when the last one is still good). */
  refresh(force?: boolean): Promise<void>;
  /** Asks the OS for the permission, then syncs. */
  requestPermission(): Promise<PushPermission>;
  openSettings(): void;
  /** The push module is built in (not in Expo Go or tests). */
  available: boolean;
  /** Ottiri can send notifications to this system at all (gateway/config.ts). */
  offered: boolean;
}

const PushContext = createContext<PushContextValue | null>(null);

export interface PushProviderProps {
  children: ReactNode;
  /** Tests: this instead of the native module. */
  native?: OttiriPushModule | null;
  /** Tests: this instead of the gateway controller's `registerDevice`. */
  register?: (device: PushDevice) => Promise<DeviceRegistration>;
  now?: () => number;
  /** Tests: whether notifications are offered on this system. */
  offered?: boolean;
}

export function PushProvider({ children, native, register, now, offered = PUSH_OFFERED[Platform.OS === 'ios' ? 'ios' : 'android'] }: PushProviderProps) {
  const { client, status: device, snapshot } = useRing();
  const subscription = useGateway();
  const mod = !offered ? null : native === undefined ? OttiriPush : native;
  const [status, setStatus] = useState<PushStatus | null>(null);
  const controller = subscription?.controller ?? null;
  // The latest one, read when a sync registers (a sync never restarts for a new controller).
  const registerRef = useRef<((device: PushDevice) => Promise<DeviceRegistration>) | null>(null);
  registerRef.current = register ?? (controller ? (d) => controller.registerDevice(d) : null);

  const ringId = device.kind === 'paired' ? device.ring.ringId : null;
  const identity = device.kind === 'paired' ? device.ring.me.signKey : null;
  // This phone's own entitlement (never the Ring's Hosted pass): a new one starts a sync.
  const own = snapshot.ownEntitlement;
  const ownKey = own ? `${own.ref}\n${own.tier}\n${own.entitledUntil}` : null;

  // The Ring a sync runs for: a change makes every sync in flight stale.
  const epoch = useRef(0);
  const ringKey = `${ringId ?? ''}\n${identity ?? ''}`;
  const lastRing = useRef(ringKey);
  // Native token operations, one at a time.
  const nativeQueue = useRef<Promise<unknown>>(Promise.resolve());
  const enqueueNative = useCallback(<T,>(f: () => Promise<T>): Promise<T> => {
    const p = nativeQueue.current.then(f, f);
    nativeQueue.current = p.catch(() => undefined);
    return p;
  }, []);
  const running = useRef<Promise<void> | null>(null);
  const again = useRef<boolean | null>(null);

  const runSync = useCallback(
    async (force: boolean): Promise<void> => {
      if (!mod) {
        return;
      }
      const mine = epoch.current;
      const s = await syncPush({
        native: {
          permission: () => mod.permission(),
          getToken: () => enqueueNative(() => mod.getToken()),
        },
        client,
        register: registerRef.current ? (d) => registerRef.current?.(d) ?? Promise.resolve({ kind: 'unavailable' }) : null,
        texts: pushTexts(),
        now: now ?? Date.now,
        isCurrent: () => epoch.current === mine,
        force: force || mod.takeTokenChanged(),
      });
      if (s && epoch.current === mine) {
        setStatus(s);
      }
    },
    [mod, client, enqueueNative, now],
  );

  /** One sync at a time; a request while one runs runs once more after it. */
  const refreshSync = useCallback(
    async (force = false): Promise<void> => {
      if (running.current) {
        again.current = (again.current ?? false) || force;
        return running.current;
      }
      const loop = async () => {
        let f = force;
        for (;;) {
          try {
            await runSync(f);
          } catch {
            // syncPush never throws; a native module error is retried on the next trigger.
          }
          if (again.current === null) {
            return;
          }
          f = again.current;
          again.current = null;
        }
      };
      running.current = loop().finally(() => {
        running.current = null;
      });
      return running.current;
    },
    [runSync],
  );

  /**
   * `refreshSync`, while the gateway controller holds its own check of this phone's proof
   * back: what this sync registers (with the destination) is not registered a second time.
   */
  const refresh = useCallback(
    async (force = false): Promise<void> => {
      const release = controller?.holdOwnCheck();
      try {
        await refreshSync(force);
      } finally {
        release?.();
      }
    },
    [refreshSync, controller],
  );

  // A new Ring or identity (pairing, Forget): syncs in flight are stale. After Forget, the
  // token is deleted and the notifications removed, before any later sync asks for a token.
  useEffect(() => {
    if (lastRing.current === ringKey) {
      return;
    }
    const wasPaired = lastRing.current !== '\n';
    lastRing.current = ringKey;
    epoch.current += 1;
    setStatus(null);
    if (wasPaired && mod) {
      const m = mod;
      void enqueueNative(async () => {
        m.clearDelivered();
        await m.deleteToken();
      });
    }
  }, [ringKey, mod, enqueueNative]);

  // While paired: now, on every return to the foreground, on a new token, on a new
  // entitlement of this phone, and once the gateway controller is there (`refresh`
  // changes with it, so this effect runs again).
  useEffect(() => {
    if (!ringId || !mod) {
      return;
    }
    if (AppState.currentState === 'active') {
      void refresh();
    }
    const sub = AppState.addEventListener('change', (s) => {
      if (s === 'active') {
        void refresh();
      }
    });
    // A new token: one forced sync, only when the native side says the token really changed
    // (an event for the same token again, as asking APNs gives, must not loop a sync that
    // asks again).
    const tok = mod.addListener?.('onToken', () => {
      if (mod.takeTokenChanged()) {
        void refresh(true);
      }
    });
    return () => {
      sub.remove();
      tok?.remove();
    };
  }, [ringId, identity, mod, refresh]);

  useEffect(() => {
    if (ringId && mod && ownKey && AppState.currentState === 'active') {
      void refresh();
    }
  }, [ownKey]); // eslint-disable-line react-hooks/exhaustive-deps

  // What a Host lists decides which of its notifications stay: what was seen on another device, or
  // is over, goes as soon as this phone hears it.
  const kept = useRef(new Map<string, string>());
  useEffect(() => {
    if (!mod) {
      return;
    }
    for (const h of snapshot.hosts) {
      // Ready, but nothing listed yet: that says nothing about what it showed before.
      const listed = h.syncedAtMs !== undefined && !h.stale;
      if (!h.pushThread || !h.features?.notices || !listed || h.session.kind !== 'ready') {
        continue;
      }
      const open = h.terminals.flatMap((t) => t.notices ?? []).filter((n) => !n.seen).map((n) => n.id);
      const now = `${h.listRevision} ${open.join(' ')}`;
      if (kept.current.get(h.pushThread) !== now) {
        kept.current.set(h.pushThread, now);
        mod.keepNotices(h.pushThread, open);
      }
    }
  }, [mod, snapshot.hosts]);

  const requestPermission = useCallback(async (): Promise<PushPermission> => {
    if (!mod) {
      return 'denied';
    }
    const p = await mod.requestPermission();
    await refresh(true);
    return p;
  }, [mod, refresh]);

  const openSettings = useCallback(() => mod?.openSettings(), [mod]);

  const value = useMemo(
    () => ({ status, refresh, requestPermission, openSettings, available: !!mod, offered }),
    [status, refresh, requestPermission, openSettings, mod, offered],
  );
  return <PushContext.Provider value={value}>{children}</PushContext.Provider>;
}

/** Push for the screens; `null` outside a PushProvider. */
export function usePush(): PushContextValue | null {
  return useContext(PushContext);
}
