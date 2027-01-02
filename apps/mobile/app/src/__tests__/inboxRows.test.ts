import { folderLabel } from '../ui/terminalName';
import { strings } from '../strings';
import {
  agentName, inboxEmpty, inboxRowAge, inboxRows, lastLineText, priorityRequestText, projectLabel, rowLabel,
} from '../ui/inbox';
import { filterCount, inboxSections, rowState, shownRows, type InboxFilter } from '../ui/overview';
import type { Notice, Terminal } from '../ring/types';
import { host, snap, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
/** The Inbox top to bottom, with a filter and a search. */
const shown = (rows: ReturnType<typeof inboxRows>, filter: InboxFilter = 'all', query = '') =>
  inboxSections(shownRows(rows, { project: null, query }), filter).flatMap((x) => x.data).map((r) => r.terminal.id);
const ids = (s: ReturnType<typeof snap>) => inboxRows(s).map((r) => r.terminal.id);

describe('access requests', () => {
  const req = (id: string, atMs: number) => ({ id, right: { kind: 'control' as const }, atMs });
  const rights = (atMs: number[]) => ({ links: [], inbound: [], control: false, requests: atMs.map((t, i) => req(`q${i}`, t)), answered: [] });

  it('rank with needs you, by the newest request; needs you wins when both apply', () => {
    const s = snap([
      host('a', online, ready, [
        terminal('needs', { agentStatus: 'needs-you', statusAtMs: 50 }),
        terminal('asks-old', { agentStatus: 'working', statusAtMs: 99, rights: rights([10, 20]) }),
        terminal('asks-new', { agentStatus: 'finished', statusAtMs: 1, rights: rights([60]) }),
        terminal('both', { agentStatus: 'needs-you', statusAtMs: 40, rights: rights([90]) }),
        terminal('working', { agentStatus: 'working', statusAtMs: 98 }),
        terminal('ended', { agentStatus: 'working', exitCode: 0, rights: rights([95]) }),
      ]),
    ]);
    const rows = inboxRows(s);
    expect(rows.map((r) => [r.terminal.id, r.group])).toEqual([
      ['asks-new', 'asks-access'],
      ['needs', 'needs-you'],
      ['both', 'needs-you'],
      ['asks-old', 'asks-access'],
      ['working', 'working'],
      ['ended', 'ended'],
    ]);
    const label = rowLabel(rows[0], strings.time.justNow, strings.inbox.accessDetail);
    expect(label).toContain(strings.inbox.state.asksAccess);
    expect(label).toContain(strings.access.mark.asks(1));
  });

  it('a message an agent sent shows its sender, not You, without the sender line', () => {
    const line = '[ottiri] Message from "Bee" (claude, laptop, 0123abcd): please check';
    const skip = [...'[ottiri] Message from "Bee" (claude, laptop, 0123abcd): '].length;
    const t = terminal('x', {
      lastLine: {
        from: 'user',
        text: line,
        sender: { kind: 'terminal', terminal: { terminal: 'B' }, name: 'A very long tab name here', agent: 'claude', hostName: 'laptop' },
        senderSkip: skip,
      },
    });
    expect(lastLineText(t)).toBe(strings.inbox.lastLineFrom('A very long tab n…', 'please check'));
    expect(lastLineText(terminal('y', { lastLine: { from: 'user', text: line } }))).toBe(strings.inbox.lastLineYou(line));
  });
});

describe('inboxRows', () => {
  it('orders rows across Hosts: needs you, unread, working, read, no status, ended', () => {
    const s = snap([
      host('a', online, ready, [
        terminal('a-working', { agentStatus: 'working', statusAtMs: 50 }),
        terminal('a-read', { agentStatus: 'finished', statusAtMs: 90, unread: false }),
        terminal('a-exited', { agentStatus: 'needs-you', statusAtMs: 99, exitCode: 0 }),
        terminal('a-needs', { agentStatus: 'needs-you', statusAtMs: 10 }),
      ]),
      host('b', online, ready, [
        terminal('b-unread', { agentStatus: 'finished', statusAtMs: 20, unread: true }),
        terminal('b-none', { agentStatus: undefined, statusAtMs: undefined }),
        terminal('b-ended', { agentStatus: 'ended', statusAtMs: 70 }),
        terminal('b-needs', { agentStatus: 'needs-you', statusAtMs: 40 }),
      ]),
    ]);
    expect(ids(s)).toEqual(['b-needs', 'a-needs', 'b-unread', 'a-working', 'a-read', 'b-none', 'a-exited', 'b-ended']);
  });

  it('breaks ties by the newest status time, then the newest Terminal, then the id', () => {
    const s = snap([
      host('a', online, ready, [
        terminal('old', { statusAtMs: 5, createdAtMs: 100 }),
        terminal('z', { statusAtMs: 7, createdAtMs: 1 }),
        terminal('y', { statusAtMs: 7, createdAtMs: 1 }),
      ]),
      host('b', online, ready, [terminal('newer', { statusAtMs: 7, createdAtMs: 2 })]),
    ]);
    expect(ids(s)).toEqual(['newer', 'y', 'z', 'old']);
  });

  it('leaves out shells and Refused Hosts, and flags stale Hosts', () => {
    const s = snap([
      host('a', online, ready, [terminal('agent'), terminal('shell', { agent: undefined })]),
      host('closed', { kind: 'closed', reason: 'quit' }, { kind: 'offline' }, [terminal('kept')], {
        stale: true,
        syncedAtMs: 1,
      }),
      host('refused', online, { kind: 'refused', reason: 'x' }, [terminal('hidden')]),
    ]);
    const rows = inboxRows(s);
    expect(rows.map((r) => r.terminal.id).sort()).toEqual(['agent', 'kept']);
    expect(rows.find((r) => r.terminal.id === 'kept')).toMatchObject({ stale: true, hostName: 'closed' });
    expect(rows.find((r) => r.terminal.id === 'agent')?.stale).toBe(false);
  });
});

describe('Inbox filters and freshness', () => {
  it('keeps current requests ahead of newer cached requests across Hosts in All', () => {
    const rows = inboxRows(snap([
      host('cached', online, ready, [terminal('old-access', {
        rights: { links: [], inbound: [], control: false, requests: [{ id: 'q', atMs: 200, right: { kind: 'control' } }], answered: [] },
      })], { stale: true }),
      host('current', online, ready, [terminal('live-prompt', { agentStatus: 'needs-you', statusAtMs: 100 })]),
    ]));
    expect(shown(rows, 'all')).toEqual(['live-prompt', 'old-access']);
  });

  it('uses the existing group order and never treats cached work as a live status', () => {
    const request = { links: [], inbound: [], control: false, requests: [{ id: 'q', atMs: 120,
      right: { kind: 'control' as const }, reason: 'Coordinate branches' }], answered: [] };
    const rows = inboxRows(snap([
      host('current', online, ready, [
        terminal('access', { rights: request }), terminal('asks', { agentStatus: 'needs-you', statusAtMs: 200 }),
        terminal('work'), terminal('ended', { exitCode: 0 }), terminal('done', { agentStatus: 'finished', unread: true }),
      ]),
      host('cached', online, ready, [terminal('old-access', { rights: request }), terminal('old-working')], { stale: true }),
      host('refused', online, { kind: 'refused', reason: 'x' }, [terminal('hidden')]),
    ]));
    expect(shown(rows, 'attention')).toEqual(['asks', 'access']);
    expect(shown(rows, 'running')).toEqual(['work']);
    expect(shown(rows, 'ready')).toEqual(['done']);
    // Ended and last known sessions only stand under All, after the live ones.
    expect(shown(rows)).toEqual(['asks', 'access', 'done', 'work', 'old-access', 'old-working', 'ended']);
    expect((['all', 'attention', 'ready', 'running'] as const).map((f) => filterCount(rows, f))).toEqual([7, 2, 1, 1]);
    expect(shown(rows, 'all', 'coordinate')).toEqual(['access']);
    expect(shown(rows, 'all', 'hidden')).toEqual([]);
  });

  it('does not search concealed sender text', () => {
    const prefix = 'unlisted-sender: ';
    const rows = inboxRows(snap([host('box', online, ready, [terminal('t', { lastLine: {
      from: 'user', text: `${prefix}hello`, sender: { kind: 'other-agent' }, senderSkip: prefix.length,
    } })])]));
    expect(shown(rows, 'all', 'hello')).toEqual(['t']);
    expect(shown(rows, 'all', 'unlisted-sender')).toEqual([]);
  });

  it('uses agent status time, newest access request time, or creation time as fallback', () => {
    const now = 400_000;
    const requests = [{ id: 'newest', atMs: now - 60_000, right: { kind: 'control' as const }, reason: 'Latest' },
      { id: 'older', atMs: now - 180_000, right: { kind: 'control' as const }, reason: 'Older' }];
    const [access, working, unknown] = inboxRows(snap([host('box', online, ready, [
      terminal('working', { statusAtMs: now - 120_000 }),
      terminal('unknown', { agentStatus: undefined, statusAtMs: undefined, createdAtMs: now - 180_000 }),
      terminal('access', { statusAtMs: now - 240_000, rights: { links: [], inbound: [], control: false, requests, answered: [] } }),
    ])]));
    expect(priorityRequestText(access)).toBe('Latest');
    expect([access, working, unknown].map((r) => inboxRowAge(r, now))).toEqual([1, 2, 3].map(strings.time.minutesAgo));
  });
});

describe('what a computer says the user is told', () => {
  const notice = (kind: Notice['kind'], seen: boolean): Notice => ({ id: kind, kind, atMs: 1, seen, title: 'Import', below: [], text: 'Accept the licence.' });
  const rowOf = (over: Partial<Terminal>) => inboxRows(snap([host('h', online, ready, [terminal('t', { agentStatus: 'finished', ...over })])]))[0];

  it('what an agent needs stays on top until it is done; work that goes on elsewhere is not ready', () => {
    for (const seen of [false, true]) {
      const needed = rowOf({ notices: [notice('needed', seen)] });
      expect([needed.group, rowState(needed).label, needed.words]).toEqual(['needs-you', 'Needs you', 'Accept the licence.']);
    }
    const waits = rowOf({ unread: false, waitsFor: 'Waits for Tester', waitsText: 'It is ready.' });
    expect([waits.group, rowState(waits).label, waits.words]).toEqual(['working', 'Waits for Tester', 'It is ready.']);
    const two = [{ ...notice('needed', false), id: 'one' }, { ...notice('needed', false), id: 'two', text: 'Plug it in.' }];
    expect(rowOf({ notices: two }).words).toBe('Plug it in. · Accept the licence.');
    const over = { unread: false, notices: [notice('finished', true)] };
    expect(rowOf(over).words).toBe('Accept the licence.');
    expect(rowOf({ ...over, agentStatus: 'working' }).words).toBeUndefined();
    expect(rowState(rowOf({ notices: [notice('stopped', false)] })).label).toBe('Stopped');
    expect(rowState(rowOf({ notices: [notice('stopped', true)] })).label).not.toBe('Stopped');
  });
});

describe('row labels', () => {
  it('says the Project a Terminal has, never its folder instead', () => {
    expect(projectLabel(terminal('1', { projectName: 'web' }))).toBe('web');
    expect(projectLabel(terminal('1', { projectName: undefined, cwd: '/home/dev/api/' }))).toBe(strings.project.none);
    expect(['/home/dev/api/', 'C:\\code\\docs', '/'].map((cwd) => folderLabel(terminal('1', { cwd })))).toEqual(['api', 'docs', '/']);
  });

  it('agentName names the known agents and shows unknown ids as they are', () => {
    expect(agentName('claude')).toBe(strings.agentName.claude);
    expect(agentName('opencode')).toBe('opencode');
    expect(agentName('aider')).toBe('aider');
  });

  it('lastLineText prefixes the user, else falls back to the title', () => {
    expect(lastLineText(terminal('1', { lastLine: { from: 'user', text: 'go' } }))).toBe(strings.inbox.lastLineYou('go'));
    expect(lastLineText(terminal('1', { lastLine: { from: 'agent', text: 'done' } }))).toBe('done');
    expect(lastLineText(terminal('1', { title: 'fix bug' }))).toBe('fix bug');
  });
});

describe('inboxEmpty', () => {
  const closed = { kind: 'closed' as const, reason: 'quit' };
  const offline = { kind: 'offline' as const };
  it('no Host connected: says so instead of "no agents"', () => {
    expect(inboxEmpty(snap([host('Alpha', closed, offline), host('Bravo', { kind: 'unreachable' }, offline)])))
      .toEqual({ kind: 'none-connected', offline: ['Alpha', 'Bravo'], unusable: [] });
  });
  it('only refused, failed or outdated Hosts: connected but unusable, never "none connected"', () => {
    expect(inboxEmpty(snap([host('no', online, { kind: 'refused', reason: 'removed' }), host('Alpha', closed, offline)])))
      .toEqual({ kind: 'none-usable', offline: ['Alpha'], unusable: ['no'] });
  });
  it('waits for the Relay and the Roster', () => {
    expect(inboxEmpty(snap([host('dev', online, ready)], { link: { kind: 'connecting', attempt: 1 } })).kind).toBe('waiting-relay');
    expect(inboxEmpty(snap([], { rosterVersion: 0 })).kind).toBe('waiting-relay');
    expect(inboxEmpty(snap([])).kind).toBe('no-hosts');
  });
});
