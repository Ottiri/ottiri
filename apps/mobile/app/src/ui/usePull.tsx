// Pull to refresh, the same on every list: the system's own indicator, one light tap when it
// starts, and an end in every case. What a refresh does is in the core (`RingClient.refresh`).
import * as Haptics from 'expo-haptics';
import { useCallback, useEffect, useRef, useState } from 'react';
import { AccessibilityInfo, Platform, RefreshControl } from 'react-native';
import { useRing } from '../ring/context';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';

/** Shown at least this long: the answer often comes in a few milliseconds. */
export const PULL_SHOWN_MS = 500;
/** Over by then, whatever does not answer. */
export const PULL_LIMIT_MS = 10_000;

/** iOS gives the tap itself, with its own refresh control. Android's follows the phone's setting. */
function tap() {
  if (Platform.OS === 'android') {
    void Haptics.performAndroidHapticsAsync(Haptics.AndroidHaptics.Context_Click).catch(() => {});
  }
}

const wait = (ms: number) => new Promise<void>((done) => setTimeout(done, ms));

/**
 * `more`: what this list reads for itself, beside the connections and what the computers send.
 * `refreshControl` is for the list's own property.
 */
export function usePull(more?: () => unknown) {
  const { client } = useRing();
  const { isLocked, locked } = useAppLock();
  const { palette } = useAppearance();
  const [pulling, setPulling] = useState(false);
  // The refresh on its way: a second pull starts nothing, and a late end ends only its own.
  const running = useRef<object | null>(null);
  const end = useCallback((one: object | null) => {
    if (one === null || running.current === one) {
      running.current = null;
      setPulling(false);
    }
  }, []);
  useEffect(() => {
    if (locked) {
      end(null);
    }
  }, [locked, end]);
  useEffect(() => () => {
    running.current = null;
  }, []);
  const pull = async () => {
    if (running.current || isLocked()) {
      return;
    }
    const one = {};
    running.current = one;
    setPulling(true);
    tap();
    AccessibilityInfo.announceForAccessibility(strings.overview.refreshing);
    // What fails says so in the connection line and at each computer.
    const quiet = async (what: () => unknown) => {
      try {
        await what();
      } catch {}
    };
    const all = Promise.all([wait(PULL_SHOWN_MS), quiet(() => client.refresh()), quiet(() => more?.())]);
    await Promise.race([all, wait(PULL_LIMIT_MS)]);
    end(one);
  };
  const refreshControl = (
    <RefreshControl
      refreshing={pulling}
      onRefresh={() => void pull()}
      tintColor={palette.accentText}
      colors={[palette.accent]}
      progressBackgroundColor={palette.surface}
    />
  );
  return { pulling, pull, refreshControl };
}
