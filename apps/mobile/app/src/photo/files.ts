// Deleting a photo's copies in the app's cache: the picker's copy and the re-encoded
// JPEG. Mocked in jest.
import { File, Paths } from 'expo-file-system';

/**
 * Deletes `uri` if it is a file in the app's cache (the picker's and the manipulator's
 * copies are; a photo elsewhere, such as the user's library, is never touched). Best effort.
 */
export function deletePhotoFile(uri: string) {
  try {
    const cache = Paths.cache.uri;
    if (!uri.startsWith(cache.endsWith('/') ? cache : `${cache}/`)) {
      return;
    }
    const f = new File(uri);
    if (f.exists) {
      f.delete();
    }
  } catch {
    // Gone already, or the cache was cleared: nothing to delete.
  }
}
