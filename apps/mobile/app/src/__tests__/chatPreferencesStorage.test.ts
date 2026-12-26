import { appearanceFiles as fs } from '../../test/mocks/appearanceFileSystem';
import { defaultChatPreferences, loadChatPreferences, saveChatPreferences } from '../theme/chatPreferencesStorage';

const primary = 'document/chat-preferences.json';
const backup = 'document/chat-preferences.backup.json';
const preferences = { wrapCode: true, expandTools: true };

it('defaults without writing or touching enrollment and appearance files', () => {
  fs.data.set('document/appearance.json', '{"appearance":"dark"}');
  expect(loadChatPreferences()).toEqual({ preference: defaultChatPreferences, loadFailed: false });
  expect([...fs.data.keys()]).toEqual(['document/appearance.json']);
});
it('round trips both formatting preferences across startup', async () => {
  await saveChatPreferences(preferences);
  expect(loadChatPreferences()).toEqual({ preference: preferences, loadFailed: false });
});
it.each(['null', '{"preferences":{"wrapCode":"yes","expandTools":false}}', 'malformed'])('rejects invalid preferences %s', content => {
  fs.data.set(primary, content);
  expect(loadChatPreferences()).toEqual({ preference: defaultChatPreferences, loadFailed: true });
});
it('keeps the previous commit recoverable after a failed overwrite, then retries', async () => {
  await saveChatPreferences(preferences);
  fs.failMoveAfterDeletion.add(primary);
  await expect(saveChatPreferences(defaultChatPreferences)).rejects.toThrow();
  expect(loadChatPreferences()).toEqual({ preference: preferences, loadFailed: false });
  fs.failMoveAfterDeletion.clear();
  await saveChatPreferences(defaultChatPreferences);
  expect(loadChatPreferences().preference).toEqual(defaultChatPreferences);
  expect(fs.data.has(backup)).toBe(false);
});
it('never overwrites a possibly valid unreadable commit with defaults', async () => {
  fs.data.set(primary, JSON.stringify({ preferences }));
  fs.failRead.add(primary);
  await expect(saveChatPreferences(defaultChatPreferences)).rejects.toThrow('unreadable');
  expect(fs.data.get(primary)).toBe(JSON.stringify({ preferences }));
});
