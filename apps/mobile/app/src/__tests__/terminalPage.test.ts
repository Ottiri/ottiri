/** @jest-environment jsdom */
// The terminal page (src/terminal/page/page.js): first against a fake xterm that records
// what the page asks of it, then against the real @xterm/xterm. The page is display only:
// nothing (typed, pasted, composed, or made by xterm itself) ever leaves it as input.

/* eslint-disable @typescript-eslint/no-require-imports */
const page = require('../terminal/page/page.js');

type Msg = Record<string, unknown>;
type Handler = (...args: unknown[]) => boolean;

// --- A fake xterm -------------------------------------------------------------------------

class FakeTerminal {
  static last: FakeTerminal;
  options: Record<string, unknown>;
  cols = 80;
  rows = 24;
  modes = { applicationCursorKeysMode: false };
  buffer = {
    active: { type: 'normal', cursorX: 0, cursorY: 0, viewportY: 0, baseY: 0 },
    onBufferChange() {},
  };
  selected = false;
  hasSelection() { return this.selected; }
  onSelectionChange() {}
  onScroll() {}
  onRender() {}
  csi: { id: Record<string, string>; cb: Handler }[] = [];
  dcs: { id: Record<string, string>; cb: Handler }[] = [];
  osc: { id: number; cb: Handler }[] = [];
  writes: Uint8Array[] = [];
  resizes: [number, number][] = [];
  calls: string[] = [];
  textarea: HTMLTextAreaElement | undefined;
  dataCb: ((s: string) => void) | undefined;
  parser = {
    registerCsiHandler: (id: Record<string, string>, cb: Handler) => this.csi.push({ id, cb }),
    registerDcsHandler: (id: Record<string, string>, cb: Handler) => this.dcs.push({ id, cb }),
    registerOscHandler: (id: number, cb: Handler) => this.osc.push({ id, cb }),
  };

  constructor(options: Record<string, unknown>) {
    this.options = { ...options };
    FakeTerminal.last = this;
  }
  loadAddon() {}
  open(el: HTMLElement) {
    this.textarea = document.createElement('textarea');
    el.appendChild(this.textarea);
  }
  onData(cb: (s: string) => void) {
    this.dataCb = cb;
  }
  onBinary() {}
  write(data: Uint8Array | string, cb?: () => void) {
    if (typeof data !== 'string') this.writes.push(data);
    cb?.();
  }
  resize(c: number, r: number) {
    this.cols = c;
    this.rows = r;
    this.resizes.push([c, r]);
  }
  reset() {
    this.calls.push('reset');
  }
  focus() {
    this.calls.push('focus');
  }
  blur() {
    this.calls.push('blur');
  }
  csiFor(id: Record<string, string>): Handler[] {
    const key = (o: Record<string, string>) =>
      `${o.prefix ?? ''}|${o.intermediates ?? ''}|${o.final}`;
    return this.csi.filter((h) => key(h.id) === key(id)).map((h) => h.cb);
  }
}

interface Setup {
  posted: Msg[];
  page: {
    recv(s: string): void;
  };
  term: FakeTerminal;
  wrap: HTMLElement;
  host: HTMLElement;
  paint(): void;
  resize(): void;
  observeResize(): void;
  vp: { width: number; height: number };
}

// jsdom does not do layout. Model the outer overflow and its native clamping;
// xterm's scrollback is modeled independently by the xterm test itself.
function gridClip(vp: { width: number; height: number }) {
  const wrap = document.createElement('div');
  const host = document.createElement('div');
  const grid = document.createElement('div');
  grid.appendChild(host);
  wrap.appendChild(grid);
  document.body.appendChild(wrap);
  const axis = (dim: 'width' | 'height', name: 'Width' | 'Height', pos: 'Top' | 'Left') => {
    let offset = 0;
    const extent = () => grid.style[dim].endsWith('px')
      ? parseFloat(grid.style[dim])
      : vp[dim];
    const clamp = (v: number) => Math.max(0, Math.min(v, extent() - vp[dim]));
    Object.defineProperties(wrap, {
      [`client${name}`]: { get: () => vp[dim] },
      [`scroll${name}`]: { get: extent },
      [`scroll${pos}`]: { get: () => (offset = clamp(offset)), set: (v: number) => { offset = clamp(v); } },
    });
  };
  axis('width', 'Width', 'Left');
  axis('height', 'Height', 'Top');
  return { wrap, host };
}
function setup(): Setup {
  // 40 x 20 cells of 8 x 16 px fit, beside the 14 px scrollbar.
  const vp = { width: 40 * 8 + 14, height: 20 * 16 };
  const { wrap, host } = gridClip(vp);
  const posted: Msg[] = [];
  const frame: FrameRequestCallback[] = [];
  const events = new EventTarget();
  let onObservedResize: ResizeObserverCallback;
  class ResizeObserver {
    constructor(cb: ResizeObserverCallback) { onObservedResize = cb; }
    observe() {}
  }
  const p = page.createPage({
    Terminal: FakeTerminal,
    wrap,
    host,
    window: {
      requestAnimationFrame: (cb: FrameRequestCallback) => frame.push(cb),
      addEventListener: events.addEventListener.bind(events),
      ResizeObserver,
    },
    post: (m: Msg) => posted.push(m),
    viewport: () => vp,
    cell: (t: FakeTerminal) => {
      const f = (t.options.fontSize as number) / page.BASE;
      return { width: 8 * f, height: 16 * f };
    },
  });
  return {
    posted, page: p, term: FakeTerminal.last, vp, wrap, host,
    paint: () => frame.splice(0).forEach((cb) => cb(0)),
    resize: () => events.dispatchEvent(new Event('resize')),
    observeResize: () => onObservedResize([], {} as globalThis.ResizeObserver),
  };
}
const b64 = (s: string) => Buffer.from(s, 'binary').toString('base64');
const data = (posted: Msg[]) => posted.filter((m) => m.t === 'data');

