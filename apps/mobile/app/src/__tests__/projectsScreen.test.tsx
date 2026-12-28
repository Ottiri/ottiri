import { Stack, useLocalSearchParams } from 'expo-router';
import { act, fireEvent, renderRouter, screen, within } from 'expo-router/testing-library';
import { Text } from 'react-native';
import Projects from '../app/projects';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Host, ProjectChoice, RingClient } from '../ring/types';
import { strings } from '../strings';
import { host, snap } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const away = { kind: 'closed' as const, reason: 'quit' };

const projects: ProjectChoice[] = [
  { path: '/home/dev/web', name: 'web', lastActive: '', agents: ['claude'] },
  { path: '/home/dev/api', name: 'api', lastActive: '', agents: ['codex'] },
];

function ProjectStub() {
  const p = useLocalSearchParams<{ host: string; path: string; name: string }>();
  return <Text testID="project-screen">{JSON.stringify([p.host, p.path, p.name])}</Text>;
}

function start(hosts: Host[], prep: (f: FakeRingClient) => void = () => {}) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.projects.set('key-one', projects);
  prep(fake);
  fake.emit(snap(hosts));
  renderRouter(
    {
      _layout: () => (
        <RingProvider client={fake}>
          <Stack />
        </RingProvider>
      ),
      inbox: () => <Text>Inbox</Text>,
      projects: Projects,
      new: () => <Text testID="new-screen">new</Text>,
      settings: () => <Text testID="settings-screen">settings</Text>,
      'project/[host]': ProjectStub,
      pair: () => <Text>pair</Text>,
    },
    { initialUrl: '/inbox' },
  );
  return fake;
}

async function settle() {
  await act(async () => {
    for (let i = 0; i < 6; i += 1) {
      await Promise.resolve();
    }
  });
}

async function openProjects() {
  act(() => require('expo-router').router.push('/projects'));
  await settle();
  expect(screen.getByTestId('projects-list')).toBeTruthy();
}

const two = () => [host('one', online, ready), host('two', away, { kind: 'offline' })];
const listCalls = (fake: FakeRingClient) => fake.calls.filter(c => c.startsWith('listProjects:'));
const search = (query: string) => fireEvent.changeText(screen.getByTestId('projects-search'), query);

