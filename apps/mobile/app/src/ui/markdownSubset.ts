// Not named after Markdown.tsx with another case: on a case-insensitive file system (macOS,
// Windows) an extensionless import of one would resolve to the other.
// A small Markdown subset for agent messages: fenced code, headings, lists, quotes,
// paragraphs; inline code, bold, italic, and links (shown as text, never tappable). HTML is
// never interpreted: it stays text. Pure: no React here (Markdown.tsx renders it).
//
// Bounded for hostile input: quotes nest at most MAX_DEPTH deep and emphasis and links at
// most MAX_DEPTH deep (deeper content is plain text), and inline parsing stays close to
// linear (a marker without a closer is never searched for again).

export type Span =
  | { kind: 'text'; text: string }
  | { kind: 'code'; text: string }
  | { kind: 'bold'; children: Span[] }
  | { kind: 'italic'; children: Span[] }
  /** Shown as its label, with the target in brackets when they differ. */
  | { kind: 'link'; label: Span[]; url: string };

export type Block =
  | { kind: 'heading'; level: number; spans: Span[] }
  | { kind: 'paragraph'; spans: Span[] }
  | { kind: 'code'; lang?: string; text: string }
  | { kind: 'list'; ordered: boolean; start: number; items: Span[][] }
  | { kind: 'quote'; blocks: Block[] }
  | { kind: 'rule' }
  | { kind: 'table'; headers: Span[][]; rows: Span[][][] };

/** The deepest nesting of quotes, and of emphasis and links, that is parsed. */
export const MAX_DEPTH = 8;

const FENCE = /^ {0,3}(`{3,}|~{3,})\s*([^`\s]*)[^`]*$/;
const HEADING = /^ {0,3}(#{1,6})\s+(.*?)\s*#*\s*$/;
const BULLET = /^ {0,3}[-*+]\s+(.*)$/;
const ORDERED = /^ {0,3}(\d{1,9})[.)]\s+(.*)$/;
const QUOTE = /^ {0,3}>\s?(.*)$/;
const RULE = /^ {0,3}([-*_])(\s*\1){2,}\s*$/;

/** Pipes inside inline code or escaped by a backslash are not cell boundaries. */
function tableCells(line: string): string[] {
  const cells: string[] = [];
  let cell = '';
  let ticks = 0;
  const source = line.trim().replace(/^\|/, '').replace(/(?<!\\)\|$/, '');
  for (let i = 0; i < source.length; i++) {
    if (source[i] === '\\' && source[i + 1] === '|') { cell += '|'; i++; continue; }
    if (source[i] === '`') {
      let count = 1;
      while (source[i + count] === '`') count++;
      if (ticks === 0) ticks = count;
      else if (ticks === count) ticks = 0;
      cell += '`'.repeat(count); i += count - 1; continue;
    }
    if (source[i] === '|' && ticks === 0) { cells.push(cell.trim()); cell = ''; }
    else cell += source[i];
  }
  cells.push(cell.trim());
  return cells;
}

/** Parses `src` into blocks. */
export function parseMarkdown(src: string): Block[] {
  return blocks(src.replace(/\r\n?/g, '\n').split('\n'), 0);
}

