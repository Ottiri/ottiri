// React Native's jest mock leaves AppState.currentState unset; the app starts in the
// foreground unless a test says otherwise.
import { AppState } from 'react-native';

beforeEach(() => {
  (AppState as { currentState: unknown }).currentState = 'active';
});

jest.mock('../src/terminal/NativeKeyboard', () => require('./mocks/terminalKeyboard'));
jest.mock('expo-file-system', () => require('./mocks/appearanceFileSystem'));
jest.mock('expo-system-ui', () => ({ setBackgroundColorAsync: jest.fn(async () => {}) }));
jest.mock('react-native/Libraries/Utilities/Appearance', () => require('./mocks/appearance').nativeAppearance);
// Use RN's real subscription hook, not the preset's constant-Light stub.
jest.unmock('react-native/Libraries/Utilities/useColorScheme');

beforeEach(() => {
  require('./mocks/appearanceFileSystem').appearanceFiles.reset();
  require('./mocks/appearance').appearanceNative.reset();
});
