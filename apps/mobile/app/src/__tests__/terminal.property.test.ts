/** @jest-environment jsdom */
// The terminal page and its messages: any output, layout and touch.
import fc from 'fast-check';
import { b64, gridClip, page, setup, type Msg } from '../../test/terminalPage';
import { chunk, decodePageMsg, injection } from '../terminal/bridge';

/* eslint-disable @typescript-eslint/no-require-imports */

beforeEach(() => {
  // jsdom has no layout; xterm's DOM renderer needs little: a cell of 8 x 16 px at 13 px.
  window.matchMedia = ((media: string) => ({ matches: false, media, addListener() {}, removeListener() {}, addEventListener() {}, removeEventListener() {} })) as unknown as typeof window.matchMedia;
  HTMLCanvasElement.prototype.getContext = (() => null) as never;
  const measured = (el: HTMLElement, px: number) => (el.classList.contains('xterm-char-measure-element') ? Math.round((px * parseFloat(el.style.fontSize)) / 13) : 0);
  jest.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockImplementation(function (this: HTMLElement) { return measured(this, 32 * 8); });
  jest.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockImplementation(function (this: HTMLElement) { return measured(this, 16); });
});
afterEach(() => {
  jest.restoreAllMocks();
  document.body.innerHTML = '';
});

/** The page around the real xterm, with frames drawn when the test says so. */
function real() {
  const { Terminal } = require('@xterm/xterm') as typeof import('@xterm/xterm');
  const vp = { width: 40 * 8 + 14, height: 10 * 16 };
  const { wrap, host } = gridClip(vp);
  const posted: Msg[] = [];
  const frames: FrameRequestCallback[] = [];
  const p = page.createPage({
    Terminal,
    wrap,
    host,
    window: { requestAnimationFrame: (cb: FrameRequestCallback) => frames.push(cb) },
    viewport: () => vp,
    post: (m: Msg) => posted.push(m),
  });
  const term = p.term as import('@xterm/xterm').Terminal;
  return {
    term,
    posted,
    wrap,
    vp,
    recv: (m: Msg) => p.recv(JSON.stringify(m)),
    out: async (s: string) => {
      p.recv(JSON.stringify({ t: 'out', b64: b64(s) }));
      await new Promise<void>((r) => term.write('', r));
    },
    paint: () => {
      while (frames.length > 0) frames.splice(0).forEach((cb) => cb(0));
    },
    end: () => {
      term.dispose();
      wrap.remove();
    },
  };
}

const BLOCKED = [9, 1000, 1001, 1002, 1003, 1004, 1005, 1006, 1015, 1016];
const mode = fc.constantFrom(...BLOCKED, 1, 7, 25, 2004);
const output = fc.oneof(
  // Everything a program can ask a terminal.
  fc.constantFrom('\x1b[6n', '\x1b[5n', '\x1b[?6n', '\x1b[c', '\x1b[>c', '\x1b[=c', '\x1b[4$p', '\x1b[?2004$p', '\x1b[14t', '\x1b[18t', '\x1b[>q', '\x1bP$qm\x1b\\', '\x1b]10;?\x07', '\x1b]11;?\x07', '\x1b]12;?\x07', '\x1b]4;1;?\x07', '\x1b[I', 'text\r\n'),
  fc.tuple(fc.array(mode, { minLength: 1, maxLength: 4 }), fc.constantFrom('h', 'l')).map(([m, to]) => `\x1b[?${m.join(';')}${to}`),
);

