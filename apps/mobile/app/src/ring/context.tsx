import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from 'react';
import { usePathname, useRouter } from 'expo-router';
import { AppState } from 'react-native';
import { authInProgress, onAuthSettled } from '../security/biometric';
import { clearReplies } from '../ui/replyStore';
import type { DeviceStatus, RingClient, Snapshot } from './types';

interface RingContextValue {
  client: RingClient;
  status: DeviceStatus;
  snapshot: Snapshot;
  /** Reads the status again (after pairing or forgetting). */
  refresh: () => DeviceStatus;
}

const RingContext = createContext<RingContextValue | null>(null);

/** Connects while the app is in the foreground and paired; disconnects in the background. */
export function RingProvider({ client, children }: { client: RingClient; children: ReactNode }) {
  const [status, setStatus] = useState<DeviceStatus>(() => client.status());
  const [snapshot, setSnapshot] = useState<Snapshot>(() => client.snapshot());

  const refresh = useCallback(() => {
    const s = client.status();
    setStatus(s);
    return s;
  }, [client]);

  useEffect(() => {
    const unsubscribe = client.subscribe((s) => {
      setSnapshot(s);
      // An interrupted join finishes by itself, outside the Pairing screen: a snapshot may
      // mean a new device status.
      refresh();
    });
    return () => {
      unsubscribe();
      client.dispose();
      // Replies (drafts, pending) belong to this client's Ring.
      clearReplies();
    };
  }, [client, refresh]);

  // Chat View replies are kept in memory per Terminal: none survive Forget, pairing with
  // another Ring or this phone's removal, and outcomes on their way then are dropped.
  const ringId = status.kind === 'paired' ? status.ring.ringId : null;
  useEffect(() => () => clearReplies(), [ringId]);
  const removed = snapshot.link.kind === 'removed';
  const unpaired = status.kind === 'unpaired';
  useEffect(() => {
    if (removed || unpaired) {
      clearReplies();
    }
  }, [removed, unpaired]);

  const paired = status.kind === 'paired';
  useEffect(() => {
    if (!paired) {
      return;
    }
    // Connects still starting; a later disconnect supersedes them in the core.
    let pending = 0;
    const connect = () => {
      pending += 1;
      client
        .connect()
        .catch(() => {
          // KeysUnavailable and the like show up in the status.
          refresh();
        })
        .finally(() => {
          pending = Math.max(0, pending - 1);
        });
    };
    const disconnect = () => {
      pending = 0;
      void client.disconnect();
    };
    // Relay sessions only in the foreground: a connection starts only while the app is
    // active (never while inactive, unknown or in the background). `background` ends it;
    // `inactive` keeps one that is established (a transient overlay on iOS) but cancels one
    // still starting, so no session is left over from a connect the app no longer wants.
    if (AppState.currentState === 'active') {
      client.setForeground(true);
      connect();
    } else {
      client.setForeground(false);
    }
    // The owner's confirmation prompt can take the app out of the foreground by itself
    // (security/biometric.ts): what that means waits until the prompt settles, and only a
    // background still in effect then ends the connection.
    let held = false;
    const sub = AppState.addEventListener('change', (state) => {
      // Push foreground follows `active` alone, apart from the connection: an inactive app
      // (iOS Control Center, Face ID) keeps its connection but is not in front, so another
      // phone of the Ring still gets the push.
      client.setForeground(state === 'active');
      if (state === 'active') {
        held = false;
        connect();
      } else if (state === 'background' || pending > 0) {
        if (authInProgress()) {
          held = true;
        } else {
          disconnect();
        }
      }
    });
    const offAuth = onAuthSettled(() => {
      if (held && !authInProgress()) {
        held = false;
        if (AppState.currentState !== 'active') {
          disconnect();
        }
      }
    });
    return () => {
      sub.remove();
      offAuth();
    };
  }, [client, paired, refresh]);

  const value = useMemo(() => ({ client, status, snapshot, refresh }), [client, status, snapshot, refresh]);
  return <RingContext.Provider value={value}>{children}</RingContext.Provider>;
}

/**
 * The screens below see `client` in place of the Ring's own (the App lock's guard, which
 * refuses to send anything while the app is locked).
 */
export function RingClientOverride({ client, children }: { client: RingClient; children: ReactNode }) {
  const v = useRing();
  const value = useMemo(() => ({ ...v, client }), [v, client]);
  return <RingContext.Provider value={value}>{children}</RingContext.Provider>;
}

export function useRing(): RingContextValue {
  const v = useContext(RingContext);
  if (!v) {
    throw new Error('useRing outside RingProvider');
  }
  return v;
}

/** Where the app starts, for a device status. */
export function routeFor(status: DeviceStatus): '/pair' | '/inbox' | '/recover' {
  switch (status.kind) {
    case 'paired':
      return '/inbox';
    case 'keys-unavailable':
      return '/recover';
    default:
      return '/pair';
  }
}

/**
 * Lives in the root layout, so the device status routes from any screen: lost keys go to
 * recovery (also after a failed connect or pairing), an unpaired phone leaves every screen
 * for Pairing.
 */
export function StatusRouter() {
  const { status } = useRing();
  const pathname = usePathname();
  const router = useRouter();
  useEffect(() => {
    if (status.kind === 'keys-unavailable') {
      if (pathname !== '/recover') {
        router.replace('/recover');
      }
    } else if (status.kind === 'unpaired') {
      // Every screen but Pairing needs a Ring: an unpaired phone leaves it, whatever it is.
      // Leaving unmounts the screen, which cancels its pending confirmations and sheets.
      if (pathname !== '/pair') {
        router.replace('/pair');
      }
    } else if (pathname === '/recover' || pathname === '/pair') {
      router.replace('/inbox');
    }
  }, [status, pathname, router]);
  return null;
}
