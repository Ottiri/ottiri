import type { PastSession, PastSessionsPage, RingFailure } from '../ring/types';
import { strings } from '../strings';
import {
  MAX_ROWS,
  autoLoadMore,
  initialPast,
  loadError,
  openTerminalFor,
  pastReducer,
  resumeError,
  sessionKey,
  type PastState,
} from '../ui/pastSessions';
import { host, snap, terminal } from '../../test/fixtures';

const s = (id: string, agent = 'claude', modifiedMs = 1): PastSession => ({
  id,
  agent,
  title: `t ${id}`,
  modifiedMs,
  messageCount: 2,
});
const page = (sessions: PastSession[], next?: PastSession): PastSessionsPage => ({
  sessions,
  next: next ? { modifiedMs: next.modifiedMs, agent: next.agent, id: next.id } : undefined,
});
const k = (agent: string, id: string) => sessionKey({ agent, id });
const ids = (st: PastState) => ('rows' in st ? st.rows.map(sessionKey) : []);

describe('past sessions pages', () => {
  it('loads page one, then the next ones, without duplicates by (agent, id)', () => {
    let st = pastReducer(initialPast, { type: 'load' });
    expect(st.kind).toBe('loading');
    st = pastReducer(st, { type: 'loaded', page: page([s('a'), s('b'), s('b', 'codex')], s('b', 'codex')) });
    expect(st.kind).toBe('ready');
    expect(ids(st)).toEqual([k('claude', 'a'), k('claude', 'b'), k('codex', 'b')]);
    expect(autoLoadMore(st)).toBe(true);
    st = pastReducer(st, { type: 'load-more' });
    expect(st.kind).toBe('loading-more');
    // A second end-of-list while loading changes nothing.
    expect(pastReducer(st, { type: 'load-more' })).toBe(st);
    // The same session again (a file that changed between pages) keeps its first place.
    st = pastReducer(st, { type: 'more', page: page([s('b'), s('c', 'codex')]) });
    expect(ids(st)).toEqual([k('claude', 'a'), k('claude', 'b'), k('codex', 'b'), k('codex', 'c')]);
    expect(st.kind === 'ready' && st.next).toBeUndefined();
    expect(autoLoadMore(st)).toBe(false);
    expect(pastReducer(st, { type: 'load-more' })).toBe(st);
  });

  it('a failed next page keeps the rows and can be tried again; a failed first page says so', () => {
    let st = pastReducer(pastReducer(initialPast, { type: 'load' }), { type: 'loaded', page: page([s('a')], s('a')) });
    st = pastReducer(pastReducer(st, { type: 'load-more' }), { type: 'more-failed' });
    expect(st.kind).toBe('more-failed');
    expect(ids(st)).toEqual([k('claude', 'a')]);
    expect(autoLoadMore(st)).toBe(false);
    st = pastReducer(st, { type: 'load-more' });
    expect(st.kind).toBe('loading-more');
    const failure: RingFailure = { kind: 'network', message: 'timeout' };
    const f = pastReducer(pastReducer(initialPast, { type: 'load' }), { type: 'failed', failure });
    expect(f).toEqual({ kind: 'failed', failure });
    // Late answers of a state that moved on change nothing.
    expect(pastReducer(f, { type: 'more', page: page([s('z')]) })).toBe(f);
    expect(pastReducer(initialPast, { type: 'failed', failure })).toBe(initialPast);
    expect(pastReducer(f, { type: 'reset' })).toEqual(initialPast);
    // The end of paging (the Project left the Host's history): rows kept, no next page.
    let e = pastReducer(pastReducer(initialPast, { type: 'load' }), { type: 'loaded', page: page([s('a')], s('a')) });
    e = pastReducer(pastReducer(e, { type: 'load-more' }), { type: 'end' });
    expect(e.kind).toBe('ready');
    expect(ids(e)).toEqual([k('claude', 'a')]);
    expect(autoLoadMore(e)).toBe(false);
    expect(pastReducer(e, { type: 'load-more' })).toBe(e);
    expect(pastReducer(f, { type: 'end' })).toBe(f);
  });

  it(`keeps at most ${MAX_ROWS} rows: past that, more only on request, the oldest loaded make room`, () => {
    const many = (from: number, n: number) => Array.from({ length: n }, (_, i) => s(`s${from + i}`));
    let st = pastReducer(pastReducer(initialPast, { type: 'load' }), { type: 'loaded', page: page(many(0, 50), s('s49')) });
    for (let p = 1; p < 10; p += 1) {
      st = pastReducer(pastReducer(st, { type: 'load-more' }), { type: 'more', page: page(many(p * 50, 50), s(`s${p * 50 + 49}`)) });
    }
    expect(ids(st)).toHaveLength(MAX_ROWS);
    expect(autoLoadMore(st)).toBe(false);
    st = pastReducer(pastReducer(st, { type: 'load-more' }), { type: 'more', page: page(many(500, 50)) });
    expect(ids(st)).toHaveLength(MAX_ROWS);
    expect(ids(st)[0]).toBe(k('claude', 's50'));
    expect(st.kind === 'ready' && st.trimmed).toBe(50);
  });
});

