// The App lock (user story 49): an opaque cover over every screen after a cold start and
// after time away from the app, until the owner confirms (Face ID, a fingerprint or the
// phone's credential). A gate in the app only: the Daemon cannot observe it, and the keys
// are not bound to it (ADR-0004). The decisions are appLock.ts's; this feeds it the app's
// state, the owner's confirmations and the clocks, and renders the cover.
//
// The cover is in the tree, after the screens (so it is there on the first frame and covers
// the native headers); the screens stay mounted under it, hidden from accessibility and
// touches. Anything that draws in its own window (a Modal, an Alert) must close on
// `useAppLock().locked` (see TerminalActions), and every send checks `isLocked()` (the
// screens' RingClient refuses too: lockedClient.ts).
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { AppState, Keyboard, StyleSheet, View } from 'react-native';
import { RingClientOverride, useRing } from '../ring/context';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import { ThemedButton, ThemedText as Text } from '../ui/ThemedControls';
import * as lock from './appLock';
import { authHeldSince, authInProgress, confirmFresh, instant as now, onAuthSettled } from './biometric';
import { lockGuardedClient } from './lockedClient';

export interface AppLockValue {
  locked: boolean;
  /** Verified: no biometric and no screen lock on this phone, so nothing locks. */
  noScreenLock: boolean;
  /** The timeout in seconds. */
  afterS: number;
  /** Stores a new timeout (no confirmation here: Settings asks for one). Throws a RingError. */
  setAfter(s: number): Promise<void>;
  /** Asks the owner to unlock (the Unlock button). */
  unlock(): void;
  /** The lock as of now (for handlers that run after an await). */
  isLocked(): boolean;
}

const unlocked: AppLockValue = {
  locked: false,
  noScreenLock: false,
  afterS: 300,
  setAfter: async () => {},
  unlock: () => {},
  isLocked: () => false,
};

// Outside an AppLockProvider (screen tests) nothing is locked.
const AppLockContext = createContext<AppLockValue>(unlocked);

export function useAppLock(): AppLockValue {
  return useContext(AppLockContext);
}

