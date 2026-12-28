// What starts, changes or resumes a chat: one at a time, on the right computer, and a failure
// that says what may have happened.
import fc from 'fast-check';
import { connected, hosts, link } from '../../test/arbitraries';
import { host, snap, terminal } from '../../test/fixtures';
import { daemonFailure } from '../ring/native';
import type { PastSession, PastSessionsPage, ProjectChoice, RingFailure } from '../ring/types';
import { strings } from '../strings';
import { LoadFence, startError, startIndeterminate, utf8Length } from '../ui/newChat';
import { autoLoadMore, initialPast, MAX_ROWS, openTerminalFor, pastReducer, resumeError, type PastAction } from '../ui/pastSessions';
import { favouriteKey, projectMatcher } from '../ui/projects';
import {
  applyFailure,
  applyList,
  confirmationStands,
  displayList,
  followSpec,
  initDraft,
  isDirty,
  MAX_PARAMS,
  toggle,
} from '../ui/startupParameters';
import { OpFence, relaunchState, type OpKey } from '../ui/terminalActionRules';

jest.mock('../../modules/ottiri-ffi/src/generated/ottiri_ffi-ffi', () => ({
  __esModule: true,
  default: new Proxy({}, { get: () => () => { throw new Error('native'); } }),
}));
jest.mock('ottiri-ffi', () => jest.requireActual('../../modules/ottiri-ffi/src/generated/ottiri_ffi'));
jest.mock('../../modules/ottiri-vault/src', () => ({ __esModule: true, default: { ensureInstalled: () => '/data' } }));
jest.mock('../../modules/ottiri-push/src', () => ({ __esModule: true, default: null }));

const key: fc.Arbitrary<OpKey> = fc.record({ hostKey: fc.constantFrom('h', 'k'), terminalId: fc.constantFrom('t', 'u'), epoch: fc.constantFrom(1, 2, undefined) });

describe('an operation', () => {
  const step = fc.oneof(
    fc.record({ do: fc.constant('tap' as const), key }),
    fc.record({ do: fc.constantFrom('leave' as const) }),
    fc.record({ do: fc.constantFrom('done' as const, 'send' as const), op: fc.nat(6), key }),
  );

  // Bug: two quick taps sent the change twice, and a confirmation given for one Terminal or
  // one connection was used for the next one after the sheet had gone.
  it('runs alone, and sends only for what was tapped, while nobody left', () => {
    fc.assert(
      fc.property(fc.array(step, { size: 'max', maxLength: 30 }), (steps) => {
        const f = new OpFence();
        const ops: { token: number; key: OpKey; left: boolean; done: boolean }[] = [];
        steps.forEach((s) => {
          const running = ops.filter((o) => !o.done);
          expect(running.length).toBeLessThanOrEqual(1);
          if (s.do === 'tap') {
            const token = f.reserve(s.key);
            expect(token === null).toBe(running.length > 0);
            if (token !== null) ops.push({ token, key: s.key, left: false, done: false });
          } else if (s.do === 'leave') {
            f.invalidate();
            running.forEach((o) => (o.left = true));
          } else if (ops.length > 0) {
            const o = ops[s.op % ops.length];
            if (s.do === 'done') {
              f.finish(o.token);
              o.done = true;
            } else {
              const same = o.key.hostKey === s.key.hostKey && o.key.terminalId === s.key.terminalId && o.key.epoch === s.key.epoch;
              expect(f.valid(o.token, s.key)).toBe(!o.done && !o.left && same);
            }
          }
        });
      }),
    );
  });

  // Bug: a confirmation counted although the app had been in the background during the prompt.
  it('is confirmed only when the app never went to the background', () => {
    const states = fc.array(fc.constantFrom('active', 'inactive', 'background'), { maxLength: 4 });
    fc.assert(
      fc.property(fc.constantFrom('ios', 'android'), states, states, fc.constantFrom('active', 'inactive', 'background'), (os, during, after, now) => {
        expect(confirmationStands(os, during, after, now)).toBe(now === 'active' && ![...during, ...after].includes('background'));
      }),
    );
  });

  // Bug: the switch acted on what a list from before a reconnect had shown.
  it('is offered only on a list of this connection', () => {
    fc.assert(
      fc.property(hosts(1), (hs) => {
        hs.forEach((h) => h.terminals.forEach((t) => {
          if (relaunchState(h, { ...t, hasSession: true }) !== 'enabled') return;
          expect(h).toMatchObject({ session: { kind: 'ready' }, stale: false });
          expect(t.exitCode).toBeUndefined();
        }));
      }),
    );
  });
});

