// Config plugin: WRITE_EXTERNAL_STORAGE only up to Android 9 (API 28).
//
// expo-image-picker asks for it together with CAMERA before taking a photo on Android below
// 10 (`ensureCameraPermissionsAreGranted`), so blocking it would break Take photo there.
// From Android 10 on nothing in the app needs it. Its libraries (expo-image-picker,
// expo-file-system) declare it up to API 32 together with READ_EXTERNAL_STORAGE; this
// replaces their bound with 28. READ_EXTERNAL_STORAGE and READ_MEDIA_* stay blocked in
// app.json (the library uses the system Photo Picker).
const { withAndroidManifest } = require('expo/config-plugins');

const WRITE = 'android.permission.WRITE_EXTERNAL_STORAGE';
const MAX_SDK = '28';

module.exports = function withCameraStorageLegacy(config) {
  return withAndroidManifest(config, (c) => {
    const manifest = c.modResults.manifest;
    manifest.$ = manifest.$ ?? {};
    manifest.$['xmlns:tools'] = manifest.$['xmlns:tools'] ?? 'http://schemas.android.com/tools';
    const perms = (manifest['uses-permission'] ?? []).filter((p) => p.$?.['android:name'] !== WRITE);
    perms.push({
      $: {
        'android:name': WRITE,
        'android:maxSdkVersion': MAX_SDK,
        'tools:replace': 'android:maxSdkVersion',
      },
    });
    manifest['uses-permission'] = perms;
    return c;
  });
};
