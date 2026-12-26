import { render } from '@testing-library/react-native';
import { Markdown } from '../ui/Markdown';
import { MAX_DEPTH, parseInline, parseMarkdown, spanText, type Block, type Span } from '../ui/markdownSubset';

function blockDepth(bs: Block[]): number {
  return Math.max(0, ...bs.map((b) => (b.kind === 'quote' ? 1 + blockDepth(b.blocks) : 0)));
}

function spanDepth(ss: Span[]): number {
  return Math.max(
    0,
    ...ss.map((s) =>
      s.kind === 'bold' || s.kind === 'italic' ? 1 + spanDepth(s.children) : s.kind === 'link' ? 1 + spanDepth(s.label) : 0,
    ),
  );
}

const hostile: Record<string, string> = {
  'deep quotes': '> '.repeat(16000) + 'x',
  'deep quote lines': Array.from({ length: 2000 }, (_, i) => '>'.repeat(i + 1) + ' q').join('\n'),
  'deep lists': Array.from({ length: 4000 }, (_, i) => ' '.repeat(Math.min(i, 200)) + '- item').join('\n'),
  'nested emphasis': '**_*'.repeat(4000) + 'x' + '*_**'.repeat(4000),
  'nested links': '['.repeat(8000) + 'x' + '](u)'.repeat(8000),
  'star run': '*'.repeat(32_000),
  'underscore run': '_'.repeat(32_000),
  'bold pairs': '**a'.repeat(11_000),
  'brackets': '[a]('.repeat(8000),
  'ticks': '`'.repeat(16_000) + 'x',
  'tick pairs': '`a'.repeat(16_000),
  '32K line': 'word '.repeat(6600),
};

describe('Markdown against hostile input', () => {
  for (const [name, src] of Object.entries(hostile)) {
    it(`parses and renders ${name} quickly and bounded`, () => {
      const t0 = Date.now();
      const blocks = parseMarkdown(src);
      expect(blockDepth(blocks)).toBeLessThanOrEqual(MAX_DEPTH);
      for (const b of blocks) {
        if (b.kind === 'paragraph' || b.kind === 'heading') {
          expect(spanDepth(b.spans)).toBeLessThanOrEqual(MAX_DEPTH);
          spanText(b.spans);
        }
      }
      expect(spanDepth(parseInline(src))).toBeLessThanOrEqual(MAX_DEPTH);
      const r = render(<Markdown text={src} testID="md" />);
      expect(r.getByTestId('md')).toBeTruthy();
      r.unmount();
      expect(Date.now() - t0).toBeLessThan(3000);
    });
  }

  it('content past the depth stays as text', () => {
    const b = parseMarkdown('> '.repeat(MAX_DEPTH + 3) + 'deep');
    expect(blockDepth(b)).toBe(MAX_DEPTH);
    let inner: Block[] = b;
    while (inner[0]?.kind === 'quote') {
      inner = inner[0].blocks;
    }
    expect(inner[0]).toMatchObject({ kind: 'paragraph' });
    expect(spanText((inner[0] as { spans: Span[] }).spans)).toContain('deep');
  });
});
