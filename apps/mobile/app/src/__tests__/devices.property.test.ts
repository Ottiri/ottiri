// Adding and removing a device from the phone: only the owner, only once, and never a guess
// about what became of it.
import fc from 'fast-check';
import { link } from '../../test/arbitraries';
import { RingError, type RingFailure } from '../ring/types';
import type { Confirmation } from '../security/biometric';
import { strings } from '../strings';
import { runAdd } from '../ui/addMachine';
import { removeBlocked, runRemove } from '../ui/removeMachine';

const codes = ['invalid_code', 'unknown_word', 'not_found', 'expired', 'already_used', 'not_approver', 'offline', 'cancelled', 'refused', 'uncertain', 'busy', 'not_authorized', 'closed', 'conflict', 'not_done_standalone', 'a_new_code'];
const failure: fc.Arbitrary<RingFailure> = fc.oneof(
  fc.constant<RingFailure>({ kind: 'ring-change', code: 'uncertain' }),
  fc.constantFrom(...codes).map((code) => ({ kind: 'ring-change', code }) as RingFailure),
  fc.constantFrom<RingFailure>({ kind: 'stale', reason: 'locked' }, { kind: 'not-paired' }, { kind: 'busy' }, { kind: 'network', message: 'reset by peer' }),
);
const world = fc.record({
  connected: fc.constantFrom(true, true, true, false),
  answer: fc.constantFrom<Confirmation>('confirmed', 'confirmed', 'confirmed', 'cancelled', 'expired', 'failed', 'unavailable', 'no-credential'),
  locks: fc.constantFrom('never', 'never', 'never', 'never', 'before', 'during'),
  leaves: fc.constantFrom('never', 'never', 'never', 'never', 'before', 'during'),
  fails: fc.option(failure, { nil: undefined }),
});

const jobs = [
  { name: 'adding', run: (d: Deps, s: AbortSignal) => runAdd({ ...d, approve: async () => (await d.act(), { names: ['desk'] }) as never }, s) },
  { name: 'removing', run: (d: Deps, s: AbortSignal) => runRemove({ ...d, remove: d.act }, s) },
];
interface Deps {
  connected(): boolean;
  isLocked(): boolean;
  confirm(): Promise<Confirmation>;
  act(): Promise<void>;
}

// Bug: a change went out although the phone had been locked, or the screen left, while the
// prompt was up; and one that may have happened was reported as failed, so that it was tried
// again.
it.each(jobs)('$name goes out once, for a confirmation that still counts', async ({ name, run }) => {
  await fc.assert(
    fc.asyncProperty(world, async (w) => {
      const abort = new AbortController();
      let locked = w.locks === 'before';
      let prompts = 0;
      let sent = 0;
      if (w.leaves === 'before') abort.abort();
      const r = await run(
        {
          connected: () => w.connected,
          isLocked: () => locked,
          confirm: async () => {
            prompts += 1;
            if (w.locks === 'during') locked = true;
            if (w.leaves === 'during') abort.abort();
            return w.answer;
          },
          act: async () => {
            sent += 1;
            if (w.fails) throw new RingError(w.fails);
          },
        },
        abort.signal,
      );
      const mayAsk = w.connected && w.locks !== 'before' && w.leaves !== 'before';
      expect(prompts).toBe(mayAsk ? 1 : 0);
      const may = mayAsk && w.answer === 'confirmed' && w.locks !== 'during' && w.leaves !== 'during';
      expect(sent).toBe(may ? 1 : 0);
      expect(r.kind === 'added' || r.kind === 'removed').toBe(may && !w.fails);
      if (r.kind !== 'message') return;
      expect(codes).not.toContain(r.text);
      expect(r.text).not.toMatch(/[a-z]_[a-z]/);
      // "It may have happened" is said for exactly that.
      const maybe = may && w.fails?.kind === 'ring-change' && w.fails.code === 'uncertain';
      expect(r.text === (name === 'adding' ? strings.addMachine.errors.uncertain : strings.devices.removeUncertain)).toBe(maybe);
      if ('uncertain' in r) expect(r.uncertain).toBe(maybe);
    }),
    { numRuns: 500 },
  );
});

it('a removal is not offered while the phone is not connected', () => {
  fc.assert(fc.property(link, (l) => expect(removeBlocked(l) === null).toBe(l.kind === 'connected')));
});
