// Links, addresses, names and photos: pure rules about text and numbers.
import fc from 'fast-check';
import { hosts } from '../../test/arbitraries';
import type { Artifact } from '../ring/types';
import { artifactLink, newestUnseen, pageLoad } from '../ui/artifacts';
import { MAX_DEPTH, parseInline, parseMarkdown, spanText, type Block, type Span } from '../ui/markdownSubset';
import { fitWithin, PHOTO_MAX_BYTES, PHOTO_MAX_EDGE, withinLimit } from '../ui/photo';
import { renameOffered, useAutomaticOffered as automaticOffered } from '../ui/renameRules';
import { accessRoute, artifactRoute, chatRoute, newChatRoute, projectRoute, terminalViewRoute } from '../ui/routes';
import { hasPrintableInsertion } from '../ui/useNativeInsertion';

const forms = ['https://ottiri.com/artifact/', 'http://ottiri.com/artifact/', 'ottiri.com/artifact/', 'ottiri://artifact/', 'https://ottiri://artifact/', 'https://ottiri.artifact/', 'ottiri.artifact/'];
const id = fc.tuple(fc.uuid(), fc.boolean()).map(([u, upper]) => ({ id: u, text: upper ? u.toUpperCase() : u }));

describe('a link to an Artifact', () => {
  const links = (spans: Span[]): string[] => spans.flatMap((s) => (s.kind === 'link' ? [s.url] : 'children' in s ? links(s.children) : []));

  // Bug: agents write the link in several wrong ways, and as code; then it was plain text that
  // could not be opened.
  it('is one in every way agents write it, wherever it stands', () => {
    fc.assert(
      fc.property(id, fc.constantFrom(...forms), fc.constantFrom('', 'See ', '(', '“', '\n'), fc.constantFrom('', '.', ')', ' for more', '`'), fc.constantFrom('', '`', '**'), (i, form, before, after, mark) => {
        const link = form + i.text;
        const spans = parseInline(`${before}${mark}${link}${mark}${after}`);
        expect(links(spans)).toEqual([link]);
        expect(artifactLink(link)).toBe(i.id);
        expect(artifactLink(`${link}/`)).toBe(i.id);
        expect(spanText(spans)).toBe(`${before}${link}${after}`);
      }),
    );
  });

  // Bug: an address with the right id and a wrong server opened a browser page that is not there.
  it('is known by its id, whatever the server, and nothing else is taken for one', () => {
    fc.assert(
      fc.property(id, id, fc.constantFrom('https://localhost:3000/a/', 'https://example.com/?x='), (a, b, server) => {
        const known = [{ id: a.id } as Artifact];
        expect(artifactLink(server + a.id, known)).toBe(a.id);
        expect(artifactLink(server + b.id, known)).toBe(a.id === b.id ? a.id : null);
        expect(artifactLink(`${forms[0]}${b.text}/edit`)).toBeNull();
      }),
    );
  });

  it('the bar names the newest one that was not seen', () => {
    fc.assert(
      fc.property(fc.array(fc.record({ id: fc.uuid(), unseen: fc.boolean(), changedAtMs: fc.nat(5) }), { maxLength: 6 }), (all) => {
        const open = all.filter((x) => x.unseen);
        const n = newestUnseen(all as unknown as Artifact[]);
        expect(n === null).toBe(open.length === 0);
        if (!n) return;
        expect(n.more).toBe(open.length - 1);
        expect(n.one).toMatchObject({ unseen: true, changedAtMs: Math.max(...open.map((x) => x.changedAtMs)) });
      }),
    );
  });

  // Bug: a page could take the view to a web address, or a look-alike of the phone's own server.
  it('its page stays on this phone; only a page of the web goes to the browser', () => {
    const url = fc.constantFrom('http://127.0.0.1:4000/x', 'http://127.0.0.1:40001/x', 'http://127.0.0.1:4000.evil.example/', 'https://example.com/', 'file:///etc/hosts', 'intent://x', 'javascript:1', 'about:blank');
    fc.assert(
      fc.property(url, fc.constantFrom(true, false, undefined), (u, isTopFrame) => {
        const own = u === 'http://127.0.0.1:4000/x' || u === 'about:blank';
        const web = u.startsWith('http');
        expect(pageLoad('http://127.0.0.1:4000/page/1', { url: u, isTopFrame })).toBe(own ? 'load' : web && isTopFrame !== false ? 'browser' : 'refuse');
      }),
    );
  });
});

// Bug: a message made only of marks took seconds to show, and one nested very deep closed the app.
it('hostile text is read in time and loses no words', () => {
  const piece = fc.constantFrom('*', '_', '**', '`', '[', '](', ')', '> ', '- ', '```\n', '|', '---|', '\n', 'word ', '\\');
  fc.assert(
    fc.property(fc.oneof({ weight: 5, arbitrary: fc.array(piece, { maxLength: 12 }) }, { weight: 1, arbitrary: fc.constant(['> ']) }), fc.integer({ min: 1, max: 400 }), (unit, times) => {
      const words = unit.filter((p) => p === 'word ').length;
      const parsed = parseMarkdown(unit.join('').repeat(times));
      const depth = (b: Block): number => (b.kind === 'quote' ? 1 + Math.max(0, ...b.blocks.map(depth)) : 0);
      expect(Math.max(0, ...parsed.map(depth))).toBeLessThanOrEqual(MAX_DEPTH);
      const blocks = JSON.stringify(parsed);
      // A table has no room for more cells than its head; everything else keeps its words.
      if (!unit.some((p) => p.includes('|'))) expect(blocks.split('word').length - 1).toBe(words * times);
    }),
    { numRuns: 60 },
  );
});

