// Config plugin: push notifications on iOS. Android needs nothing here: the push
// module's manifest brings the service and the permission.
//
// - The app's entitlements: `aps-environment`, the App Group the Notification Service
//   Extension shares (`group.com.ottiri.app`), and the keychain groups. The app's own
//   group stays FIRST: it is the default group, where the existing seed key lives; the
//   shared group holds only the seal key.
// - Info.plist: `OttiriKeychainGroup` (read by the Rust seal vault) and `OttiriAppGroup`.
// - The extension target `NotificationService` (com.ottiri.app.NotificationService):
//   its Swift source and bridging header (modules/ottiri-push/ios-nse, copied into
//   ios/NotificationService), linked with the Rust core's OttiriFfiFramework.xcframework
//   (dead-stripped to the opener) and Security.framework, embedded in the app. No React Native.
//
// `OTTIRI_APS_ENVIRONMENT` (development | production; default development) picks the APNs
// environment of the entitlement.
const fs = require('fs');
const path = require('path');
const { withDangerousMod, withEntitlementsPlist, withInfoPlist, withXcodeProject } = require('expo/config-plugins');

const NSE = 'NotificationService';
const APP_GROUP = 'group.com.ottiri.app';
const SHARED_KEYCHAIN = '$(AppIdentifierPrefix)com.ottiri.app.shared';
const NSE_SOURCES = path.join(__dirname, '..', 'modules', 'ottiri-push', 'ios-nse');
const NSE_FILES = ['NotificationService.swift', 'ottiri_push.h', 'Info.plist', 'NotificationService.entitlements'];
const XCFRAMEWORK = '../modules/ottiri-ffi/OttiriFfiFramework.xcframework';
const DEPLOYMENT_TARGET = '16.4';

/** The app's entitlements, edited in place. */
function appEntitlements(ent, bundleId, apsEnvironment = 'development') {
  ent['aps-environment'] = apsEnvironment;
  const groups = new Set(ent['com.apple.security.application-groups'] ?? []);
  groups.add(APP_GROUP);
  ent['com.apple.security.application-groups'] = [...groups];
  const own = `$(AppIdentifierPrefix)${bundleId}`;
  const rest = (ent['keychain-access-groups'] ?? []).filter((g) => g !== own && g !== SHARED_KEYCHAIN);
  ent['keychain-access-groups'] = [own, SHARED_KEYCHAIN, ...rest];
  return ent;
}

/** The app's Info.plist keys, edited in place. */
function appInfoPlist(plist) {
  plist.OttiriKeychainGroup = SHARED_KEYCHAIN;
  plist.OttiriAppGroup = APP_GROUP;
  return plist;
}

const quoted = (s) => `"${s}"`;

/**
 * Sets the extension's version, build and signing team to the app's, on every run: an extension must match
 * its app's, and a prebuild without `--clean` keeps the target from the last run. Quoted: a
 * value with `$(`, spaces or most punctuation must be, or CocoaPods cannot read the project.
 */
function syncExtensionVersion(project, { version = '1.0.0', buildNumber = '1', teamId }) {
  const target = project.pbxTargetByName(NSE) || project.pbxTargetByName(quoted(NSE));
  if (!target) return project;
  const configs = project.pbxXCBuildConfigurationSection();
  for (const ref of project.pbxXCConfigurationList()[target.buildConfigurationList].buildConfigurations) {
    Object.assign(configs[ref.value].buildSettings, {
      MARKETING_VERSION: quoted(version),
      CURRENT_PROJECT_VERSION: quoted(buildNumber),
      // Signed like the app: Expo sets the app target's team from `ios.appleTeamId`, never ours.
      ...(teamId ? { DEVELOPMENT_TEAM: teamId, CODE_SIGN_STYLE: 'Automatic' } : {}),
    });
  }
  return project;
}

/**
 * Adds the extension target to `project` (an `xcode` project), then syncs its version;
 * idempotent.
 */
