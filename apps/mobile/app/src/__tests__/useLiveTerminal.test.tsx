import { Stack, router } from 'expo-router';
import { act, renderRouter } from 'expo-router/testing-library';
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

const waiting = { kind: 'state', state: { kind: 'waiting' } } as const;
const live = { kind: 'state', state: { kind: 'live' } } as const;
const ready = { t: 'ready' } as const;
const fit = (cols: number, rows = 20) => ({ t: 'fit', cols, rows });

function receive(onMessage: LiveView['onMessage'], data: unknown) {
  onMessage({ nativeEvent: { data: JSON.stringify(data) } } as WebViewMessageEvent);
}

function start() {
  webview.reset();
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  const hosts = [host('h', { kind: 'online', since: 1 }, { kind: 'ready' }, [terminal('t1')])];
  fake.emit(snap(hosts));
  const tap = jest.fn();
  let locked = false;
  let renderedLocked = false;
  const isLocked = () => locked;
  jest.spyOn(appLock, 'useAppLock').mockImplementation(() => ({
    locked: renderedLocked, isLocked, noScreenLock: false, afterS: 300, setAfter: async () => {}, unlock: () => {},
  }));
  const open = fake.openLive.bind(fake);
  const onClose = jest.fn<void, [(e: LiveEvent) => void]>();
  const handles = jest.spyOn(fake, 'openLive').mockImplementation((hostKey, id, callback) => {
    const h = open(hostKey, id, callback);
    return { ...h, close: () => { onClose(callback); h.close(); } };
  });
  let view: LiveView;
  function Terminal() {
    view = useLiveTerminal('key-h', 't1', true, tap);
    return (
      <WebView
        key={view.pageKey}
        ref={view.page as never}
        source={{ html: '' }}
        onLoadStart={view.onPageLoadStart}
        onContentProcessDidTerminate={view.onPageProcessLost}
        onRenderProcessGone={view.onPageProcessLost}
        onMessage={view.onMessage}
      />
    );
  }
  renderRouter({
    _layout: () => <AppearanceProvider><RingProvider client={fake}><Stack /></RingProvider></AppearanceProvider>,
    terminal: Terminal,
    other: () => <Text>other</Text>,
  }, { initialUrl: '/terminal' });
  return {
    get view() { return view; }, tap, onClose, handles,
    lockNow: (value: boolean) => { locked = value; },
    renderLock: () => act(() => {
      renderedLocked = locked;
      fake.emit(snap(hosts));
    }),
    emit: (e: LiveEvent) => act(() => fake.emitLive(e)),
    message: (m: unknown) => act(() => webview.message(m)),
    resizes: () => fake.calls.filter((c) => c.startsWith('resize:')),
    input: () => fake.calls.filter((c) => c.startsWith('input:')),
  };
}

function toPage(): HostMsg[] {
  const received: HostMsg[] = [];
  const win = { ottiriRecv: (data: string) => received.push(JSON.parse(data) as HostMsg) };
  webview.injected.forEach((script) => new Function('window', script)(win));
  return received;
}

afterEach(() => {
  jest.useRealTimers();
  jest.restoreAllMocks();
});

it('measures a ready document before Live but forwards only the latest fit on Live', () => {
  const h = start();
  h.message(fit(40));
  expect(h.view.fit).toBeNull();
  h.message(ready);
  h.message(fit(41));
  h.emit(waiting);
  h.message(fit(42));
  expect(h.view.fit).toEqual({ cols: 42, rows: 20 });
  expect(h.resizes()).toEqual([]);
  h.emit(live);
  h.message(fit(42));
  h.message(fit(43, 21));
  expect(h.resizes()).toEqual(['resize:42x20', 'resize:43x21']);
});

it('drops both the queued measurement and fits delivered under App lock, even before React renders the cover', () => {
  const h = start();
  h.message(ready);
  h.message(fit(40));
  const beforeLock = h.view.onMessage;
  h.lockNow(true);
  // The keyboard can report a fit in the same turn as a lock, before rendering.
  act(() => receive(beforeLock, fit(41)));
  h.emit(live);
  act(() => receive(beforeLock, fit(42)));
  expect(h.resizes()).toEqual([]);
  h.renderLock();
  h.message({ t: 'tap' });
  expect(h.tap).not.toHaveBeenCalled();
  expect(h.view.fit).toBeNull();
  h.lockNow(false);
  h.renderLock();
  expect(h.handles).toHaveBeenCalledTimes(1);
  expect(h.resizes()).toEqual([]);
  h.message({ ...fit(43), request: 1 });
  expect(h.resizes()).toEqual(['resize:43x20']);
});