describe('Projects tab', () => {
  it('shows existing work on the first visit and only loads while focused', async () => {
    const fake = start(two());
    expect(listCalls(fake)).toEqual([]);
    await openProjects();
    expect(screen.getByText(strings.projects.favourites)).toBeTruthy();
    expect(screen.getByTestId('projects-no-favourites').props.children).toBe(strings.projects.noFavourites);
    expect(screen.getByText(strings.projects.byHost)).toBeTruthy();
    expect(screen.getByTestId('projects-host-status-one').props.children).toBe(strings.host.online);
    expect(screen.getByTestId('projects-host-one').props.accessibilityState.expanded).toBe(true);
    expect(screen.getByTestId('projects-project-one-web')).toBeTruthy();
    expect(screen.getByTestId('projects-host-status-two').props.children).toContain(strings.host.closed);
    expect(listCalls(fake)).toEqual(['listProjects:key-one']);
  });

  it('an offline Host shows its status and does not expand or load', async () => {
    const fake = start(two());
    await openProjects();
    fireEvent.press(screen.getByTestId('projects-host-two'));
    await settle();
    expect(screen.getByTestId('projects-host-two').props.accessibilityState).toEqual({ expanded: false, disabled: true });
    expect(listCalls(fake)).toEqual(['listProjects:key-one']);
  });

  it('expanding or collapsing a Host does not list its Projects again', async () => {
    const fake = start(two(), (f) => {
      f.holdProjects = true;
    });
    await openProjects();
    expect(screen.getByTestId('projects-projects-loading-one').props.children).toBe(strings.projects.projectsLoading);
    await act(async () => fake.releaseProjects('key-one'));
    await settle();
    expect(screen.getByTestId('projects-project-one-web')).toBeTruthy();
    expect(screen.getByTestId('projects-project-one-api')).toBeTruthy();
    // Collapsed and expanded again: the list kept, not asked again.
    fireEvent.press(screen.getByTestId('projects-host-one'));
    expect(screen.queryByTestId('projects-project-one-web')).toBeNull();
    fireEvent.press(screen.getByTestId('projects-host-one'));
    await settle();
    expect(screen.getByTestId('projects-project-one-web')).toBeTruthy();
    expect(fake.calls.filter((c) => c === 'listProjects:key-one')).toHaveLength(1);
  });

  it('a failed or empty list says so; a failed one loads again on a tap', async () => {
    const fake = start(two(), (f) => {
      f.failProjects.set('key-one', { kind: 'network', message: 'timeout' });
    });
    await openProjects();
    expect(screen.getByText(strings.projects.projectsFailed('one'))).toBeTruthy();
    fake.projects.set('key-one', []);
    fireEvent.press(screen.getByTestId('projects-projects-failed-one'));
    await settle();
    expect(screen.getByTestId('projects-no-projects-one').props.children).toBe(strings.projects.noProjects('one'));
  });

  it('the star stores a favourite and moves the Project into Favourites; again removes it', async () => {
    const fake = start(two());
    await openProjects();
    const starWeb = () => screen.getByTestId('projects-star-one-web');
    expect(starWeb().props.accessibilityLabel).toBe(strings.projects.favouriteA11y(false, 'web', 'one', '/home/dev/web'));
    expect(starWeb().props.accessibilityState.checked).toBe(false);
    fireEvent.press(starWeb());
    await settle();
    expect(fake.calls).toContain('setFavourite:key-one:/home/dev/web:true');
    expect(fake.favs.map((f) => [f.hostKey, f.path, f.name])).toEqual([['key-one', '/home/dev/web', 'web']]);
    expect(screen.getByTestId('projects-fav-web')).toBeTruthy();
    expect(screen.queryByTestId('projects-no-favourites')).toBeNull();
    expect(starWeb().props.accessibilityLabel).toBe(strings.projects.favouriteA11y(true, 'web', 'one', '/home/dev/web'));
    expect(starWeb().props.accessibilityState.checked).toBe(true);
    fireEvent.press(screen.getByTestId('projects-fav-star-web'));
    await settle();
    expect(fake.calls).toContain('setFavourite:key-one:/home/dev/web:false');
    expect(screen.queryByTestId('projects-fav-web')).toBeNull();
  });

  it('a favourite of a Host no longer in the Roster is hidden, not deleted', async () => {
    const fake = start(two(), (f) => {
      f.favs = [
        { hostKey: 'key-gone', path: '/p/x', name: 'x', addedAtMs: 1 },
        { hostKey: 'key-two', path: '/p/api', name: 'api2', addedAtMs: 2 },
      ];
    });
    await openProjects();
    expect(screen.queryByTestId('projects-fav-x')).toBeNull();
    // An offline Host's favourite stays, with its stored name.
    expect(screen.getByTestId('projects-fav-api2')).toBeTruthy();
    expect(fake.favs).toHaveLength(2);
  });

  it('a Project tap leaves Projects and opens its past sessions', async () => {
    start(two());
    await openProjects();
    fireEvent.press(screen.getByTestId('projects-project-one-api'));
    await settle();
    expect(screen).toHavePathname('/project/key-one');
    expect(screen.getByTestId('project-screen').props.children).toBe(JSON.stringify(['key-one', '/home/dev/api', 'api']));
    expect(screen.queryByTestId('projects-list')).toBeNull();
  });

  it('a favourite tap opens its past sessions', async () => {
    start(two(), (f) => {
      f.favs = [{ hostKey: 'key-one', path: '/home/dev/my web#1', name: 'my web', addedAtMs: 1 }];
    });
    await openProjects();
    fireEvent.press(screen.getByTestId('projects-fav-my web'));
    await settle();
    expect(screen.getByTestId('project-screen').props.children).toBe(
      JSON.stringify(['key-one', '/home/dev/my web#1', 'my web']),
    );
  });

  it('searches collapsed Hosts, then restores browse collapse after clearing or returning to the tab', async () => {
    const path = String.raw`D:\engineering\a-very-long-parent-with-a-prefix\other\api`;
    const fake = start([host('one', online, ready), host('two', online, ready)], f => {
      f.projects.set('key-two', [{ ...projects[1], path }]);
    });
    await openProjects();
    expect(listCalls(fake)).toEqual(['listProjects:key-one', 'listProjects:key-two']);
    fireEvent.press(screen.getByTestId('projects-host-two'));
    expect(screen.queryByTestId('projects-project-two-api')).toBeNull();
    search('TWO other/api');
    const row = screen.getByTestId('projects-project-two-api');
    expect(within(row).getByText(path).props.ellipsizeMode).toBe('head');
    expect(row.props.accessibilityLabel).toBe(strings.projects.projectA11y('api', 'two', path, false));
    expect(screen.queryByTestId('projects-project-one-api')).toBeNull();
    search('web');
    expect(screen.getByTestId('projects-project-one-web')).toBeTruthy();
    expect(screen.queryByTestId('projects-project-two-api')).toBeNull();
    search('missing');
    expect(screen.getByText(strings.projects.noMatches)).toBeTruthy();
    expect(listCalls(fake)).toHaveLength(2);
    fireEvent.press(screen.getByLabelText(strings.projects.clearSearch));
    expect(screen.getByTestId('projects-host-two').props.accessibilityState.expanded).toBe(false);
    act(() => require('expo-router').router.push('/new'));
    await settle();
    act(() => require('expo-router').router.back());
    await settle();
    expect(screen.getByTestId('projects-host-two').props.accessibilityState.expanded).toBe(false);
    expect(screen.queryByTestId('projects-project-two-api')).toBeNull();
    expect(screen.getByTestId('projects-project-one-api')).toBeTruthy();
  });

  it('limits concurrent Host loads, skips invalidated queued Hosts, and searches the rest', async () => {
    const readyHosts = ['one', 'two', 'three', 'four', 'five', 'six'].map(name => host(name, online, ready));
    const fake = start(readyHosts, f => {
      f.holdProjects = true;
      f.projects.set('key-five', [{ ...projects[0], name: 'last-result' }]);
    });
    await openProjects();
    expect(listCalls(fake)).toEqual(['listProjects:key-one', 'listProjects:key-two', 'listProjects:key-three']);
    search('last-result');
    expect(screen.getByText(strings.projects.searching)).toBeTruthy();
    expect(screen.queryByText(strings.projects.noMatches)).toBeNull();
    act(() => fake.emit(snap(readyHosts.filter(h => h.member.name !== 'four'))));
    await act(async () => fake.releaseProjects('key-two'));
    expect(listCalls(fake).slice(3)).toEqual(['listProjects:key-five']);
    await act(async () => fake.releaseProjects('key-five'));
    expect(listCalls(fake).slice(3)).toEqual(['listProjects:key-five', 'listProjects:key-six']);
    expect(screen.getByTestId('projects-project-five-last-result')).toBeTruthy();
    await act(async () => {
      fake.releaseProjects('key-one');
      fake.releaseProjects('key-three');
      fake.releaseProjects('key-six');
    });
    expect(screen.queryByText(strings.projects.searching)).toBeNull();
  });

  it('remembers the revealed browse batch after returning from a Project but resets search', async () => {
    const many = Array.from({ length: 30 }, (_, i) => ({ ...projects[0], name: `project-${i}`, path: `/work/${i}` }));
    const fake = start([host('one', online, ready)], f => f.projects.set('key-one', many));
    await openProjects();
    expect(screen.queryAllByTestId(/^projects-project-one-/)).toHaveLength(12);
    expect(screen.queryByTestId('projects-project-one-project-29')).toBeNull();
    fireEvent.press(screen.getByLabelText(strings.projects.showMoreA11y('one', 12)));
    expect(screen.queryAllByTestId(/^projects-project-one-/)).toHaveLength(24);
    expect(screen.queryByTestId('projects-project-one-project-29')).toBeNull();
    fireEvent.press(screen.getByTestId('projects-project-one-project-12'));
    await settle();
    expect(screen).toHavePathname('/project/key-one');
    act(() => require('expo-router').router.back());
    await settle();
    expect(screen.queryAllByTestId(/^projects-project-one-/)).toHaveLength(24);
    expect(listCalls(fake)).toEqual(['listProjects:key-one', 'listProjects:key-one']);

    search('project-29');
    expect(screen.queryAllByTestId(/^projects-project-one-/)).toHaveLength(1);
    fireEvent.press(screen.getByTestId('projects-project-one-project-29'));
    await settle();
    expect(screen).toHavePathname('/project/key-one');
    act(() => require('expo-router').router.back());
    await settle();
    expect(screen.getByTestId('projects-search').props.value).toBe('');
    expect(screen.queryAllByTestId(/^projects-project-one-/)).toHaveLength(24);
    expect(screen.queryByTestId('projects-project-one-project-29')).toBeNull();
    expect(listCalls(fake)).toEqual(['listProjects:key-one', 'listProjects:key-one', 'listProjects:key-one']);
  });

  it('keeps matching favourites while offline and distinguishes partial from complete search results', async () => {
    const fake = start(two(), f => {
      f.favs = [{ hostKey: 'key-two', path: '/p/saved', name: 'saved', addedAtMs: 1 }];
      f.holdProjects = true;
      f.failProjects.set('key-one', { kind: 'network', message: 'timeout' });
    });
    await openProjects();
    search('saved');
    expect(screen.getByTestId('projects-fav-saved').props.accessibilityLabel).toBe(
      strings.projects.projectA11y('saved', 'two', '/p/saved', true),
    );
    search('missing');
    expect(screen.getByText(strings.projects.searching)).toBeTruthy();
    expect(screen.queryByText(strings.projects.noAvailableMatches)).toBeNull();
    await act(async () => fake.releaseProjects('key-one'));
    expect(screen.getByText(strings.projects.searchIncomplete)).toBeTruthy();
    expect(screen.getByText(strings.projects.noAvailableMatches)).toBeTruthy();
    expect(screen.queryByText(strings.projects.noMatches)).toBeNull();
    expect(screen.queryByTestId('projects-fav-saved')).toBeNull();
    expect(screen.getByTestId('projects-projects-failed-one')).toBeTruthy();
  });

  it('New chat opens the existing focused flow', async () => {
    start(two());
    await openProjects();
    fireEvent.press(screen.getByText(strings.projects.newChat));
    await settle();
    expect(screen).toHavePathname('/new');
  });

  it('retains fetched history as stale offline and drops it when refused', async () => {
    const fake = start(two());
    await openProjects();
    expect(screen.getByTestId('projects-project-one-web')).toBeTruthy();
    act(() => fake.emit(snap([host('one', away, { kind: 'offline' }, [], { stale: true })])));
    await settle();
    expect(screen.getByTestId('projects-project-one-web')).toBeTruthy();
    expect(screen.getByTestId('projects-host-status-one').props.children).toContain('Last known');
    act(() => fake.emit(snap([host('one', online, { kind: 'refused', reason: 'removed' })])));
    await settle();
    expect(screen.queryByTestId('projects-project-one-web')).toBeNull();
  });

  it.each(['Host session', 'Relay'] as const)('keeps cached Projects last-known after %s reconnect until a refresh succeeds', async connection => {
    const fake = start(two());
    await openProjects();
    act(() => fake.emit(connection === 'Relay'
      ? snap(two(), { link: { kind: 'waiting', retryInMs: 1000, error: 'network' } })
      : snap([host('one', away, { kind: 'offline' })])));
    await settle();
    fake.holdProjects = true;
    fake.projects.set('key-one', [{ ...projects[0], name: 'new', path: '/new' }]);
    act(() => fake.emit(snap(two())));
    await settle();
    expect(listCalls(fake)).toHaveLength(2);
    expect(screen.getByTestId('projects-project-one-web')).toBeTruthy();
    expect(screen.getByTestId('projects-projects-loading-one')).toBeTruthy();
    expect(screen.getByTestId('projects-host-status-one').props.children).toContain('Last known');
    await act(async () => fake.releaseProjects('key-one'));
    await settle();
    expect(screen.queryByTestId('projects-project-one-web')).toBeNull();
    expect(screen.getByTestId('projects-project-one-new')).toBeTruthy();
    expect(screen.getByTestId('projects-host-status-one').props.children).not.toContain('Last known');
  });

  it('an empty cache stays last-known across a session epoch change and a failed refresh', async () => {
    const fake = start(two(), f => f.projects.set('key-one', []));
    await openProjects();
    fake.failProjects.set('key-one', { kind: 'network', message: 'timeout' });
    const newerSession = () => snap([host('one', online, ready, [], { sessionEpoch: 2 })]);
    act(() => fake.emit(newerSession()));
    await settle();
    // Unrelated snapshots from the same fresh session don't retry or erase the error.
    act(() => fake.emit(newerSession()));
    await settle();
    expect(listCalls(fake)).toHaveLength(2);
    expect(screen.getByTestId('projects-no-projects-one').props.children).toBe(strings.projects.noLastKnownProjects);
    expect(screen.getByTestId('projects-host-status-one').props.children).toContain('Last known');
    expect(screen.getByTestId('projects-projects-failed-one')).toBeTruthy();
    search('missing');
    expect(screen.getByText(strings.projects.noAvailableMatches)).toBeTruthy();
    fireEvent.press(screen.getByTestId('projects-projects-failed-one'));
    await settle();
    expect(screen.getByText(strings.projects.noMatches)).toBeTruthy();
    search('');
    expect(screen.getByTestId('projects-no-projects-one').props.children).toBe(strings.projects.noProjects('one'));
    expect(screen.getByTestId('projects-host-status-one').props.children).not.toContain('Last known');
  });

  it('discards a refresh response after another disconnect without discarding the cached list', async () => {
    const fake = start(two());
    await openProjects();
    act(() => fake.emit(snap([host('one', away, { kind: 'offline' })])));
    await settle();
    fake.holdProjects = true;
    fake.projects.set('key-one', [{ ...projects[0], name: 'new', path: '/new' }]);
    act(() => fake.emit(snap(two())));
    await settle();
    act(() => fake.emit(snap(two(), { link: { kind: 'waiting', retryInMs: 1000, error: 'network' } })));
    await settle();
    await act(async () => fake.releaseProjects('key-one'));
    expect(screen.getByTestId('projects-project-one-web')).toBeTruthy();
    expect(screen.queryByTestId('projects-project-one-new')).toBeNull();
    expect(screen.queryByTestId('projects-projects-loading-one')).toBeNull();
    expect(screen.getByTestId('projects-host-status-one').props.children).toContain('Last known');
  });

  it.each(['refused Host', 'different Ring'] as const)('discards an old project load after a %s', async invalidation => {
    const fake = start(two(), f => { f.holdProjects = true; });
    const calls = jest.spyOn(fake as RingClient, 'listProjects');
    await openProjects();
    expect(screen.getByTestId('projects-projects-loading-one')).toBeTruthy();
    if (invalidation === 'refused Host') {
      act(() => fake.emit(snap([host('one', online, { kind: 'refused', reason: 'removed' })])));
    } else {
      fake.deviceStatus = { kind: 'paired', ring: { ...fakeSummary, ringId: 'other-ring' }, protection: 'tee' };
      act(() => fake.emit(snap([host('other', away, { kind: 'offline' })])));
    }
    await settle();
    expect(calls.mock.calls[0][1]?.aborted).toBe(true);
    await act(async () => fake.releaseProjects('key-one'));
    expect(screen.queryByTestId('projects-project-one-web')).toBeNull();
    expect(screen.queryByTestId('projects-projects-loading-one')).toBeNull();
  });

  it.each([
    ['closed and opened again', async (_f: FakeRingClient) => {
      act(() => require('expo-router').router.back());
      await settle();
      await openProjects();
    }],
    ['this phone removed, then connected again', async (f: FakeRingClient) => {
      act(() => f.emit(snap(two(), { link: { kind: 'removed', error: 'x' } })));
      await settle();
      act(() => f.emit(snap(two())));
      await settle();
    }],
    ['this Host refused it, then accepted it', async (f: FakeRingClient) => {
      act(() => f.emit(snap([host('one', online, { kind: 'refused', reason: 'removed' })])));
      await settle();
      act(() => f.emit(snap(two())));
      await settle();
    }],
  ])('a favourite answer from before it was %s is not applied', async (_what, invalidate) => {
    const fake = start(two(), (f) => {
      f.holdFavourite = true;
    });
    await openProjects();
    fireEvent.press(screen.getByTestId('projects-star-one-web'));
    await settle();
    await invalidate(fake);
    expect(screen.getByTestId('projects-list')).toBeTruthy();
    await act(async () => fake.releaseFavourite());
    await settle();
    // Stored by then, but the answer was for the list before: not shown until read again.
    expect(fake.favs).toHaveLength(1);
    expect(screen.queryByTestId('projects-fav-web')).toBeNull();
    expect(screen.getByTestId('projects-no-favourites')).toBeTruthy();
  });

  it('large text: Host names keep two lines and status has its own line; offline Hosts explain why they do not open', async () => {
    const long = 'X80 Mobile Remote Alpha with a long name';
    start([host('one', online, ready), host(long, away, { kind: 'offline' })]);
    await openProjects();
    const name = screen.getByText(long);
    expect(name.props.numberOfLines).toBe(2);
    expect(name.props.ellipsizeMode).toBe('tail');
    // An offline Host never loaded: no "Last known" of nothing, a reason instead.
    const status = screen.getByTestId(`projects-host-status-${long}`).props.children;
    expect(status).toBe(strings.host.closed);
    expect(screen.getByTestId(`projects-host-offline-${long}`).props.children).toBe(strings.projects.offlineHint);
    expect(screen.queryByTestId('projects-host-offline-one')).toBeNull();
  });
});

it('a pull reads the projects of every computer it can reach again', async () => {
  const fake = start(two());
  await openProjects();
  expect(listCalls(fake)).toHaveLength(1);
  fake.projects.set('key-one', [...projects, { path: '/home/dev/new', name: 'new', lastActive: '', agents: ['claude'] }]);
  await act(async () => { screen.getByTestId('projects-scroll').props.refreshControl.props.onRefresh(); });
  await settle();
  expect(fake.calls).toContain('refresh');
  expect(listCalls(fake)).toHaveLength(2);
  expect(screen.getByTestId('projects-project-one-new')).toBeTruthy();
});

// Bug: the sign stayed for ten seconds, because nobody said that the last load had gone.
it('a pull ends when the computer it waits for leaves', async () => {
  const fake = start(two());
  await openProjects();
  fake.holdProjects = true;
  const list = () => screen.getByTestId('projects-scroll').props.refreshControl.props;
  await act(async () => { list().onRefresh(); });
  await act(async () => { jest.advanceTimersByTime(550); });
  expect(list().refreshing).toBe(true);
  await act(async () => { fake.emit(snap([host('one', away, { kind: 'offline' }), host('two', away, { kind: 'offline' })])); });
  await settle();
  expect(list().refreshing).toBe(false);
});
