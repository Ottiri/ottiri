import { File, Paths } from 'expo-file-system';

export type AppearancePreference = 'system' | 'light' | 'dark';
export interface StoredAppearance {
  preference: AppearancePreference;
  loadFailed: boolean;
}

const primaryName = 'appearance.json';
const backupName = 'appearance.backup.json';
const temporaryName = 'appearance.tmp.json';
const backupTemporaryName = 'appearance.backup.tmp.json';

export function isAppearancePreference(value: unknown): value is AppearancePreference {
  return value === 'system' || value === 'light' || value === 'dark';
}

function file(name: string) {
  return new File(Paths.document, name);
}

function read(name: string): { preference?: AppearancePreference; failed: boolean; unreadable?: boolean } {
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
    if (typeof value === 'object' && value !== null && 'appearance' in value && isAppearancePreference(value.appearance)) {
      return { preference: value.appearance, failed: false };
    }
  } catch {
    // Malformed content is known not to be a valid commit and can be repaired.
  }
  return { failed: true };
}

/** Synchronous first-frame preference, independent of Ring enrollment and Rust prefs.json. */
export function loadAppearance(): StoredAppearance {
  const primary = read(primaryName);
  if (primary.preference) return { preference: primary.preference, loadFailed: false };
  const backup = read(backupName);
  if (backup.preference) return { preference: backup.preference, loadFailed: false };
  return { preference: 'system', loadFailed: primary.failed || backup.failed };
}

async function replace(name: string, temporary: string, preference: AppearancePreference) {
  const candidate = file(temporary);
  candidate.write(JSON.stringify({ appearance: preference }));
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
export async function saveAppearance(preference: AppearancePreference): Promise<void> {
  const primary = read(primaryName);
  const backup = read(backupName);
  if (primary.unreadable || backup.unreadable) {
    throw new Error('Cannot safely replace an unreadable appearance setting');
  }
  if (primary.preference || !backup.preference) {
    await replace(backupName, backupTemporaryName, primary.preference ?? 'system');
  }
  await replace(primaryName, temporaryName, preference);
  cleanup(backupName);
  cleanup(temporaryName);
  cleanup(backupTemporaryName);
}
