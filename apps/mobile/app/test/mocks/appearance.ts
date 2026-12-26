import type { ColorSchemeName } from 'react-native';
type Scheme = 'light' | 'dark' | null;
type Listener = (event: { colorScheme: Scheme }) => void;
let cached: Scheme = 'light';
const listeners = new Set<Listener>();
export const nativeAppearance = {
  getColorScheme: jest.fn(() => cached),
  setColorScheme: jest.fn((scheme: ColorSchemeName) => {
    // Clearing the native override is asynchronous. Its immediate getter can still be
    // the old forced value; only emit() delivers the later actual native notification.
    if (scheme === 'light' || scheme === 'dark') cached = scheme;
  }),
  addChangeListener: jest.fn((listener: Listener) => {
    listeners.add(listener);
    return { remove: () => listeners.delete(listener) };
  }),
};
export const appearanceNative = {
  reset(scheme: Scheme = 'light') {
    cached = scheme;
    listeners.clear();
    nativeAppearance.getColorScheme.mockClear();
    nativeAppearance.setColorScheme.mockClear();
    nativeAppearance.addChangeListener.mockClear();
  },
  emit(scheme: Scheme) {
    cached = scheme;
    [...listeners].forEach((listener) => listener({ colorScheme: scheme }));
  },
};