it.each(['unlock', 'a long outage'])('requests current geometry after %s without another layout change', recovery => {
  jest.useFakeTimers();
  const h = start();
  h.message(ready);
  h.emit(live);
  h.message(fit(40));
  if (recovery === 'unlock') { h.lockNow(true); h.renderLock(); }
  else {
    h.emit(waiting);
    act(() => jest.advanceTimersByTime(KEPT_MS));
  }
  h.message(fit(40, 30));
  expect(h.resizes()).toEqual(['resize:40x20']);
  if (recovery === 'unlock') { h.lockNow(false); h.renderLock(); }
  else h.emit(live);
  expect(toPage().at(-1)).toEqual({ t: 'measure', request: 1 });
  h.message(fit(40)); // A ResizeObserver event already in transit.
  h.message({ ...fit(40), request: 99 });
  expect(h.resizes()).toEqual(['resize:40x20']);
  expect(h.view.measuring).toBe(true);
  act(() => { expect(h.view.send('keep draft')).toBe(false); h.view.pressKey('enter'); });
  expect(h.input()).toEqual([]);
  h.message({ ...fit(40, 30), request: 1 }); // No second viewport change.
  expect(h.resizes()).toEqual(['resize:40x20', 'resize:40x30']);
  expect(h.view.measuring).toBe(false);
  act(() => { expect(h.view.send('keep draft')).toBe(true); });
  expect(h.input()).toEqual(['input:keep draft\r']);
});

it('discards the initial pending fit if a lock renders without any fit or Live callback', () => {
  const h = start();
  h.message(ready);
  h.message(fit(40));
  h.lockNow(true);
  h.renderLock();
  expect(h.view.fit).toBeNull();
  h.lockNow(false);
  h.renderLock();
  h.emit(live);
  expect(h.resizes()).toEqual([]);
});

it('checks the synchronous lock state when Live itself would flush the initial pending fit', () => {
  const h = start();
  h.message(ready);
  h.message(fit(40));
  h.lockNow(true);
  h.emit(live);
  h.lockNow(false);
  h.emit(live);
  expect(h.resizes()).toEqual([]);
});

it('does not queue fits while waiting again, refused, gone, unsupported, or exited', () => {
  const h = start();
  h.message(ready);
  h.message(fit(39));
  h.emit({ kind: 'state', state: { kind: 'refused', reason: 'no' } });
  h.emit(live);
  expect(h.resizes()).toEqual([]);
  h.message({ ...fit(40), request: 1 });
  h.emit(waiting);
  h.message(fit(41));
  h.emit({ kind: 'state', state: { kind: 'gone' } });
  h.message(fit(42));
  h.emit({ kind: 'state', state: { kind: 'unsupported' } });
  h.message(fit(43));
  h.emit(live);
  h.emit({ kind: 'exit', code: 4 });
  h.message(fit(44));
  expect(h.view.fit).toBeNull();
  expect(h.resizes()).toEqual(['resize:40x20']);
  h.emit(waiting);
  h.emit(live);
  expect(h.resizes()).toEqual(['resize:40x20']);
  h.message({ ...fit(40), request: 2 });
  expect(h.resizes()).toEqual(['resize:40x20']);
  h.message({ ...fit(40), request: 3 });
  expect(h.resizes()).toEqual(['resize:40x20', 'resize:40x20']);
});

