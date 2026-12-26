#!/usr/bin/env node
// Writes src/licences.generated.json: the software built into the app, with its licence texts
// (the app shows them under About, Licences). Run it again after a dependency changed:
//
//   node scripts/licences.mjs
//
// JavaScript: the packages in the release bundles of both systems, from their source maps.
// Native: packages with Android or iOS code, and the Rust core's crates. The rest is named here.
import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const app = join(dirname(fileURLToPath(import.meta.url)), '..');
const out = join(app, 'src/licences.generated.json');
const run = (cmd, args, opts = {}) => execFileSync(cmd, args, { encoding: 'utf8', maxBuffer: 1 << 28, cwd: app, stdio: ['ignore', 'pipe', 'inherit'], ...opts });

/** The licence files of a package directory, joined. */
function licenceText(dir) {
  const names = readdirSync(dir).filter((n) => /^(licen[cs]e|copying|unlicense)([-._].*)?$/i.test(n)).sort();
  return names.map((n) => readFileSync(join(dir, n), 'utf8').replace(/\r\n/g, '\n').trim()).filter(Boolean).join('\n\n----\n\n');
}

const standard = {
  MIT: (who) => `MIT License\n\nCopyright (c) ${who}\n\nPermission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:\n\nThe above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.\n\nTHE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.`,
};

const found = new Map(); // "name version" -> { licence, text, who }
function add(name, version, licence, text, who = '', source = '') {
  // The MPL asks to say where the source is.
  const mpl = /MPL-2\.0/.test(licence) ? `Source: ${source}\n\n${text || readFileSync(join(app, 'scripts/licence-texts/MPL-2.0.txt'), 'utf8').trim()}` : text;
  found.set(version ? `${name} ${version}` : name, { licence, text: mpl, who });
}

// ---- npm --------------------------------------------------------------------------------
const packages = new Set();
const work = mkdtempSync(join(tmpdir(), 'ottiri-licences-'));
try {
  for (const os of ['android', 'ios']) {
    const map = join(work, `${os}.map`);
    run('npx', ['expo', 'export:embed', '--platform', os, '--dev', 'false', '--entry-file', 'node_modules/expo-router/entry.js',
      '--bundle-output', join(work, `${os}.js`), '--sourcemap-output', map, '--assets-dest', join(work, os)],
    { env: { ...process.env, NODE_ENV: 'production', OTTIRI_TEST_BUILD: '1', TMPDIR: work } });
    for (const source of JSON.parse(readFileSync(map, 'utf8')).sources) {
      const m = /^(.*node_modules\/(?:@[^/]+\/)?[^/]+)\//.exec(source);
      if (m) packages.add(m[1].slice(m[1].indexOf('node_modules/')));
    }
  }
} finally {
  rmSync(work, { recursive: true, force: true });
}
const lock = JSON.parse(readFileSync(join(app, 'package-lock.json'), 'utf8'));
for (const [p, entry] of Object.entries(lock.packages)) {
  const dir = join(app, p);
  if (!p.startsWith('node_modules/') || entry.dev || entry.link || !existsSync(dir)) continue;
  const native = (d) => existsSync(d) && readdirSync(d).some((n) => n.endsWith('.podspec'));
  if (native(dir) || native(join(dir, 'ios')) || existsSync(join(dir, 'android/build.gradle'))) packages.add(p);
}
packages.add('node_modules/@xterm/xterm').add('node_modules/@xterm/addon-fit'); // in the terminal page
for (const p of packages) {
  const dir = join(app, p);
  if (!existsSync(join(dir, 'package.json'))) continue;
  const j = JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8'));
  if (!j.version || j.private && j.name.startsWith('ottiri-')) continue;
  const who = typeof j.author === 'string' ? j.author : j.author?.name ?? '';
  const licence = typeof j.license === 'string' ? j.license : j.license?.type ?? 'unknown';
  add(j.name, j.version, licence, licenceText(dir), who, `https://www.npmjs.com/package/${j.name}/v/${j.version}`);
}

