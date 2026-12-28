import { Stack } from 'expo-router';
import { act, fireEvent, renderRouter, screen, within } from 'expo-router/testing-library';
import { Text } from 'react-native';
import ProjectScreen from '../app/project/[host]';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Host, PastSession, RingFailure, Terminal } from '../ring/types';
import { strings } from '../strings';
import { projectRoute } from '../ui/routes';
import { featuresWithout, host, snap, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const WEB = '/home/dev/web';

const past = (i: number, agent = i % 2 === 0 ? 'claude' : 'codex'): PastSession => ({
  id: `s${i}`,
  agent,
  title: i === 3 ? '' : `past ${i}`,
  modifiedMs: Date.now() - (i + 1) * 60_000,
  messageCount: i === 0 ? 1 : 4,
  gitBranch: i === 0 ? 'main' : undefined,
});

function hosts(terms: Terminal[] = [], over: Partial<Host> = {}): Host[] {
  return [host('one', online, ready, terms, over)];
}

function start(hs: Host[], prep: (f: FakeRingClient) => void = () => {}, n = 60, path = WEB) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.pastSessions.set(`key-one:${path}`, Array.from({ length: n }, (_, i) => past(i)));
  prep(fake);
  fake.emit(snap(hs));
  renderRouter(
    {
      _layout: () => (
        <RingProvider client={fake}>
          <Stack />
        </RingProvider>
      ),
      inbox: () => <Text testID="inbox-screen">inbox</Text>,
      'project/[host]': ProjectScreen,
      'terminal/[host]/[id]': () => <Text testID="chat-screen">chat</Text>,
      new: () => <Text testID="new-screen">new</Text>,
      pair: () => <Text>pair</Text>,
    },
    { initialUrl: projectRoute('key-one', path, 'web') },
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

const listCalls = (f: FakeRingClient) => f.calls.filter((c) => c.startsWith('listPastSessions:'));
const resumeCalls = (f: FakeRingClient) => f.calls.filter((c) => c.startsWith('resumeSession:'));

describe('past sessions screen', () => {
  it('renders page one, and the end of the list loads the next page', async () => {
    const fake = start(hosts());
    expect(screen.getByTestId('past-loading').props.children).toBe(strings.pastSessions.loading);
    await settle();
    expect(listCalls(fake)).toEqual([`listPastSessions:key-one:${WEB}:-`]);
    const row0 = screen.getByTestId('past-row-s0');
    expect(row0.props.accessibilityLabel).toBe(
      strings.pastSessions.rowA11y('Claude Code', 'past 0', strings.time.minutesAgo(1)),
    );
    expect(screen.getByText(`${strings.time.minutesAgo(1)} · ${strings.pastSessions.messages(1)} · main`)).toBeTruthy();
    // An untitled session.
    expect(screen.getByText(`Codex · ${strings.pastSessions.untitled}`)).toBeTruthy();
    fireEvent(screen.getByTestId('past-list'), 'onEndReached');
    await settle();
    expect(listCalls(fake)).toEqual([`listPastSessions:key-one:${WEB}:-`, `listPastSessions:key-one:${WEB}:codex/s49`]);
    // The last page: no more loads.
    fireEvent(screen.getByTestId('past-list'), 'onEndReached');
    await settle();
    expect(listCalls(fake)).toHaveLength(2);
  });

  it('a failed next page offers a retry row', async () => {
    const fake = start(hosts());
    await settle();
    fake.failPast.set(`key-one:${WEB}`, { kind: 'network', message: 'timeout' });
    fireEvent(screen.getByTestId('past-list'), 'onEndReached');
    await settle();
    expect(screen.getByText(strings.pastSessions.moreFailed)).toBeTruthy();
    expect(screen.getByTestId('past-row-s0')).toBeTruthy();
    fireEvent.press(screen.getByTestId('past-more-failed'));
    await settle();
    expect(listCalls(fake)).toHaveLength(3);
    expect(screen.queryByTestId('past-more-failed')).toBeNull();
  });

  it('a tap resumes the session and replaces the screen with its Chat View', async () => {
    const fake = start(hosts());
    await settle();
    fireEvent.press(screen.getByTestId('past-row-s2'));
    await settle();
    expect(resumeCalls(fake)).toEqual([`resumeSession:key-one:${WEB}:claude:s2:past 2`]);
    expect(screen).toHavePathname('/terminal/key-one/resumed-1');
  });

  it('a Finished agent can still have an open Terminal, which opens without resuming', async () => {
    const t = terminal('t9', { sessionId: 's1', agent: 'codex', agentStatus: 'finished' });
    const fake = start(hosts([t]));
    await settle();
    expect(screen.getByTestId('past-open-s1').props.children).toBe('Terminal open · Finished');
    expect(screen.getByTestId('past-row-s1').props.accessibilityLabel).toContain('Terminal open · Finished');
    expect(screen.getByTestId('past-row-s1').props.accessibilityHint).toBe(strings.pastSessions.openHint);
    // The same id under another agent is not it.
    expect(screen.queryByTestId('past-open-s0')).toBeNull();
    fireEvent.press(screen.getByTestId('past-row-s1'));
    await settle();
    expect(screen).toHavePathname('/terminal/key-one/t9');
    expect(resumeCalls(fake)).toEqual([]);
  });

  it('shows the full Project path and leaves history and New chat unavailable on a stale list', async () => {
    const path = String.raw`D:\engineering\a-very-long-parent-with-a-prefix\other\api #1`;
    const live = terminal('t9', { sessionId: 's1', agent: 'codex' });
    const fake = start(hosts([live], { stale: true }), () => {}, 2, path);
    await settle();
    const pathText = screen.getByTestId('project-full-path');
    expect(pathText.props.children).toBe(path);
    expect(pathText.props.selectable).toBe(true);
    expect(pathText.props.numberOfLines).toBeUndefined();
    expect(screen.getByTestId('past-unavailable')).toBeTruthy();
    expect(screen.getByTestId('project-new-chat').props.accessibilityState.disabled).toBe(true);
    fireEvent.press(screen.getByTestId('project-new-chat'));
    expect(screen).toHavePathname('/project/key-one');
    expect(listCalls(fake)).toEqual([]);
    expect(screen.queryByTestId('past-open-s1')).toBeNull();

    act(() => fake.emit(snap(hosts([live], { sessionEpoch: 2 }))));
    await settle();
    expect(listCalls(fake)).toEqual([`listPastSessions:key-one:${path}:-`]);
    expect(screen.getByTestId('past-open-s1')).toBeTruthy();
    expect(screen.queryByTestId('past-unavailable')).toBeNull();
    act(() => fake.emit(snap(hosts([live]), { link: { kind: 'waiting', retryInMs: 1000, error: 'network' } })));
    await settle();
    expect(screen.queryByTestId('past-open-s1')).toBeNull();
    expect(screen.getByTestId('past-unavailable')).toBeTruthy();
    expect(resumeCalls(fake)).toEqual([]);
  });

  it('a double tap sends once; the row says it is resuming', async () => {
    const fake = start(hosts(), (f) => {
      f.resumeResult = 'hold';
    });
    await settle();
    fireEvent.press(screen.getByTestId('past-row-s0'));
    fireEvent.press(screen.getByTestId('past-row-s0'));
    fireEvent.press(screen.getByTestId('past-row-s2'));
    await settle();
    expect(resumeCalls(fake)).toHaveLength(1);
    expect(screen.getByTestId('past-resuming-s0').props.children).toBe(strings.pastSessions.resuming);
    expect(screen.getByTestId('past-row-s2').props.accessibilityState.disabled).toBe(true);
    await act(async () => fake.releaseResume({ terminal: 't5', existing: true }));
    await settle();
    expect(screen).toHavePathname('/terminal/key-one/t5');
  });

  it('an unknown outcome says to check the Inbox and keeps that row off', async () => {
    const fake = start(hosts(), (f) => {
      f.resumeResult = { failure: { kind: 'indeterminate', reason: 'timeout' } };
    });
    await settle();
    fireEvent.press(screen.getByTestId('past-row-s0'));
    await settle();
    expect(screen.getByTestId('past-error').props.children).toBe(strings.pastSessions.error.indeterminate);
    expect(screen.getByTestId('past-row-s0').props.accessibilityState.disabled).toBe(true);
    fireEvent.press(screen.getByTestId('past-row-s0'));
    await settle();
    expect(resumeCalls(fake)).toHaveLength(1);
    // Other rows still resume; an offline Host says so.
    fake.resumeResult = { failure: { kind: 'host-offline' } };
    fireEvent.press(screen.getByTestId('past-row-s2'));
    await settle();
    expect(screen.getByTestId('past-error').props.children).toBe(strings.pastSessions.error.offline('one'));
    expect(screen.getByTestId('past-row-s2').props.accessibilityState.disabled).toBe(false);
  });

  it('a session the computer runs elsewhere, or is still closing, says so; the row can be tried again', async () => {
    const refused = (message: string, session: 'open' | 'closing'): RingFailure => ({
      kind: 'daemon',
      message,
      forbidden: false,
      indeterminate: false,
      session,
    });
    const fake = start(hosts(), (f) => {
      f.resumeResult = { failure: refused('session is open in another terminal', 'open') };
    });
    await settle();
    fireEvent.press(screen.getByTestId('past-row-s0'));
    await settle();
    expect(screen.getByTestId('past-error').props.children).toBe(strings.pastSessions.error.sessionOpen);
    expect(screen.getByTestId('past-row-s0').props.accessibilityState.disabled).toBe(false);
    fake.resumeResult = { failure: refused('session is still closing; try again', 'closing') };
    fireEvent.press(screen.getByTestId('past-row-s0'));
    await settle();
    expect(screen.getByTestId('past-error').props.children).toBe(strings.pastSessions.error.sessionClosing);
    // Retried once it has closed: the resume goes through.
    fake.resumeResult = { terminal: 'resumed-2', existing: false };
    fireEvent.press(screen.getByTestId('past-row-s0'));
    await settle();
    expect(resumeCalls(fake)).toHaveLength(3);
    expect(screen).toHavePathname('/terminal/key-one/resumed-2');
  });

  it('a resume the computer answers with its existing Terminal opens that Terminal', async () => {
    const fake = start(hosts(), (f) => {
      f.resumeResult = { terminal: 'held-by-desk', existing: true };
    });
    await settle();
    fireEvent.press(screen.getByTestId('past-row-s0'));
    await settle();
    expect(resumeCalls(fake)).toHaveLength(1);
    expect(screen).toHavePathname('/terminal/key-one/held-by-desk');
  });

  it('without project.sessions it says to update ottiri and asks nothing', async () => {
    const fake = start(hosts([], { features: featuresWithout('pastSessions') }));
    await settle();
    expect(screen.getByTestId('past-unsupported').props.children).toBe(strings.pastSessions.unsupported('one'));
    expect(listCalls(fake)).toEqual([]);
  });

  it('a Host that needs an update shows its notice and asks nothing', async () => {
    const session = { kind: 'needs-update' as const, update: 'daemon' as const, ours: { min: 1, max: 1 }, theirs: { min: 0, max: 0 }, daemonVersion: '0.9.0' };
    const fake = start([host('one', online, session, [], { features: undefined })]);
    await settle();
    expect(screen.getByTestId('host-notice-title').props.children).toBe(strings.host.updateDaemon);
    expect(screen.getByTestId('host-notice-detail').props.children).toBe(strings.host.updateDaemonDetail('one'));
    expect(listCalls(fake)).toEqual([]);
  });

  it('a Project the Host no longer knows: the notice, and Remove from favourites for a favourite', async () => {
    const forbidden: RingFailure = { kind: 'daemon', message: 'forbidden for mobile: not a known project', forbidden: true, indeterminate: false };
    const fake = start(hosts(), (f) => {
      f.failPast.set(`key-one:${WEB}`, forbidden);
      f.favs = [{ hostKey: 'key-one', path: WEB, name: 'web', addedAtMs: 1 }];
    });
    await settle();
    expect(screen.getByText(strings.pastSessions.unknownProject('one'))).toBeTruthy();
    fireEvent.press(screen.getByTestId('past-remove-favourite'));
    await settle();
    expect(fake.calls).toContain(`setFavourite:key-one:${WEB}:false`);
    expect(screen.queryByTestId('past-remove-favourite')).toBeNull();
  });

  it('a resume refused for the Project shows the same notice', async () => {
    const fake = start(hosts(), (f) => {
      f.resumeResult = { failure: { kind: 'daemon', message: 'forbidden for mobile: x', forbidden: true, indeterminate: false } };
    });
    await settle();
    fireEvent.press(screen.getByTestId('past-row-s0'));
    await settle();
    expect(screen.getByTestId('past-unknown-project')).toBeTruthy();
    expect(screen.queryByTestId('past-remove-favourite')).toBeNull();
    expect(screen.queryByTestId('past-error')).toBeNull();
    expect(resumeCalls(fake)).toHaveLength(1);
  });

  it('the favourite toggle (its own row, not in the header) and New chat here', async () => {
    const fake = start(hosts());
    await settle();
    expect(screen.getByTestId('project-star').props.accessibilityLabel).toBe(strings.projects.favouriteAdd);
    expect(within(screen.getByTestId('project-star')).getByText(strings.projects.favouriteOff)).toBeTruthy();
    expect(within(screen.getByTestId('past-list')).getByTestId('project-star')).toBeTruthy();
    fireEvent.press(screen.getByTestId('project-star'));
    await settle();
    expect(fake.favs.map((f) => [f.hostKey, f.path, f.name])).toEqual([['key-one', WEB, 'web']]);
    expect(screen.getByTestId('project-star').props.accessibilityLabel).toBe(strings.projects.favouriteRemove);
    expect(within(screen.getByTestId('project-star')).getByText(strings.projects.favouriteOn)).toBeTruthy();
    fireEvent.press(screen.getByTestId('project-new-chat'));
    await settle();
    expect(screen).toHavePathname('/new');
  });

  it('an empty Project says so; a failed list can be retried', async () => {
    const fake = start(hosts(), (f) => {
      f.failPast.set(`key-one:${WEB}`, { kind: 'network', message: 'timeout' });
    }, 0);
    await settle();
    expect(screen.getByTestId('past-failed').props.children).toBe(strings.pastSessions.loadFailed('one'));
    fireEvent.press(screen.getByTestId('past-retry'));
    await settle();
    expect(screen.getByTestId('past-empty').props.children).toBe(strings.pastSessions.empty);
    expect(listCalls(fake)).toHaveLength(2);
  });

  it.each([
    ['this phone is removed', (f: FakeRingClient) => f.emit(snap(hosts(), { link: { kind: 'removed', error: 'x' } }))],
    ['the Host refuses this phone', (f: FakeRingClient) => f.emit(snap([host('one', online, { kind: 'refused', reason: 'x' })]))],
  ])('when %s, the rows go and a resume on its way navigates nowhere', async (_what, end) => {
    const fake = start(hosts(), (f) => {
      f.resumeResult = 'hold';
    });
    await settle();
    fireEvent.press(screen.getByTestId('past-row-s0'));
    await settle();
    act(() => end(fake));
    await settle();
    expect(screen.queryByTestId('past-row-s0')).toBeNull();
    await act(async () => fake.releaseResume({ terminal: 'late', existing: false }));
    await settle();
    expect(screen).toHavePathname('/project/key-one');
    expect(screen.queryByTestId('past-error')).toBeNull();
  });

  it('a page or a resume that lands after the screen is gone does nothing', async () => {
    const fake = start(hosts(), (f) => {
      f.resumeResult = 'hold';
    });
    await settle();
    fireEvent.press(screen.getByTestId('past-row-s0'));
    fake.holdPast = true;
    fireEvent(screen.getByTestId('past-list'), 'onEndReached');
    await settle();
    act(() => {
      screen.unmount();
    });
    await act(async () => {
      fake.releaseResume({ terminal: 'late', existing: false });
      fake.releasePast();
    });
    await settle();
    expect(resumeCalls(fake)).toHaveLength(1);
  });

  it('a favourite answer from before a refusal is not applied once the Host is usable again', async () => {
    const fake = start(hosts(), (f) => {
      f.holdFavourite = true;
    });
    await settle();
    fireEvent.press(screen.getByTestId('project-star'));
    await settle();
    act(() => fake.emit(snap([host('one', online, { kind: 'refused', reason: 'x' })])));
    await settle();
    act(() => fake.emit(snap(hosts())));
    await settle();
    await act(async () => fake.releaseFavourite());
    await settle();
    expect(fake.favs).toHaveLength(1);
    expect(screen.getByTestId('project-star').props.accessibilityLabel).toBe(strings.projects.favouriteAdd);
  });

  it('the Project deleted between pages: the unknown-Project notice, removal, and no more paging', async () => {
    const fake = start(hosts(), (f) => {
      f.favs = [{ hostKey: 'key-one', path: WEB, name: 'web', addedAtMs: 1 }];
    });
    await settle();
    fake.failPast.set(`key-one:${WEB}`, {
      kind: 'daemon',
      message: 'forbidden for mobile: not a known project',
      forbidden: true,
      indeterminate: false,
    });
    fireEvent(screen.getByTestId('past-list'), 'onEndReached');
    await settle();
    expect(screen.getByText(strings.pastSessions.unknownProject('one'))).toBeTruthy();
    expect(screen.queryByTestId('past-more-failed')).toBeNull();
    expect(screen.queryByTestId('past-load-more')).toBeNull();
    fireEvent(screen.getByTestId('past-list'), 'onEndReached');
    await settle();
    expect(listCalls(fake)).toHaveLength(2);
    fireEvent.press(screen.getByTestId('past-remove-favourite'));
    await settle();
    expect(fake.calls).toContain(`setFavourite:key-one:${WEB}:false`);
    expect(screen.queryByTestId('past-remove-favourite')).toBeNull();
  });

  it('a row with an unknown outcome that a later list shows live opens that Terminal', async () => {
    const fake = start(hosts(), (f) => {
      f.resumeResult = { failure: { kind: 'indeterminate', reason: 'timeout' } };
    });
    await settle();
    fireEvent.press(screen.getByTestId('past-row-s0'));
    await settle();
    expect(screen.getByTestId('past-row-s0').props.accessibilityState.disabled).toBe(true);
    act(() => fake.emit(snap(hosts([terminal('t7', { sessionId: 's0', agent: 'claude' })]))));
    await settle();
    expect(screen.getByTestId('past-open-s0')).toBeTruthy();
    expect(screen.getByTestId('past-row-s0').props.accessibilityState.disabled).toBe(false);
    fireEvent.press(screen.getByTestId('past-row-s0'));
    await settle();
    expect(screen).toHavePathname('/terminal/key-one/t7');
    expect(resumeCalls(fake)).toHaveLength(1);
  });
});

describe('pull to refresh', () => {
  const pull = async () => {
    await act(async () => { screen.getByTestId('past-list').props.refreshControl.props.onRefresh(); });
    await settle();
  };

  it('reads the first page again and keeps the rows until it is there', async () => {
    const fake = start(hosts());
    await settle();
    fake.holdPast = true;
    await pull();
    expect(fake.calls).toContain('refresh');
    expect(listCalls(fake)).toHaveLength(2);
    expect(screen.getByTestId('past-row-s0')).toBeTruthy();
    fake.pastSessions.set(`key-one:${WEB}`, [past(7)]);
    await act(async () => { fake.releasePast(); });
    await settle();
    expect(screen.getByTestId('past-row-s7')).toBeTruthy();
    expect(screen.queryByTestId('past-row-s0')).toBeNull();
  });

  // Bug: the rows and the place in the list went, because only one state counted as a list.
  it.each(['failed', 'on its way'])('keeps every row when the next page is %s', async (next) => {
    const fake = start(hosts());
    await settle();
    if (next === 'failed') {
      fake.failPast.set(`key-one:${WEB}`, { kind: 'network', message: 'timeout' });
    } else {
      fake.holdPast = true;
    }
    fireEvent(screen.getByTestId('past-list'), 'onEndReached');
    await settle();
    fake.holdPast = true;
    await pull();
    expect(screen.getByTestId('past-row-s0')).toBeTruthy();
    // The end of the list asks for nothing before the first page is there, and its late page is dropped.
    const asked = listCalls(fake).length;
    fireEvent(screen.getByTestId('past-list'), 'onEndReached');
    expect(listCalls(fake)).toHaveLength(asked);
    fake.pastSessions.set(`key-one:${WEB}`, [past(7)]);
    await act(async () => { fake.releasePast(); fake.releasePast(); });
    await settle();
    expect(screen.getByTestId('past-row-s7')).toBeTruthy();
    expect(screen.queryByTestId('past-row-s0')).toBeNull();
  });

  it('follows a project that leaves the history and comes back', async () => {
    const fake = start(hosts());
    await settle();
    fake.failPast.set(`key-one:${WEB}`, { kind: 'daemon', message: 'no', forbidden: true } as RingFailure);
    await pull();
    expect(screen.getByTestId('past-unknown-project')).toBeTruthy();
    await act(async () => { jest.advanceTimersByTime(550); });
    await pull();
    expect(screen.queryByTestId('past-unknown-project')).toBeNull();
  });

  it('keeps the rows when it fails', async () => {
    const fake = start(hosts());
    await settle();
    fake.failPast.set(`key-one:${WEB}`, { kind: 'network', message: 'timeout' });
    await pull();
    expect(screen.getByTestId('past-row-s0')).toBeTruthy();
    expect(screen.queryByTestId('past-failed')).toBeNull();
  });

  it('tries a list again that could not be read', async () => {
    const fake = start(hosts(), (f) => f.failPast.set(`key-one:${WEB}`, { kind: 'network', message: 'timeout' }));
    await settle();
    expect(screen.getByTestId('past-failed')).toBeTruthy();
    await pull();
    expect(screen.getByTestId('past-row-s0')).toBeTruthy();
    expect(listCalls(fake)).toHaveLength(2);
  });
});
