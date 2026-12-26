// The app's config: app.json, plus what depends on the build machine.
//
// - The push plugin (plugins/withOttiriPush.js): the iOS entitlements, Info.plist keys and the
//   Notification Service Extension.
// - `OTTIRI_GOOGLE_SERVICES_JSON`: the Firebase config for FCM (never committed). Set only
//   when that file exists; without it the build has no Firebase project, and debug builds
//   use a fake push token.
// - A production build is refused with a placeholder key or a test override
//   (scripts/release-checks.js), unless `OTTIRI_TEST_BUILD=1` marks it as one for local tests.
// - `OTTIRI_BUILD_NUMBER`: the iOS build number (CFBundleVersion); every TestFlight upload
//   needs a higher one.
// - `OTTIRI_APPLE_TEAM_ID`: the Apple team that signs an iOS build for a device.
// The Android versionCode and release signing are read by Gradle at build time, not here
// (plugins/withAndroidRelease.js, scripts/android-release.sh).
const fs = require('fs');
const { configProblems } = require('./scripts/release-checks');

module.exports = ({ config }) => {
  if (process.env.NODE_ENV === 'production' && process.env.OTTIRI_TEST_BUILD !== '1') {
    const problems = configProblems();
    if (problems.length > 0) throw new Error(`Ottiri: no release build: ${problems.join('; ')}`);
  }
  const plugins = [...(config.plugins ?? []), './plugins/withOttiriPush'];
  const out = { ...config, plugins };
  const gs = process.env.OTTIRI_GOOGLE_SERVICES_JSON;
  if (gs && fs.existsSync(gs)) {
    out.android = { ...config.android, googleServicesFile: gs };
  }
  const build = process.env.OTTIRI_BUILD_NUMBER;
  const team = process.env.OTTIRI_APPLE_TEAM_ID;
  out.ios = {
    ...config.ios,
    ...(build ? { buildNumber: build } : {}),
    ...(team ? { appleTeamId: team } : {}),
  };
  return out;
};