function blocks(lines: string[], depth: number): Block[] {
  const out: Block[] = [];
  let para: string[] = [];
  const flush = () => {
    if (para.length > 0) {
      out.push({ kind: 'paragraph', spans: parseInline(para.join('\n')) });
      para = [];
    }
  };
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const fence = FENCE.exec(line);
    if (fence) {
      flush();
      const marker = fence[1];
      const body: string[] = [];
      i++;
      // Unterminated: the rest of the message is code.
      while (i < lines.length && !new RegExp(`^ {0,3}${marker[0]}{${marker.length},}\\s*$`).test(lines[i])) {
        body.push(lines[i]);
        i++;
      }
      i++;
      out.push({ kind: 'code', lang: fence[2] || undefined, text: body.join('\n') });
      continue;
    }
    if (line.trim() === '') {
      flush();
      i++;
      continue;
    }
    const separator = i + 1 < lines.length ? tableCells(lines[i + 1]) : [];
    if (line.includes('|') && separator.length > 0 && separator.every(c => /^:?-{3,}:?$/.test(c))) {
      const headers = tableCells(line);
      if (headers.length === separator.length) {
        flush(); i += 2;
        const rows: Span[][][] = [];
        while (i < lines.length && lines[i].trim() && lines[i].includes('|')) {
          const cells = tableCells(lines[i++]);
          rows.push(headers.map((_, k) => parseInline(cells[k] ?? '')));
        }
        out.push({ kind: 'table', headers: headers.map(parseInline), rows });
        continue;
      }
    }
    const heading = HEADING.exec(line);
    if (heading) {
      flush();
      out.push({ kind: 'heading', level: heading[1].length, spans: parseInline(heading[2]) });
      i++;
      continue;
    }
    if (RULE.test(line)) {
      flush();
      out.push({ kind: 'rule' });
      i++;
      continue;
    }
    if (depth < MAX_DEPTH && QUOTE.test(line)) {
      flush();
      const body: string[] = [];
      while (i < lines.length) {
        const q = QUOTE.exec(lines[i]);
        if (!q) {
          break;
        }
        body.push(q[1]);
        i++;
      }
      out.push({ kind: 'quote', blocks: blocks(body, depth + 1) });
      continue;
    }
    const bullet = BULLET.exec(line);
    const ordered = ORDERED.exec(line);
    if (bullet || ordered) {
      flush();
      const isOrdered = !bullet;
      const start = ordered ? Number(ordered[1]) : 1;
      const items: string[] = [];
      while (i < lines.length) {
        const l = lines[i];
        const b = BULLET.exec(l);
        const o = ORDERED.exec(l);
        const m = isOrdered ? o : b;
        if (m) {
          items.push(isOrdered ? (m[2] ?? '') : (m[1] ?? ''));
          i++;
        } else if (l.trim() !== '' && /^\s+\S/.test(l) && items.length > 0) {
          // An indented continuation line.
          items[items.length - 1] += `\n${l.trim()}`;
          i++;
        } else {
          break;
        }
      }
      out.push({ kind: 'list', ordered: isOrdered, start, items: items.map(parseInline) });
      continue;
    }
    para.push(line);
    i++;
  }
  flush();
  return out;
}

/**
 * A link of an Artifact: as it is now, as 0.3.6 wrote it, and as models misspell those. The same
 * as `links_in` (crates/protocol/src/artifact.rs) and as in terminal/page/page.js.
 */
export const ARTIFACT_LINK =
  /(?:https?:\/\/)?ottiri(?:\.com\/|:\/\/|\.)artifact\/([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})/i;
/** An agent prints the link of an Artifact as it is: it is a link without any marks. */
const ARTIFACT = new RegExp(`^${ARTIFACT_LINK.source}`, 'i');
/** Longer than any form of it. */
const ARTIFACT_LENGTH = 80;

/** Parses inline spans. Unclosed markers stay text. */
export function parseInline(src: string): Span[] {
  return inline(src, 0);
}