describe('Startup Parameters', () => {
  const entry = fc.constantFrom('--a', '--b', '--c', '--d', '--e');
  const list = fc.uniqueArray(entry, { maxLength: 5 });
  const step = fc.oneof(fc.record({ tick: entry }), fc.record({ spec: list }));

  // Bug: Apply put the parameters in another order than the agent had them, so that it started
  // again without a change; and a ticked row was gone when the computer's list changed.
  it('keep their order, lose none that is ticked and repeat none', () => {
    fc.assert(
      fc.property(list, list, fc.array(step, { maxLength: 8 }), (offered, first, steps) => {
        let spec = first;
        let d = initDraft(spec);
        const mine = new Set(first);
        let touched = false;
        steps.forEach((s) => {
          if ('spec' in s) {
            spec = s.spec;
            d = followSpec(d, spec);
            if (!touched) {
              mine.clear();
              spec.forEach((e) => mine.add(e));
            }
          } else {
            const next = toggle(d, s.tick);
            if ('error' in next) throw new Error('too many');
            d = next;
            touched = true;
            if (!mine.delete(s.tick)) mine.add(s.tick);
          }
          const rows = displayList(offered, spec, d);
          expect(new Set(rows).size).toBe(rows.length);
          expect(rows).toEqual(expect.arrayContaining([...mine, ...spec, ...offered]));
          const sent = applyList(d, spec, rows);
          expect([...sent].sort()).toEqual([...mine].sort());
          const kept = spec.filter((e) => mine.has(e));
          expect(sent.slice(0, kept.length)).toEqual(kept);
          const same = mine.size === spec.length && spec.every((e) => mine.has(e));
          expect(isDirty(d, spec, rows)).toBe(!same);
        });
      }),
    );
  });

  it('are never more than a session takes', () => {
    fc.assert(
      fc.property(fc.uniqueArray(fc.nat(40).map((n) => `--${n}`), { size: 'max', maxLength: 30 }), (all) => {
        let d = initDraft([]);
        all.forEach((e) => {
          const next = toggle(d, e);
          if (!('error' in next)) d = next;
        });
        expect(d.ticked).toEqual(all.slice(0, MAX_PARAMS));
      }),
    );
  });

  // Bug: a refusal of the whole set marked a row, and a refusal without an answer offered a
  // second Apply that might have been one too many.
  it('a refusal marks a row only when it is about that row', () => {
    const codes = ['managed', 'notOption', 'duplicate', 'secret', 'inlineConfig', 'shellValue', 'new-code', 'constructor'];
    fc.assert(
      fc.property(fc.constantFrom(...codes), entry, list, (code, e, sent) => {
        const f = applyFailure({ kind: 'parameter-refused', entry: e, code, reason: 'the reason' }, 'Claude Code', 'desk', sent)!;
        const whole = ['secret', 'inlineConfig', 'shellValue'].includes(code);
        expect(f.row).toBe(!whole && sent.includes(e) ? e : null);
        if (code === 'new-code' || code === 'constructor') expect(f.message).toContain('the reason');
        expect(applyFailure({ kind: 'indeterminate', reason: code }, 'Claude Code', 'desk', sent)).toBeNull();
      }),
    );
  });
});

