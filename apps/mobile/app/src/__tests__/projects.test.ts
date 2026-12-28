import type { Favourite } from '../ring/types';
import { strings } from '../strings';
import { projectSections, favouriteKey, isFavourite, projectMatcher } from '../ui/projects';
import { host, snap } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const fav = (hostKey: string, path: string, name = 'n'): Favourite => ({ hostKey, path, name, addedAtMs: 1 });

describe('Projects sections', () => {
  it('lists the favourites of Hosts in the Roster; one of a removed Host is hidden, not deleted', () => {
    const favs = [fav('key-one', '/p/web', 'web'), fav('key-gone', '/p/x', 'x'), fav('key-two', '/p/api', 'api'), fav('key-refused', '/p/refused')];
    const s = snap([
      host('one', online, ready),
      host('two', { kind: 'closed', reason: 'quit' }, { kind: 'offline' }),
      host('refused', online, { kind: 'refused', reason: 'removed' }),
    ]);
    const d = projectSections(s, favs);
    expect(d.favourites.map((f) => [f.favourite.name, f.host.member.name])).toEqual([
      ['web', 'one'],
      ['api', 'two'],
    ]);
    // The list given is untouched: the hidden one is still stored.
    expect(favs).toHaveLength(4);
  });

  it('each Host has its status, and only a Ready one can list its Projects', () => {
    const s = snap([
      host('one', online, ready),
      host('two', { kind: 'closed', reason: 'quit' }, { kind: 'offline' }),
      host('old', online, {
        kind: 'needs-update',
        update: 'daemon',
        ours: { min: 1, max: 1 },
        theirs: { min: 0, max: 0 },
        daemonVersion: '0.9',
      }),
    ]);
    const d = projectSections(s, []);
    expect(d.hosts.map((h) => [h.host.member.name, h.status.label, h.canLoad])).toEqual([
      ['one', strings.host.online, true],
      ['two', strings.host.closed, false],
      ['old', strings.host.updateDaemon, false],
    ]);
  });

  it('matches search terms across Project name, path and Host without changing identity', () => {
    const path = String.raw`D:\Work\Studio\api`;
    const project = { name: 'Checkout service', path };
    expect(projectMatcher('   Tulip STUDIO/api checkout  ')(project, 'Tulip 1')).toBe(true);
    expect(projectMatcher(' tulip 2 ')(project, 'Tulip 1')).toBe(false);
    expect(projectMatcher('  ')(project, 'Tulip 1')).toBe(true);
    expect(project.path).toBe(path);
  });

  it('a favourite is its Host and its exact path', () => {
    const favs = [fav('h1', '/p/web')];
    expect(isFavourite(favs, 'h1', '/p/web')).toBe(true);
    expect(isFavourite(favs, 'h2', '/p/web')).toBe(false);
    expect(isFavourite(favs, 'h1', '/p/web/')).toBe(false);
    expect(isFavourite(favs, 'h1', '/P/web')).toBe(false);
    expect(favouriteKey('a', 'b\nc')).not.toBe(favouriteKey('a\nb', 'c'));
    expect(favouriteKey('h1', '/p/web')).toBe(favouriteKey('h1', '/p/web'));
  });
});
