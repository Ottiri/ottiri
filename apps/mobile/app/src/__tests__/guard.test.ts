import * as fs from 'fs';
import * as path from 'path';

function files(dir: string): string[] {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const p = path.join(dir, e.name);
    return e.isDirectory() ? files(p) : /\.(ts|tsx|js)$/.test(e.name) ? [p] : [];
  });
}

describe('the native seam', () => {
  it('only src/ring/native.ts imports ottiri-ffi', () => {
    const src = path.join(__dirname, '..');
    const importers = files(src)
      .filter((f) => !f.includes('__tests__'))
      .filter((f) => /from ['"]ottiri-ffi['"]|require\(['"]ottiri-ffi['"]\)/.test(fs.readFileSync(f, 'utf8')))
      .map((f) => path.relative(src, f));
    expect(importers).toEqual([path.join('ring', 'native.ts')]);
  });

});