describe('openTerminalFor', () => {
  const past = s('sid-1', 'claude');
  const withTerms = (ts: ReturnType<typeof terminal>[], over = {}) =>
    snap([host('one', { kind: 'online' }, { kind: 'ready' }, ts, over)]);

  it('is a live Terminal of the same agent and session, from a current list', () => {
    const live = terminal('t1', { sessionId: 'sid-1' });
    expect(openTerminalFor(withTerms([live]), 'key-one', past)?.id).toBe('t1');
    // Another agent, another session, an ended one: not it.
    expect(openTerminalFor(withTerms([terminal('t2', { sessionId: 'sid-1', agent: 'codex' })]), 'key-one', past)).toBeNull();
    expect(openTerminalFor(withTerms([terminal('t3', { sessionId: 'sid-2' })]), 'key-one', past)).toBeNull();
    expect(openTerminalFor(withTerms([terminal('t4', { sessionId: 'sid-1', exitCode: 0 })]), 'key-one', past)).toBeNull();
    expect(openTerminalFor(withTerms([terminal('t5', { sessionId: 'sid-1', agentStatus: 'ended' })]), 'key-one', past)).toBeNull();
    // Last known only: no answer for now.
    expect(openTerminalFor(withTerms([live], { stale: true }), 'key-one', past)).toBeNull();
    expect(openTerminalFor({ ...withTerms([live]), link: { kind: 'waiting', retryInMs: 1000, error: 'network' } }, 'key-one', past)).toBeNull();
    expect(openTerminalFor(withTerms([live]), 'key-two', past)).toBeNull();
  });
});

describe('resume and load errors', () => {
  const d = (message: string, forbidden = false, indeterminate = false, session?: 'open' | 'closing'): RingFailure => ({
    kind: 'daemon',
    message,
    forbidden,
    indeterminate,
    session,
  });

  it.each<[RingFailure, string]>([
    [{ kind: 'indeterminate', reason: 'timeout' }, strings.pastSessions.error.indeterminate],
    [d('open-indeterminate: x', false, true), strings.pastSessions.error.indeterminate],
    [d('forbidden for mobile: not a known project', true), strings.pastSessions.unknownProject('one')],
    [d('boom'), strings.pastSessions.error.generic('boom')],
    [{ kind: 'host-offline' }, strings.pastSessions.error.offline('one')],
    [{ kind: 'stale', reason: 'list' }, strings.pastSessions.error.offline('one')],
    [{ kind: 'network', message: 'timeout' }, strings.pastSessions.error.timeout],
    [{ kind: 'internal', message: 'x' }, strings.pastSessions.error.generic('x')],
    [{ kind: 'busy' }, strings.pastSessions.error.generic('busy')],
    // The computer runs the session in another Terminal, or is still closing it.
    [d('session is open in another terminal: t1', false, false, 'open'), strings.pastSessions.error.sessionOpen],
    [d('session is still closing; try again', false, false, 'closing'), strings.pastSessions.error.sessionClosing],
  ])('resumeError(%j)', (f, text) => {
    expect(resumeError(f, 'one')).toBe(text);
  });

  it('a list that failed', () => {
    expect(loadError(d('forbidden for mobile: x', true), 'one')).toBe(strings.pastSessions.unknownProject('one'));
    expect(loadError({ kind: 'unsupported', capability: 'x' }, 'one')).toBe(strings.pastSessions.unsupported('one'));
    expect(loadError({ kind: 'network', message: 'timeout' }, 'one')).toBe(strings.pastSessions.loadFailed('one'));
  });
});
