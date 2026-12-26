// A photo sent to an agent, the pure part: the documented limit (README "Photos":
// JPEG, longest edge at most 2048 px, at most 2 MiB; metadata removed) and the steps the
// phone tries to meet it. The native part (picking, re-encoding, deleting the copies) is
// `src/photo/pick.ts`; the Rust core strips the metadata again and checks the size.

/** The longest edge of a photo the phone sends, in pixels. */
export const PHOTO_MAX_EDGE = 2048;

/** The largest photo the phone sends (the core refuses more: `photo-too-large`). */
export const PHOTO_MAX_BYTES = 2 * 1024 * 1024;

/** The re-encodes tried in order until one is within the limit: edge and JPEG quality. */
export const PHOTO_STEPS: readonly { max: number; q: number }[] = [
  { max: PHOTO_MAX_EDGE, q: 0.8 },
  { max: PHOTO_MAX_EDGE, q: 0.6 },
  { max: 1600, q: 0.6 },
];

/** A photo attached to a reply: the JPEG to send and the file it was saved as (its thumbnail). */
export interface PhotoAttachment {
  /** Standard base64 of the JPEG. */
  b64: string;
  /** The re-encoded file in the app's cache; deleted when the photo is no longer kept. */
  uri: string;
  width: number;
  height: number;
}

/** `w`×`h` scaled to fit within `max` on its longest edge (never enlarged), aspect kept. */
export function fitWithin(w: number, h: number, max: number = PHOTO_MAX_EDGE): { width: number; height: number } {
  if (!(w > 0) || !(h > 0)) {
    return { width: max, height: max };
  }
  const scale = Math.min(1, max / Math.max(w, h));
  return {
    width: Math.max(1, Math.round(w * scale)),
    height: Math.max(1, Math.round(h * scale)),
  };
}

/**
 * Whether base64 of `b64Length` characters decodes to at most the limit. Padding is counted
 * as data, so this errs by at most 2 bytes on the safe side.
 */
export function withinLimit(b64Length: number): boolean {
  return Math.ceil(b64Length / 4) * 3 <= PHOTO_MAX_BYTES;
}
