// Deleting a photo's copies: Expo's File.delete(), only for files in the app's cache, never anything else.
const mockFiles = new Set<string>(['file:///data/cache/ImagePicker/p.jpg', 'file:///sdcard/DCIM/p.jpg']);
const mockDeletes: string[] = [];
jest.mock('expo-file-system', () => ({
  Paths: { cache: { uri: 'file:///data/cache/' } },
  File: class {
    mockUri: string;
    constructor(u: string) {
      this.mockUri = u;
    }
    get exists() {
      return mockFiles.has(this.mockUri);
    }
    delete() {
      if (!mockFiles.delete(this.mockUri)) {
        throw new Error('no such file');
      }
      mockDeletes.push(this.mockUri);
    }
  },
}));

import { deletePhotoFile } from '../photo/files';

it('deletes cache files only, once, and never throws', () => {
  deletePhotoFile('file:///data/cache/ImagePicker/p.jpg');
  deletePhotoFile('file:///data/cache/ImagePicker/p.jpg');
  // Outside the cache (the user's own photo), or a look-alike prefix: untouched.
  deletePhotoFile('file:///sdcard/DCIM/p.jpg');
  deletePhotoFile('file:///data/cache-other/x.jpg');
  deletePhotoFile('content://media/external/images/1');
  expect(mockDeletes).toEqual(['file:///data/cache/ImagePicker/p.jpg']);
  expect(mockFiles.has('file:///sdcard/DCIM/p.jpg')).toBe(true);
});