it('revokes an attachment before closing and never forwards an old screen fit on refocus', () => {
  const h = start();
  h.message(ready);
  h.message(fit(40));
  const beforeBlur = h.view;
  const oldEvent = h.handles.mock.calls[0][2];
  h.onClose.mockImplementation((cb) => cb({ kind: 'output', b64: 'b2xk' }));
  const beforeClose = webview.injected.length;
  act(() => router.push('/other'));
  act(() => receive(beforeBlur.onMessage, fit(41)));
  expect(webview.injected).toHaveLength(beforeClose);
  expect(h.resizes()).toEqual([]);
  act(() => router.back());
  expect(h.view.pageKey).not.toBe(beforeBlur.pageKey);
  expect(h.handles).toHaveBeenCalledTimes(2);
  act(() => {
    oldEvent({ kind: 'size', cols: 111, rows: 31 });
    oldEvent({ kind: 'exit', code: 4 });
    oldEvent(live);
    receive(beforeBlur.onMessage, ready);
    receive(beforeBlur.onMessage, fit(42));
  });
  expect(h.view.size).toBeNull();
  expect(h.view.exitCode).toBeNull();
  expect(h.view.state.kind).toBe('waiting');
  h.message(ready);
  h.emit(live);
  expect(h.resizes()).toEqual([]);
  h.message(fit(40));
  expect(h.resizes()).toEqual(['resize:40x20']);
});

it.each(['onLoadStart', 'onContentProcessDidTerminate', 'onRenderProcessGone'])(
  'replaces a document on %s and delivers only new-handle replay once that document is ready',
  (event) => {
    const h = start();
    const load = () => act(() => (webview.props?.onLoadStart as () => void)());
    h.message(ready);
    load();
    expect(h.handles).toHaveBeenCalledTimes(1);
    h.emit(live);
    h.message(fit(40));
    h.message({ t: 'modes', appCursor: true });
    act(() => h.view.pressKey('up'));
    expect(h.input()).toEqual(['input:\x1bOA']);
    const beforeReload = h.view;
    webview.injected = [];
    act(() => (webview.props?.[event] as () => void)());
    expect(h.view.pageKey).not.toBe(beforeReload.pageKey);
    expect(h.handles).toHaveBeenCalledTimes(2);
    load();
    expect(h.handles).toHaveBeenCalledTimes(2);
    act(() => {
      h.handles.mock.calls[0][2]({ kind: 'output', b64: 'b2xk' });
      beforeReload.onPageProcessLost();
      beforeReload.onPageLoadStart();
      receive(beforeReload.onMessage, ready);
      receive(beforeReload.onMessage, fit(41));
      receive(beforeReload.onMessage, { t: 'modes', appCursor: true });
      receive(beforeReload.onMessage, { t: 'tap' });
    });
    h.emit({ kind: 'size', cols: 100, rows: 30 });
    h.emit(live);
    h.emit({ kind: 'output', b64: 'bmV3' });
    h.message(fit(42));
    expect(h.tap).not.toHaveBeenCalled();
    expect(h.handles).toHaveBeenCalledTimes(2);
    expect(webview.injected).toEqual([]);
    expect(h.resizes()).toEqual(['resize:40x20']);
    act(() => h.view.pressKey('up'));
    expect(h.input()).toEqual(['input:\x1bOA']);
    h.message(ready);
    h.message(ready);
    expect(toPage().map(({ t }) => t)).toEqual(['theme', 'reset', 'size', 'out']);
    expect(toPage().slice(1)).toEqual([
      { t: 'reset' }, { t: 'size', cols: 100, rows: 30 }, { t: 'out', b64: 'bmV3' },
    ]);
    h.message({ t: 'modes', appCursor: false });
    act(() => h.view.pressKey('up'));
    expect(h.input()).toEqual(['input:\x1bOA', 'input:\x1b[A']);
    h.message(fit(40));
    expect(h.resizes()).toEqual(['resize:40x20', 'resize:40x20']);
  },
);

it('drops output queued for a document lost before ready', () => {
  const h = start();
  h.emit({ kind: 'size', cols: 80, rows: 24 });
  h.emit({ kind: 'output', b64: 'b2xk' });
  act(() => h.view.onPageProcessLost());
  h.emit({ kind: 'size', cols: 100, rows: 30 });
  h.emit({ kind: 'output', b64: 'bmV3' });
  h.message(ready);
  expect(toPage().slice(1)).toEqual([
    { t: 'reset' }, { t: 'size', cols: 100, rows: 30 }, { t: 'out', b64: 'bmV3' },
  ]);
});
