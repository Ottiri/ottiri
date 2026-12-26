import { createContext, useContext, useRef, useState, type ReactNode } from 'react';
import { defaultChatPreferences, loadChatPreferences, saveChatPreferences, type ChatPreferences } from './chatPreferencesStorage';

interface Value {
  preferences: ChatPreferences;
  saving: boolean;
  error: boolean;
  change(next: ChatPreferences): Promise<void>;
}
const Context = createContext<Value | null>(null);
export function useChatPreferences(): Value {
  return useContext(Context) ?? { preferences: defaultChatPreferences, saving: false, error: false, change: async () => {} };
}
export function ChatPreferencesProvider({ children }: { children: ReactNode }) {
  const [initial] = useState(loadChatPreferences);
  const [preferences, setPreferences] = useState(initial.preference);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState(initial.loadFailed);
  const busy = useRef(false);
  const change = async (next: ChatPreferences) => {
    if (busy.current) return;
    busy.current = true; setSaving(true);
    try { await saveChatPreferences(next); setPreferences(next); setError(false); }
    catch { setError(true); }
    finally { busy.current = false; setSaving(false); }
  };
  return <Context.Provider value={{ preferences, saving, error, change }}>{children}</Context.Provider>;
}
