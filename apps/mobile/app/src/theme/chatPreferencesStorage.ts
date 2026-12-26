import { File, Paths } from 'expo-file-system';

export interface ChatPreferences { wrapCode: boolean; expandTools: boolean }
export const defaultChatPreferences: ChatPreferences = { wrapCode: false, expandTools: false };
export interface StoredChatPreferences {
  preference: ChatPreferences;
  loadFailed: boolean;
}

const primaryName = 'chat-preferences.json';
const backupName = 'chat-preferences.backup.json';
const temporaryName = 'chat-preferences.tmp.json';
const backupTemporaryName = 'chat-preferences.backup.tmp.json';

export function isChatPreferences(value: unknown): value is ChatPreferences {
  return typeof value === 'object' && value !== null && 'wrapCode' in value && typeof value.wrapCode === 'boolean' && 'expandTools' in value && typeof value.expandTools === 'boolean';
}

function file(name: string) {
  return new File(Paths.document, name);
}

function read(name: string): { preference?: ChatPreferences; failed: boolean; unreadable?: boolean } {
  let content: string;
  try {
    const source = file(name);
    if (!source.exists) return { failed: false };
    content = source.textSync();
  } catch {
    // A read failure may hide a valid commit. Loading can recover another slot,
    // but saving must not replace this slot with an invented default.
    return { failed: true, unreadable: true };
  }
  try {
    const value: unknown = JSON.parse(content);
    if (typeof value === 'object' && value !== null && 'preferences' in value && isChatPreferences(value.preferences)) {
      return { preference: value.preferences, failed: false };
    }
  } catch {
    // Malformed content is known not to be a valid commit and can be repaired.
  }
  return { failed: true };
}

/** Synchronous first-frame preference, independent of Ring enrollment and Rust prefs.json. */
export function loadChatPreferences(): StoredChatPreferences {
  const primary = read(primaryName);
  if (primary.preference) return { preference: primary.preference, loadFailed: false };
  const backup = read(backupName);
  if (backup.preference) return { preference: backup.preference, loadFailed: false };
  return { preference: defaultChatPreferences, loadFailed: primary.failed || backup.failed };
}

async function replace(name: string, temporary: string, preference: ChatPreferences) {
  const candidate = file(temporary);
  candidate.write(JSON.stringify({ preferences: preference }));
  await candidate.move(file(name), { overwrite: true });
}

function cleanup(name: string) {
  try {
    const stale = file(name);
    if (stale.exists) stale.delete();
  } catch {
    // A committed primary wins over a stale backup; cleanup is never a failed save.
  }
}

/**
 * Native overwrite-move deletes its destination first: it is NOT atomic. Before replacing
 * the primary, commit a backup of its old value. Startup prefers a valid primary, otherwise
 * the backup; temporary candidates are never committed. If startup recovered the backup,
 * leave it untouched until the primary is successfully replaced. Interruption at any stage
 * thus leaves either the previous commit or the new commit readable. One provider serializes
 * saves. No unrelated files (including Ring preferences/keys) are read, removed or written.
 */
export async function saveChatPreferences(preference: ChatPreferences): Promise<void> {
  const primary = read(primaryName);
  const backup = read(backupName);
  if (primary.unreadable || backup.unreadable) {
    throw new Error('Cannot safely replace an unreadable chat-preferences setting');
  }
  if (primary.preference || !backup.preference) {
    await replace(backupName, backupTemporaryName, primary.preference ?? defaultChatPreferences);
  }
  await replace(primaryName, temporaryName, preference);
  cleanup(backupName);
  cleanup(temporaryName);
  cleanup(backupTemporaryName);
}