function addExtensionTarget(project, { bundleId, displayName, version = '1.0.0', buildNumber = '1', teamId }) {
  const objects = project.hash.project.objects;
  if (project.pbxTargetByName(NSE) || project.pbxTargetByName(quoted(NSE))) {
    return syncExtensionVersion(project, { version, buildNumber, teamId });
  }
  objects.PBXTargetDependency = objects.PBXTargetDependency ?? {};
  objects.PBXContainerItemProxy = objects.PBXContainerItemProxy ?? {};

  const group = project.addPbxGroup(NSE_FILES, NSE, NSE);
  const mainGroup = project.getFirstProject().firstProject.mainGroup;
  project.addToPbxGroup(group.uuid, mainGroup);

  const target = project.addTarget(NSE, 'app_extension', NSE, `${bundleId}.${NSE}`);
  project.addBuildPhase(['NotificationService.swift'], 'PBXSourcesBuildPhase', 'Sources', target.uuid);
  project.addBuildPhase([], 'PBXResourcesBuildPhase', 'Resources', target.uuid);
  const frameworks = project.addBuildPhase([], 'PBXFrameworksBuildPhase', 'Frameworks', target.uuid);
  project.addFramework('Security.framework', { target: target.uuid, link: true });
  const xcf = project.addFramework(XCFRAMEWORK, {
    target: target.uuid,
    link: true,
    customFramework: true,
    lastKnownFileType: 'wrapper.xcframework',
    sourceTree: 'SOURCE_ROOT',
  });
  // The embed phase the library made: name it as Xcode does, and make it copy into PlugIns.
  for (const [, phase] of Object.entries(objects.PBXCopyFilesBuildPhase ?? {})) {
    if (typeof phase === 'object' && phase.name === '"Copy Files"' && phase.dstSubfolderSpec === 13) {
      phase.name = '"Embed Foundation Extensions"';
    }
  }

  const configs = project.pbxXCBuildConfigurationSection();
  const listId = target.pbxNativeTarget.buildConfigurationList;
  const list = project.pbxXCConfigurationList()[listId];
  for (const ref of list.buildConfigurations) {
    const s = configs[ref.value].buildSettings;
    Object.assign(s, {
      INFOPLIST_FILE: quoted(`${NSE}/Info.plist`),
      CODE_SIGN_ENTITLEMENTS: quoted(`${NSE}/NotificationService.entitlements`),
      SWIFT_OBJC_BRIDGING_HEADER: quoted(`${NSE}/ottiri_push.h`),
      PRODUCT_BUNDLE_IDENTIFIER: quoted(`${bundleId}.${NSE}`),
      PRODUCT_NAME: quoted(NSE),
      SWIFT_VERSION: '5.0',
      IPHONEOS_DEPLOYMENT_TARGET: DEPLOYMENT_TARGET,
      TARGETED_DEVICE_FAMILY: quoted('1,2'),
      DEAD_CODE_STRIPPING: 'YES',
      CLANG_ENABLE_MODULES: 'YES',
      FRAMEWORK_SEARCH_PATHS: quoted('$(inherited) $(SRCROOT)/../modules/ottiri-ffi'),
      OTHER_LDFLAGS: quoted('$(inherited) -lc++ -lresolv'),
      OTTIRI_APP_DISPLAY_NAME: quoted(displayName),
      GENERATE_INFOPLIST_FILE: 'NO',
      SKIP_INSTALL: 'YES',
    });
  }
  void frameworks;
  void xcf;
  return syncExtensionVersion(project, { version, buildNumber, teamId });
}

const SIM_EXCLUDED_ARCHS = '"EXCLUDED_ARCHS[sdk=iphonesimulator*]"';

/**
 * The Rust core has no x86_64 simulator slice (modules/ottiri-ffi/ubrn.config.yaml): a build
 * for "any simulator" (or a Release simulator build) would link the app and the extension for
 * x86_64 too and fail. Set on the project, so both targets inherit it.
 */
function excludeSimulatorX86(project) {
  const configs = project.pbxXCBuildConfigurationSection();
  const listId = project.getFirstProject().firstProject.buildConfigurationList;
  for (const ref of project.pbxXCConfigurationList()[listId].buildConfigurations) {
    configs[ref.value].buildSettings[SIM_EXCLUDED_ARCHS] = 'x86_64';
  }
  return project;
}

const withOttiriPush = (config) => {
  const bundleId = config.ios?.bundleIdentifier ?? 'com.ottiri.app';
  const displayName = config.name ?? '';
  const version = config.version ?? '1.0.0';
  const buildNumber = config.ios?.buildNumber ?? '1';
  const teamId = config.ios?.appleTeamId;
  config = withEntitlementsPlist(config, (c) => {
    appEntitlements(c.modResults, bundleId, process.env.OTTIRI_APS_ENVIRONMENT || 'development');
    return c;
  });
  config = withInfoPlist(config, (c) => {
    appInfoPlist(c.modResults);
    return c;
  });
  config = withDangerousMod(config, [
    'ios',
    async (c) => {
      const dest = path.join(c.modRequest.platformProjectRoot, NSE);
      fs.mkdirSync(dest, { recursive: true });
      for (const f of NSE_FILES) {
        fs.copyFileSync(path.join(NSE_SOURCES, f), path.join(dest, f));
      }
      return c;
    },
  ]);
  config = withXcodeProject(config, (c) => {
    addExtensionTarget(c.modResults, { bundleId, displayName, version, buildNumber, teamId });
    excludeSimulatorX86(c.modResults);
    return c;
  });
  return config;
};

module.exports = withOttiriPush;
module.exports.appEntitlements = appEntitlements;
module.exports.appInfoPlist = appInfoPlist;
module.exports.addExtensionTarget = addExtensionTarget;
module.exports.excludeSimulatorX86 = excludeSimulatorX86;
module.exports.NSE = NSE;
module.exports.APP_GROUP = APP_GROUP;
module.exports.SHARED_KEYCHAIN = SHARED_KEYCHAIN;
