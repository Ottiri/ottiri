// The Project shown and the search, shared by the Inbox, the Board and the Terminals: a choice
// made in one view holds in the others.
import { createContext, useContext, useEffect, useMemo, useState, type ReactNode } from 'react';
import { useRing } from '../ring/context';
import type { Shown } from './overview';

interface OverviewContextValue extends Shown {
  setProject(name: string | null): void;
  setQuery(q: string): void;
  /** The search field is open. */
  searching: boolean;
  setSearching(on: boolean): void;
}

const OverviewContext = createContext<OverviewContextValue | null>(null);

export function OverviewProvider({ children }: { children: ReactNode }) {
  const { status } = useRing();
  const [project, setProject] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [searching, setSearching] = useState(false);
  const ringId = status.kind === 'paired' ? status.ring.ringId : null;
  // Names of one Ring's Projects never carry over to another.
  useEffect(() => { setProject(null); setQuery(''); setSearching(false); }, [ringId]);
  const value = useMemo(() => ({ project, setProject, query, setQuery, searching, setSearching }), [project, query, searching]);
  return <OverviewContext.Provider value={value}>{children}</OverviewContext.Provider>;
}

export function useOverview(): OverviewContextValue {
  const v = useContext(OverviewContext);
  if (!v) throw new Error('useOverview outside OverviewProvider');
  return v;
}
