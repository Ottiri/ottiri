import { parseInline, parseMarkdown, spanText } from '../ui/markdownSubset';

describe('markdown', () => {
  it('fences with and without a language, and unterminated', () => {
    expect(parseMarkdown('a\n```sh\nnpm test\n```\nb')).toEqual([
      { kind: 'paragraph', spans: [{ kind: 'text', text: 'a' }] },
      { kind: 'code', lang: 'sh', text: 'npm test' },
      { kind: 'paragraph', spans: [{ kind: 'text', text: 'b' }] },
    ]);
    expect(parseMarkdown('```\nx\n**y**')).toEqual([{ kind: 'code', lang: undefined, text: 'x\n**y**' }]);
  });

  it('inline code, bold and italic', () => {
    expect(parseInline('run `a*b` **now** and *then*, snake_case_name')).toEqual([
      { kind: 'text', text: 'run ' },
      { kind: 'code', text: 'a*b' },
      { kind: 'text', text: ' ' },
      { kind: 'bold', children: [{ kind: 'text', text: 'now' }] },
      { kind: 'text', text: ' and ' },
      { kind: 'italic', children: [{ kind: 'text', text: 'then' }] },
      { kind: 'text', text: ', snake_case_name' },
    ]);
    expect(parseInline('2 * 3 * 4')).toEqual([{ kind: 'text', text: '2 * 3 * 4' }]);
    expect(parseInline('**open')).toEqual([{ kind: 'text', text: '**open' }]);
  });

  it('headings, lists and quotes', () => {
    const b = parseMarkdown('# Title\n- one\n- two\n\n3. three\n4. four\n> quoted\n> more');
    expect(b[0]).toEqual({ kind: 'heading', level: 1, spans: [{ kind: 'text', text: 'Title' }] });
    expect(b[1]).toMatchObject({ kind: 'list', ordered: false, items: [[{ text: 'one' }], [{ text: 'two' }]] });
    expect(b[2]).toMatchObject({ kind: 'list', ordered: true, start: 3 });
    expect(b[3]).toMatchObject({ kind: 'quote', blocks: [{ kind: 'paragraph', spans: [{ text: 'quoted\nmore' }] }] });
  });

  it('links are text; HTML stays text', () => {
    const s = parseInline('see [the docs](https://x.dev/a) <b>bold</b>');
    expect(spanText(s)).toBe('see the docs (https://x.dev/a) <b>bold</b>');
    expect(parseMarkdown('<script>alert(1)</script>')).toEqual([
      { kind: 'paragraph', spans: [{ kind: 'text', text: '<script>alert(1)</script>' }] },
    ]);
  });
});
