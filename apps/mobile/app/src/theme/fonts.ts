import { Platform } from 'react-native';

/** Built into the app (app.json, expo-font): 500, 600 and 700; any other weight takes the nearest. */
export const SANS = 'Inter';
/** The phone's own fixed-width font: the bundled subset has no box-drawing characters. */
export const MONO = Platform.select({ ios: 'Menlo', default: 'monospace' });
