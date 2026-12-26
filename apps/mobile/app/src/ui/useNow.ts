import { useFocusEffect } from 'expo-router';
import { useCallback, useState } from 'react';
import { AppState } from 'react-native';

/** The time for "4 min ago", moved on every 30 s while the screen is seen. */
export function useNow(): number {
  const [now, setNow] = useState(Date.now);
  useFocusEffect(useCallback(() => {
    setNow(Date.now());
    const timer = setInterval(() => {
      if (AppState.currentState === 'active') setNow(Date.now());
    }, 30_000);
    const app = AppState.addEventListener('change', (state) => {
      if (state === 'active') setNow(Date.now());
    });
    return () => { clearInterval(timer); app.remove(); };
  }, []));
  return now;
}
