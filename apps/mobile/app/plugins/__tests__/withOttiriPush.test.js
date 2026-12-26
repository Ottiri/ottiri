// The push config plugin on a pbxproj from `expo prebuild -p ios` of this app before
// the plugin (fixtures/template.pbxproj). iOS cannot be built on the dev machines: this and
// the CI's xcodebuild are the evidence until a Mac runs it.
const fs = require('fs');
const os = require('os');
const path = require('path');
const xcode = require('xcode');
const plugin = require('../withOttiriPush');

const { appEntitlements, appInfoPlist, addExtensionTarget, excludeSimulatorX86, NSE, APP_GROUP, SHARED_KEYCHAIN } =
  plugin;

function project() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ottiri-push-plugin-'));
  const file = path.join(dir, 'project.pbxproj');
  fs.copyFileSync(path.join(__dirname, 'fixtures', 'template.pbxproj'), file);
  const p = xcode.project(file);
  p.parseSync();
  return { p, file };
}

const unq = (s) => (typeof s === 'string' ? s.replace(/^"|"$/g, '') : s);

describe('withOttiriPush', () => {
  it('adds the extension target: sources, bridging header, the Rust core, dead stripping, embedded', () => {
    const { p, file } = project();
    addExtensionTarget(p, { bundleId: 'com.ottiri.app', displayName: 'Ottiri', version: '0.1.0' });
    // It survives a write and a read back.
    const text = p.writeSync();
    // CocoaPods' stricter parser rejects an unquoted value with `$(` (the `xcode` library reads it).
    expect(text).not.toMatch(/= \$\(/);
    fs.writeFileSync(file, text);
    const back = xcode.project(file);
    back.parseSync();
    const objects = back.hash.project.objects;
    const [targetId, target] = Object.entries(objects.PBXNativeTarget).find(
      ([, t]) => typeof t === 'object' && unq(t.name) === NSE,
    );
    expect(unq(target.productType)).toBe('com.apple.product-type.app-extension');
    const phases = target.buildPhases.map((b) => b.value);
    const phaseOf = (isa) => phases.map((id) => objects[isa]?.[id]).find(Boolean);
    const sources = phaseOf('PBXSourcesBuildPhase');
    const names = (ph) => ph.files.map((f) => f.comment);
    expect(names(sources).join(' ')).toContain('NotificationService.swift');
    const frameworks = names(phaseOf('PBXFrameworksBuildPhase')).join(' ');
    expect(frameworks).toContain('OttiriFfiFramework.xcframework');
    expect(frameworks).toContain('Security.framework');
    const xcf = Object.values(objects.PBXFileReference).find(
      (f) => typeof f === 'object' && unq(f.name) === 'OttiriFfiFramework.xcframework',
    );
    expect(unq(xcf.path)).toBe('../modules/ottiri-ffi/OttiriFfiFramework.xcframework');
    expect(xcf.lastKnownFileType).toBe('wrapper.xcframework');
    // Build settings, both configurations.
    const list = objects.XCConfigurationList[target.buildConfigurationList];
    expect(list.buildConfigurations).toHaveLength(2);
    for (const ref of list.buildConfigurations) {
      const s = objects.XCBuildConfiguration[ref.value].buildSettings;
      expect(unq(s.SWIFT_OBJC_BRIDGING_HEADER)).toBe('NotificationService/ottiri_push.h');
      expect(unq(s.INFOPLIST_FILE)).toBe('NotificationService/Info.plist');
      expect(unq(s.CODE_SIGN_ENTITLEMENTS)).toBe('NotificationService/NotificationService.entitlements');
      expect(unq(s.PRODUCT_BUNDLE_IDENTIFIER)).toBe('com.ottiri.app.NotificationService');
      expect(s.DEAD_CODE_STRIPPING).toBe('YES');
      expect(unq(s.OTTIRI_APP_DISPLAY_NAME)).toBe('Ottiri');
      expect(unq(s.MARKETING_VERSION)).toBe('0.1.0');
      expect(unq(s.CURRENT_PROJECT_VERSION)).toBe('1');
    }
    // The app embeds it in PlugIns and depends on it.
    const app = Object.values(objects.PBXNativeTarget).find(
      (t) => typeof t === 'object' && unq(t.productType) === 'com.apple.product-type.application',
    );
    const embed = app.buildPhases.map((b) => objects.PBXCopyFilesBuildPhase?.[b.value]).find(Boolean);
    expect(embed.dstSubfolderSpec).toBe(13);
    expect(embed.files.map((f) => f.comment).join(' ')).toContain('NotificationService.appex');
    const dep = objects.PBXTargetDependency[app.dependencies[0].value];
    expect(dep.target).toBe(targetId);
    // Idempotent: a second run adds nothing.
    const count = Object.keys(objects.PBXNativeTarget).length;
    addExtensionTarget(back, { bundleId: 'com.ottiri.app', displayName: 'x' });
    expect(Object.keys(back.hash.project.objects.PBXNativeTarget).length).toBe(count);
  });

  it("the extension is signed by the app's team, automatically", () => {
    const { p } = project();
    addExtensionTarget(p, { bundleId: 'com.ottiri.app', displayName: 'x', teamId: 'ABCDE12345' });
    const objects = p.hash.project.objects;
    const target = Object.values(objects.PBXNativeTarget).find((t) => typeof t === 'object' && unq(t.name) === NSE);
    for (const ref of objects.XCConfigurationList[target.buildConfigurationList].buildConfigurations) {
      const s = objects.XCBuildConfiguration[ref.value].buildSettings;
      expect(s.DEVELOPMENT_TEAM).toBe('ABCDE12345');
      expect(s.CODE_SIGN_STYLE).toBe('Automatic');
    }
  });

  it('a prebuild without --clean: the existing extension takes the new version and build', () => {
    const { p } = project();
    addExtensionTarget(p, { bundleId: 'com.ottiri.app', displayName: 'x', version: '0.1.0' });
    addExtensionTarget(p, { bundleId: 'com.ottiri.app', displayName: 'x', version: '0.2.0', buildNumber: '7' });
    const objects = p.hash.project.objects;
    const target = Object.values(objects.PBXNativeTarget).find((t) => typeof t === 'object' && unq(t.name) === NSE);
    const refs = objects.XCConfigurationList[target.buildConfigurationList].buildConfigurations;
    expect(refs).toHaveLength(2);
    for (const ref of refs) {
      const s = objects.XCBuildConfiguration[ref.value].buildSettings;
      expect(unq(s.MARKETING_VERSION)).toBe('0.2.0');
      expect(unq(s.CURRENT_PROJECT_VERSION)).toBe('7');
    }
    expect(p.writeSync()).not.toMatch(/= \$\(/);
  });

  it('no x86_64 simulator slice: the project (both configurations) excludes it, the targets inherit it', () => {
    const { p } = project();
    excludeSimulatorX86(p);
    const objects = p.hash.project.objects;
    const proj = Object.values(objects.PBXProject).find((o) => typeof o === 'object');
    const list = objects.XCConfigurationList[proj.buildConfigurationList];
    expect(list.buildConfigurations).toHaveLength(2);
    for (const ref of list.buildConfigurations) {
      expect(objects.XCBuildConfiguration[ref.value].buildSettings['"EXCLUDED_ARCHS[sdk=iphonesimulator*]"']).toBe('x86_64');
    }
    expect(p.writeSync()).toContain('"EXCLUDED_ARCHS[sdk=iphonesimulator*]" = x86_64;');
  });

  it("the app's entitlements: push, the App Group, and its own keychain group first", () => {
    const e = appEntitlements(
      { 'keychain-access-groups': ['$(AppIdentifierPrefix)other', SHARED_KEYCHAIN] },
      'com.ottiri.app',
      'production',
    );
    expect(e['aps-environment']).toBe('production');
    expect(e['com.apple.security.application-groups']).toEqual([APP_GROUP]);
    // The default group (the first) stays the app's own: the seed key is found there.
    expect(e['keychain-access-groups']).toEqual([
      '$(AppIdentifierPrefix)com.ottiri.app',
      SHARED_KEYCHAIN,
      '$(AppIdentifierPrefix)other',
    ]);
    expect(appEntitlements({}, 'com.ottiri.app')['aps-environment']).toBe('development');
  });

  it("the extension's own files: the shared groups only, the extension point, the group keys", () => {
    const dir = path.join(__dirname, '..', '..', 'modules', 'ottiri-push', 'ios-nse');
    const ent = fs.readFileSync(path.join(dir, 'NotificationService.entitlements'), 'utf8');
    expect(ent).toContain(APP_GROUP);
    expect(ent).toContain('$(AppIdentifierPrefix)com.ottiri.app.shared');
    expect(ent).not.toContain('<string>$(AppIdentifierPrefix)com.ottiri.app</string>');
    const info = fs.readFileSync(path.join(dir, 'Info.plist'), 'utf8');
    expect(info).toContain('com.apple.usernotifications.service');
    expect(info).toContain('<key>OttiriKeychainGroup</key>');
    expect(info).toContain('<key>OttiriAppGroup</key>');
  });

  it('adopts the UIKit scene lifecycle (iOS 27 asserts at launch without it; SDK 58 makes it the default)', () => {
    const app = require('../../app.json');
    const bp = app.expo.plugins.find((p) => Array.isArray(p) && p[0] === 'expo-build-properties');
    expect(bp[1].ios.enableSceneSupport).toBe(true);
  });

  it('Info.plist keys of the app', () => {
    expect(appInfoPlist({})).toEqual({ OttiriKeychainGroup: SHARED_KEYCHAIN, OttiriAppGroup: APP_GROUP });
  });

  it('googleServicesFile only when the env file exists', () => {
    const appConfig = require('../../app.config.js');
    const base = { name: 'x', plugins: ['expo-router'], android: { package: 'com.ottiri.app' } };
    const before = process.env.OTTIRI_GOOGLE_SERVICES_JSON;
    try {
      delete process.env.OTTIRI_GOOGLE_SERVICES_JSON;
      let c = appConfig({ config: base });
      expect(c.android.googleServicesFile).toBeUndefined();
      expect(c.plugins).toEqual(['expo-router', './plugins/withOttiriPush']);
      process.env.OTTIRI_GOOGLE_SERVICES_JSON = '/nonexistent/google-services.json';
      c = appConfig({ config: base });
      expect(c.android.googleServicesFile).toBeUndefined();
      const f = path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'gs-')), 'google-services.json');
      fs.writeFileSync(f, '{}');
      process.env.OTTIRI_GOOGLE_SERVICES_JSON = f;
      c = appConfig({ config: base });
      expect(c.android.googleServicesFile).toBe(f);
      expect(c.android.package).toBe('com.ottiri.app');
    } finally {
      if (before === undefined) delete process.env.OTTIRI_GOOGLE_SERVICES_JSON;
      else process.env.OTTIRI_GOOGLE_SERVICES_JSON = before;
    }
  });
});
