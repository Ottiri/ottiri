import { KEY_BAR, keySequence, type KeyName } from '../terminal/keys';

test('the key bar order', () => {
  expect(KEY_BAR).toEqual([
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
  ]);
});

test('the bytes of every key', () => {
  const fixed: [KeyName, string][] = [
    ['esc', '\x1b'],
    ['ctrlC', '\x03'],
    ['shiftTab', '\x1b[Z'],
    ['tab', '\t'],
    ['enter', '\r'],
  ];
  for (const [k, s] of fixed) {
    expect(keySequence(k, false)).toBe(s);
    expect(keySequence(k, true)).toBe(s);
  }
  for (const d of ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'] as KeyName[]) {
    expect(keySequence(d, false)).toBe(d);
    expect(keySequence(d, true)).toBe(d);
  }
});

test('arrows follow the cursor key mode', () => {
  expect(keySequence('up', false)).toBe('\x1b[A');
  expect(keySequence('down', false)).toBe('\x1b[B');
  expect(keySequence('right', false)).toBe('\x1b[C');
  expect(keySequence('left', false)).toBe('\x1b[D');
  expect(keySequence('up', true)).toBe('\x1bOA');
  expect(keySequence('down', true)).toBe('\x1bOB');
  expect(keySequence('right', true)).toBe('\x1bOC');
  expect(keySequence('left', true)).toBe('\x1bOD');
});

it('keysHiddenRight: only while keys lie past the right edge', () => {
  const { keysHiddenRight } = require('../terminal/keys');
  expect(keysHiddenRight(1040, 330, 0)).toBe(true);
  expect(keysHiddenRight(1040, 330, 710)).toBe(false);
  expect(keysHiddenRight(300, 330, 0)).toBe(false);
  expect(keysHiddenRight(1040, 0, 0)).toBe(false);
});
