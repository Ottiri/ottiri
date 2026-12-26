// The generated terminal page: up to date, self-contained, and it starts.
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';
import { JSDOM } from 'jsdom';
import { TERMINAL_HTML } from '../terminal/html.generated';

const app = join(__dirname, '..', '..');

test('the generated file is up to date', () => {
  const r = spawnSync(process.execPath, [join(app, 'scripts/build-terminal-html.mjs'), '--check'], {
    encoding: 'utf8',
  });
  expect(r.stderr).toBe('');
  expect(r.status).toBe(0);
});

test('the page has the CSP and no external references', () => {
  expect(TERMINAL_HTML).toContain(
    `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; font-src data:">`,
  );
  // The markup and styles, without scripts or comments (xterm's CSS keeps its license).
  const markup = TERMINAL_HTML.replace(/<script>[\s\S]*?<\/script>/g, '<script></script>').replace(
    /\/\*[\s\S]*?\*\//g,
    '',
  );
  expect(markup).not.toMatch(/\b(src|href)\s*=/i);
  expect(markup).not.toMatch(/https?:/i);
  expect(markup).not.toMatch(/@import|url\(/i);
  expect(TERMINAL_HTML).not.toContain('sourceMappingURL');
});

test('the page starts in a browser and says ready', () => {
  const posted: unknown[] = [];
  const dom = new JSDOM(TERMINAL_HTML, {
    runScripts: 'dangerously',
    pretendToBeVisual: true,
    beforeParse(win) {
      const w = win as unknown as Record<string, unknown>;
      w.matchMedia = () => ({
        matches: false,
        addListener() {},
        removeListener() {},
        addEventListener() {},
        removeEventListener() {},
      });
      (win.HTMLCanvasElement.prototype as unknown as Record<string, unknown>).getContext = () =>
        null;
      w.ReactNativeWebView = {
        postMessage: (s: string) => posted.push(JSON.parse(s)),
      };
    },
  });
  const w = dom.window as unknown as { ottiriRecv?: unknown };
  expect(typeof w.ottiriRecv).toBe('function');
  expect(posted[0]).toEqual({ t: 'ready' });
  dom.window.close();
});