describe('a failed start or resume', () => {
  const daemonError = fc.tuple(
    fc.constantFrom('', 'forbidden for mobile: ', 'open-indeterminate: ', 'session is open in another terminal', 'session is still closing; try again', 'busy: ', 'save_failed: ', 'shutting_down: ', 'reply_lost: ', 'path_missing: '),
    fc.constantFrom('', ': t1', 'no such directory'),
  );

  // Bug: "already open" and "still closing" are plain refusals, but the person was sent to
  // the Inbox to see whether the chat had started.
  // Bug: the code in front of a computer's message was on the screen.
  it('sends to the Inbox only when the chat may have started, and shows no code', () => {
    fc.assert(
      fc.property(daemonError, ([prefix, rest]) => {
        const f = daemonFailure(prefix + rest);
        const maybe = prefix.startsWith('open-indeterminate');
        expect(startIndeterminate(f)).toBe(maybe);
        const e = strings.pastSessions.error;
        expect(resumeError(f, 'desk') === e.indeterminate).toBe(maybe);
        expect(startError(f, 'desk') === strings.newChat.error.indeterminate).toBe(maybe);
        if (prefix.startsWith('session is open')) expect(resumeError(f, 'desk')).toBe(e.sessionOpen);
        if (prefix.startsWith('session is still')) expect(resumeError(f, 'desk')).toBe(e.sessionClosing);
        if (!maybe) expect(startError(f, 'desk')).not.toMatch(/\b(busy|save_failed|shutting_down|reply_lost|path_missing):/);
      }),
    );
  });

  // Bug: an unsent start (the computer was away) said that the chat may have started.
  it('a failure on this phone never says that it may have started', () => {
    const local = fc.constantFrom<RingFailure>({ kind: 'host-offline' }, { kind: 'unknown-host' }, { kind: 'stale', reason: 'session' }, { kind: 'network', message: 'timeout' }, { kind: 'internal', message: 'x' });
    fc.assert(fc.property(local, (f) => {
      expect(startIndeterminate(f)).toBe(false);
      expect(resumeError(f, 'desk')).not.toBe(strings.pastSessions.error.indeterminate);
    }));
  });
});

describe('the list of past chats', () => {
  const past = (n: number): PastSession => ({ agent: n < 700 ? 'codex' : 'claude', id: `s${n % 700}`, title: `chat ${n}` }) as unknown as PastSession;
  const key = (s: PastSession) => `${s.agent}/${s.id}`;
  const page = fc
    .record({ from: fc.nat(1400), count: fc.constantFrom(0, 1, 60, 300, 300), more: fc.constantFrom(true, true, false) })
    .map((p) => ({ sessions: Array.from({ length: p.count }, (_, i) => past(p.from + i)), next: p.more ? { ms: 1, id: 'c' } : undefined }) as unknown as PastSessionsPage);
  const single = fc.oneof(
    fc.constantFrom<PastAction>({ type: 'reset' }, { type: 'load' }, { type: 'failed', failure: { kind: 'host-offline' } }, { type: 'load-more' }, { type: 'more-failed' }, { type: 'end' }),
    fc.record({ type: fc.constantFrom('loaded' as const, 'more' as const), page }),
  );
  // Mostly the way it goes: a page is asked for, then it comes.
  const action: fc.Arbitrary<PastAction[]> = fc.oneof(
    single.map((a) => [a]),
    page.map((p): PastAction[] => [{ type: 'load' }, { type: 'loaded', page: p }]),
    page.map((p): PastAction[] => [{ type: 'load-more' }, { type: 'more', page: p }]),
    page.map((p): PastAction[] => [{ type: 'load-more' }, { type: 'more', page: p }]),
  );

  // Bug: a page that overlapped the last one showed a chat twice, a slow page landed in a list
  // that had been started again, and the list grew without an end.
  it('has each chat once and stays small, and a late page changes nothing', () => {
    fc.assert(
      fc.property(fc.array(action, { size: 'max', maxLength: 14 }), (actions) => {
        let s = initialPast;
        actions.flat().forEach((a) => {
          const before = s;
          s = pastReducer(s, a);
          if (a.type === 'more' && before.kind !== 'loading-more') expect(s).toBe(before);
          if (a.type === 'failed' && before.kind !== 'loading') expect(s).toBe(before);
          if (!('rows' in s)) return;
          expect(s.rows.length).toBeLessThanOrEqual(MAX_ROWS);
          expect(new Set(s.rows.map(key)).size).toBe(s.rows.length);
          if (autoLoadMore(s)) expect(s.rows.length).toBeLessThan(MAX_ROWS);
          if (a.type === 'more' && before !== s && 'rows' in before) {
            // Nothing is lost but the oldest shown rows that had to make room.
            const have = new Set(s.rows.map(key));
            const all = [...new Set([...before.rows, ...a.page.sessions].map(key))];
            expect(all.slice(-s.rows.length).every((k) => have.has(k))).toBe(true);
            expect(s.trimmed - before.trimmed).toBe(all.length - s.rows.length);
          }
        });
      }),
      { numRuns: 60 },
    );
  });

  // Bug: a past chat was taken for open because a last known list, or another agent's chat
  // with the same id, had it.
  it('says open only for a chat that runs now', () => {
    const live = fc.record({ sessionId: fc.constantFrom('s1', 's2'), agent: fc.constantFrom('claude', 'codex'), exitCode: fc.constantFrom(undefined, 0), agentStatus: fc.constantFrom('working' as const, 'ended' as const) });
    fc.assert(
      fc.property(fc.array(live, { maxLength: 4 }), fc.constantFrom(false, false, false, true), fc.constantFrom('ready' as const, 'ready' as const, 'ready' as const, 'opening' as const), fc.oneof(fc.constant(connected), link), (ts, stale, session, l) => {
        const h = host('h', { kind: 'online' }, { kind: session }, ts.map((t, i) => terminal(`t${i}`, t)), { stale });
        const found = openTerminalFor(snap([h], { link: l }), 'key-h', { agent: 'claude', id: 's1' } as PastSession);
        const now = l.kind === 'connected' && session === 'ready' && !stale;
        const runs = ts.some((t) => t.sessionId === 's1' && t.agent === 'claude' && t.exitCode === undefined && t.agentStatus !== 'ended');
        expect(found !== null).toBe(now && runs);
        if (found) expect(found).toMatchObject({ sessionId: 's1', agent: 'claude', agentStatus: 'working' });
      }),
    );
  });
});

