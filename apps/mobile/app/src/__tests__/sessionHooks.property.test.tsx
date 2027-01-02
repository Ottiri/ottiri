// Stop, "read", and opening a session: small rules over the state of a session, driven through
// their hooks.
import { act, renderHook } from '@testing-library/react-native';
import fc from 'fast-check';
import { AppState } from 'react-native';
import { hosts } from '../../test/arbitraries';
import { host, snap, terminal } from '../../test/fixtures';
import { RingError, type Host, type Snapshot, type Terminal } from '../ring/types';
import { strings } from '../strings';
import { inboxRows } from '../ui/inbox';
import { accessRoute, chatRoute } from '../ui/routes';
import { useOpenSession } from '../ui/useOpenSession';
import { useReadWhileOpen } from '../ui/useReadWhileOpen';
import { STOP_WAIT_MS, useStopAgent } from '../ui/useStopAgent';

const mockWorld = {
  snapshot: undefined as unknown as Snapshot,
  locked: false,
  /** The lock as the last render saw it: it can be older than `locked`. */
  shownLocked: false,
  focused: true,
  read: [] as unknown[][],
  stops: [] as { epoch: number; at: number; done: (r: 'stopped' | 'not-now') => void; fail: (e: unknown) => void }[],
  went: [] as string[],
};

jest.mock('expo-router', () => {
  const { useEffect } = jest.requireActual<typeof import('react')>('react');
  const navigation = { isFocused: () => mockWorld.focused };
  const router = { push: (r: string) => mockWorld.went.push(r) };
  return {
    useNavigation: () => navigation,
    useRouter: () => router,
    useFocusEffect: (f: () => void) => useEffect(() => (mockWorld.focused ? f() : undefined), [f]),
  };
});
jest.mock('../security/AppLockProvider', () => {
  const isLocked = () => mockWorld.locked;
  return { useAppLock: () => ({ locked: mockWorld.shownLocked, isLocked }) };
});
jest.mock('../ring/context', () => {
  const client = {
    snapshot: () => mockWorld.snapshot,
    markRead: (...a: unknown[]) => mockWorld.read.push(a),
    noticeSeen: (...a: unknown[]) => mockWorld.read.push(a),
    stopAgent: (_h: string, _t: string, at: number, epoch: number) =>
      new Promise((done, fail) => mockWorld.stops.push({ at, epoch, done, fail })),
  };
  return { useRing: () => ({ client, snapshot: mockWorld.snapshot }) };
});

const state = (s: string) => Object.defineProperty(AppState, 'currentState', { value: s, configurable: true });
beforeEach(() => {
  Object.assign(mockWorld, { locked: false, shownLocked: false, focused: true, read: [], stops: [], went: [] });
  state('active');
});
afterAll(() => state('active'));

const answered = new WeakSet<object>();

const press = fc.record({ do: fc.constant('press' as const), locked: fc.boolean() });
const stopStep = fc.oneof(
  { weight: 4, arbitrary: press },
  { weight: 4, arbitrary: fc.record({ do: fc.constant('answer' as const), n: fc.nat(3), as: fc.constantFrom('stopped' as const, 'not-now' as const, 'failed' as const, 'lost' as const) }) },
  { weight: 3, arbitrary: fc.record({ do: fc.constant('wait' as const), ms: fc.constantFrom(1, STOP_WAIT_MS - 1, STOP_WAIT_MS) }) },
  { weight: 2, arbitrary: fc.record({ do: fc.constant('status' as const), to: fc.constantFrom('working' as const, 'finished' as const, 'needs-you' as const), later: fc.nat(1) }) },
);

