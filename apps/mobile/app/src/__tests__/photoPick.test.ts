// Photos, the native part with the libraries mocked: picking asks for the camera only
// for the camera; preparing walks the steps until one is within the limit; and every copy in
// the cache that is not the attachment is deleted.
const mockDeleted: string[] = [];
jest.mock('../photo/files', () => ({ deletePhotoFile: (uri: string) => mockDeleted.push(uri) }));

/** The base64 length each step's re-encode produces, in order. */
const mockSizes: number[] = [];
const mockResizes: { width: number; height: number }[] = [];
const mockSaves: { compress?: number; base64?: boolean; format?: string }[] = [];
let mockFailRender = false;
jest.mock('expo-image-manipulator', () => ({
  SaveFormat: { JPEG: 'jpeg', PNG: 'png' },
  ImageManipulator: {
    manipulate: (uri: string) => {
      const ctx = {
        resize: (s: { width: number; height: number }) => {
          mockResizes.push(s);
          return ctx;
        },
        renderAsync: async () => {
          if (mockFailRender) {
            throw new Error('decode failed');
          }
          return {
            width: 0,
            height: 0,
            release() {},
            saveAsync: async (o: { compress?: number; base64?: boolean; format?: string }) => {
              mockSaves.push(o);
              const n = mockSaves.length;
              return { uri: `file:///cache/ImageManipulator/${n}.jpg`, width: 2048, height: 1536, base64: 'A'.repeat(mockSizes[n - 1] ?? 4) };
            },
          };
        },
        release() {},
        uri,
      };
      return ctx;
    },
  },
}));

const mockPicker = {
  permission: { granted: true, canAskAgain: true },
  result: { canceled: false, assets: [{ uri: 'file:///cache/ImagePicker/p.jpg', width: 4032, height: 3024 }] } as unknown,
  calls: [] as string[],
};
jest.mock('expo-image-picker', () => ({
  requestCameraPermissionsAsync: async () => {
    mockPicker.calls.push('permission');
    return mockPicker.permission;
  },
  launchCameraAsync: async (o: object) => {
    mockPicker.calls.push(`camera:${JSON.stringify(o)}`);
    return mockPicker.result;
  },
  launchImageLibraryAsync: async (o: object) => {
    mockPicker.calls.push(`library:${JSON.stringify(o)}`);
    return mockPicker.result;
  },
}));

import { pickPhoto, preparePhoto } from '../photo/pick';
import { PHOTO_MAX_BYTES } from '../ui/photo';

const picked = { uri: 'file:///cache/ImagePicker/p.jpg', width: 4032, height: 3024 };
const small = 1000;
const big = Math.ceil(PHOTO_MAX_BYTES / 3) * 4 + 4;

beforeEach(() => {
  mockDeleted.length = 0;
  mockSizes.length = 0;
  mockResizes.length = 0;
  mockSaves.length = 0;
  mockFailRender = false;
  mockPicker.calls = [];
  mockPicker.permission = { granted: true, canAskAgain: true };
});

describe('pickPhoto', () => {
  it('the library: one image, no EXIF, no permission asked', async () => {
    expect(await pickPhoto('library')).toEqual({ kind: 'picked', photo: picked });
    expect(mockPicker.calls).toEqual([
      'library:{"mediaTypes":["images"],"allowsMultipleSelection":false,"exif":false,"quality":1}',
    ]);
  });

  it('the camera asks first; denied says whether it can ask again', async () => {
    expect((await pickPhoto('camera')).kind).toBe('picked');
    expect(mockPicker.calls[0]).toBe('permission');
    mockPicker.calls = [];
    mockPicker.permission = { granted: false, canAskAgain: false };
    expect(await pickPhoto('camera')).toEqual({ kind: 'denied', canAskAgain: false });
    expect(mockPicker.calls).toEqual(['permission']);
  });

  it('cancelled', async () => {
    mockPicker.result = { canceled: true, assets: null };
    expect(await pickPhoto('library')).toEqual({ kind: 'cancelled' });
    mockPicker.result = { canceled: false, assets: [picked] };
  });
});

describe('preparePhoto', () => {
  it('the first step that fits: 2048 px at 0.8, the picker copy deleted', async () => {
    mockSizes.push(small);
    const r = await preparePhoto(picked);
    expect(r).toEqual({
      kind: 'ok',
      photo: { b64: 'A'.repeat(small), uri: 'file:///cache/ImageManipulator/1.jpg', width: 2048, height: 1536 },
    });
    expect(mockResizes).toEqual([{ width: 2048, height: 1536 }]);
    expect(mockSaves).toEqual([{ format: 'jpeg', compress: 0.8, base64: true }]);
    // Only the picker's copy: the re-encode is the attachment (its thumbnail).
    expect(mockDeleted).toEqual([picked.uri]);
  });

  it('too large: the next steps, each unused re-encode deleted', async () => {
    mockSizes.push(big, big, small);
    const r = await preparePhoto(picked);
    expect(r.kind).toBe('ok');
    expect(mockResizes).toEqual([
      { width: 2048, height: 1536 },
      { width: 2048, height: 1536 },
      { width: 1600, height: 1200 },
    ]);
    expect(mockSaves.map((s) => s.compress)).toEqual([0.8, 0.6, 0.6]);
    expect(mockDeleted).toEqual([
      'file:///cache/ImageManipulator/1.jpg',
      'file:///cache/ImageManipulator/2.jpg',
      picked.uri,
    ]);
  });

  it('never small enough, or unreadable: nothing kept', async () => {
    mockSizes.push(big, big, big);
    expect(await preparePhoto(picked)).toEqual({ kind: 'too-large' });
    expect(mockDeleted).toHaveLength(4);
    mockDeleted.length = 0;
    mockFailRender = true;
    expect(await preparePhoto(picked)).toEqual({ kind: 'failed' });
    expect(mockDeleted).toEqual([picked.uri]);
  });
});
