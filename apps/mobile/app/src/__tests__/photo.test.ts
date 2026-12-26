// Photos, the pure part: the documented limit (README "Photos": JPEG, longest edge at
// most 2048 px, at most 2 MiB) as code, and how a photo reply finds itself in the
// conversation.
import { pendingReset, photoMessageKey, type PendingReply } from '../ui/chat';
import { PHOTO_MAX_BYTES, PHOTO_MAX_EDGE, PHOTO_STEPS, fitWithin, withinLimit } from '../ui/photo';
import { user } from '../../test/chat';

describe('fitWithin', () => {
  it.each([
    ['a 12 MP landscape photo', 4032, 3024, 2048, 1536],
    ['portrait', 3024, 4032, 1536, 2048],
    ['already small: never enlarged', 800, 600, 800, 600],
    ['square', 3000, 3000, 2048, 2048],
    ['exactly the limit', 2048, 1000, 2048, 1000],
    ['a panorama', 12000, 1000, 2048, 171],
  ])('%s', (_, w, h, ww, wh) => {
    expect(fitWithin(w, h)).toEqual({ width: ww, height: wh });
  });

  it('the longest edge is within any step, aspect kept', () => {
    for (const { max } of PHOTO_STEPS) {
      const { width, height } = fitWithin(4032, 3024, max);
      expect(Math.max(width, height)).toBe(max);
      expect(Math.abs(width / height - 4032 / 3024)).toBeLessThan(0.01);
    }
    // Unknown dimensions: bounded by the limit.
    expect(fitWithin(0, 0)).toEqual({ width: PHOTO_MAX_EDGE, height: PHOTO_MAX_EDGE });
  });
});

describe('the steps', () => {
  it('try 2048 px first, quality before size, never above the limit', () => {
    expect(PHOTO_STEPS).toEqual([
      { max: 2048, q: 0.8 },
      { max: 2048, q: 0.6 },
      { max: 1600, q: 0.6 },
    ]);
    for (const s of PHOTO_STEPS) {
      expect(s.max).toBeLessThanOrEqual(PHOTO_MAX_EDGE);
    }
  });
});

describe('withinLimit', () => {
  it('2 MiB of JPEG is the most', () => {
    expect(PHOTO_MAX_BYTES).toBe(2 * 1024 * 1024);
    // 2 MiB is 699050 groups of 3 bytes and 2 left over: base64 of 2796204 characters with
    // one padding character, counted as data here (on the safe side by its padding).
    const exact = Math.ceil(PHOTO_MAX_BYTES / 3) * 4;
    expect(exact).toBe(2796204);
    expect(withinLimit(exact - 4)).toBe(true);
    expect(withinLimit(exact)).toBe(false);
    expect(withinLimit(exact + 4)).toBe(false);
    expect(withinLimit(0)).toBe(true);
  });
});

describe('a photo reply in the conversation', () => {
  it('a user message with an image is keyed by its caption', () => {
    expect(photoMessageKey('[image]\n\nwhat is this')).toBe('what is this');
    expect(photoMessageKey('[image]')).toBe('');
    expect(photoMessageKey('[Image #1] what is this')).toBe('what is this');
    expect(photoMessageKey('what is this')).toBeNull();
  });

  it('a reset shows a photo reply only as a message with an image and its caption', () => {
    const photo = { b64: 'x', uri: 'file:///cache/a.jpg', width: 1, height: 1 };
    const p = (key: string, text: string, withPhoto: boolean): PendingReply => ({
      key,
      text,
      state: 'sent',
      attempt: 1,
      photo: withPhoto ? photo : undefined,
    });
    const pending = [p('a', 'look', true), p('b', '', true), p('c', 'look', false)];
    // The text alone is the text reply's, not the photo reply's.
    expect(pendingReset(pending, [user('look', 'u1')]).map((x) => x.key)).toEqual(['a', 'b']);
    expect(pendingReset(pending, [user('[image]\n\nlook', 'u1')]).map((x) => x.key)).toEqual(['b', 'c']);
    expect(pendingReset(pending, [user('[image]', 'u1')]).map((x) => x.key)).toEqual(['a', 'c']);
  });
});