describe('Projects', () => {
  // Bug: the slow Project list of one computer was shown under another one.
  it('a list counts only for the newest load, and for its own computer', () => {
    const step = fc.oneof(fc.record({ host: fc.constantFrom('h', 'k') }), fc.record({ done: fc.nat(5), at: fc.constantFrom('h', 'k') }), fc.constant({ end: true }));
    fc.assert(
      fc.property(fc.array(step, { size: 'max', maxLength: 20 }), (steps) => {
        const f = new LoadFence();
        const loads: { token: number; host: string }[] = [];
        let ended = true;
        steps.forEach((s) => {
          if ('host' in s) {
            loads.push({ token: f.begin(s.host), host: s.host });
            ended = false;
          } else if ('end' in s) {
            f.end();
            ended = true;
          } else if (loads.length > 0) {
            const l = loads[s.done % loads.length];
            expect(f.accepts(l.token, s.at)).toBe(!ended && l === loads[loads.length - 1] && l.host === s.at);
          }
        });
      }),
    );
  });

  // Bug: two favourites were one when a path held the character between computer and path.
  it('a favourite is known by its exact computer and path', () => {
    const text = fc.string({ unit: fc.constantFrom('/', ':', '"', ',', ' ', 'a'), maxLength: 6 });
    fc.assert(
      fc.property(text, fc.nat(6), fc.nat(6), (all, i, k) => {
        // The same characters, divided at two places.
        const one = [all.slice(0, i), all.slice(i)];
        const two = [all.slice(0, k), all.slice(k)];
        expect(favouriteKey(one[0], one[1]) === favouriteKey(two[0], two[1])).toBe(one[0] === two[0]);
      }),
    );
  });

  // Bug: a search with the words in another order, or with "/" for a Windows path, found nothing.
  it('are found by any words of the name, the path and the computer, in any order', () => {
    const project = { name: 'Web Shop', path: 'C:\\work\\web-shop\\ui' } as ProjectChoice;
    const words = ['web', 'SHOP', 'work/web', 'work\\web', 'desk', 'ui'];
    fc.assert(
      fc.property(fc.shuffledSubarray(words), fc.constantFrom(' ', '   '), fc.boolean(), (some, gap, wrong) => {
        const query = [...some, ...(wrong ? ['nowhere'] : [])].join(gap);
        expect(projectMatcher(query)(project, 'Desk')).toBe(!wrong);
      }),
    );
  });
});

// Bug: a first message was measured in characters, so one with accents or emoji was let
// through here and refused by the computer.
it('a message is measured as the computer measures it', () => {
  fc.assert(fc.property(fc.string({ unit: 'grapheme' }), (s) => expect(utf8Length(s)).toBe(Buffer.byteLength(s, 'utf8'))));
});
