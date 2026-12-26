// What a build of Ottiri must be before it may leave this machine.
//
//   node scripts/release-checks.js config            # the settings a release build is made with
//   node scripts/release-checks.js source            # no development server in the source
//   node scripts/release-checks.js built <file…>     # the same in built files, archives unpacked
//
// `app.config.js` runs the first check whenever the JavaScript of a production build is made, so
// a release made without the scripts is refused too. OTTIRI_TEST_BUILD=1 marks a build for local
// tests: it may have the EXPO_PUBLIC_* overrides and must never be uploaded.
const { execFileSync } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');

const app = path.join(__dirname, '..');
const mobile = path.join(app, '..');

/** Only a test build may have these. */
const OVERRIDES = ['EXPO_PUBLIC_GATEWAY_URL', 'EXPO_PUBLIC_GATEWAY_KEYS', 'EXPO_PUBLIC_HOSTED_RELAY_URL', 'EXPO_PUBLIC_FAKE_RING'];

function gatewayKey() {
  const source = fs.readFileSync(path.join(app, 'src/gateway/config.ts'), 'utf8');
  const placeholder = /GATEWAY_PUBLIC_KEY_PLACEHOLDER = '([^']+)'/.exec(source)?.[1];
  const value = /export const GATEWAY_PUBLIC_KEY: string = ([^;]+);/.exec(source)?.[1];
  if (!placeholder || !value) throw new Error('src/gateway/config.ts: GATEWAY_PUBLIC_KEY not found');
  return { placeholder, key: value === 'GATEWAY_PUBLIC_KEY_PLACEHOLDER' ? placeholder : value.replace(/^'|'$/g, '') };
}

/** Why no release may be built with these settings; empty: it may. */
function configProblems(env = process.env, gateway = gatewayKey()) {
  const problems = [];
  if (gateway.key === gateway.placeholder) {
    problems.push('the Push Gateway\'s public key is still a placeholder: set GATEWAY_PUBLIC_KEY in src/gateway/config.ts');
  } else if (!/^[A-Za-z0-9_-]{43}$/.test(gateway.key)) {
    problems.push('GATEWAY_PUBLIC_KEY in src/gateway/config.ts is not a public key (43 characters of base64url)');
  }
  for (const name of OVERRIDES) {
    const value = (env[name] ?? '').trim();
    if (value !== '' && !(name === 'EXPO_PUBLIC_FAKE_RING' && value === '0')) problems.push(`${name} is set: only a test build may have it`);
  }
  return problems;
}

/** Addresses of Workers that are not the released service. */
const FORBIDDEN = /workers\.dev/gi;

function hits(buffer) {
  // latin1: one character per byte, so a binary keeps its strings.
  return [...new Set(buffer.toString('latin1').match(FORBIDDEN) ?? [])];
}

const SKIP = new Set(['node_modules', 'target', 'build', '.expo', 'Pods', '.git']);

function* files(dir, skip = SKIP) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (skip.has(entry.name)) continue;
    const file = path.join(dir, entry.name);
    if (entry.isDirectory()) yield* files(file, skip);
    else if (entry.isFile()) yield file;
  }
}

/** The source of apps/mobile, without what a build generates. The rule itself stands in two files. */
function sourceProblems() {
  const own = new Set([__filename, path.join(__dirname, '__tests__', 'release-checks.test.js')]);
  const generated = [path.join(app, 'android'), path.join(app, 'ios')];
  const problems = [];
  for (const file of files(mobile)) {
    if (own.has(file) || generated.some((d) => file.startsWith(d + path.sep)) || file.includes('.xcframework' + path.sep) || /\.(a|so)$/.test(file)) continue;
    for (const hit of hits(fs.readFileSync(file))) problems.push(`${path.relative(mobile, file)}: ${hit}`);
  }
  return problems;
}

/** Built files; an app archive is unpacked and every file in it read. */
function builtProblems(paths) {
  const problems = [];
  for (const file of paths) {
    if (/\.(apk|aab|ipa|zip)$/.test(file)) {
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ottiri-built-'));
      try {
        execFileSync('unzip', ['-q', '-o', path.resolve(file), '-d', dir]);
        for (const f of files(dir, new Set())) {
          for (const hit of hits(fs.readFileSync(f))) problems.push(`${path.basename(file)}:${path.relative(dir, f)}: ${hit}`);
        }
      } finally {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    } else if (fs.statSync(file).isDirectory()) {
      for (const f of files(file, new Set())) for (const hit of hits(fs.readFileSync(f))) problems.push(`${f}: ${hit}`);
    } else {
      for (const hit of hits(fs.readFileSync(file))) problems.push(`${file}: ${hit}`);
    }
  }
  return problems;
}

module.exports = { OVERRIDES, gatewayKey, configProblems, hits, sourceProblems, builtProblems };

if (require.main === module) {
  const [what, ...rest] = process.argv.slice(2);
  const run = { config: () => configProblems(), source: sourceProblems, built: () => builtProblems(rest) }[what];
  if (!run || (what === 'built' && rest.length === 0)) {
    console.error('usage: release-checks.js config | source | built <file…>');
    process.exit(2);
  }
  const problems = run();
  if (problems.length > 0) {
    console.error(`release-checks ${what}: refused`);
    for (const p of problems) console.error(`  ${p}`);
    process.exit(1);
  }
  console.log(`release-checks ${what}: ok`);
}
