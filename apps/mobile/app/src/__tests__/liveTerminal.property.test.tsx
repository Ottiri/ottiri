// The Terminal View between the computer and its page: random orders of the connection, the
// page (which can reload at any time), the App lock, leaving the screen and typing.
import fc from 'fast-check';
import { Stack, router } from 'expo-router';
import { act, renderRouter, screen } from 'expo-router/testing-library';
import { Text } from 'react-native';
import { WebView, type WebViewMessageEvent } from 'react-native-webview';
import { host, snap, terminal } from '../../test/fixtures';
import { webview } from '../../test/mocks/react-native-webview';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { LiveEvent } from '../ring/types';
import * as appLock from '../security/AppLockProvider';
import type { HostMsg } from '../terminal/bridge';
import { KEPT_MS, useLiveTerminal, type LiveView } from '../terminal/useLiveTerminal';
import { AppearanceProvider } from '../theme/AppearanceProvider';

/** The page as the phone sees it: its size, what it got, and what it has said but nobody read. */
interface Page {
  key: number;
  onMessage: LiveView['onMessage'];
  ready: boolean;
  got: HostMsg[];
  said: { t: string; cols?: number; request?: number }[];
}

class World {
  fake = new FakeRingClient();
  view!: LiveView;
  locked = false;
  shown = true;
  state = 'waiting';
  exited = false;
  /** The connection is away, and not for long yet: typing and measurements still count. */
  brief = false;
  /** Counts whatever makes an older measurement worthless. */
  gate = 0;
  measured = new Map<number, number>();
  cols = 40;
  page!: Page;
  oldPages: Page[] = [];
  oldEvents: ((e: LiveEvent) => void)[] = [];
  /** What the computer sent on the connection there is. */
  sent: HostMsg[] = [];
  injected = 0;
  /** The view of an earlier moment, and whether typing through it was called off since. */
  kept: { view: LiveView; off: boolean } | null = null;
  n = 0;

  constructor() {
    webview.reset();
    this.fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    this.fake.emit(this.snapshot());
    let coverLocked = false;
    jest.spyOn(appLock, 'useAppLock').mockImplementation(() => ({ locked: coverLocked, isLocked: () => this.locked, noScreenLock: false, afterS: 300, setAfter: async () => {}, unlock: () => {} }));
    this.cover = () => {
      coverLocked = this.locked;
      this.fake.emit(this.snapshot());
    };
    const open = this.fake.openLive.bind(this.fake);
    jest.spyOn(this.fake, 'openLive').mockImplementation((h, id, cb) => {
      this.oldEvents.push(cb);
      this.sent = [];
      this.state = 'waiting';
      this.exited = false;
      return open(h, id, cb);
    });
    const Terminal = () => {
      this.view = useLiveTerminal('key-h', 't1', true);
      return <WebView key={this.view.pageKey} ref={this.view.page as never} source={{ html: '' }} onMessage={this.view.onMessage} />;
    };
    renderRouter(
      {
        _layout: () => <AppearanceProvider><RingProvider client={this.fake}><Stack /></RingProvider></AppearanceProvider>,
        terminal: Terminal,
        other: () => <Text>other</Text>,
      },
      { initialUrl: '/terminal' },
    );
    this.newPage();
  }

  cover: () => void;
  private snapshot = () => snap([host('h', { kind: 'online' }, { kind: 'ready' }, [terminal('t1')])]);

  newPage() {
    if (this.page) this.oldPages.push(this.page);
    this.page = { key: this.view.pageKey, onMessage: this.view.onMessage, ready: false, got: [], said: [] };
  }

  measure(request?: number) {
    this.measured.set(this.cols, this.gate);
    this.page.said.push({ t: 'fit', cols: this.cols, ...(request ? { request } : {}) });
  }

  post(p: Page, m: object) {
    p.onMessage({ nativeEvent: { data: JSON.stringify({ rows: 20, ...m }) } } as WebViewMessageEvent);
  }

  /** The page runs what was injected since. */
  listen() {
    const scripts = webview.injected.slice(this.injected);
    this.injected = webview.injected.length;
    const got: HostMsg[] = [];
    scripts.forEach((s) => new Function('window', s)({ ottiriRecv: (d: string) => got.push(JSON.parse(d) as HostMsg) }));
    this.page.got.push(...got);
    got.forEach((m) => {
      if (m.t === 'measure') this.measure(m.request);
    });
  }

