// Capability names are read in one place, the Rust core's HostFeatures (crates/ffi/src/caps.rs):
// the app gates on `host.features`, never on a capability string. A source scan, so a new gate
// cannot drift back to string checks.
import * as fs from 'fs';
import * as path from 'path';

/** Every capability name of ottiri-protocol's CAPABILITIES. */
const CAPABILITIES = [
  'call',
  'term',
  'daemon.upgrade',
  'daemon.stage',
  'term.relaunch',
  'launch.prefix',
  'agent.status',
  'agent.last-line',
  'ring',
  'ring.cjoin',
  'push',
  'session.stream',
  'term.mobile',
  'term.first-message',
  'agent.prompt',
  'term.stop',
  'term.commands',
  'term.persistent',
  'term.open-existing',
  'term.custom-title.mobile',
  // Agent access: read as HostFeatures.rights / rightsEdit; the phone's
  // own `push.asks-access` is sent by the core alone.
  'agent.control',
  'term.rights.mobile',
  'push.asks-access',
];

/**
 * Where a name is also something else: `push` is a tier of access (the Push Gateway's
 * `tier`), never the capability, in these files.
 */
const OTHER_MEANING: Record<string, string[]> = {
  push: [
    'src/ring/types.ts',
    'src/ring/native.ts',
    'src/gateway/gateway.ts',
  ],
};

function sources(dir: string): string[] {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) {
      return e.name === '__tests__' ? [] : sources(p);
    }
    return /\.tsx?$/.test(e.name) && !/\.test\.tsx?$/.test(e.name) && !e.name.endsWith('.generated.ts') ? [p] : [];
  });
}

describe('capability names', () => {
  it('appear in no app source as a string literal', () => {
    const files = sources(path.join(__dirname, '..'));
    expect(files.length).toBeGreaterThan(10);
    const found: string[] = [];
    for (const f of files) {
      // Comments may name capabilities (`term.mobile`); code may not.
      const src = fs
        .readFileSync(f, 'utf8')
        .replace(/\/\*[\s\S]*?\*\//g, '')
        .replace(/(^|\s)\/\/.*$/gm, '$1');
      for (const c of CAPABILITIES) {
        const esc = c.replace(/[.-]/g, (m) => `\\${m}`);
        const rel = path.relative(path.join(__dirname, '..', '..'), f).split(path.sep).join('/');
        if (new RegExp(`(['"\`])${esc}\\1`).test(src) && !OTHER_MEANING[c]?.includes(rel)) {
          found.push(`${rel}: ${c}`);
        }
      }
    }
    expect(found).toEqual([]);
  });
});
