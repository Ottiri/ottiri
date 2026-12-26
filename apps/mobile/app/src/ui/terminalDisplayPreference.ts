import { File, Paths } from 'expo-file-system';
import type { DisplayOptions } from '../terminal/bridge';

export const terminalFontSizes = [13, 16, 19] as const satisfies readonly DisplayOptions['fontSize'][];
const readable: DisplayOptions = { fontSize: 13, fitWidth: false };
const preferenceFile = () => new File(Paths.document, 'terminal-display.json');

/** A Mobile-only display setting, independent of the Ring and Terminal being viewed. */
export function loadTerminalDisplayPreference(): DisplayOptions {
  try {
    const file = preferenceFile();
    if (file.exists) {
      const value: unknown = JSON.parse(file.textSync());
      if (value !== null && typeof value === 'object' && 'fontSize' in value && 'fitWidth' in value) {
        const fontSize = terminalFontSizes.find(size => size === value.fontSize);
        if (fontSize !== undefined && typeof value.fitWidth === 'boolean') {
          return { fontSize, fitWidth: value.fitWidth };
        }
      }
    }
  } catch {
    // Missing, unreadable or damaged preference: the Terminal is still readable.
  }
  return readable;
}

export function saveTerminalDisplayPreference(value: DisplayOptions): boolean {
  try {
    preferenceFile().write(JSON.stringify(value));
    return true;
  } catch {
    return false;
  }
}