describe('page with a fake xterm', () => {
  afterEach(() => {
    jest.useRealTimers();
    document.body.innerHTML = '';
  });

  test('creates a display-only xterm with a scrollback, no links and no keyboard', () => {
    const { term } = setup();
    expect(term.options.disableStdin).toBe(true);
    expect(term.dataCb).toBeUndefined();
    expect(term.options.scrollback).toBe(5000);
    expect(term.options.fontSize).toBe(13);
    const lh = term.options.linkHandler as {
      activate: unknown;
      allowNonHttpProtocols: boolean;
    };
    expect(typeof lh.activate).toBe('function');
    expect(lh.allowNonHttpProtocols).toBe(false);
    const ta = term.textarea!;
    expect(ta.getAttribute('autocorrect')).toBe('off');
    expect(ta.getAttribute('autocapitalize')).toBe('off');
    expect(ta.getAttribute('autocomplete')).toBe('off');
    expect(ta.getAttribute('spellcheck')).toBe('false');
    expect(ta.disabled).toBe(true);
    expect(ta.hasAttribute('readonly')).toBe(true);
    expect(ta.getAttribute('inputmode')).toBe('none');
  });

  test('swallows every query and report request', () => {
    const { term } = setup();
    const ids: Record<string, string>[] = [
      { final: 'n' },
      { prefix: '?', final: 'n' },
      { final: 'c' },
      { prefix: '>', final: 'c' },
      { prefix: '=', final: 'c' },
      { intermediates: '$', final: 'p' },
      { prefix: '?', intermediates: '$', final: 'p' },
      { final: 't' },
      { prefix: '>', final: 'q' },
    ];
    for (const id of ids) {
      const hs = term.csiFor(id);
      expect(hs).toHaveLength(1);
      expect(hs[0]([6])).toBe(true);
    }
    expect(term.dcs).toHaveLength(1);
    expect(term.dcs[0].id).toEqual({ intermediates: '$', final: 'q' });
    expect(term.dcs[0].cb('m', [])).toBe(true);
    for (const n of [8, 10, 11, 12]) {
      const h = term.osc.find((o) => o.id === n);
      expect(h?.cb('?')).toBe(true);
    }
    const osc4 = term.osc.find((o) => o.id === 4)!;
    expect(osc4.cb('1;?')).toBe(true);
    expect(osc4.cb('1;rgb:00/00/00')).toBe(false);
  });

  test('swallows focus and mouse modes but keeps the others', () => {
    const { term } = setup();
    const [set] = term.csiFor({ prefix: '?', final: 'h' });
    const [reset] = term.csiFor({ prefix: '?', final: 'l' });
    // Only other modes: xterm's own handler runs.
    expect(set([1, 25])).toBe(false);
    expect(reset([1049])).toBe(false);
    // Only blocked modes: swallowed, nothing re-issued.
    const written: string[] = [];
    term.write = ((d: string | Uint8Array) => {
      if (typeof d === 'string') written.push(d);
    }) as never;
    for (const m of [9, 1000, 1001, 1002, 1003, 1004, 1005, 1006, 1015, 1016]) {
      expect(set([m])).toBe(true);
      expect(reset([m])).toBe(true);
    }
    expect(written).toEqual([]);
    // Mixed: swallowed, the rest re-issued (the fake has no internal mode handler).
    expect(set([1004, 1000, 1006, 25, 1])).toBe(true);
    expect(reset([1000, 2004])).toBe(true);
    expect(written).toEqual(['\x1b[?25;1h', '\x1b[?2004l']);
  });

  test('posts ready, the fit and the modes on load', () => {
    const { posted } = setup();
    expect(posted).toEqual([
      { t: 'ready' },
      { t: 'fit', cols: 40, rows: 20 },
      { t: 'modes', appCursor: false },
      { t: 'history', older: false, newer: false, alternate: false },
    ]);
  });

  test('posts a new fit when the viewport changes', () => {
    const { posted, vp, term, resize } = setup();
    vp.height = 10 * 16;
    resize();
    expect(posted.slice(-1)).toEqual([{ t: 'fit', cols: 40, rows: 10 }]);
    expect([term.cols, term.rows]).toEqual([40, 10]);
    const n = posted.length;
    resize();
    expect(posted).toHaveLength(n);
  });

  test('measure reposts the current base fit without resizing the Host grid; observer callbacks do not force it', () => {
    const { page: p, term, posted, vp, paint, resize, observeResize } = setup();
    p.recv(JSON.stringify({ t: 'size', cols: 120, rows: 45 }));
    p.recv(JSON.stringify({ t: 'display', fontSize: 19, fitWidth: true }));
    paint();
    const sizes = [...term.resizes];
    const proposal = { t: 'fit', cols: 40, rows: 20 };
    const fits = () => posted.filter((m) => m.t === 'fit');
    expect(fits()).toEqual([proposal]);
    p.recv('{"t":"measure","request":1}');
    resize();
    observeResize();
    expect(fits()).toEqual([proposal, { ...proposal, request: 1 }]);
    vp.height = 0;
    p.recv('{"t":"measure","request":2}');
    vp.height = 10 * 16;
    observeResize();
    expect(fits()).toEqual([proposal, { ...proposal, request: 1 }, { t: 'fit', cols: 40, rows: 10, request: 2 }]);
    expect(term.resizes).toEqual(sizes);
  });

  test('readable and Fit width including tiny overview do not change the Host grid or fit proposal', () => {
    const { page: p, term, wrap, host, posted, paint, resize } = setup();
    p.recv(JSON.stringify({ t: 'size', cols: 60, rows: 35 }));
    paint();
    expect([term.cols, term.rows, term.options.fontSize]).toEqual([60, 35, 13]);
    expect([host.style.width, host.style.height]).toEqual(['494px', '560px']);
    expect(wrap.scrollHeight - wrap.clientHeight).toBe(240);
    expect(wrap.scrollWidth - wrap.clientWidth).toBe(160);
    wrap.scrollLeft = 80;
    wrap.scrollTop = 64;
    wrap.dispatchEvent(new Event('scroll'));
    const sizes = [...term.resizes];
    const before = posted.filter((m) => m.t !== 'history');
    const display = (fontSize: number, fitWidth: boolean) => {
      p.recv(JSON.stringify({ t: 'display', fontSize, fitWidth }));
      paint();
    };
    display(19, false);
    expect(term.options.fontSize).toBe(19);
    expect(wrap.scrollLeft).toBeCloseTo(80 * 19 / 13);
    expect(wrap.scrollTop).toBeCloseTo(64 * 19 / 13);
    display(16, true);
    expect(term.options.fontSize).toBe(16);
    expect(host.style.width).toBe('605px');
    expect(wrap.scrollLeft).toBe(0);
    expect(wrap.scrollTop).toBeCloseTo(64 * 16 / 13 * wrap.clientWidth / 605);
    resize(); // Same viewport: a layout/resize observer must not leak the view font into fit.
    expect(term.resizes).toEqual(sizes);
    expect(posted.filter((m) => m.t !== 'history')).toEqual(before);

    p.recv(JSON.stringify({ t: 'size', cols: 200, rows: 35 }));
    paint();
    expect(term.options.fontSize).toBe(16);
    expect(host.style.width).toBe('1983px');
    expect(host.style.transform).toBe(`scale(${wrap.clientWidth / 1983})`);
    expect(host.parentElement?.style.width).toBe('100%');
    expect(wrap.scrollWidth).toBeCloseTo(wrap.clientWidth);
    display(13, false);
    expect(term.options.fontSize).toBe(13);
    expect(host.style.transform).toBe('');
    expect(wrap.scrollWidth).toBeGreaterThan(wrap.clientWidth);
    expect([term.cols, term.rows]).toEqual([200, 35]);
  });

  test('display magnifies a Host grid equal to fit without proposing or resizing it', () => {
    const { page: p, term, host, posted, paint, resize, vp } = setup();
    p.recv(JSON.stringify({ t: 'size', cols: 40, rows: 20 }));
    p.recv(JSON.stringify({ t: 'display', fontSize: 19, fitWidth: false }));
    paint();
    expect([term.cols, term.rows]).toEqual([40, 20]);
    expect(term.resizes).toEqual([[40, 20]]);
    expect(host.style.width).toBe('482px');
    expect(host.style.height).toBe('468px');
    expect(posted.filter((m) => m.t === 'fit')).toEqual([{ t: 'fit', cols: 40, rows: 20 }]);
    vp.height = 10 * 16;
    resize();
    paint();
    expect(posted.slice(-1)).toEqual([{ t: 'fit', cols: 40, rows: 10 }]);
    expect(term.resizes).toEqual([[40, 20]]);
  });

  test('touch only posts a genuine tap, not a pan, pinch, cancellation or selection', () => {
    const { page: p, wrap, posted, term, paint } = setup();
    p.recv(JSON.stringify({ t: 'size', cols: 60, rows: 35 }));
    paint();
    const finger = (identifier = 1, clientX = 10, clientY = 10) => ({ identifier, clientX, clientY });
    const touch = (type: string, touches: ReturnType<typeof finger>[], changedTouches = touches) =>
      wrap.dispatchEvent(Object.assign(new Event(type, { bubbles: true, cancelable: true }), { touches, changedTouches }));
    const start = () => expect(touch('touchstart', [finger()])).toBe(true);
    const end = (which = finger(1, 12, 11)) => touch('touchend', [], [which]);
    start();
    expect(end()).toBe(false); // Suppress the synthetic click after a native focus request.
    start();
    expect(end(finger(1, 10, 200))).toBe(true);
    start();
    expect(touch('touchmove', [finger(1, 100, 10)])).toBe(true);
    touch('touchmove', [finger()]);
    end();
    start();
    touch('touchstart', [finger(), finger(2)]);
    touch('touchend', [finger()], [finger(2)]);
    end();
    start();
    end(finger(2));
    start();
    touch('touchcancel', [], [finger()]);
    end();
    start();
    wrap.scrollLeft = 20;
    wrap.dispatchEvent(new Event('scroll'));
    end();
    start();
    wrap.scrollTop = 16; // WebView has moved but the scroll event has not arrived.
    end();
    start();
    term.selected = true;
    end();
    expect(posted.filter((m) => m.t === 'tap')).toEqual([{ t: 'tap' }]);
    expect(data(posted)).toEqual([]);
  });

  test('a tap on the link of an Artifact names it, also when the link is broken over rows', () => {
    const { page: p, wrap, posted, term, paint } = setup();
    p.recv(JSON.stringify({ t: 'size', cols: 40, rows: 20 }));
    paint();
    const id = '0b5a1c1e-1234-4abc-8def-00000000000f';
    const rows = ['│ Here: ottiri://artifact/0b5a1c1e-1234 │', '│ -4abc-8def-00000000000f and more       │', '  https://example.com/', '  https://ottiri.com/artifact/0b5a1c1e-1234', '-4abc-8def-00000000000f', `  https://localhost/a/${id}`];
    Object.assign(term.buffer.active, {
      getLine: (y: number) => rows[y] && { length: rows[y].length, getCell: (x: number) => ({ getChars: () => rows[y][x] }) },
    });
    const cell = 8;
    const tap = (col: number, row: number) => {
      const finger = { identifier: 1, clientX: (col + 0.5) * cell, clientY: (row + 0.5) * 16 };
      const touch = (type: string, touches: unknown[]) => wrap.dispatchEvent(
        Object.assign(new Event(type, { bubbles: true, cancelable: true }), { touches, changedTouches: [finger] }));
      touch('touchstart', [finger]);
      touch('touchend', []);
      return posted[posted.length - 1];
    };
    expect(tap(12, 0)).toEqual({ t: 'artifact', id });
    expect(tap(4, 1)).toEqual({ t: 'artifact', id });
    expect(tap(3, 0)).toEqual({ t: 'tap' });
    expect(tap(30, 1)).toEqual({ t: 'tap' });
    expect(tap(8, 2)).toEqual({ t: 'tap' });
    expect(tap(3, 3)).toEqual({ t: 'artifact', id });
    expect(tap(3, 4)).toEqual({ t: 'artifact', id });
    expect(tap(3, 5)).toEqual({ t: 'artifact', id, guess: true });
  });

  test('pins the parsed live cursor row, not the bottom of a tall blank grid', () => {
    const { page: p, term, wrap, paint } = setup();
    p.recv(JSON.stringify({ t: 'size', cols: 80, rows: 42 }));
    paint();
    const cursor = (row: number) => {
      term.buffer.active.cursorY = row;
      p.recv(JSON.stringify({ t: 'out', b64: b64('output') }));
      paint();
    };
    const cursorVisible = () => {
      const top = term.buffer.active.cursorY * 16;
      expect(top).toBeGreaterThanOrEqual(wrap.scrollTop);
      expect(top + 16).toBeLessThanOrEqual(wrap.scrollTop + wrap.clientHeight);
    };
    cursor(32);
    cursorVisible();
    expect(wrap.scrollTop).toBe(208);
    wrap.scrollLeft = 160;
    wrap.dispatchEvent(new Event('scroll'));
    cursor(2);
    cursorVisible();
    expect(wrap.scrollTop).toBe(32);
    expect(wrap.scrollLeft).toBe(160);
    wrap.scrollTop = 120;
    wrap.dispatchEvent(new Event('scroll'));
    cursor(0);
    expect(wrap.scrollTop).toBe(120);
    p.recv(JSON.stringify({ t: 'history', action: 'live' }));
    paint();
    cursorVisible();
    expect([wrap.scrollLeft, wrap.scrollTop]).toEqual([0, 0]);
    wrap.scrollLeft = 160;
    wrap.scrollTop = 144;
    wrap.dispatchEvent(new Event('scroll'));
    p.recv(JSON.stringify({ t: 'reset' }));
    cursor(37);
    cursorVisible();
    expect(wrap.scrollLeft).toBe(0);
  });

  test('out decodes base64 and writes the bytes in order', () => {
    const { page: p, term } = setup();
    p.recv(JSON.stringify({ t: 'out', b64: b64('hello ') }));
    p.recv(JSON.stringify({ t: 'out', b64: b64('\x00\xff\x1b[1m') }));
    p.recv(JSON.stringify({ t: 'out', b64: '' }));
    expect(term.writes.map((w) => Buffer.from(w).toString('binary'))).toEqual([
      'hello ',
      '\x00\xff\x1b[1m',
      '',
    ]);
  });

  test('posts modes when application cursor mode changes', () => {
    const { page: p, term, posted } = setup();
    const modes = () => posted.filter((m) => m.t === 'modes');
    p.recv(JSON.stringify({ t: 'out', b64: b64('x') }));
    expect(modes()).toEqual([{ t: 'modes', appCursor: false }]);
    term.modes.applicationCursorKeysMode = true;
    p.recv(JSON.stringify({ t: 'out', b64: b64('\x1b[?1h') }));
    p.recv(JSON.stringify({ t: 'out', b64: b64('y') }));
    term.modes.applicationCursorKeysMode = false;
    p.recv(JSON.stringify({ t: 'reset' }));
    expect(modes()).toEqual([
      { t: 'modes', appCursor: false },
      { t: 'modes', appCursor: true },
      { t: 'modes', appCursor: false },
    ]);
  });

  test('reset reaches xterm; focus and stdin do not exist', () => {
    const { page: p, term } = setup();
    p.recv('{"t":"reset"}');
    p.recv('{"t":"focus"}');
    p.recv('{"t":"blur"}');
    p.recv('{"t":"stdin","on":true}');
    expect(term.calls).toEqual(['reset']);
    expect(term.options.disableStdin).toBe(true);
  });

  test('ignores unknown and malformed messages', () => {
    const { page: p, term, posted } = setup();
    const n = posted.length;
    for (const raw of [
      'not json',
      'null',
      '[]',
      '42',
      '{"t":"nope"}',
      '{"t":"out","b64":"%%%%"}',
      '{"t":"out","b64":"abc"}',
      '{"t":"out","b64":7}',
      '{"t":"size","cols":0,"rows":10}',
      '{"t":"size","cols":10.5,"rows":10}',
      '{"t":"size","cols":"10","rows":10}',
      '{"t":"stdin","on":"yes"}',
      '{"t":"display","fontSize":14,"fitWidth":false}',
      '{"t":"display","fontSize":"16","fitWidth":false}',
      '{"t":"display","fontSize":19,"fitWidth":1}',
      '{"t":"display","fontSize":19}',
      '{"t":"history","action":"pageUp"}',
      '{"t":"typing","active":"true"}',
      '{"t":"typing"}',
    ]) {
      expect(() => p.recv(raw)).not.toThrow();
    }
    expect(() => p.recv(undefined as unknown as string)).not.toThrow();
    expect(term.writes).toEqual([]);
    expect(term.resizes).toHaveLength(1);
    expect(term.options.fontSize).toBe(13);
    expect(term.options.disableStdin).toBe(true);
    expect(posted).toHaveLength(n);
  });
});

