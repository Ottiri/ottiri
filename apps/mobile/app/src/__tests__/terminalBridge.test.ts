import { CHUNK, chunk, decodePageMsg, injection, type HostMsg } from '../terminal/bridge';

describe('decodePageMsg', () => {
  test('round trips', () => {
    const msgs = [
      { t: 'ready' },
      { t: 'fit', cols: 1, rows: 1000 },
      { t: 'fit', cols: 80, rows: 24 },
      { t: 'tap' },
      { t: 'history', older: true, newer: false, alternate: false },
      { t: 'modes', appCursor: true },
      { t: 'modes', appCursor: false },
    ];
    for (const m of msgs) expect(decodePageMsg(JSON.stringify(m))).toEqual(m);
  });

  test('drops extra fields', () => {
    expect(decodePageMsg('{"t":"ready","x":1}')).toEqual({ t: 'ready' });
    const id = '0b5a1c1e-0000-4000-8000-00000000000f';
    expect(decodePageMsg(JSON.stringify({ t: 'artifact', id }))).toEqual({ t: 'artifact', id });
    expect(decodePageMsg(JSON.stringify({ t: 'artifact', id, guess: true }))).toEqual({ t: 'artifact', id, guess: true });
    expect(decodePageMsg('{"t":"artifact","id":"../x"}')).toBeNull();
    expect(decodePageMsg('{"t":"tap","s":"a"}')).toEqual({ t: 'tap' });
  });

  test('unknown or malformed is null', () => {
    for (const raw of [
      '',
      'not json',
      '{',
      'null',
      '1',
      '"ready"',
      '[]',
      '[{"t":"ready"}]',
      '{}',
      '{"t":"nope"}',
      '{"t":7}',
      '{"t":"fit","cols":0,"rows":10}',
      '{"t":"fit","cols":1001,"rows":10}',
      '{"t":"fit","cols":10,"rows":-1}',
      '{"t":"fit","cols":10.5,"rows":10}',
      '{"t":"fit","cols":"10","rows":10}',
      '{"t":"fit","cols":10}',
      '{"t":"history","older":1,"newer":true,"alternate":false}',
      '{"t":"history","older":true,"newer":false}',
      '{"t":"history","action":"older"}',
      '{"t":"display","fontSize":13,"fitWidth":false}',
      // The page never sends input.
      '{"t":"data","s":"a"}',
      '{"t":"data"}',
      '{"t":"modes","appCursor":"true"}',
      '{"t":"modes","appCursor":1}',
      '{"t":"modes"}',
    ]) {
      expect(decodePageMsg(raw)).toBeNull();
    }
  });
});

describe('injection', () => {
  function run(script: string): unknown[] {
    const got: unknown[] = [];
    const win = { ottiriRecv: (s: unknown) => got.push(s) };
    // eslint-disable-next-line no-new-func
    const result = new Function('window', `return eval(${JSON.stringify(script)});`)(win);
    expect(result).toBe(true);
    return got;
  }

  test('calls ottiriRecv with the JSON of the message', () => {
    const msgs: HostMsg[] = [
      { t: 'out', b64: 'aGk=' },
      { t: 'size', cols: 80, rows: 24 },
      { t: 'reset' },
    ];
    for (const m of msgs) expect(run(injection(m))).toEqual([JSON.stringify(m)]);
  });

  test('hostile text stays data', () => {
    const evil = `"'\`);alert(1);//</script><script>x()</script>\u2028\u2029\\`;
    const m = { t: 'out', b64: evil } as HostMsg;
    const s = injection(m);
    expect(s).not.toContain('</script');
    expect(s).not.toContain('\u2028');
    expect(s).not.toContain('\u2029');
    expect(s.endsWith('true;')).toBe(true);
    expect(run(s)).toEqual([JSON.stringify(m)]);
  });

  test('does nothing before the page is ready', () => {
    // eslint-disable-next-line no-new-func
    const result = new Function(
      'window',
      `return eval(${JSON.stringify(injection({ t: 'reset' }))});`,
    )({});
    expect(result).toBe(true);
  });
});

describe('chunk', () => {
  test('empty input', () => {
    expect(chunk('')).toEqual([]);
  });

  test('pieces are at most max, multiples of 4, and decode on their own', () => {
    const bytes = Buffer.alloc(1000);
    for (let i = 0; i < bytes.length; i++) bytes[i] = (i * 37) % 256;
    const b64 = bytes.toString('base64');
    for (const max of [4, 5, 7, 8, 100, 1336, 1337, 2000]) {
      const pieces = chunk(b64, max);
      expect(pieces.join('')).toBe(b64);
      for (const p of pieces) {
        expect(p.length).toBeLessThanOrEqual(max);
        expect(p.length % 4).toBe(0);
        expect(Buffer.from(p, 'base64').toString('base64')).toBe(p);
      }
      expect(Buffer.concat(pieces.map((p) => Buffer.from(p, 'base64')))).toEqual(bytes);
    }
  });

  test('the default is 256 KiB', () => {
    expect(CHUNK).toBe(256 * 1024);
    const b64 = 'A'.repeat(CHUNK * 2 + 8);
    expect(chunk(b64).map((p) => p.length)).toEqual([CHUNK, CHUNK, 8]);
  });
});
