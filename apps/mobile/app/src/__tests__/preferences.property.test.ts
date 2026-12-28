// The settings files of the phone: whatever step fails, a choice is not lost.
import fc from 'fast-check';
import { appearanceFiles as fs } from '../../test/mocks/appearanceFileSystem';
import { loadAppearance, saveAppearance } from '../theme/storage';
import { loadChatPreferences, saveChatPreferences } from '../theme/chatPreferencesStorage';

const stores = [
  { file: 'appearance', load: () => loadAppearance() as { preference: unknown; loadFailed: boolean }, save: (v: unknown) => saveAppearance(v as 'dark'), values: ['system', 'light', 'dark'] as unknown[], first: 'system' as unknown },
  {
    file: 'chat-preferences',
    load: () => loadChatPreferences() as { preference: unknown; loadFailed: boolean },
    save: (v: unknown) => saveChatPreferences(v as { wrapCode: boolean; expandTools: boolean }),
    values: [true, false].flatMap((wrapCode) => [true, false].map((expandTools) => ({ wrapCode, expandTools }))) as unknown[],
    first: { wrapCode: false, expandTools: false } as unknown,
  },
];

const faults = ['failWrite', 'failMoveBefore', 'failMoveAfterDeletion', 'failDelete', 'failRead'] as const;
const step = fc.record({
  value: fc.nat(3),
  faults: fc.array(fc.record({ how: fc.constantFrom(...faults), slot: fc.constantFrom('', '.backup', '.tmp', '.backup.tmp') }), { maxLength: 2 }),
});
/** The file that holds the choice cannot be read for a moment, and the move over it fails. */
const both = fc.record({ value: fc.nat(3), faults: fc.constant([{ how: 'failRead' as const, slot: '' }, { how: 'failMoveAfterDeletion' as const, slot: '' }]) });

// Bug: the app was closed in the middle of a save, and the setting was back at its default the
// next time, because moving the new file over the old one removes the old one first.
it.each(stores)('$file: after any failure the last choice or the new one is there', async (store) => {
  await fc.assert(
    fc.asyncProperty(fc.array(fc.oneof({ weight: 5, arbitrary: step }, { weight: 1, arbitrary: both }), { size: 'max', maxLength: 8 }), async (steps) => {
      fs.reset();
      let last = store.first;
      for (const s of steps) {
        const value = store.values[s.value % store.values.length];
        s.faults.forEach((f) => fs[f.how].add(`document/${store.file}${f.slot}.json`));
        let saved = true;
        try {
          await store.save(value);
        } catch {
          saved = false;
        }
        faults.forEach((how) => fs[how].clear());
        // The app starts again and reads what there is.
        const now = store.load();
        expect(now.loadFailed).toBe(false);
        if (saved) expect(now.preference).toEqual(value);
        else expect([last, value]).toContainEqual(now.preference);
        last = now.preference;
      }
    }),
    { numRuns: 300 },
  );
});