describe('page with the real xterm: never any input', () => {
  beforeAll(() => {
    // jsdom has no matchMedia, canvas or ResizeObserver; xterm's DOM renderer needs little.
    window.matchMedia = ((q: string) => ({
      matches: false,
      media: q,
      onchange: null,
      addListener() {},
      removeListener() {},
      addEventListener() {},
      removeEventListener() {},
      dispatchEvent: () => false,
    })) as unknown as typeof window.matchMedia;
    HTMLCanvasElement.prototype.getContext = (() => null) as never;
    const width = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetWidth')!.get!;
    const height = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetHeight')!.get!;
    jest.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockImplementation(function (this: HTMLElement) {
      if (!this.classList.contains('xterm-char-measure-element')) return width.call(this);
      return Math.round(32 * 8 * parseFloat(this.style.fontSize) / 13);
    });
    jest.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockImplementation(function (this: HTMLElement) {
      if (!this.classList.contains('xterm-char-measure-element')) return height.call(this);
      return Math.round(16 * parseFloat(this.style.fontSize) / 13);
    });
  });
  afterEach(() => {
    document.body.innerHTML = '';
  });

  afterAll(() => jest.restoreAllMocks());

  function real() {
    const { Terminal } = require('@xterm/xterm');
    const { FitAddon } = require('@xterm/addon-fit');
    const vp = { width: 40 * 8 + 14, height: 20 * 16 };
    const { wrap, host } = gridClip(vp);
    const posted: Msg[] = [];
    const p = page.createPage({
      Terminal,
      FitAddon,
      wrap,
      host,
      window: { requestAnimationFrame: window.requestAnimationFrame.bind(window) },
      viewport: () => vp,
      post: (m: Msg) => posted.push(m),
    });
    const term = p.term as import('@xterm/xterm').Terminal & { textarea: HTMLTextAreaElement; element: HTMLElement };
    const recv = (m: Msg) => p.recv(JSON.stringify(m));
    const out = (s: string) => new Promise<void>((r) => {
      recv({ t: 'out', b64: b64(s) });
      term.write('', r);
    });
    const resize = (height: number) => {
      vp.height = height;
      p.refit();
    };
    return { p, term, posted, out, recv, wrap, resize };
  }
  const paint = () => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
  const numbered = (start: number, n: number) => Array.from({ length: n }, (_, i) => `row ${start + i}`).join('\r\n');

  const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

  const QUERIES = [
    '\x1bP$qm\x1b\\',
    '\x1bP$q"p\x1b\\',
    '\x1b[5n',
    '\x1b[6n',
    '\x1b[?6n',
    '\x1b[c',
    '\x1b[0c',
    '\x1b[>c',
    '\x1b[=c',
    '\x1b[?1$p',
    '\x1b[4$p',
    '\x1b]10;?\x07',
    '\x1b]11;?\x1b\\',
    '\x1b]12;?\x07',
    '\x1b]4;1;?\x07',
    '\x1b[18t',
    '\x1b[14t',
    '\x1b[16t',
    '\x1b[>q',
  ];

  test('no reply, report, key, wheel or focus is ever posted', async () => {
    const { term, posted, out } = real();
    for (const q of QUERIES) await out(q);

    await out('\x1b[?1004;1000;1006h');
    expect(term.modes.mouseTrackingMode).toBe('none');
    expect(term.modes.sendFocusMode).toBe(false);
    term.focus();
    term.blur();
    term.textarea.dispatchEvent(new FocusEvent('focus'));
    term.textarea.dispatchEvent(new FocusEvent('blur'));
    for (const type of ['mousedown', 'mouseup', 'click', 'wheel']) {
      term.element.dispatchEvent(
        new MouseEvent(type, {
          bubbles: true,
          clientX: 5,
          clientY: 5,
          button: 0,
        }),
      );
    }
    // On the alternate screen (no mouse tracking) xterm turns the wheel into
    // arrow keys, here right after a modifier keydown.
    await out('\x1b[?1049h');
    term.textarea.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Shift', keyCode: 16, shiftKey: true, bubbles: true }),
    );
    for (let i = 0; i < 3; i++) {
      term.element.dispatchEvent(
        new WheelEvent('wheel', { bubbles: true, cancelable: true, deltaY: 100, deltaMode: 0 }),
      );
    }
    // Typed keys, a composition and a paste: none goes out.
    term.textarea.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'a', keyCode: 65, bubbles: true }),
    );
    term.textarea.dispatchEvent(new KeyboardEvent('keypress', { key: 'a', charCode: 97, bubbles: true }));
    const ta = term.textarea;
    ta.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
    ta.value = 'ü';
    ta.dispatchEvent(new CompositionEvent('compositionend', { data: 'ü', bubbles: true }));
    const paste = new Event('paste', { bubbles: true }) as Event & { clipboardData: unknown };
    paste.clipboardData = { getData: () => 'pasted' };
    ta.dispatchEvent(paste);
    await wait(50);
    expect(data(posted)).toEqual([]);

    // Application cursor mode still applies, alone and mixed with a swallowed mode.
    await out('\x1b[?1049l\x1b[?1h');
    expect(term.modes.applicationCursorKeysMode).toBe(true);
    await out('\x1b[?1l');
    expect(term.modes.applicationCursorKeysMode).toBe(false);
    await out('\x1b[?1004;1h');
    expect(term.modes.applicationCursorKeysMode).toBe(true);
    expect(term.modes.sendFocusMode).toBe(false);
    await out('\x1b[?1000;1l');
    expect(term.modes.applicationCursorKeysMode).toBe(false);
    expect(data(posted)).toEqual([]);
  });

  test('even data xterm marks as user input is never posted', () => {
    const { p, posted } = real();
    const core = (
      p.term as {
        _core: {
          coreService: { triggerDataEvent(s: string, user?: boolean): void };
        };
      }
    )._core;
    core.coreService.triggerDataEvent('\x1b[I');
    core.coreService.triggerDataEvent('z', true);
    expect(data(posted)).toEqual([]);
    expect(posted.every((m) => ['ready', 'fit', 'modes', 'history'].includes(m.t as string))).toBe(true);
  });

  test('pages through a tall grid before entering scrollback, then follows again at Live', async () => {
    const { term, wrap, out, posted, recv } = real();
    const active = term.buffer.active;
    const visibleTop = () => active.viewportY + Math.round(wrap.scrollTop / 16);
    const firstLine = () => active.getLine(visibleTop())?.translateToString(true);
    const historyState = () => posted.filter((m) => m.t === 'history').slice(-1)[0];
    const history = async (action: string) => {
      recv({ t: 'history', action });
      await paint();
    };
    recv({ t: 'size', cols: 80, rows: 45 });
    await out(numbered(0, 45));
    await paint();
    expect(active.baseY).toBe(0);
    expect(visibleTop()).toBe(25);
    expect(firstLine()).toBe('row 25');
    expect(historyState()).toEqual({ t: 'history', older: true, newer: false, alternate: false });
    await history('older');
    expect(visibleTop()).toBe(6);
    expect(firstLine()).toBe('row 6');
    expect(historyState()).toEqual({ t: 'history', older: true, newer: true, alternate: false });
    await history('newer');
    expect(visibleTop()).toBe(25);
    await history('older');
    await out('\r\nrow 45');
    await paint();
    expect(firstLine()).toBe('row 6'); // Now xterm has scrollback; don't jump forward.
    await history('older');
    expect(firstLine()).toBe('row 0');
    await history('newer');
    expect(firstLine()).toBe('row 19');
    await history('newer');
    expect(active.viewportY).toBe(active.baseY);
    expect(firstLine()).toBe('row 26');
    wrap.scrollTop = 3 * 16;
    wrap.scrollLeft = 160;
    wrap.dispatchEvent(new Event('scroll'));
    await paint();
    expect(historyState().newer).toBe(true);
    await history('live');
    expect(wrap.scrollLeft).toBe(0);
    expect(firstLine()).toBe('row 26');
    expect([term.cols, term.rows]).toEqual([80, 45]);
    expect(posted.filter((m) => m.t === 'fit')).toEqual([{ t: 'fit', cols: 40, rows: 20 }]);
    expect(data(posted)).toEqual([]);
  });

  test('real normal scrollback keeps the selected line through zoom and output, then clamps on trim', async () => {
    const { term, posted, out, recv } = real();
    const active = term.buffer.active;
    const firstLine = () => active.getLine(active.viewportY)?.translateToString(true);
    const history = async (action: string) => {
      recv({ t: 'history', action });
      await paint();
    };
    term.options.scrollback = 60;
    await out(numbered(0, 70));
    await paint();
    expect(active.baseY).toBe(50);
    expect(firstLine()).toBe('row 50');
    await history('older');
    expect(firstLine()).toBe('row 31');
    const historyCount = posted.filter((m) => m.t === 'history').length;
    recv({ t: 'display', fontSize: 19, fitWidth: false });
    expect(firstLine()).toBe('row 31');
    await history('older');
    expect(firstLine()).toBe('row 19');
    await out('\r\n' + numbered(70, 5));
    await paint();
    expect(firstLine()).toBe('row 19');
    expect(posted.filter((m) => m.t === 'history')).toHaveLength(historyCount);
    await history('older');
    await history('older');
    expect(firstLine()).toBe('row 0');
    await out('\r\n' + numbered(75, 35));
    await paint();
    expect(active.baseY).toBe(60);
    expect(active.viewportY).toBe(0);
    expect(firstLine()).toBe('row 30');
    await history('live');
    expect(active.viewportY).toBe(active.baseY);
    expect(firstLine()).toBe('row 90');
    expect(data(posted)).toEqual([]);
  });

  test('native focus returns normal history to live input without resizing the Host grid', async () => {
    const { term, posted, out, recv, wrap, resize } = real();
    recv({ t: 'size', cols: 80, rows: 30 });
    const resizeGrid = jest.spyOn(term, 'resize');
    await out(numbered(0, 60));
    await paint();
    recv({ t: 'history', action: 'older' });
    await paint();
    const b = term.buffer.active;
    const browsed = [b.viewportY, wrap.scrollTop];
    expect(b.viewportY).toBeLessThan(b.baseY);
    resize(12 * 16);
    await out('\r\n\x1b[80G>');
    await paint();
    expect([b.viewportY, wrap.scrollTop]).toEqual(browsed);
    expect(wrap.scrollLeft).toBe(0);

    recv({ t: 'typing', active: true });
    await paint();
    expect(b.viewportY).toBe(b.baseY);
    expect(wrap.scrollTop + wrap.clientHeight).toBe(30 * 16);
    expect(wrap.scrollLeft).toBeLessThanOrEqual(79 * 8);
    expect(wrap.scrollLeft + wrap.clientWidth).toBeGreaterThanOrEqual(80 * 8);
    expect(resizeGrid).not.toHaveBeenCalled();
    expect(data(posted)).toEqual([]);
  });

  test('alternate screen opens top-left, keeps pan local, and restores normal live on exit', async () => {
    const { term, wrap, out, posted, recv } = real();
    recv({ t: 'size', cols: 80, rows: 45 });
    await out(numbered(0, 80));
    await paint();
    recv({ t: 'history', action: 'older' });
    recv({ t: 'history', action: 'older' });
    await paint();
    expect(term.buffer.active.viewportY).toBeLessThan(term.buffer.active.baseY);
    wrap.scrollLeft = 160;
    wrap.scrollTop = 160;
    wrap.dispatchEvent(new Event('scroll'));
    await out('\x1b[?1049;1000h\x1b[Hheader\x1b[45;1Hfooter');
    await paint();
    expect(term.buffer.active.type).toBe('alternate');
    expect(term.buffer.active.getLine(0)?.translateToString(true)).toBe('header');
    expect([wrap.scrollLeft, wrap.scrollTop]).toEqual([0, 0]);
    const alternate = { t: 'history', older: false, newer: false, alternate: true };
    expect(posted.slice(-1)).toEqual([alternate]);
    wrap.scrollLeft = wrap.scrollWidth;
    wrap.scrollTop = wrap.scrollHeight;
    wrap.dispatchEvent(new Event('scroll'));
    expect(term.buffer.active.getLine(44)?.translateToString(true)).toBe('footer');
    expect(wrap.scrollTop + wrap.clientHeight).toBe(45 * 16);
    const pan = [wrap.scrollLeft, wrap.scrollTop];
    for (const action of ['older', 'newer', 'live']) recv({ t: 'history', action });
    await out('\x1b[44;1Hmore');
    await paint();
    expect([wrap.scrollLeft, wrap.scrollTop]).toEqual(pan);
    expect(posted.filter((m) => m.alternate === true)).toEqual([alternate]);
    await out('\x1b[?1049l');
    await paint();
    expect(term.buffer.active.type).toBe('normal');
    expect(term.buffer.active.viewportY).toBe(term.buffer.active.baseY);
    expect([wrap.scrollLeft, wrap.scrollTop]).toEqual([0, 25 * 16]);
    recv({ t: 'reset' });
    await out('\x1b[4;1Hprompt');
    await paint();
    expect([wrap.scrollLeft, wrap.scrollTop]).toEqual([0, 0]);
    expect(data(posted)).toEqual([]);
    expect(posted.every((m) => ['ready', 'fit', 'modes', 'history'].includes(m.t as string))).toBe(true);
  });

  test('a shorter viewport follows the visible alternate cursor until height is restored', async () => {
    const { term, posted, out, recv, wrap, resize } = real();
    recv({ t: 'size', cols: 80, rows: 30 });
    const resizeGrid = jest.spyOn(term, 'resize');
    await out('\x1b[?1049h\x1b[30;1Hbottom prompt');
    await paint();
    expect(wrap.scrollTop).toBe(0);

    resize(10 * 16);
    await paint();
    expect(wrap.scrollTop + wrap.clientHeight).toBe(30 * 16);
    await out('\x1b[12;1Hhigher prompt');
    await paint();
    expect(wrap.scrollTop).toBe(11 * 16);
    resize(15 * 16);
    await out('\x1b[8;1Hupdated prompt');
    await paint();
    expect(wrap.scrollTop).toBe(7 * 16);

    resize(20 * 16);
    await paint();
    await out('\x1b[30;1Hbottom prompt');
    await paint();
    expect(wrap.scrollTop).toBe(7 * 16);
    expect(resizeGrid).not.toHaveBeenCalled();
    expect(data(posted)).toEqual([]);
  });

  test('native focus reveals the alternate bottom region with a hidden cursor, while manual pan wins', async () => {
    const { term, posted, out, recv, wrap, resize } = real();
    recv({ t: 'size', cols: 80, rows: 30 });
    const resizeGrid = jest.spyOn(term, 'resize');
    await out('\x1b[?1049h\x1b[29;1Hcomposer\x1b[H\x1b[?25l');
    await paint();
    expect(term.buffer.active.cursorY).toBe(0);
    expect(wrap.scrollTop).toBe(0);

    recv({ t: 'typing', active: true });
    await paint();
    expect(wrap.scrollTop + wrap.clientHeight).toBe(30 * 16);
    recv({ t: 'typing', active: false });
    await out('\x1b[?25h\x1b[1;80H');
    await paint();
    expect([wrap.scrollLeft, wrap.scrollTop]).toEqual([0, 10 * 16]);
    await out('\x1b[?25l');
    recv({ t: 'typing', active: true });
    recv({ t: 'display', fontSize: 19, fitWidth: false });
    resize(12 * 16);
    await paint();
    expect(wrap.scrollTop + wrap.clientHeight).toBe(wrap.scrollHeight);

    wrap.scrollTop = 64;
    wrap.scrollLeft = 80;
    wrap.dispatchEvent(new Event('scroll'));
    await out('\x1b[29;1Hupdated composer\x1b[H');
    resize(10 * 16);
    await paint();
    expect([wrap.scrollLeft, wrap.scrollTop]).toEqual([80, 64]);

    recv({ t: 'typing', active: true }); // An accepted insertion, already focused.
    await paint();
    expect(wrap.scrollTop + wrap.clientHeight).toBe(wrap.scrollHeight);
    expect(wrap.scrollLeft).toBe(80);

    await out('\x1b[?25h\x1b[29;80H');
    await paint();
    const rowWidth = parseFloat(term.element.querySelector<HTMLElement>('.xterm-rows > div')!.style.width);
    const cursorLeft = wrap.scrollLeft;
    expect(cursorLeft).toBeLessThanOrEqual(rowWidth * 79 / 80);
    expect(cursorLeft + wrap.clientWidth).toBeGreaterThanOrEqual(rowWidth);
    wrap.scrollLeft = 120;
    wrap.dispatchEvent(new Event('scroll'));
    await out('\x1b[28;80H');
    await paint();
    expect(wrap.scrollLeft).toBe(120);
    recv({ t: 'typing', active: true });
    await paint();
    expect(wrap.scrollLeft).toBe(cursorLeft);
    expect(resizeGrid).not.toHaveBeenCalled();
    expect(data(posted)).toEqual([]);
  });

  test('a mixed DECSET keeps alternate screen and bracketed paste in order', async () => {
    const { term, out } = real();
    const t = term as unknown as {
      buffer: { active: { type: string } };
      modes: { bracketedPasteMode: boolean };
    };
    await out('\x1b[?1049;1000;2004hX');
    expect(t.buffer.active.type).toBe('alternate');
    expect(t.modes.bracketedPasteMode).toBe(true);
    expect(term.modes.mouseTrackingMode).toBe('none');
  });
});

test('theme messages update chrome without resizing or emitting Terminal input', () => {
  const { page: p, term, posted } = setup();
  expect(term.options.minimumContrastRatio).toBe(4.5);
  const sizes = [...term.resizes];
  const before = [...posted];
  p.recv(JSON.stringify({ t: 'theme', background: '#F0EEE9', foreground: '#1A1917', cursor: '#A9461F' }));
  expect(term.options.theme).toEqual({ background: '#F0EEE9', foreground: '#1A1917', cursor: '#A9461F' });
  expect(term.resizes).toEqual(sizes);
  expect(posted).toEqual(before);
  p.recv(JSON.stringify({ t: 'theme', background: 'url(secret)', foreground: '#1A1917', cursor: '#A9461F' }));
  expect(term.options.theme).toEqual({ background: '#F0EEE9', foreground: '#1A1917', cursor: '#A9461F' });
});