function inline(src: string, depth: number): Span[] {
  if (depth >= MAX_DEPTH) {
    return src ? [{ kind: 'text', text: src }] : [];
  }
  const out: Span[] = [];
  let text = '';
  const push = (s: Span) => {
    if (text) {
      out.push({ kind: 'text', text });
      text = '';
    }
    out.push(s);
  };
  // Markers with no closer from some position on have none after it either.
  const none = new Set<string>();
  let i = 0;
  while (i < src.length) {
    const c = src[i];
    if (c === '\\' && i + 1 < src.length && /[\\`*_[\]()#>~-]/.test(src[i + 1])) {
      text += src[i + 1];
      i += 2;
      continue;
    }
    if (c === '`') {
      let n = 1;
      while (src[i + n] === '`') {
        n++;
      }
      const tick = '`'.repeat(n);
      const end = none.has(tick) ? -1 : src.indexOf(tick, i + n);
      if (end > i) {
        const code = src.slice(i + n, end).replace(/^ (.*) $/s, '$1');
        const link = ARTIFACT.exec(code);
        push(link?.[0] === code ? { kind: 'link', label: [{ kind: 'text', text: code }], url: code } : { kind: 'code', text: code });
        i = end + n;
        continue;
      }
      none.add(tick);
      text += tick;
      i += n;
      continue;
    }
    if ((c === '*' || c === '_') && src[i + 1] === c && !none.has(c + c)) {
      const marker = c + c;
      const end = src.indexOf(marker, i + 2);
      if (end < 0) {
        none.add(marker);
      } else if (end > i + 2) {
        push({ kind: 'bold', children: inline(src.slice(i + 2, end), depth + 1) });
        i = end + 2;
        continue;
      }
    }
    if ((c === '*' || c === '_') && !none.has(c)) {
      // `_` inside a word (snake_case) is not emphasis.
      const wordBefore = c === '_' && i > 0 && /\w/.test(src[i - 1]);
      if (!wordBefore && src[i + 1] !== ' ' && src[i + 1] !== c) {
        const end = findSingle(src, c, i + 1);
        if (end < 0) {
          none.add(c);
        } else if (end > i + 1) {
          push({ kind: 'italic', children: inline(src.slice(i + 1, end), depth + 1) });
          i = end + 1;
          continue;
        }
      }
    }
    if ((c === 'o' || c === 'h') && !/[\w./@=-]/.test(src[i - 1] ?? '')) {
      const link = ARTIFACT.exec(src.slice(i, i + ARTIFACT_LENGTH));
      if (link) {
        push({ kind: 'link', label: [{ kind: 'text', text: link[0] }], url: link[0] });
        i += link[0].length;
        continue;
      }
    }
    if (c === '[' && !none.has('[')) {
      const close = src.indexOf('](', i + 1);
      const end = close < 0 ? -1 : src.indexOf(')', close + 2);
      if (close < 0 || end < 0) {
        none.add('[');
      } else {
        push({
          kind: 'link',
          label: inline(src.slice(i + 1, close), depth + 1),
          url: src.slice(close + 2, end).trim(),
        });
        i = end + 1;
        continue;
      }
    }
    text += c;
    i++;
  }
  if (text) {
    out.push({ kind: 'text', text });
  }
  return out;
}

/** The next single `c` (not doubled) after `from`, not preceded by a space; -1 if none. */
function findSingle(src: string, c: string, from: number): number {
  for (let k = from; k < src.length; k++) {
    if (src[k] === '\\') {
      k++;
      continue;
    }
    if (src[k] === c && src[k + 1] !== c && src[k - 1] !== c && src[k - 1] !== ' ') {
      if (c === '_' && k + 1 < src.length && /\w/.test(src[k + 1])) {
        continue;
      }
      return k;
    }
  }
  return -1;
}

/** The plain text of spans (accessibility labels, link labels). */
export function spanText(spans: Span[]): string {
  return spans
    .map((s) => {
      switch (s.kind) {
        case 'text':
        case 'code':
          return s.text;
        case 'bold':
        case 'italic':
          return spanText(s.children);
        case 'link': {
          const label = spanText(s.label);
          return label === s.url || !s.url ? label : `${label} (${s.url})`;
        }
      }
    })
    .join('');
}

/** Plain, compact Inbox preview; never interpret HTML or expose Markdown punctuation. */
export function markdownPreview(source: string): string {
  const plain = (blocks: Block[]): string => blocks.map(b => {
    switch (b.kind) {
      case 'paragraph': case 'heading': return spanText(b.spans);
      case 'code': return b.text;
      case 'list': return b.items.map(spanText).map(s => s.replace(/^\[[ xX]\]\s*/, '')).join(' ');
      case 'quote': return plain(b.blocks);
      case 'table': return [...b.headers.map(spanText), ...b.rows.flatMap(r => r.map(spanText))].join(' ');
      case 'rule': return '';
    }
  }).join(' ');
  return plain(parseMarkdown(source)).replace(/\s+/g, ' ').trim();
}
