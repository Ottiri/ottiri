/** @type {import('jest').Config} */
module.exports = {
  preset: 'jest-expo',
  // The Rust core is native: no test may load it (see src/ring/native.ts).
  moduleNameMapper: {
    '^ottiri-ffi$': '<rootDir>/test/ottiri-ffi-unavailable.js',
    // A native view: tests play the page through the mock.
    '^react-native-webview$': '<rootDir>/test/mocks/react-native-webview.tsx',
  },
  setupFilesAfterEnv: ['<rootDir>/test/setup.ts'],
  testPathIgnorePatterns: ['/node_modules/', '/android/', '/ios/', '/modules/'],
};
