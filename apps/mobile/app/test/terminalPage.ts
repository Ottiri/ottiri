// The terminal page (src/terminal/page/page.js) around a fake xterm, in jsdom.
/* eslint-disable @typescript-eslint/no-require-imports */
export const page = require('../src/terminal/page/page.js');

export type Msg = Record<string, unknown>;
export type Handler = (...args: unknown[]) => boolean;

// --- A fake xterm -------------------------------------------------------------------------

export class FakeTerminal {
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

export interface Setup {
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
export function gridClip(vp: { width: number; height: number }) {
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
export function setup(): Setup {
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
export const b64 = (s: string) => Buffer.from(s, 'binary').toString('base64');
export const data = (posted: Msg[]) => posted.filter((m) => m.t === 'data');