// ---- Rust -------------------------------------------------------------------------------
const crate = join(app, '../crates/ffi');
const meta = JSON.parse(run('cargo', ['metadata', '--locked', '--format-version', '1'], { cwd: crate }));
const byId = new Map(meta.packages.map((p) => [`${p.name} ${p.version}`, p]));
for (const target of ['aarch64-linux-android', 'x86_64-linux-android', 'aarch64-apple-ios']) {
  const lines = run('cargo', ['tree', '--locked', '-e', 'normal', '--target', target, '--prefix', 'none', '--format', '{p}'], { cwd: crate }).split('\n');
  for (const line of lines) {
    const m = /^(\S+) v(\S+)/.exec(line);
    const p = m && byId.get(`${m[1]} ${m[2]}`);
    if (!p || p.source === null) continue; // our own
    add(p.name, p.version, p.license ?? 'unknown', licenceText(dirname(p.manifest_path)), (p.authors ?? []).join(', '), `https://crates.io/crates/${p.name}/${p.version}`);
  }
}

// ---- Not a package ----------------------------------------------------------------------
const apache = meta.packages.map((p) => join(dirname(p.manifest_path), 'LICENSE-APACHE'))
  .filter((f) => existsSync(f)).map((f) => readFileSync(f, 'utf8').replace(/\r\n/g, '\n').trim())
  .find((t) => /^\s*Apache License\s+Version 2\.0/.test(t) && t.includes('END OF TERMS'));
if (!apache) throw new Error('no Apache 2.0 text among the crates');
add('Inter', '', 'OFL-1.1', readFileSync(join(app, 'assets/fonts/inter-LICENSE.txt'), 'utf8').trim());
add('Lucide icons', '', 'ISC', `ISC License\n\nCopyright (c) for portions of Lucide are held by Cole Bemis 2013-2022 as part of Feather (MIT). All other copyright (c) for Lucide are held by Lucide Contributors 2022.\n\nPermission to use, copy, modify, and/or distribute this software for any purpose with or without fee is hereby granted, provided that the above copyright notice and this permission notice appear in all copies.\n\nTHE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.\n\n----\n\nFeather: ${standard.MIT('2013-2022 Cole Bemis')}`);
add('Hermes', '', 'MIT', standard.MIT('Meta Platforms, Inc. and affiliates'));
add('Rust standard library', '', 'MIT OR Apache-2.0', `${standard.MIT('The Rust Project Contributors')}\n\n----\n\n${apache}`);
for (const n of ['AndroidX', 'Firebase Cloud Messaging for Android', 'Fresco', 'Kotlin', 'OkHttp and Okio', 'ML Kit and CameraX']) add(n, '', 'Apache-2.0', apache);

// ---- Out --------------------------------------------------------------------------------
const texts = [];
const index = new Map();
const list = [...found].sort(([a], [b]) => a.toLowerCase() < b.toLowerCase() ? -1 : 1).map(([name, v]) => {
  // A package that names its licence but ships no text gets the standard one.
  const text = v.text || (/Apache-2\.0/.test(v.licence) && !/MIT/.test(v.licence) ? apache : standard.MIT(v.who || `the authors of ${name}`));
  if (!v.text && !/MIT|Apache-2\.0/.test(v.licence)) throw new Error(`${name}: ${v.licence}, and no licence text`);
  if (!index.has(text)) { index.set(text, texts.length); texts.push(text); }
  return { name, licence: v.licence.replace(/\//g, ' OR '), text: index.get(text) };
});
writeFileSync(out, JSON.stringify({ packages: list, texts }) + '\n');
console.log(`${list.length} entries, ${texts.length} texts, ${readFileSync(out).length} bytes`);
const unusual = [...new Set(list.map((p) => p.licence))].sort();
console.log(unusual.join('\n'));