export function AppLockProvider({ children }: { children: ReactNode }) {
  const { client, status } = useRing();
  const { palette } = useAppearance();
  // The state lives in a ref, so a check right after a change (isLocked) never sees an old one.
  const state = useRef<lock.LockState | null>(null);
  if (!state.current) {
    // Synchronous: the first frame is already locked, before any screen paints.
    state.current = lock.start({ paired: status.kind === 'paired', afterMs: client.appLockAfterS() * 1000 });
  }
  const [, setTick] = useState(0);
  // Bumped by every reset: a prompt from before answers nothing.
  const cycle = useRef(0);

  const apply = useCallback((f: (s: lock.LockState) => lock.LockState) => {
    const prev = state.current!;
    const next = f(prev);
    if (next !== prev) {
      state.current = next;
      if (!lock.isLocked(prev) && lock.isLocked(next)) {
        // Nobody sees a pairing under the cover: it ends, unless it is already saved.
        client.cancelPairing();
        // Nothing typed into a field under the cover.
        Keyboard.dismiss();
      }
      setTick((t) => t + 1);
    }
  }, [client]);

  const unlock = useCallback(() => {
    if (state.current!.phase !== 'locked') {
      return;
    }
    apply(lock.unlockStart);
    const mine = cycle.current;
    void confirmFresh(strings.appLock.prompt).then((c) => {
      if (cycle.current === mine) {
        apply((s) => lock.unlockResult(s, c));
      }
    });
  }, [apply]);

  const maybePrompt = useCallback(() => {
    if (lock.shouldAutoPrompt(state.current!, AppState.currentState === 'active', authInProgress())) {
      unlock();
    }
  }, [unlock]);

  // Forget, pairing, lost keys.
  const kind = status.kind;
  useEffect(() => {
    const before = state.current;
    apply((s) => lock.ring(s, kind, client.appLockAfterS() * 1000));
    if (kind === 'unpaired' && state.current !== before) {
      cycle.current += 1;
    }
  }, [apply, client, kind]);

  useEffect(() => {
    const sub = AppState.addEventListener('change', (st) => {
      if (st === 'background') {
        apply((s) => lock.background(s, now(), authHeldSince()));
      } else if (st === 'active') {
        apply((s) => lock.active(s, now(), authInProgress()));
        maybePrompt();
      }
    });
    const off = onAuthSettled(() => {
      apply((s) => lock.authSettled(s, now(), AppState.currentState === 'active'));
      // A confirmation of another screen held the lock's own prompt back.
      maybePrompt();
    });
    maybePrompt();
    return () => {
      sub.remove();
      off();
    };
  }, [apply, maybePrompt]);

  const s = state.current;
  const locked = lock.isLocked(s);
  const setAfter = useCallback(
    async (secs: number) => {
      if (lock.isLocked(state.current!)) {
        throw new Error('locked');
      }
      await client.setAppLockAfterS(secs);
      apply((x) => lock.settings(x, secs * 1000));
    },
    [apply, client],
  );
  const isLocked = useCallback(() => lock.isLocked(state.current!), []);
  const guarded = useMemo(() => lockGuardedClient(client, isLocked), [client, isLocked]);
  const value = useMemo<AppLockValue>(
    () => ({ locked, noScreenLock: s.noScreenLock, afterS: Math.round(s.afterMs / 1000), setAfter, unlock, isLocked }),
    [locked, s.noScreenLock, s.afterMs, setAfter, unlock, isLocked],
  );

  return (
    <AppLockContext.Provider value={value}>
      <RingClientOverride client={guarded}>
        <View
          testID="app-content"
          style={[styles.content, { backgroundColor: palette.bg }]}
          importantForAccessibility={locked ? 'no-hide-descendants' : 'auto'}
          accessibilityElementsHidden={locked}
          pointerEvents={locked ? 'none' : 'auto'}
        >
          {children}
        </View>
        {locked ? <LockScreen state={s} onUnlock={unlock} /> : null}
      </RingClientOverride>
    </AppLockContext.Provider>
  );
}

function outcomeText(o: lock.Outcome | undefined): string | null {
  switch (o) {
    case 'cancelled':
      return strings.appLock.cancelled;
    case 'failed':
      return strings.appLock.failed;
    case 'expired':
      return strings.appLock.expired;
    case 'unavailable':
      return strings.appLock.unavailable;
    default:
      return null;
  }
}

/** The cover: the app's name, why it is still locked, and Unlock. Never any Ring data. */
function LockScreen({ state, onUnlock }: { state: lock.LockState; onUnlock: () => void }) {
  const { palette } = useAppearance();
  const message = outcomeText(state.outcome);
  const busy = state.phase === 'unlocking';
  return (
    <View testID="app-lock" style={[styles.cover, { backgroundColor: palette.bg }]} accessibilityViewIsModal>
      <Text style={styles.title} accessibilityRole="header">
        {strings.appLock.title}
      </Text>
      {message ? (
        <Text testID="app-lock-message" style={[styles.message, { color: palette.danger }]}>
          {message}
        </Text>
      ) : null}
      <ThemedButton testID="app-lock-unlock" title={strings.appLock.unlock} disabled={busy} onPress={onUnlock} />
    </View>
  );
}

const styles = StyleSheet.create({
  content: { flex: 1 },
  cover: {
    position: 'absolute',
    top: 0,
    left: 0,
    right: 0,
    bottom: 0,
    alignItems: 'center',
    justifyContent: 'center',
    padding: 24,
    gap: 16,
    zIndex: 1000,
    elevation: 1000,
  },
  title: { fontSize: 20, fontWeight: '600', textAlign: 'center' },
  message: { textAlign: 'center' },
});
