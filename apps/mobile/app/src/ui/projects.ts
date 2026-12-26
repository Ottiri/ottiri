// Projects logic, without React: its Favourites and Host sections, and the key a
// favourite is known by (the Host and the exact path).
import type { Favourite, Host, Link, ProjectChoice, Snapshot } from '../ring/types';
import { hostStatus, type Tone } from './hostStatus';

/** A favourite's identity: its Host's sign key and its exact path (`/p/a` is not `/p/a/`). */
export function favouriteKey(hostKey: string, path: string): string {
  return JSON.stringify([hostKey, path]);
}

/** Whether Project `path` of Host `hostKey` is starred. */
export function isFavourite(favourites: readonly Favourite[], hostKey: string, path: string): boolean {
  const k = favouriteKey(hostKey, path);
  return favourites.some((f) => favouriteKey(f.hostKey, f.path) === k);
}

export interface FavouriteRow {
  favourite: Favourite;
  host: Host;
}

export interface HostRow {
  host: Host;
  status: { label: string; tone: Tone };
  /** Its Projects can be listed now (its session is Ready). */
  canLoad: boolean;
}

export interface ProjectSections {
  favourites: FavouriteRow[];
  hosts: HostRow[];
}

/**
 * A favourite is hidden, not deleted, while its Host is absent or refuses this phone.
 * Forget clears the stored favourites.
 */
export function projectSections(snapshot: Snapshot, favourites: readonly Favourite[], link: Link = snapshot.link): ProjectSections {
  const byKey = new Map(snapshot.hosts.map((h) => [h.member.signKey, h]));
  const favs: FavouriteRow[] = [];
  for (const f of favourites) {
    const host = byKey.get(f.hostKey);
    if (host && host.session.kind !== 'refused') {
      favs.push({ favourite: f, host });
    }
  }
  return {
    favourites: favs,
    hosts: snapshot.hosts.map((host) => ({
      host,
      status: hostStatus(host, link),
      canLoad: hasCurrentHostSession(host, link),
    })),
  };
}

export function hasCurrentHostSession(host: Host | undefined, link: Link): boolean {
  return link.kind === 'connected' && host?.session.kind === 'ready' && !host.stale;
}

/** Each search term can match the Project's name, path or Host name. Paths remain exact for routing. */
export function projectMatcher(query: string) {
  const normalize = (text: string) => text.toLowerCase().replace(/\\/g, '/');
  const terms = normalize(query).trim().split(/\s+/).filter(Boolean);
  return (project: Pick<ProjectChoice, 'name' | 'path'>, hostName: string): boolean => {
    if (terms.length === 0) return true;
    const fields = [project.name, project.path, hostName].map(normalize);
    return terms.every(term => fields.some(field => field.includes(term)));
  };
}
