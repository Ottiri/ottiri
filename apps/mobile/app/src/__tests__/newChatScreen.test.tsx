import { Stack } from 'expo-router';
import { act, fireEvent, renderRouter, screen, within } from 'expo-router/testing-library';
import { Text } from 'react-native';
import Inbox from '../screens/Inbox';
import NewChat from '../app/new';
import { RingProvider } from '../ring/context';
import { OverviewProvider } from '../ui/OverviewProvider';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Host, ProjectChoice } from '../ring/types';
import { strings } from '../strings';
import { featuresWithout, host, snap, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const able = {};
const old = { features: featuresWithout('newChat') };

const day = 24 * 3600 * 1000;
const iso = (agoMs: number) => new Date(Date.now() - agoMs).toISOString();
const projects: ProjectChoice[] = [
  { path: '/home/dev/api', name: 'api', lastActive: iso(day), agents: ['codex', 'claude'] },
  { path: '/home/dev/web', name: 'web', lastActive: iso(3 * day), agents: ['claude'] },
  { path: '/home/dev/docs', name: 'docs', lastActive: iso(5 * day), agents: ['claude'] },
];

function start(hosts: Host[], prep: (f: FakeRingClient) => void = () => {}, initialUrl = '/new') {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.projects.set('key-one', projects);
  prep(fake);
  fake.emit(snap(hosts));
  renderRouter(
    {
      _layout: () => (
        <RingProvider client={fake}>
          <OverviewProvider>
            <Stack />
          </OverviewProvider>
        </RingProvider>
      ),
      inbox: Inbox,
      new: NewChat,
      'terminal/[host]/[id]': () => <Text testID="chat-screen">chat</Text>,
      pair: () => <Text>pair</Text>,
    },
    { initialUrl },
  );
  return fake;
}

const one = () => [host('one', online, ready, [], able)];

/** Lets pending promises settle. */
async function settle() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

const projectNames = () =>
  screen
    .queryAllByTestId(/^project-(?!filter)/)
    .map((e) => String(e.props.testID).slice('project-'.length));

const startDisabled = () => screen.getByTestId('new-chat-start').props.accessibilityState?.disabled === true;

describe('New chat screen', () => {
  it('the Inbox header "+" opens it', async () => {
    start(one(), () => {}, '/inbox');
    fireEvent.press(screen.getByTestId('new-chat'));
    await settle();
    expect(screen).toHavePathname('/new');
    expect(screen.getByTestId('host-chip-one')).toBeTruthy();
  });

  it('lists the Projects newest first and starts a chat, then opens its Chat View', async () => {
    const fake = start(one());
    expect(fake.calls).toContain('listProjects:key-one');
    await settle();
    expect(projectNames()).toEqual(['api', 'web', 'docs']);
    expect(screen.getByTestId('project-api').props.accessibilityLabel).toBe(
      strings.newChat.a11y.project('api', '/home/dev/api', strings.time.daysAgo(1)),
    );
    expect(startDisabled()).toBe(true);
    fireEvent.press(screen.getByTestId('project-api'));
    // api was last used with Codex.
    expect(screen.getByTestId('agent-codex').props.accessibilityState.selected).toBe(true);
    fireEvent.press(screen.getByTestId('agent-claude'));
    expect(startDisabled()).toBe(true);
    fireEvent.changeText(screen.getByTestId('new-chat-message'), 'hello from phone');
    expect(startDisabled()).toBe(false);
    fireEvent.press(screen.getByTestId('new-chat-start'));
    await settle();
    expect(fake.calls).toContain('startChat:key-one:claude:/home/dev/api:hello from phone');
    expect(screen).toHavePathname('/terminal/key-one/new-1');
  });

  /** Chooses `folder`, writes a message and starts; the Project it was started with. */
  async function startIn(fake: FakeRingClient, folder: string | null) {
    if (folder) fireEvent.press(screen.getByTestId(`project-${folder}`));
    fireEvent.changeText(screen.getByTestId('new-chat-message'), 'go');
    await settle();
    fireEvent.press(screen.getByTestId('new-chat-start'));
    await settle();
    return fake.started[fake.started.length - 1];
  }
  const shownProject = () => screen.getByTestId('chat-project-name').props.children;
  const choose = (id: string) => {
    fireEvent.press(screen.getByTestId('chat-project'));
    fireEvent.press(screen.getByTestId(id));
  };
  const suggests = (f: FakeRingClient) => {
    f.suggestions.set('/home/dev/api', { id: 'git:x/api', name: 'api' });
    f.suggestions.set('/home/dev/web', { id: 'git:x/web', name: 'web' });
  };
  const sessions = () => [host('one', online, ready, [terminal('t', { project: 'git:x/web', projectName: 'web', cwd: '/home/dev/web' })])];

  it('shows the Project that the folder suggests, and sends one only when the user chose it', async () => {
    const fake = start(sessions(), suggests);
    await settle();
    fireEvent.press(screen.getByTestId('project-api'));
    await settle();
    expect(shownProject()).toBe('api');
    fireEvent.press(screen.getByTestId('project-docs'));
    await settle();
    expect(shownProject()).toBe(strings.project.none);
    expect(await startIn(fake, 'api')).not.toHaveProperty('project');
  });

  it.each([
    ['another one', () => choose('pick-git:x/web'), 'web', 'git:x/web'],
    ['none', () => choose('pick-none'), strings.project.none, ''],
    ['the suggested one again', () => { choose('pick-none'); choose('pick-git:x/api'); }, 'api', undefined],
    ['a new one', () => {
      choose('pick-new');
      fireEvent.changeText(screen.getByTestId('project-name-input'), 'Launch');
      fireEvent.press(screen.getByTestId('project-name-save'));
    }, 'Launch', 'new-Launch'],
  ])('starts in the chosen Project: %s', async (_what, pick, name, project) => {
    const fake = start(sessions(), suggests);
    await settle();
    fireEvent.press(screen.getByTestId('project-api'));
    await settle();
    pick();
    expect(shownProject()).toBe(name);
    // Nothing is made before the chat starts, and a start that is tried again makes no second one.
    expect(fake.calls.filter((c) => c.startsWith('createProject'))).toEqual([]);
    fake.startChatResult = { failure: { kind: 'internal', message: 'x' } };
    await startIn(fake, null);
    fake.startChatResult = { id: 'new-1' };
    expect((await startIn(fake, null)).project).toBe(project);
    expect(fake.calls.filter((c) => c.startsWith('createProject'))).toHaveLength(name === 'Launch' ? 1 : 0);
  });

  it('from a Project: the computers that have it, its folder, and itself when the folder suggests another', async () => {
    const both = () => [host('two', online, ready, []), ...sessions()];
    let fake = start(both(), suggests, '/new?project=git%3Ax%2Fweb');
    await settle();
    expect(screen.queryByTestId('host-chip-two')).toBeNull();
    expect(screen.getByTestId('project-web').props.accessibilityState.selected).toBe(true);
    expect(await startIn(fake, null)).toMatchObject({ hostKey: 'key-one', cwd: '/home/dev/web' });
    expect(fake.started[0]).not.toHaveProperty('project');
    screen.unmount();
    fake = start(both(), suggests, '/new?project=git%3Ax%2Fweb');
    await settle();
    expect((await startIn(fake, 'api')).project).toBe('git:x/web');
  });

  it('starts without a role until the user chooses one, and offers none on an older computer', async () => {
    const roles = [{ id: 'reviewer', name: 'Reviewer', purpose: 'You check.' }];
    const older = host('old', online, ready, [], { features: featuresWithout('roles') });
    const fake = start([...sessions(), older]);
    fake.projects.set('key-old', projects);
    act(() => fake.emit(snap([...sessions(), older], { roles })));
    await settle();
    fake.startChatResult = { failure: { kind: 'internal', message: 'x' } };
    fireEvent.press(screen.getByTestId('project-api'));
    expect(screen.getByTestId('chat-role-name').props.children).toBe(strings.role.none);
    expect(await startIn(fake, null)).not.toHaveProperty('role');
    fireEvent.press(screen.getByTestId('chat-role'));
    fireEvent.press(screen.getByTestId('pick-reviewer'));
    expect(screen.getByTestId('chat-role-name').props.children).toBe('Reviewer');
    expect((await startIn(fake, null)).role).toBe('reviewer');
    fireEvent.press(screen.getByTestId('host-chip-old'));
    await settle();
    expect(screen.queryByTestId('chat-role')).toBeNull();
    const last = await startIn(fake, 'api');
    expect(last.hostKey).toBe('key-old');
    expect(last).not.toHaveProperty('role');
  });

  it('an older computer has no Project to choose', async () => {
    const fake = start([host('one', online, ready, [], { features: featuresWithout('projects') })], suggests);
    await settle();
    expect(screen.queryByTestId('chat-project')).toBeNull();
    expect(screen.getByText(strings.project.oldHost('one'))).toBeTruthy();
    expect(await startIn(fake, 'api')).not.toHaveProperty('project');
    expect(fake.calls.filter((c) => c.startsWith('projectsAt'))).toEqual([]);
  });

  it('a second tap while starting records nothing', async () => {
    const fake = start(one(), (f) => {
      f.startChatResult = 'hold';
    });
    await settle();
    fireEvent.press(screen.getByTestId('project-web'));
    fireEvent.changeText(screen.getByTestId('new-chat-message'), 'go');
    fireEvent.press(screen.getByTestId('new-chat-start'));
    fireEvent.press(screen.getByTestId('new-chat-start'));
    await settle();
    fireEvent.press(screen.getByTestId('new-chat-start'));
    expect(fake.calls.filter((c) => c.startsWith('startChat:'))).toHaveLength(1);
    expect(screen.getByTestId('new-chat-start').props.accessibilityState?.disabled).toBe(true);
    await act(async () => fake.releaseStart({ id: 't9' }));
    await settle();
    expect(screen).toHavePathname('/terminal/key-one/t9');
  });

  it('shows errors and keeps the form', async () => {
    const fake = start(one(), (f) => {
      f.startChatResult = {
        failure: { kind: 'daemon', message: 'forbidden for mobile: x', forbidden: true, indeterminate: false },
      };
    });
    await settle();
    fireEvent.press(screen.getByTestId('project-docs'));
    fireEvent.changeText(screen.getByTestId('new-chat-message'), 'hi');
    fireEvent.press(screen.getByTestId('new-chat-start'));
    await settle();
    expect(screen.getByTestId('new-chat-error').props.children).toBe(strings.newChat.error.unknownProject);
    expect(screen.getByTestId('new-chat-message').props.value).toBe('hi');
    expect(screen).toHavePathname('/new');
    // The list can be loaded again; the Project is chosen again from it.
    fireEvent.press(screen.getByTestId('projects-reload'));
    await settle();
    expect(fake.calls.filter((c) => c === 'listProjects:key-one')).toHaveLength(2);
    expect(screen.queryByTestId('new-chat-error')).toBeNull();
    expect(screen.queryByTestId('projects-reload')).toBeNull();
    fireEvent.press(screen.getByTestId('project-docs'));
    expect(screen.getByTestId('new-chat-message').props.value).toBe('hi');
    // Sent, outcome unknown.
    fake.startChatResult = { failure: { kind: 'indeterminate', reason: 'timeout' } };
    fireEvent.press(screen.getByTestId('new-chat-start'));
    await settle();
    expect(screen.getByTestId('new-chat-unknown').props.children).toBe(strings.newChat.error.indeterminate);
    // Editing the message is the acknowledgement.
    fireEvent.changeText(screen.getByTestId('new-chat-message'), 'hi again');
    expect(screen.queryByTestId('new-chat-unknown')).toBeNull();
    fake.startChatResult = { failure: { kind: 'host-offline' } };
    fireEvent.press(screen.getByTestId('new-chat-start'));
    await settle();
    expect(screen.getByTestId('new-chat-error').props.children).toBe(strings.newChat.error.offline('one'));
  });

  it('an unknown outcome survives reconnects, reloads and reselection, and blocks a resend', async () => {
    const hosts = one();
    const fake = start(hosts, (f) => {
      f.startChatResult = 'hold';
    });
    await settle();
    fireEvent.press(screen.getByTestId('project-web'));
    fireEvent.changeText(screen.getByTestId('new-chat-message'), 'do it');
    fireEvent.press(screen.getByTestId('new-chat-start'));
    await settle();
    await act(async () => fake.releaseStart({ failure: { kind: 'indeterminate', reason: 'ended' } }));
    await settle();
    const warning = () => screen.getByTestId('new-chat-unknown').props.children;
    expect(warning()).toBe(strings.newChat.error.indeterminate);
    // Offline, then Ready again (the Project list loads again).
    act(() => fake.emit(snap([host('one', { kind: 'unreachable' }, { kind: 'offline' }, [], able)])));
    await settle();
    expect(warning()).toBe(strings.newChat.error.indeterminate);
    act(() => fake.emit(snap(one())));
    await settle();
    expect(warning()).toBe(strings.newChat.error.indeterminate);
    // Picking the Project again, the same message unchanged: Start stays off.
    fireEvent.press(screen.getByTestId('project-web'));
    expect(warning()).toBe(strings.newChat.error.indeterminate);
    expect(screen.getByTestId('new-chat-message').props.value).toBe('do it');
    expect(startDisabled()).toBe(true);
    fireEvent.press(screen.getByTestId('new-chat-start'));
    await settle();
    expect(fake.calls.filter((c) => c.startsWith('startChat:'))).toHaveLength(1);
    expect(fake.calls.filter((c) => c.startsWith('listProjects:'))).toHaveLength(2);
  });

  it('an empty or too long message cannot start', async () => {
    const fake = start(one());
    await settle();
    fireEvent.press(screen.getByTestId('project-web'));
    fireEvent.changeText(screen.getByTestId('new-chat-message'), '   ');
    expect(startDisabled()).toBe(true);
    fireEvent.changeText(screen.getByTestId('new-chat-message'), 'x'.repeat(16 * 1024 + 1));
    expect(startDisabled()).toBe(true);
    expect(screen.getByTestId('message-too-long').props.children).toBe(strings.newChat.messageTooLong);
    fireEvent.press(screen.getByTestId('new-chat-start'));
    expect(fake.calls.filter((c) => c.startsWith('startChat:'))).toEqual([]);
  });

  it.each([
    ['daemon', '0.9.0', () => strings.host.updateDaemon, () => strings.host.updateDaemonDetail('old')],
    ['app', '2.0.0', () => strings.host.updateApp, () => strings.host.updateAppDetail],
  ] as const)('a Host whose %s needs an update is disabled and says what to update', (update, version, title, detail) => {
    const session = { kind: 'needs-update' as const, update, ours: { min: 1, max: 1 }, theirs: { min: 0, max: 0 }, daemonVersion: version };
    start([host('old', online, session, [], { features: undefined }), host('one', online, ready, [], able)]);
    expect(screen.getByTestId('host-reason-old').props.children).toBe(title());
    expect(screen.getByTestId('host-detail-old').props.children).toBe(detail());
    expect(screen.getByTestId('host-version-old').props.children).toBe(strings.host.versionDetail(version));
    expect(screen.getByTestId('host-chip-old').props.accessibilityState.disabled).toBe(true);
    expect(screen.queryByTestId('host-detail-one')).toBeNull();
    expect(screen.queryByTestId('host-version-one')).toBeNull();
  });

  it('an unsupported Host shows the note and cannot be picked', async () => {
    const fake = start([host('old', online, ready, [], old), host('one', online, ready, [], able)], (f) => {
      f.lastHost = 'key-old';
    });
    await settle();
    expect(screen.getByTestId('host-reason-old').props.children).toBe(strings.newChat.hostUnsupported('old'));
    expect(screen.getByTestId('host-chip-old').props.accessibilityState.disabled).toBe(true);
    // The last used Host cannot be picked: the first one that can.
    expect(screen.getByTestId('host-chip-one').props.accessibilityState.selected).toBe(true);
    fireEvent.press(screen.getByTestId('host-chip-old'));
    expect(fake.calls.filter((c) => c.startsWith('listProjects:'))).toEqual(['listProjects:key-one']);
  });

  it('no Host can start a chat', async () => {
    start([host('old', online, ready, [], old), host('away', { kind: 'closed', reason: 'quit' }, { kind: 'offline' }, [], able)]);
    await settle();
    // One is connected, just not able: its own note says why.
    expect(screen.queryByTestId('new-chat-no-hosts')).toBeNull();
    expect(screen.getByTestId('host-reason-away').props.children).toBe(strings.host.closed);
    expect(startDisabled()).toBe(true);
  });

  it('says when no computer is connected', async () => {
    start([host('away', { kind: 'closed', reason: 'quit' }, { kind: 'offline' }, [], able)]);
    await settle();
    expect(screen.getByTestId('new-chat-no-hosts').props.children).toBe(strings.newChat.noHosts);
  });

  it('defaults to the last used Host', async () => {
    const fake = start([host('one', online, ready, [], able), host('two', online, ready, [], able)], (f) => {
      f.lastHost = 'key-two';
      f.projects.set('key-two', [projects[1]]);
    });
    await settle();
    expect(screen.getByTestId('host-chip-two').props.accessibilityState.selected).toBe(true);
    expect(fake.calls).toContain('listProjects:key-two');
    expect(projectNames()).toEqual(['web']);
  });

  it('a slow Project list of the Host before never lands on the new one', async () => {
    const fake = start([host('one', online, ready, [], able), host('two', online, ready, [], able)], (f) => {
      f.holdProjects = true;
      f.projects.set('key-two', [projects[2]]);
    });
    await settle();
    fireEvent.press(screen.getByTestId('host-chip-two'));
    await settle();
    // Two answers first, then One's late one.
    await act(async () => fake.releaseProjects('key-two'));
    await settle();
    await act(async () => fake.releaseProjects('key-one'));
    await settle();
    expect(projectNames()).toEqual(['docs']);
    // A Project picked on Two is dropped when the Host changes.
    fireEvent.press(screen.getByTestId('project-docs'));
    fireEvent.press(screen.getByTestId('host-chip-one'));
    await settle();
    expect(screen.getByTestId('agent-claude').props.accessibilityState.disabled).toBe(true);
    expect(screen.getByTestId('new-chat-start-hint').props.children).toBe(strings.newChat.needProject);
    expect(screen.getByTestId('projects-loading')).toBeTruthy();
    await act(async () => fake.releaseProjects('key-one'));
    await settle();
    expect(projectNames()).toEqual(['api', 'web', 'docs']);
    expect(startDisabled()).toBe(true);
  });

  it('a failed Project list can be retried; an empty one says so', async () => {
    const fake = start(one(), (f) => {
      f.failProjects.set('key-one', { kind: 'network', message: 'timeout' });
    });
    await settle();
    expect(screen.getByTestId('projects-failed').props.children).toBe(strings.newChat.projectsFailed);
    fake.projects.set('key-one', []);
    fireEvent.press(screen.getByTestId('projects-retry'));
    await settle();
    expect(screen.getByTestId('projects-empty').props.children).toBe(strings.newChat.projectsEmpty('one'));
  });

  it('marks an agent with no history in the Project, and filters', async () => {
    start(one());
    await settle();
    fireEvent.changeText(screen.getByTestId('project-filter'), 'WE');
    expect(projectNames()).toEqual(['web']);
    fireEvent.press(screen.getByTestId('project-web'));
    expect(screen.queryByTestId('agent-new')).toBeNull();
    fireEvent.press(screen.getByTestId('agent-codex'));
    expect(screen.getByTestId('agent-new').props.children).toBe(strings.newChat.agentNew('Codex'));
  });
  it('host and path params pick that Host and, once listed, that Project ("New chat here")', async () => {
    const fake = start([host('one', online, ready, [], able), host('two', online, ready, [], able)], (f) => {
      f.lastHost = 'key-one';
      f.projects.set('key-two', projects);
      f.holdProjects = true;
    }, `/new?host=key-two&path=${encodeURIComponent('/home/dev/web')}`);
    await settle();
    expect(screen.getByTestId('host-chip-two').props.accessibilityState.selected).toBe(true);
    expect(fake.calls).toEqual(expect.arrayContaining(['listProjects:key-two']));
    expect(fake.calls).not.toContain('listProjects:key-one');
    await act(async () => fake.releaseProjects('key-two'));
    await settle();
    expect(screen.getByTestId('project-web').props.accessibilityState.selected).toBe(true);
    expect(screen.getByTestId('agent-claude').props.accessibilityState.selected).toBe(true);
    // Applied once: another Host and back, nothing is picked again.
    fireEvent.press(screen.getByTestId('host-chip-one'));
    await settle();
    await act(async () => fake.releaseProjects('key-one'));
    fireEvent.press(screen.getByTestId('host-chip-two'));
    await settle();
    await act(async () => fake.releaseProjects('key-two'));
    await settle();
    expect(screen.getByTestId('project-web').props.accessibilityState.selected).toBe(false);
  });

  it('a prefilled Host that cannot start chats falls back to the default; its path is not applied', async () => {
    start([host('old', online, ready, [], old), host('one', online, ready, [], able)], () => {}, '/new?host=key-old&path=%2Fhome%2Fdev%2Fweb');
    await settle();
    expect(screen.getByTestId('host-chip-one').props.accessibilityState.selected).toBe(true);
    // No Project picked: the agent choice is shown but off.
    expect(screen.getByTestId('agent-claude').props.accessibilityState).toEqual({ selected: false, disabled: true });
  });

  it('says why Start chat is off and shows the next steps disabled before a Project is chosen', async () => {
    start(one());
    await settle();
    expect(startDisabled()).toBe(true);
    expect(screen.getByTestId('new-chat-start-hint').props.children).toBe(strings.newChat.needProject);
    expect(screen.getByTestId('agent-claude').props.accessibilityState.disabled).toBe(true);
    expect(screen.getByTestId('new-chat-message')).toBeTruthy();
    fireEvent.press(screen.getByTestId('project-web'));
    expect(screen.getByTestId('new-chat-start-hint').props.children).toBe(strings.newChat.needMessage);
    expect(screen.getByTestId('agent-claude').props.accessibilityState.disabled).toBe(false);
    fireEvent.changeText(screen.getByTestId('new-chat-message'), 'Fix the tests');
    expect(screen.queryByTestId('new-chat-start-hint')).toBeNull();
    expect(startDisabled()).toBe(false);
  });

  it("each Host chip carries its own status inside it", async () => {
    start([host('one', online, ready, [], able), host('away', { kind: 'closed', reason: 'quit' }, { kind: 'offline' }, [], able)]);
    await settle();
    const chip = (name: string) => screen.getByTestId(`host-chip-${name}`);
    expect(within(chip('away')).getByTestId('host-reason-away').props.children).toBe(strings.host.closed);
    expect(within(chip('one')).getByTestId('host-status-one').props.children).toBe(strings.host.online);
  });
});
