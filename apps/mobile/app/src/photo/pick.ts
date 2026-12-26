// A photo sent to an agent, the native part: choosing or taking one, re-encoding it
// within the limit (`src/ui/photo.ts`), and deleting the copies the libraries leave in the
// app's cache. Mocked in jest.
//
// - The library goes through the system Photo Picker: no storage or media permission (the
//   app blocks them in app.json). The camera asks for its permission on first use only (on
//   Android 9 and older, expo-image-picker asks for WRITE_EXTERNAL_STORAGE with it).
// - The re-encode drops the photo's metadata (EXIF with GPS, XMP); the Rust core strips any
//   that is left before anything leaves the phone.
// - Nothing stays on the phone: the picker's copy and every re-encode not used are deleted
//   at once; the one used is the attachment's thumbnail, deleted when the reply store lets
//   go of it (`src/ui/replyStore.ts`).
import { ImageManipulator, SaveFormat } from 'expo-image-manipulator';
import * as ImagePicker from 'expo-image-picker';
import { PHOTO_STEPS, fitWithin, withinLimit, type PhotoAttachment } from '../ui/photo';
import { deletePhotoFile } from './files';

/** A photo the user picked or took (the picker's copy in the app's cache). */
export interface PickedPhoto {
  uri: string;
  width: number;
  height: number;
}

export type PickResult =
  | { kind: 'picked'; photo: PickedPhoto }
  | { kind: 'cancelled' }
  /** The camera permission is off; `canAskAgain` false: only the phone's settings can turn it on. */
  | { kind: 'denied'; canAskAgain: boolean };

export type PrepareResult = { kind: 'ok'; photo: PhotoAttachment } | { kind: 'too-large' } | { kind: 'failed' };

/** Lets the user choose a photo (`library`) or take one (`camera`). */
export async function pickPhoto(source: 'camera' | 'library'): Promise<PickResult> {
  const options: ImagePicker.ImagePickerOptions = {
    mediaTypes: ['images'],
    allowsMultipleSelection: false,
    exif: false,
    quality: 1,
  };
  let r: ImagePicker.ImagePickerResult;
  if (source === 'camera') {
    const p = await ImagePicker.requestCameraPermissionsAsync();
    if (!p.granted) {
      return { kind: 'denied', canAskAgain: p.canAskAgain };
    }
    r = await ImagePicker.launchCameraAsync(options);
  } else {
    r = await ImagePicker.launchImageLibraryAsync(options);
  }
  const a = r.canceled ? undefined : r.assets?.[0];
  if (!a) {
    return { kind: 'cancelled' };
  }
  return { kind: 'picked', photo: { uri: a.uri, width: a.width, height: a.height } };
}

/**
 * `picked` re-encoded as a JPEG within the limit, trying `PHOTO_STEPS` in order. The
 * picker's copy and every re-encode not returned are deleted.
 */
export async function preparePhoto(picked: PickedPhoto): Promise<PrepareResult> {
  try {
    for (const step of PHOTO_STEPS) {
      const ctx = ImageManipulator.manipulate(picked.uri);
      try {
        ctx.resize(fitWithin(picked.width, picked.height, step.max));
        const image = await ctx.renderAsync();
        try {
          const out = await image.saveAsync({ format: SaveFormat.JPEG, compress: step.q, base64: true });
          if (out.base64 && withinLimit(out.base64.length)) {
            return { kind: 'ok', photo: { b64: out.base64, uri: out.uri, width: out.width, height: out.height } };
          }
          deletePhotoFile(out.uri);
        } finally {
          image.release();
        }
      } finally {
        ctx.release();
      }
    }
    return { kind: 'too-large' };
  } catch {
    return { kind: 'failed' };
  } finally {
    deletePhotoFile(picked.uri);
  }
}
