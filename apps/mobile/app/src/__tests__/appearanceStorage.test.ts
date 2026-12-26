import { appearanceFiles as fs } from '../../test/mocks/appearanceFileSystem';
import { loadAppearance, saveAppearance } from '../theme/storage';

const primary = 'document/appearance.json';
const backup = 'document/appearance.backup.json';
const temporary = 'document/appearance.tmp.json';
const backupTemporary = 'document/appearance.backup.tmp.json';
const saved = (appearance: string) => JSON.stringify({ appearance });
const read = (preference: string, loadFailed = false) => expect(loadAppearance()).toEqual({ preference, loadFailed });

beforeEach(() => { fs.data.set('document/prefs.json', 'unrelated Ring preferences'); });
afterEach(() => { expect(fs.data.get('document/prefs.json')).toBe('unrelated Ring preferences'); });

it('no appearance file defaults to System without writing', () => {
  read('system');
  expect([...fs.data.keys()]).toEqual(['document/prefs.json']);
});

it.each(['system', 'light', 'dark'] as const)('round trips %s through the public adapter', async (mode) => {
  await saveAppearance(mode);
  read(mode);
  expect(fs.data.get(primary)).toBe(saved(mode));
  expect([...fs.data.keys()].sort()).toEqual(['document/appearance.json', 'document/prefs.json']);
});

it.each(['{bad', saved('sepia'), 'null', 'true'])('invalid content %s falls back with a warning', (value) => {
  fs.data.set(primary, value);
  read('system', true);
});

it('reports read failure unless a committed backup recovers it', () => {
  fs.data.set(primary, saved('light'));
  fs.failRead.add(primary);
  read('system', true);
  fs.data.set(backup, saved('dark'));
  read('dark');
});

it('recovers the previous commit after a replacement deletes its destination and fails, then retries and cleans up', async () => {
  await saveAppearance('dark');
  fs.failMoveAfterDeletion.add(primary);
  await expect(saveAppearance('light')).rejects.toThrow('after deletion');
  expect(fs.data.has(primary)).toBe(false);
  read('dark'); // a new process reads disk, not provider state
  expect(fs.data.get(backup)).toBe(saved('dark'));
  expect(fs.data.get(temporary)).toBe(saved('light')); // never treated as committed
  fs.failMoveAfterDeletion.clear();
  await saveAppearance('light');
  read('light');
  expect(fs.data.has(backup)).toBe(false);
  expect(fs.data.has(temporary)).toBe(false);
  expect(fs.data.has(backupTemporary)).toBe(false);
});

it('failure preparing the backup never destroys the committed primary', async () => {
  await saveAppearance('dark');
  fs.failMoveAfterDeletion.add(backup);
  await expect(saveAppearance('light')).rejects.toThrow();
  read('dark');
});

it.each([
  ['before backup commit', { [primary]: saved('dark'), [backupTemporary]: saved('dark') }, 'dark'],
  ['after backup commit', { [primary]: saved('dark'), [backup]: saved('dark') }, 'dark'],
  ['after primary deletion', { [backup]: saved('dark'), [temporary]: saved('light') }, 'dark'],
  ['after primary commit before cleanup', { [primary]: saved('light'), [backup]: saved('dark') }, 'light'],
  ['during first-ever save', { [backup]: saved('system'), [temporary]: saved('light') }, 'system'],
] as const)('startup after interruption %s reads only a committed value', (_stage, files, expected) => {
  Object.entries(files).forEach(([name, value]) => fs.data.set(name, value));
  read(expected);
});

it('a recovered backup remains intact if retry fails after primary deletion again', async () => {
  fs.data.set(backup, saved('dark'));
  fs.failMoveAfterDeletion.add(primary);
  await expect(saveAppearance('light')).rejects.toThrow();
  read('dark');
  expect(fs.moves).toEqual([primary]);
});

it('failed cleanup does not report a failed save or let a stale backup override a commit', async () => {
  await saveAppearance('dark');
  fs.failDelete.add(backup);
  await saveAppearance('light');
  read('light');
  fs.failDelete.clear();
  await saveAppearance('system');
  read('system');
  expect(fs.data.has(backup)).toBe(false);
});

it.each(['primary', 'backup'] as const)('an unreadable sole committed %s is never replaced with a fabricated default', async (slot) => {
  await saveAppearance('dark');
  const committed = slot === 'primary' ? primary : backup;
  if (slot === 'backup') {
    fs.data.set(backup, fs.data.get(primary)!);
    fs.data.delete(primary);
  }
  const before = [...fs.data.entries()];
  fs.failRead.add(committed);
  fs.failMoveAfterDeletion.add(primary);
  await expect(saveAppearance('light')).rejects.toThrow('unreadable');
  expect([...fs.data.entries()]).toEqual(before);
  fs.failRead.clear();
  read('dark');
  fs.failMoveAfterDeletion.clear();
  await saveAppearance('light');
  read('light');
  expect(fs.data.has(backup)).toBe(false);
  expect(fs.data.has(temporary)).toBe(false);
  expect(fs.data.has(backupTemporary)).toBe(false);
});

it('malformed settings remain deliberately repairable', async () => {
  fs.data.set(primary, '{invalid');
  await saveAppearance('dark');
  read('dark');
});

it('a temporary write failure retains the committed preference across reload', async () => {
  await saveAppearance('dark');
  fs.failWrite.add(temporary);
  await expect(saveAppearance('light')).rejects.toThrow();
  read('dark');
});
