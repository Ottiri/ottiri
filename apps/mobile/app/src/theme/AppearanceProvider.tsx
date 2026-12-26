import { createContext, useCallback, useContext, useEffect, useMemo, useReducer, useRef, useState, type ReactNode } from 'react';
import { Appearance, AppState, useColorScheme } from 'react-native';
import { palettes, type AppearanceMode, type Palette } from './palette';
import { loadAppearance, saveAppearance, type AppearancePreference } from './storage';
export type { AppearancePreference } from './storage';

export interface AppearanceValue {
  preference: AppearancePreference;
  mode: AppearanceMode;
  palette: Palette;
  saving: boolean;
  error: 'load' | 'save' | null;
  change(preference: AppearancePreference): Promise<void>;
}

function modeFor(scheme: string | null | undefined): AppearanceMode {
  return scheme === 'dark' ? 'dark' : 'light';
}

// Isolated screen tests can use System without mounting a second production provider.
const AppearanceContext = createContext<AppearanceValue | null>(null);
export function useAppearance(): AppearanceValue {
  const value = useContext(AppearanceContext);
  return value ?? {
    preference: 'system', mode: modeFor(Appearance.getColorScheme()),
    palette: palettes[modeFor(Appearance.getColorScheme())],
    saving: false, error: null, change: async () => {},
  };
}

export function AppearanceProvider({ children }: { children: ReactNode }) {
  const [initial] = useState(loadAppearance);
  const [preference, setPreference] = useState(initial.preference);
  const nativeScheme = useColorScheme();
  const [, resampleCachedScheme] = useReducer((tick: number) => tick + 1, 0);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<AppearanceValue['error']>(initial.loadFailed ? 'load' : null);
  const inFlight = useRef(false);
  const committed = useRef(initial.preference);

  useEffect(() => {
    const appState = AppState.addEventListener('change', (state) => {
      if (state === 'active') {
        // Best effort only: RN's public getter is cached, NOT a native resample API.
        // Actual delayed native notifications remain authoritative after foregrounding.
        resampleCachedScheme();
      }
    });
    return () => appState.remove();
  }, []);

  useEffect(() => {
    // Only initialization/preference transitions, never OS notifications or foreground events.
    // Clearing an override may initially return its OLD value. Native notifications settle
    // System asynchronously; an explicit preference never depends on these notifications.
    Appearance.setColorScheme(preference === 'system' ? 'unspecified' : preference);
    resampleCachedScheme();
  }, [preference]);

  const change = useCallback(async (next: AppearancePreference) => {
    if (inFlight.current || (next === committed.current && error === null)) return;
    inFlight.current = true;
    setSaving(true);
    try {
      await saveAppearance(next);
      committed.current = next;
      setPreference(next);
      setError(null);
    } catch {
      setError('save');
    } finally {
      inFlight.current = false;
      setSaving(false);
    }
  }, [error]);

  const mode = preference === 'system' ? modeFor(nativeScheme) : preference;
  const value = useMemo<AppearanceValue>(() => ({
    preference, mode, palette: palettes[mode], saving, error, change,
  }), [preference, mode, saving, error, change]);
  return <AppearanceContext.Provider value={value}>{children}</AppearanceContext.Provider>;
}
