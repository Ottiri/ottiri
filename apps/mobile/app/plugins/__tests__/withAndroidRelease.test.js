const fs = require('fs');
const path = require('path');
const { releaseGradle, ARCHITECTURES, MARK } = require('../withAndroidRelease');

// What `expo prebuild` generates for this app without the plugin (Expo SDK 57).
const template = fs.readFileSync(path.join(__dirname, 'fixtures', 'app-build.gradle'), 'utf8');

/** The body of `name { … }` at this indent inside `block`. */
function section(source, header, indent) {
  const start = source.indexOf(`${indent}${header} {\n`);
  expect(start).toBeGreaterThanOrEqual(0);
  const end = source.indexOf(`\n${indent}}\n`, start);
  return source.slice(start, end);
}

describe('releaseGradle', () => {
  const out = releaseGradle(template);

  it('takes the versionCode from the build and keeps the versionName of app.json', () => {
    expect(out).toContain('        versionCode ottiriVersionCode()\n');
    expect(out).not.toMatch(/versionCode\s+\d/);
    expect(out).toContain('ottiriSetting("OTTIRI_VERSION_CODE", "ottiri.versionCode")');
    expect(out).toContain('2100000000');
    const { version } = require('../../app.json').expo;
    expect(template).toContain(`versionName "${version}"`);
    expect(out).toContain(`versionName "${version}"`);
  });

  it('signs release builds with the release config only', () => {
    const types = section(out, 'buildTypes', '    ');
    const release = types.slice(types.indexOf('        release {'));
    expect(release).toContain('signingConfig signingConfigs.release');
    expect(release).not.toContain('signingConfigs.debug');
    // Debug builds keep the debug key.
    expect(types.slice(0, types.indexOf('        release {'))).toMatch(/signingConfig\s*=?\s*signingConfigs\.debug/);
    const configs = section(out, 'signingConfigs', '    ');
    expect(configs).toContain("storeFile file('debug.keystore')");
    expect(configs).toContain('storeFile ottiriSigning.storeFile');
  });

  it('reads the key from a path outside the repository and holds no secret itself', () => {
    expect(out).toContain('ottiriSetting("OTTIRI_ANDROID_SIGNING_PROPERTIES", "ottiri.signingProperties")');
    expect(out).toContain('must be outside the repository');
    const added = out.slice(out.indexOf(MARK), out.indexOf('\nandroid {'));
    expect(added).not.toMatch(/\.jks|password\s*[:=]\s*['"]/i);
  });

  it('fails a release build without the key or the versionCode', () => {
    expect(out).toContain('gradle.taskGraph.whenReady');
    expect(out).toContain('needs the release signing key');
    expect(out).toContain('A release build is never signed with the debug key.');
    expect(out).toContain('a release build needs a versionCode');
  });

  it('changes nothing else and is idempotent', () => {
    expect(releaseGradle(out)).toBe(out);
    const kept = template.split('\n').filter((l) => !/versionCode 1|signingConfigs\.debug/.test(l));
    for (const line of kept) expect(out).toContain(line);
  });

  it('fails visibly if the template changes', () => {
    expect(() => releaseGradle('android {\n}\n')).toThrow(/versionCode/);
    expect(() => releaseGradle(template.replace('versionCode 1', 'versionCode 1\n        versionCode 2'))).toThrow(/versionCode/);
    expect(() => releaseGradle(template.replace(/signingConfigs \{/, 'signing {'))).toThrow(/signingConfigs/);
    const twice = template.replace(/(        release \{\n)/, '$1            signingConfig signingConfigs.debug\n');
    expect(() => releaseGradle(twice)).toThrow(/debug key/);
  });

  it('builds only the ABIs the Rust core is built for', () => {
    const ubrn = fs.readFileSync(path.join(__dirname, '..', '..', 'modules', 'ottiri-ffi', 'ubrn.config.yaml'), 'utf8');
    const targets = ubrn.slice(ubrn.indexOf('android:'), ubrn.indexOf('ios:')).match(/^\s+- (\S+)$/gm).map((l) => l.trim().slice(2));
    expect(ARCHITECTURES.split(',').sort()).toEqual(targets.sort());
  });
});
