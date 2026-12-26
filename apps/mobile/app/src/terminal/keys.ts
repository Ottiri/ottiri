// The key bar of the Terminal View: its keys, in order, and the bytes each one sends.

export type KeyName =
  | 'esc'
  | 'ctrlC'
  | 'shiftTab'
  | 'tab'
  | 'enter'
  | 'up'
  | 'down'
  | 'left'
  | 'right'
  | '0'
  | '1'
  | '2'
  | '3'
  | '4'
  | '5'
  | '6'
  | '7'
  | '8'
  | '9';

/** The keys of the bar, left to right (plan D11). */
export const KEY_BAR: KeyName[] = [
  'esc',
  'ctrlC',
  'shiftTab',
  'tab',
  'left',
  'up',
  'down',
  'right',
  'enter',
  '1',
  '2',
  '3',
  '4',
  '5',
  '6',
  '7',
  '8',
  '9',
  '0',
];

const ARROW: Record<'up' | 'down' | 'right' | 'left', string> = {
  up: 'A',
  down: 'B',
  right: 'C',
  left: 'D',
};

/**
 * The bytes a key sends. Arrows follow the terminal's cursor key mode (DECCKM): `ESC [ x`
 * normally, `ESC O x` in application cursor mode.
 */
export function keySequence(name: KeyName, appCursor: boolean): string {
  switch (name) {
    case 'esc':
      return '\x1b';
    case 'ctrlC':
      return '\x03';
    case 'shiftTab':
      return '\x1b[Z';
    case 'tab':
      return '\t';
    case 'enter':
      return '\r';
    case 'up':
    case 'down':
    case 'right':
    case 'left':
      return (appCursor ? '\x1bO' : '\x1b[') + ARROW[name];
    default:
      return name;
  }
}

/** Whether keys are hidden past the right edge of the key bar's one scrolling row. */
export function keysHiddenRight(contentWidth: number, viewWidth: number, scrollX: number): boolean {
  return viewWidth > 0 && contentWidth - viewWidth - scrollX > 1;
}
