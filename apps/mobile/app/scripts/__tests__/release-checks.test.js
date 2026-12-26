const { spawnSync } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { builtProblems, configProblems, gatewayKey, hits, sourceProblems } = require('../release-checks');

const real = { placeholder: 'P', key: 'A'.repeat(43) };

it('refuses the placeholder key, a malformed key and every override', () => {
  expect(configProblems({}, real)).toEqual([]);
  expect(configProblems({ EXPO_PUBLIC_FAKE_RING: '0' }, real)).toEqual([]);
  expect(configProblems({}, { placeholder: 'P', key: 'P' })[0]).toContain('placeholder');
  expect(configProblems({}, { placeholder: 'P', key: 'short' })[0]).toContain('not a public key');
  const env = { EXPO_PUBLIC_GATEWAY_URL: 'http://127.0.0.1:1', EXPO_PUBLIC_GATEWAY_KEYS: 'k', EXPO_PUBLIC_HOSTED_RELAY_URL: 'ws://127.0.0.1:1', EXPO_PUBLIC_FAKE_RING: '1' };
  expect(configProblems(env, real)).toHaveLength(4);
});

it('reads the key the app is built with', () => {
  const { GATEWAY_PUBLIC_KEY, GATEWAY_PUBLIC_KEY_PLACEHOLDER } = require('../../src/gateway/config');
  expect(gatewayKey()).toEqual({ key: GATEWAY_PUBLIC_KEY, placeholder: GATEWAY_PUBLIC_KEY_PLACEHOLDER });
});

it('a production build is refused by app.config.js too, a marked test build is not', () => {
  const load = (env) => spawnSync(process.execPath, ['-e', "require('./app.config.js')({config:{plugins:[]}})"], {
    cwd: path.join(__dirname, '../..'), encoding: 'utf8', env: { PATH: process.env.PATH, ...env } });
  const over = { EXPO_PUBLIC_HOSTED_RELAY_URL: 'ws://127.0.0.1:1' };
  const refused = load({ NODE_ENV: 'production', ...over });
  expect(refused.status).not.toBe(0);
  expect(refused.stderr).toContain('EXPO_PUBLIC_HOSTED_RELAY_URL is set');
  expect(load({ NODE_ENV: 'production', OTTIRI_TEST_BUILD: '1', ...over }).status).toBe(0);
  expect(load({ NODE_ENV: 'development' }).status).toBe(0);
});

it('no development server is in the source', () => {
  expect(sourceProblems()).toEqual([]);
});

it('finds them in built files, also between binary bytes and in an archive', () => {
  expect(hits(Buffer.from('\0\xffwss://relay.example.workers.dev\0', 'latin1'))).toEqual(['workers.dev']);
  expect(hits(Buffer.from('wss://relay.ottiri.com com.ottiri.app'))).toEqual([]);
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ottiri-checks-'));
  try {
    fs.writeFileSync(path.join(dir, 'main.jsbundle'), 'x https://push.example.workers.dev y');
    spawnSync('zip', ['-q', 'a.apk', 'main.jsbundle'], { cwd: dir });
    expect(builtProblems([path.join(dir, 'a.apk')])).toEqual(['a.apk:main.jsbundle: workers.dev']);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