// Bug: a Stop whose answer came late said something about the next one, or a Stop that did
// nothing left the button off for good.
it('Stop has one press under way, and its own answer or its time ends it', async () => {
  jest.useFakeTimers();
  try {
    await fc.assert(
      fc.asyncProperty(fc.array(stopStep, { size: 'max', maxLength: 16 }), async (steps) => {
        mockWorld.stops = [];
        mockWorld.locked = false;
        let t = terminal('t', { agentStatus: 'working', statusAtMs: 1 });
        let h!: Host;
        const update = () => {
          h = host('h', { kind: 'online' }, { kind: 'ready' }, [t], { features: { ...host('x', { kind: 'online' }, { kind: 'ready' }, []).features!, stop: true } });
          mockWorld.snapshot = snap([h]);
        };
        update();
        const { result, rerender, unmount } = renderHook(() => useStopAgent('key-h', 't', h, t));
        // The presses, and the one the button waits for.
        const open: { turn: number; at: number }[] = [];
        let now = 0;
        let mine: { press: number; until: number } | null = null;
        let note: string | undefined;
        for (const s of steps) {
          if (s.do === 'press') {
            mockWorld.locked = s.locked;
            const may = !!result.current && !s.locked && !mine;
            const before = mockWorld.stops.length;
            await act(async () => result.current?.onPress());
            expect(mockWorld.stops.length - before).toBe(may ? 1 : 0);
            if (may) {
              open.push({ turn: t.statusAtMs!, at: now });
              expect(mockWorld.stops[before].at).toBe(t.statusAtMs);
              mine = { press: before, until: now + STOP_WAIT_MS };
              note = undefined;
            }
          } else if (s.do === 'answer' && open.length > 0) {
            const at = s.n % open.length;
            const stop = mockWorld.stops[at];
            await act(async () => {
              if (s.as === 'failed') stop.fail(new RingError({ kind: 'stale', reason: 'session' }));
              else if (s.as === 'lost') stop.fail(new RingError({ kind: 'indeterminate', reason: 'ended' }));
              else stop.done(s.as);
            });
            const first = !answered.has(stop);
            answered.add(stop);
            if (first && mine?.press === at && (s.as === 'not-now' || s.as === 'failed')) {
              mine = null;
              note = s.as === 'not-now' ? strings.chat.stop.notNow : strings.chat.stop.failed;
            }
          } else if (s.do === 'wait') {
            now += s.ms;
            await act(async () => { jest.advanceTimersByTime(s.ms); });
            if (mine && now >= mine.until) {
              mine = null;
              note = strings.chat.stop.stillWorks;
            }
          } else if (s.do === 'status') {
            if (s.later === 0 && s.to === t.agentStatus) continue;
            t = { ...t, agentStatus: s.to, statusAtMs: t.statusAtMs! + 1 };
            mine = null;
            note = undefined;
            update();
            await act(async () => rerender({}));
          }
          const works = t.agentStatus === 'working';
          expect(result.current === undefined).toBe(!works);
          if (result.current) {
            expect({ stopping: result.current.stopping, note: result.current.note }).toEqual({ stopping: !!mine, note });
          }
        }
        unmount();
      }),
      { numRuns: 150 },
    );
  } finally {
    jest.useRealTimers();
  }
});

// Bug: a finished turn stayed unread although its Terminal was on screen, or it was marked as
// read behind the lock, in the background, or under another screen.
it('a finished turn and a notice are read exactly when they are seen', () => {
  const at = fc.record({ unread: fc.boolean(), told: fc.constantFrom(undefined, false, true), agentStatus: fc.constantFrom('finished' as const, 'working' as const, 'needs-you' as const), statusAtMs: fc.nat(3) });
  fc.assert(
    fc.property(at, fc.boolean(), fc.boolean(), fc.boolean(), fc.constantFrom('active', 'background', 'inactive'), (over, locked, shownLocked, focused, app) => {
      Object.assign(mockWorld, { locked, shownLocked, focused, read: [], snapshot: snap([]) });
      state(app);
      const notice = { id: 'n', kind: 'needed' as const, atMs: 1, title: 'Import needs you', below: [] };
      const t: Terminal = terminal('t', { ...over, notices: over.told === undefined ? [] : [{ ...notice, seen: over.told }] });
      const { rerender, unmount } = renderHook(() => useReadWhileOpen('key-h', 't', t));
      rerender({});
      const open = !locked && !shownLocked && focused && app === 'active';
      const finished = over.unread && over.agentStatus === 'finished';
      expect(mockWorld.read).toEqual(
        open ? [...(finished ? [['key-h', 't', over.statusAtMs, undefined]] : []), ...(over.told === false ? [['key-h', 't', 'n', false]] : [])] : [],
      );
      unmount();
    }),
    { numRuns: 200 },
  );
});

// Bug: opening the access of a session marked its answer as read, and the access was opened for
// a computer that cannot change it.
it('only opening the conversation reads it, and access opens only where it can be changed', () => {
  fc.assert(
    fc.property(hosts(2), fc.boolean(), fc.boolean(), fc.constantFrom('active', 'background'), fc.constantFrom('conversation' as const, 'access' as const), (hs, locked, focused, app, to) => {
      const shown = snap(hs);
      Object.assign(mockWorld, { locked, focused, snapshot: shown });
      state(app);
      const { result, unmount } = renderHook(() => useOpenSession());
      for (const row of inboxRows(shown)) {
        Object.assign(mockWorld, { read: [], went: [] });
        result.current.open(row, to);
        const may = !locked && focused && app === 'active';
        const h = shown.hosts.find((x) => x.member.signKey === row.hostKey)!;
        const review = !row.stale && row.group === 'asks-access' && h.features?.rightsEdit === true;
        const chat = may && to === 'conversation';
        expect(mockWorld.read.length).toBe(chat ? 1 : 0);
        const key: [string, string] = [row.hostKey, row.terminal.id];
        expect(mockWorld.went).toEqual(chat ? [chatRoute(...key)] : may && review ? [accessRoute(...key)] : []);
      }
      unmount();
    }),
    { numRuns: 200 },
  );
});
