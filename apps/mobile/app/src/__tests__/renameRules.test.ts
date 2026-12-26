import type { Host, RingFailure } from '../ring/types';
import { strings } from '../strings';
import { nameConfirmed, nameProblem, renameError, renameOffered, useAutomaticOffered } from '../ui/renameRules';
import { featuresWithout, host, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };

function h(over: Partial<Host> = {}, custom?: string): Host {
  return host('h', online, ready, [terminal('t1', { customTitle: custom })], over);
}

describe('Rename is offered', () => {
  it('when the computer offers it and the Terminal is on a current list', () => {
    const x = h();
    expect(renameOffered(x, x.terminals[0])).toBe(true);
  });

  it('not by an older computer (capability absent or features unknown)', () => {
    const old = h({ features: featuresWithout('rename') });
    expect(renameOffered(old, old.terminals[0])).toBe(false);
    const { rename: _drop, ...noField } = featuresWithout();
    const older = h({ features: noField });
    expect(renameOffered(older, older.terminals[0])).toBe(false);
    const unknown = h({ features: undefined });
    expect(renameOffered(unknown, unknown.terminals[0])).toBe(false);
  });

  it('not while disconnected, stale or for a Terminal the list does not have', () => {
    const off = h({ session: { kind: 'offline' } });
    expect(renameOffered(off, off.terminals[0])).toBe(false);
    const stale = h({ stale: true });
    expect(renameOffered(stale, stale.terminals[0])).toBe(false);
    const x = h();
    expect(renameOffered(x, terminal('gone'))).toBe(false);
    expect(renameOffered(undefined, x.terminals[0])).toBe(false);
    expect(renameOffered(x, undefined)).toBe(false);
  });

  it('Use automatic name only with a custom name', () => {
    const plain = h();
    expect(useAutomaticOffered(plain, plain.terminals[0])).toBe(false);
    const named = h({}, 'Review queue');
    expect(useAutomaticOffered(named, named.terminals[0])).toBe(true);
    const oldNamed = h({ features: featuresWithout('rename') }, 'Review queue');
    expect(useAutomaticOffered(oldNamed, oldNamed.terminals[0])).toBe(false);
    const offNamed = h({ stale: true }, 'Review queue');
    expect(useAutomaticOffered(offNamed, offNamed.terminals[0])).toBe(false);
  });
});

describe('rename texts', () => {
  it('name problems come from the core check', () => {
    expect(nameProblem({ ok: true, name: 'x' })).toBeNull();
    expect(nameProblem({ ok: false, reason: 'blank', maxChars: 256 })).toBe(strings.rename.blank);
    expect(nameProblem({ ok: false, reason: 'too-long', maxChars: 256 })).toBe(strings.rename.tooLong(256));
    expect(nameProblem({ ok: false, reason: 'controls', maxChars: 256 })).toBe(strings.rename.controls);
    expect(nameProblem({ ok: false, reason: 'internal', maxChars: 0 })).toBe(strings.rename.invalid);
  });

  it('failures are told apart', () => {
    const e = (f: RingFailure) => renameError(f, 'Laptop');
    expect(e({ kind: 'host-offline' })).toBe(strings.rename.notConnected('Laptop'));
    expect(e({ kind: 'stale', reason: 'session' })).toBe(strings.rename.stale('Laptop'));
    expect(e({ kind: 'busy' })).toBe(strings.rename.busy);
    // No internal kind reaches the UI.
    expect(e({ kind: 'not-paired' })).toBe(strings.rename.failedOther);
    expect(renameError({ kind: 'not-paired' }, 'Laptop', true)).toBe(strings.rename.restoreFailedOther);
    expect(e({ kind: 'unsupported', capability: 'x' })).toBe(strings.rename.oldDaemon('Laptop'));
    expect(e({ kind: 'indeterminate', reason: 'not-durable' })).toBe(strings.rename.notDurable('Laptop'));
    expect(e({ kind: 'indeterminate', reason: 'timeout' })).toBe(strings.rename.unknownOutcome);
    expect(e({ kind: 'invalid-name', reason: 'too-long', maxChars: 256 })).toBe(strings.rename.tooLong(256));
    expect(e({ kind: 'daemon', message: 'forbidden for mobile: term.update', forbidden: true, indeterminate: false })).toBe(
      strings.rename.refused('Laptop'),
    );
    expect(e({ kind: 'daemon', message: 'boom', forbidden: false, indeterminate: false })).toBe(strings.rename.failed('boom'));
    expect(renameError({ kind: 'daemon', message: 'boom', forbidden: false, indeterminate: false }, 'Laptop', true)).toBe(
      strings.rename.restoreFailed('boom'),
    );
  });

  it('a rename is confirmed by the list', () => {
    expect(nameConfirmed(terminal('t', { customTitle: 'A' }), 'A')).toBe(true);
    expect(nameConfirmed(terminal('t', { customTitle: 'A' }), 'B')).toBe(false);
    expect(nameConfirmed(terminal('t'), null)).toBe(true);
    expect(nameConfirmed(terminal('t', { customTitle: 'A' }), null)).toBe(false);
    expect(nameConfirmed(undefined, null)).toBe(false);
  });
});