describe('output', () => {
  // Bug: the terminal on the phone answered a program's questions as well as the computer's
  // own, so that a second answer was typed into the prompt; and with mouse reports on, a touch
  // was typed as characters.
  it('is never answered, and turns on no reports; other modes in the same sequence still count', async () => {
    await fc.assert(
      fc.asyncProperty(fc.array(output, { size: 'max', maxLength: 15 }), async (list) => {
        const { term, posted, out, end } = real();
        // Also with xterm's own guard off: it never comes to an answer.
        term.options.disableStdin = false;
        const answers: string[] = [];
        term.onData((s) => answers.push(s));
        term.onBinary((s) => answers.push(s));
        let paste = false;
        let cursorKeys = false;
        for (const s of list) {
          await out(s);
          const m = /^\x1b\[\?([\d;]+)([hl])$/.exec(s);
          m?.[1].split(';').forEach((n) => {
            if (n === '2004') paste = m[2] === 'h';
            if (n === '1') cursorKeys = m[2] === 'h';
          });
          expect(term.modes).toMatchObject({ mouseTrackingMode: 'none', sendFocusMode: false, bracketedPasteMode: paste, applicationCursorKeysMode: cursorKeys });
        }
        expect(answers).toEqual([]);
        expect(posted.filter((m) => m.t === 'modes').pop()).toEqual({ t: 'modes', appCursor: cursorKeys });
        expect(posted.every((m) => ['ready', 'fit', 'modes', 'history'].includes(m.t as string))).toBe(true);
        end();
      }),
      { numRuns: 15 },
    );
  });

  const line = (n: number) => `line ${n}`;
  const gesture = fc.oneof({ weight: 4, arbitrary: fc.constantFrom('older' as const, 'newer' as const) }, fc.constantFrom('live' as const, 'output' as const));

  // Bug: paging back left lines out where the visible part of a tall screen met the lines
  // above it, and "newer" was off although there was more.
  // Bug: output on a screen without anything above it yet moved the view of a person who was
  // looking at its first lines.
  it('that has gone by is paged through without a gap, in both directions', async () => {
    await fc.assert(
      fc.asyncProperty(fc.oneof(fc.integer({ min: 1, max: 14 }), fc.integer({ min: 1, max: 90 })), fc.integer({ min: 4, max: 20 }), fc.integer({ min: 3, max: 12 }), fc.oneof(fc.constant(['older' as const, 'output' as const]), fc.array(gesture, { size: 'max', maxLength: 10 })), fc.boolean(), async (some, rows, visible, list, full) => {
        // Also a screen that is just full: the next line is the first to scroll it.
        const lines = full ? rows : some;
        const t = real();
        t.vp.height = visible * 16;
        t.recv({ t: 'measure', request: 1 });
        t.recv({ t: 'size', cols: 40, rows });
        await t.out(Array.from({ length: lines }, (_, i) => line(i)).join('\r\n'));
        t.paint();
        const top = () => t.term.buffer.active.viewportY + Math.round(t.wrap.scrollTop / 16);
        const flags = () => t.posted.filter((m) => m.t === 'history').pop();
        // At the end the last line is in view.
        const atEnd = () => {
          const last = t.term.buffer.active.baseY + t.term.buffer.active.cursorY;
          expect(last).toBeGreaterThanOrEqual(top());
          expect(last).toBeLessThan(top() + visible);
          expect(flags()).toMatchObject({ newer: false });
        };
        atEnd();
        let live = top();
        let following = true;
        for (const g of list) {
          const before = top();
          if (g === 'output') {
            await t.out('\r\nmore');
            t.paint();
            if (following) {
              atEnd();
              live = top();
            } else expect(top()).toBe(before);
            continue;
          }
          t.recv({ t: 'history', action: g });
          t.paint();
          if (g === 'live') atEnd();
          else if (g === 'older') {
            expect(top()).toBe(Math.max(0, before - Math.max(1, Math.min(rows, visible) - 1)));
          } else {
            expect(top()).toBeGreaterThanOrEqual(before);
            expect(top() - before).toBeLessThan(Math.max(2, visible));
          }
          following = !(flags() as { newer: boolean }).newer;
          expect(flags()).toMatchObject({ older: top() > 0, alternate: false });
          if (g !== 'older') expect(following || top() > before).toBe(true);
          if (g === 'live') live = top();
        }
        expect(live).toBeGreaterThanOrEqual(0);
        t.end();
      }),
      { numRuns: 25 },
    );
  });
});

const dims = fc.record({ width: fc.integer({ min: 0, max: 900 }), height: fc.integer({ min: 0, max: 900 }) });
const layout = fc.oneof(
  fc.record({ do: fc.constant('view' as const), ...{ to: dims } }),
  fc.record({ do: fc.constant('size' as const), cols: fc.integer({ min: 1, max: 200 }), rows: fc.integer({ min: 1, max: 60 }) }),
  fc.record({ do: fc.constant('display' as const), fontSize: fc.constantFrom(13, 16, 19), fitWidth: fc.boolean() }),
  fc.constantFrom({ do: 'measure' as const }, { do: 'paint' as const }),
);

describe('the size', () => {
  // Bug: with larger text or "fit width" the phone asked the computer for another size, which
  // changed the terminal for everybody; and the page answered a question about its size with
  // nothing while the keyboard moved, so that typing stayed blocked.
  it('that is asked for depends only on the room there is, and every question gets its answer', () => {
    fc.assert(
      fc.property(fc.array(layout, { size: 'max', maxLength: 25 }), (list) => {
        const t = setup();
        let request = 0;
        let open: number | undefined;
        let size: [number, number] | null = null;
        list.forEach((x) => {
          const n = t.posted.length;
          if (x.do === 'view') {
            Object.assign(t.vp, x.to);
            t.observeResize();
          } else if (x.do === 'size') {
            size = [x.cols, x.rows];
            t.page.recv(JSON.stringify({ t: 'size', cols: x.cols, rows: x.rows }));
          } else if (x.do === 'display') {
            t.page.recv(JSON.stringify({ t: 'display', fontSize: x.fontSize, fitWidth: x.fitWidth }));
          } else if (x.do === 'measure') {
            open = ++request;
            t.page.recv(JSON.stringify({ t: 'measure', request }));
          } else t.paint();
          const visible = t.vp.width > 0 && t.vp.height > 0;
          const fits = t.posted.filter((m) => m.t === 'fit');
          const now = { cols: Math.max(2, Math.floor((t.vp.width - 14) / 8)), rows: Math.max(1, Math.floor(t.vp.height / 16)) };
          if (visible) expect(fits[fits.length - 1]).toMatchObject(now);
          const fresh = t.posted.slice(n).filter((m) => m.t === 'fit');
          if (x.do === 'size' || x.do === 'display' || x.do === 'paint') expect(fresh).toEqual([]);
          if (open !== undefined && visible) {
            expect(fresh).toEqual([{ t: 'fit', ...now, request: open }]);
            open = undefined;
          } else fresh.forEach((m) => expect(m.request).toBeUndefined());
          // The computer's size is the terminal's, once it is known.
          if (size) expect([t.term.cols, t.term.rows]).toEqual(size);
        });
        t.wrap.remove();
      }),
    );
  });

  const follow = fc.oneof(
    fc.record({ do: fc.constant('cursor' as const), row: fc.nat(59) }),
    fc.record({ do: fc.constant('view' as const), rows: fc.integer({ min: 4, max: 24 }) }),
    fc.record({ do: fc.constant('display' as const), fontSize: fc.constantFrom(13, 16, 19), fitWidth: fc.boolean() }),
    fc.record({ do: fc.constant('pan' as const), to: fc.nat(60) }),
    fc.constantFrom({ do: 'live' as const }, { do: 'typing' as const }, { do: 'reset' as const }),
  );

  // Bug: the prompt was below the edge: under the keyboard, after larger text, or because the
  // bottom of an empty screen was shown in place of the line with the cursor.
  it('of the view never hides the line with the cursor, until the person looks elsewhere', () => {
    fc.assert(
      fc.property(fc.integer({ min: 10, max: 60 }), fc.integer({ min: 20, max: 160 }), fc.array(follow, { size: 'max', maxLength: 20 }), (rows, cols, list) => {
        const t = setup();
        t.page.recv(JSON.stringify({ t: 'size', cols, rows }));
        t.paint();
        let following = true;
        let font = 13;
        let fit = false;
        const cellHeight = () => (16 * font / 13) * (fit ? Math.min(1, t.vp.width / (Math.round(cols * 8 * font / 13) + 14)) : 1);
        list.forEach((x) => {
          const before = cellHeight();
          if (x.do === 'cursor') t.term.buffer.active.cursorY = x.row % rows;
          else if (x.do === 'view') {
            t.vp.height = x.rows * 16;
            t.resize();
          } else if (x.do === 'display') {
            font = x.fontSize;
            fit = x.fitWidth;
            t.page.recv(JSON.stringify({ t: 'display', fontSize: font, fitWidth: fit }));
          } else if (x.do === 'pan') {
            const was = t.wrap.scrollTop;
            t.wrap.scrollTop = x.to * 16;
            t.wrap.dispatchEvent(new Event('scroll'));
            if (Math.abs(t.wrap.scrollTop - was) > 1) following = false;
          } else {
            if (x.do === 'live') t.page.recv(JSON.stringify({ t: 'history', action: 'live' }));
            else if (x.do === 'typing') t.page.recv(JSON.stringify({ t: 'typing', active: true }));
            else t.page.recv(JSON.stringify({ t: 'reset' }));
            following = true;
          }
          const was = t.wrap.scrollTop;
          t.page.recv(JSON.stringify({ t: 'out', b64: b64('x') }));
          t.paint();
          if (following) {
            const cell = cellHeight();
            const y = t.term.buffer.active.cursorY * cell;
            expect(y).toBeGreaterThanOrEqual(t.wrap.scrollTop - 1);
            expect(y + cell).toBeLessThanOrEqual(t.wrap.scrollTop + t.vp.height + 1);
          } else if (x.do === 'cursor' || x.do === 'pan') {
            // Output does not take the person away from what they look at.
            expect(t.wrap.scrollTop).toBeCloseTo(was);
          } else if (x.do === 'display') {
            // The same line stays at the top, as far as there is enough below it.
            const now = cellHeight();
            const top = Math.min((was / before) * now, Math.max(0, rows * now - t.vp.height));
            expect(Math.abs(t.wrap.scrollTop - top)).toBeLessThan(2);
          }
        });
        t.wrap.remove();
      }),
    );
  });
});

describe('a touch', () => {
  const at = (x: number, y: number, identifier = 1) => ({ identifier, clientX: x, clientY: y });
  const send = (wrap: HTMLElement, type: string, touches: unknown[], changed: unknown[] = touches) =>
    wrap.dispatchEvent(Object.assign(new Event(type, { bubbles: true, cancelable: true }), { touches, changedTouches: changed }));

  const step = fc.oneof(
    fc.record({ do: fc.constant('move' as const), dx: fc.integer({ min: -14, max: 14 }), dy: fc.integer({ min: -14, max: 14 }) }),
    fc.record({ do: fc.constant('wait' as const), ms: fc.constantFrom(50, 250, 499, 500) }),
    fc.record({ do: fc.constant('scroll' as const), by: fc.constantFrom(5, 40) }),
    fc.constantFrom({ do: 'second finger' as const }, { do: 'cancel' as const }, { do: 'select' as const }),
  );

  // Bug: letting go after a scroll, a pinch or a long press opened the keyboard.
  it('is a tap only when it is short, single and still', () => {
    fc.assert(
      fc.property(fc.array(step, { maxLength: 3 }), fc.integer({ min: -12, max: 12 }), (steps, endX) => {
        let now = 1000;
        jest.spyOn(Date, 'now').mockImplementation(() => now);
        const t = setup();
        t.page.recv(JSON.stringify({ t: 'size', cols: 60, rows: 60 }));
        t.paint();
        let tap = true;
        send(t.wrap, 'touchstart', [at(100, 100)]);
        steps.forEach((s) => {
          if (s.do === 'move') {
            send(t.wrap, 'touchmove', [at(100 + s.dx, 100 + s.dy)]);
            tap &&= Math.abs(s.dx) + Math.abs(s.dy) < 10;
          } else if (s.do === 'wait') now += s.ms;
          else if (s.do === 'scroll') {
            // The view has moved, and the event for it has not come yet.
            t.wrap.scrollTop += s.by;
            tap = false;
          } else {
            tap = false;
            if (s.do === 'second finger') {
              send(t.wrap, 'touchstart', [at(100, 100), at(200, 200, 2)]);
              send(t.wrap, 'touchend', [at(100, 100)], [at(200, 200, 2)]);
            } else if (s.do === 'cancel') send(t.wrap, 'touchcancel', [], [at(100, 100)]);
            else t.term.selected = true;
          }
        });
        send(t.wrap, 'touchend', [], [at(100 + endX, 100)]);
        tap &&= now - 1000 < 500 && Math.abs(endX) < 10;
        expect(t.posted.filter((m) => m.t === 'tap')).toHaveLength(tap ? 1 : 0);
        t.wrap.remove();
      }),
      { numRuns: 300 },
    );
  });

  const forms = ['ottiri://artifact/', 'https://ottiri.com/artifact/', 'http://ottiri.com/artifact/', 'ottiri.com/artifact/', 'https://ottiri.artifact/', 'https://ottiri://artifact/', 'https://localhost:8080/a/'];
  const cuts = fc.array(fc.nat(70), { maxLength: 2 });

  // Bug: a link to an Artifact that an agent had broken over two lines of a narrow terminal,
  // or had copied with a wrong address, opened nothing.
  it('on any part of a link to an Artifact names it, and next to it is a tap', () => {
    fc.assert(
      fc.property(fc.uuid(), fc.boolean(), fc.constantFrom(...forms), cuts, fc.boolean(), fc.nat(10), fc.nat(200), (uuid, upper, form, breaks, frame, before, where) => {
        const t = setup();
        const link = form + (upper ? uuid.toUpperCase() : uuid);
        const parts: string[] = [];
        let from = 0;
        [...new Set(breaks)].sort((a, b) => a - b).forEach((c) => {
          if (c > from && c < link.length) {
            parts.push(link.slice(from, c));
            from = c;
          }
        });
        parts.push(link.slice(from));
        const lead = frame ? '│ ' : '';
        const text = parts.map((p, i) => ({ start: lead.length + (i === 0 ? before + 1 : 0), row: `${lead}${i === 0 ? '-'.repeat(before) + ' ' : ''}${p}${i === parts.length - 1 ? ' and more' : ''}${frame ? ' │' : ''}`, p }));
        const rows = ['', ...text.map((x) => x.row), ''];
        const width = Math.max(...rows.map((r) => r.length)) + 3;
        t.vp.width = width * 8 + 14;
        t.page.recv(JSON.stringify({ t: 'size', cols: width, rows: 20 }));
        t.paint();
        Object.assign(t.term.buffer.active, { getLine: (y: number) => (y < rows.length ? { length: width, getCell: (x: number) => ({ getChars: () => rows[y][x] ?? '' }) } : undefined) });
        const y = where % rows.length;
        const x = (where * 7) % width;
        const touch = at((x + 0.5) * 8, (y + 0.5) * 16);
        send(t.wrap, 'touchstart', [touch]);
        send(t.wrap, 'touchend', [], [touch]);
        const piece = text[y - 1];
        const on = !!piece && x >= piece.start && x < piece.start + piece.p.length;
        const guess = form.includes('localhost') ? { guess: true } : {};
        expect(t.posted[t.posted.length - 1]).toEqual(on ? { t: 'artifact', id: uuid, ...guess } : { t: 'tap' });
        t.wrap.remove();
      }),
      { numRuns: 500 },
    );
  });
});

describe('the messages', () => {
  // Bug: output with a line separator or "</script>" in it broke the script that carries it.
  it('carry any text to the page as it is', () => {
    const text = fc.string({ unit: fc.constantFrom('"', '\\', '\u2028', '\u2029', '</script>', "'", '`${', '\n', 'a'), maxLength: 12 });
    fc.assert(
      fc.property(text, (s) => {
        const got: string[] = [];
        const script = injection({ t: 'theme', background: s, foreground: s, cursor: '' });
        expect(script).not.toMatch(/[\u2028\u2029<]/);
        new Function('window', script)({ ottiriRecv: (m: string) => got.push(m) });
        expect(got.map((m) => JSON.parse(m))).toEqual([{ t: 'theme', background: s, foreground: s, cursor: '' }]);
      }),
    );
  });

  // Bug: long output was cut in the middle of a character's bytes and came out garbled.
  it('carry long output in pieces that give the same bytes', () => {
    fc.assert(
      fc.property(fc.uint8Array({ size: 'max', maxLength: 200 }), fc.integer({ min: 1, max: 40 }), (bytes, max) => {
        const pieces = chunk(Buffer.from(bytes).toString('base64'), max);
        pieces.forEach((p) => expect(p.length).toBeLessThanOrEqual(Math.max(4, max)));
        const decoded = pieces.map((p) => page.decodeBase64(p) as Uint8Array | null);
        expect(decoded).not.toContain(null);
        expect(Buffer.concat(decoded as Uint8Array[]).equals(Buffer.from(bytes))).toBe(true);
      }),
    );
  });

  // Bug: a theme with an odd colour, and a size of 0, reached xterm, which then failed.
  it('that are malformed change nothing, in either direction', () => {
    const colour = fc.constantFrom('#102030', '#ABCDEF', '#12345', 'red', '#1234567', 'url(x)', '');
    const n = fc.constantFrom<unknown>(0, 1, 80, 1000, 1001, 2.5, '80', null);
    fc.assert(
      fc.property(colour, colour, colour, n, n, fc.jsonValue(), (background, foreground, cursor, cols, rows, junk) => {
        const t = setup();
        const theme = t.term.options.theme;
        t.page.recv(JSON.stringify({ t: 'theme', background, foreground, cursor }));
        const good = [background, foreground, cursor].every((c) => /^#[0-9a-f]{6}$/i.test(c));
        expect(t.term.options.theme).toEqual(good ? { background, foreground, cursor } : theme);
        const dim = (v: unknown) => typeof v === 'number' && Number.isInteger(v) && v >= 1 && v <= 1000;
        const before = [t.term.cols, t.term.rows];
        t.page.recv(JSON.stringify({ t: 'size', cols, rows }));
        expect([t.term.cols, t.term.rows]).toEqual(dim(cols) && dim(rows) ? [cols, rows] : before);
        t.page.recv(JSON.stringify(junk));
        expect(decodePageMsg(JSON.stringify({ t: 'fit', cols, rows })) !== null).toBe(dim(cols) && dim(rows));
        expect(decodePageMsg(JSON.stringify(junk))).toBeNull();
        t.wrap.remove();
      }),
    );
  });
});