  /** What was measured no longer counts, and a keyboard of a connection that was up is cut off. */
  callOff(up = true) {
    this.gate += 1;
    if (this.kept && up) this.kept.off = true;
  }

  calls = (kind: string) => this.fake.calls.filter((c) => c.startsWith(`${kind}:`));
  /** Something may go to the computer now. */
  open = () => this.shown && !this.locked && this.state === 'live' && !this.exited;
}

const step = fc.oneof(
  { weight: 3, arbitrary: fc.constantFrom('ready', 'read', 'read', 'type') },
  { weight: 3, arbitrary: fc.constantFrom('live', 'waiting', 'too long', 'output', 'exit', 'refused') },
  { weight: 2, arbitrary: fc.constantFrom('bigger', 'smaller', 'keep', 'type old') },
  { weight: 2, arbitrary: fc.constantFrom('lock', 'unlock', 'reload', 'leave', 'back', 'old page', 'old connection') },
);

function run(w: World, s: string, early: boolean) {
  const event = (e: LiveEvent) => {
    if (w.shown) w.fake.emitLive(e);
  };
  switch (s) {
    case 'ready':
      if (!w.shown || w.page.ready) return;
      w.page.ready = true;
      w.post(w.page, { t: 'ready' });
      w.measure();
      break;
    case 'read': {
      const m = w.page.said.shift();
      if (m) w.post(w.page, m);
      break;
    }
    case 'bigger':
    case 'smaller':
      // Left out unless `early`: see the skipped test below.
      if (w.view.measuring && w.state === 'waiting' && !early) return;
      // Each size is new, so that a resize tells which measurement it came from.
      w.cols = s === 'bigger' ? 41 + 2 * ++w.n : 40 + 2 * ++w.n;
      if (w.page.ready) w.measure();
      break;
    case 'live':
      if (!w.shown) return;
      w.state = 'live';
      w.exited = false;
      w.brief = false;
      event({ kind: 'state', state: { kind: 'live' } });
      break;
    case 'waiting':
    case 'refused':
      if (!w.shown) return;
      // A connection that never came up takes no input by itself: the phone's core refuses it.
      if (s === 'waiting' && w.state === 'live' && !w.exited) w.brief = true;
      else if (w.state !== 'waiting' || s === 'refused') {
        w.callOff(w.brief || (w.state === 'live' && !w.exited));
        w.brief = false;
      }
      w.state = s;
      event({ kind: 'state', state: s === 'waiting' ? { kind: 'waiting' } : { kind: 'refused', reason: 'no' } });
      break;
    case 'too long':
      jest.advanceTimersByTime(KEPT_MS);
      if (w.brief) w.callOff();
      w.brief = false;
      break;
    case 'exit':
      if (!w.shown) return;
      w.callOff();
      w.brief = false;
      w.exited = true;
      event({ kind: 'exit', code: 0 });
      break;
    case 'output': {
      if (!w.shown) return;
      const b64 = Buffer.from(`out ${++w.n}`).toString('base64');
      const cols = 100 + (w.n % 50);
      event({ kind: 'size', cols, rows: 30 });
      event({ kind: 'output', b64 });
      w.sent.push({ t: 'size', cols, rows: 30 }, { t: 'out', b64 });
      break;
    }
    case 'lock':
      w.locked = true;
      w.gate += 1;
      if (w.n % 2) w.cover();
      break;
    case 'unlock':
      if (!w.locked) return;
      w.locked = false;
      w.gate += 1;
      w.cover();
      break;
    case 'reload':
      if (!w.shown) return;
      w.callOff();
      w.view.onPageProcessLost();
      break;
    case 'leave':
      if (!w.shown) return;
      w.callOff();
      w.brief = false;
      w.shown = false;
      router.push('/other');
      break;
    case 'back':
      if (w.shown) return;
      w.shown = true;
      router.back();
      break;
    case 'keep':
      w.kept = { view: w.view, off: false };
      break;
    case 'old page': {
      const p = w.oldPages[0];
      if (!p) return;
      w.post(p, { t: 'ready' });
      w.post(p, { t: 'fit', cols: 999 });
      break;
    }
    case 'old connection':
      w.oldEvents.slice(0, -1).forEach((cb) => {
        cb({ kind: 'size', cols: 999, rows: 9 });
        cb({ kind: 'state', state: { kind: 'live' } });
        cb({ kind: 'output', b64: 'b2xk' });
      });
      break;
  }
}