// Bug: a computer or a path with "/", "?" or "#" in it opened another screen, or none.
it('an address of a screen gives back exactly what it was made for', () => {
  const part = fc.string({ unit: fc.constantFrom('/', '?', '#', '%', '&', '=', ' ', '+', 'é', 'a', '.'), minLength: 1, maxLength: 8 }).filter((s) => !/^\.+$/.test(s));
  fc.assert(
    fc.property(part, part, part, (h, t, x) => {
      const read = (route: string) => {
        const [path, query = ''] = route.split('?');
        return { path: path.split('/').slice(1).map(decodeURIComponent), query: Object.fromEntries(query.split('&').filter(Boolean).map((q) => q.split('=').map(decodeURIComponent))) };
      };
      expect(read(chatRoute(h, t))).toEqual({ path: ['terminal', h, t], query: {} });
      expect(read(terminalViewRoute(h, t)).path).toEqual(['terminal', h, t, 'raw']);
      expect(read(accessRoute(h, t)).path).toEqual(['terminal', h, t, 'access']);
      expect(read(artifactRoute(h, t, x))).toEqual({ path: ['terminal', h, t, 'artifact'], query: { artifact: x } });
      expect(read(projectRoute(h, t, x))).toEqual({ path: ['project', h], query: { path: t, name: x } });
      expect(read(newChatRoute(h, t))).toEqual({ path: ['new'], query: { host: h, path: t } });
    }),
  );
});

// Bug: a rename was offered on an old list or to a computer that cannot do it.
it('a rename is offered only where it can be done now', () => {
  fc.assert(
    fc.property(hosts(1), fc.constantFrom(true, false, undefined), fc.constantFrom(undefined, null, 'my name'), (hs, rename, customTitle) => {
      hs.map((h) => ({ ...h, features: h.features && { ...h.features, rename } })).forEach((h) => h.terminals.forEach((t) => {
        const may = h.session.kind === 'ready' && !h.stale && h.features?.rename === true;
        expect(renameOffered(h, t)).toBe(may);
        expect(renameOffered(h, { ...t, id: 'gone' })).toBe(false);
        expect(automaticOffered(h, { ...t, customTitle: customTitle ?? undefined })).toBe(may && !!customTitle);
      }));
    }),
    { numRuns: 1000 },
  );
});

// Bug: a photo came out larger than what the computer takes, or one pixel high.
it('a photo keeps its shape within the limits', () => {
  const side = fc.integer({ min: 1, max: 12_000 });
  fc.assert(
    fc.property(side, side, fc.integer({ min: 0, max: 4 }), (w, h, off) => {
      const f = fitWithin(w, h);
      expect(Math.max(f.width, f.height)).toBeLessThanOrEqual(PHOTO_MAX_EDGE);
      expect(f.width).toBeGreaterThanOrEqual(1);
      expect(f.height).toBeGreaterThanOrEqual(1);
      if (Math.max(w, h) <= PHOTO_MAX_EDGE) expect(f).toEqual({ width: w, height: h });
      expect(Math.abs(f.width * h - f.height * w)).toBeLessThanOrEqual(Math.max(w, h));
      const bytes = PHOTO_MAX_BYTES - 2 + off;
      // At most two bytes on the safe side.
      const ok = withinLimit(Math.ceil(bytes / 3) * 4);
      if (ok) expect(bytes).toBeLessThanOrEqual(PHOTO_MAX_BYTES);
      if (bytes <= PHOTO_MAX_BYTES - 2) expect(ok).toBe(true);
    }),
  );
});

// Bug: deleting a word or a line break counted as an answer to the agent, and a replacement of
// the same length (from the keyboard's suggestions) did not.
it('only text that was put in counts as typing', () => {
  const text = fc.string({ unit: fc.constantFrom('a', 'b', ' ', '😀', '語'), maxLength: 6 });
  const quiet = fc.string({ unit: fc.constantFrom('\n', '\t', '\u200b', '\ufeff'), maxLength: 3 });
  fc.assert(
    fc.property(text, text, text, quiet, (before, middle, after, silent) => {
      expect(hasPrintableInsertion(before + middle + after, before + after)).toBe(false);
      expect(hasPrintableInsertion(before + after, before + silent + after)).toBe(false);
      expect(hasPrintableInsertion(before + after, before + middle + after)).toBe(middle !== '');
      // One character for another.
      expect(hasPrintableInsertion(`${before}x${after}`, `${before}y${after}`)).toBe(true);
    }),
  );
});