function check(w: World, s: string, resizes: number) {
  const fresh = w.calls('resize').slice(resizes);
  if (fresh.length > 0) expect([s, w.open()]).toEqual([s, true]);
  fresh.forEach((c) => {
    const cols = Number(/^resize:(\d+)x/.exec(c)![1]);
    expect(w.measured.get(cols)).toBe(w.gate);
  });
}

/** Orders that chance alone seldom makes. */
const story = fc.constantFrom(
  ['ready', 'read', 'live', 'lock', 'unlock', 'type'],
  ['ready', 'read', 'live', 'waiting', 'too long', 'live', 'type'],
  ['ready', 'read', 'live', 'keep', 'waiting', 'type old', 'bigger', 'read', 'live', 'type old'],
  ['live', 'keep', 'waiting', 'too long', 'live', 'read', 'read', 'type old'],
);
const orders = fc.array(fc.oneof({ weight: 12, arbitrary: step.map((s) => [s]) }, { weight: 1, arbitrary: story }), { size: 'max', maxLength: 24 }).map((all) => all.flat());

// Bug: a size from before the lock, a lost connection or a reload was sent to the computer
// afterwards, and a phone that came back with another keyboard height never sent its new one.
// Bug: typing went out while the size was still being measured, after the program had ended,
// and from a keyboard that belonged to an earlier connection.
// Bug: a reloaded page got the end of the old output, or none.
const settles = (lists: fc.Arbitrary<string[]>, early: boolean) =>
  fc.assert(
    fc.asyncProperty(lists, async (list) => {
      jest.useFakeTimers();
      const w = new World();
      try {
        const type = (view: LiveView, may: boolean | null) => {
          const n = w.calls('input').length;
          const measuring = w.view.measuring;
          let ok = false;
          act(() => {
            ok = view.send('x');
          });
          expect(w.calls('input').length - n).toBe(ok ? 1 : 0);
          if (w.brief && view === w.view && !measuring && !w.locked) expect(ok).toBe(true);
          if (may === false || measuring || !w.shown || w.locked || w.exited) expect(ok).toBe(false);
          return ok;
        };
        const next = (s: string) => {
          const resizes = w.calls('resize').length;
          if (s === 'type') type(w.view, null);
          else if (s === 'type old') {
            if (w.kept) type(w.kept.view, w.kept.off ? false : null);
          } else {
            // The cover is always drawn before somebody can unlock.
            if (s === 'unlock' && w.locked) act(() => w.cover());
            act(() => run(w, s, early));
          }
          if (w.view.pageKey !== w.page.key && w.shown) w.newPage();
          w.page.onMessage = w.view.onMessage;
          w.listen();
          check(w, s, resizes);
        };
        list.forEach(next);
        // Everything calms down.
        ['back', 'unlock', 'live', 'ready'].forEach(next);
        for (let i = 0; i < 60 && w.page.said.length > 0; i += 1) next('read');
        expect(w.view.fit?.cols).toBe(w.cols);
        expect(w.calls('resize').pop()).toBe(`resize:${w.cols}x20`);
        expect(w.view.measuring).toBe(false);
        expect(type(w.view, null)).toBe(true);
        const from = w.page.got.map((m) => m.t).lastIndexOf('reset');
        expect(w.page.got.slice(from + 1).filter((m) => m.t === 'size' || m.t === 'out')).toEqual(w.sent);
      } finally {
        screen.unmount();
        jest.useRealTimers();
        jest.restoreAllMocks();
      }
    }),
    { numRuns: 40 },
  );
it('only the current page and connection count, and in the end everything is in place', () => settles(orders, false));

// Bug: after an unlock the view asks for a new measurement. When it came before the connection
// was up, the request stayed open, and a size that changed until then was dropped: the Terminal
// kept the old one until the next change.
it('a size that changes after an unlock, before the connection is up, counts', () => {
  const sizes = fc.array(fc.constantFrom('bigger', 'smaller', 'read'), { minLength: 1, maxLength: 6 });
  return settles(sizes.map((l) => ['ready', 'read', 'lock', 'unlock', ...l]), true);
});
