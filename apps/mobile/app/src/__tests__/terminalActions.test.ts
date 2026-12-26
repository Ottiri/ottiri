import type { Host, Terminal } from '../ring/types';
import { strings } from '../strings';
import {
  OpFence,
  closeError,
  closeLabel,
  relaunchError,
  relaunchNote,
  relaunchState,
} from '../ui/terminalActionRules';
import { featuresWithout, host, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const };
const ready = { kind: 'ready' as const };

function setup(t: Partial<Terminal> = {}, over: Partial<Host> = {}) {
  const tt = terminal('t1', { hasSession: true, ...t });
  const h = host('h', online, ready, [tt], { sessionEpoch: 1, ...over });
  return { h, t: tt };
}

describe('relaunchState', () => {
  it('enabled for a linked Claude Code or Codex agent on a current list', () => {
    const { h, t } = setup();
    expect(relaunchState(h, t)).toBe('enabled');
    const c = setup({ agent: 'codex' });
    expect(relaunchState(c.h, c.t)).toBe('enabled');
  });

  it('every other branch', () => {
    let s = setup({ hasSession: false });
    expect(relaunchState(s.h, s.t)).toBe('needs-session');
    s = setup({ hasSession: undefined });
    expect(relaunchState(s.h, s.t)).toBe('needs-session');
    s = setup({ agent: 'cursor' });
    expect(relaunchState(s.h, s.t)).toBe('unsupported-agent');
    s = setup({ agent: undefined });
    expect(relaunchState(s.h, s.t)).toBe('unsupported-agent');
    s = setup({}, { features: featuresWithout('relaunch') });
    expect(relaunchState(s.h, s.t)).toBe('old-daemon');
    // Not known yet (no `hello`): like not connected.
    s = setup({}, { features: undefined });
    expect(relaunchState(s.h, s.t)).toBe('offline');
    s = setup({ exitCode: 0 });
    expect(relaunchState(s.h, s.t)).toBe('ended');
    s = setup({}, { stale: true });
    expect(relaunchState(s.h, s.t)).toBe('offline');
    s = setup({}, { session: { kind: 'opening' } });
    expect(relaunchState(s.h, s.t)).toBe('offline');
    expect(relaunchState(undefined, s.t)).toBe('offline');
    const { h } = setup();
    expect(relaunchState(h, terminal('gone', { hasSession: true }))).toBe('offline');
  });

  it('notes', () => {
    const { h, t } = setup({ agent: 'cursor' });
    expect(relaunchNote('enabled', h, t)).toBeNull();
    expect(relaunchNote('needs-session', h, t)).toBe(strings.terminalActions.needsSession);
    expect(relaunchNote('unsupported-agent', h, t)).toBe(strings.terminalActions.unsupportedAgent('Cursor'));
    expect(relaunchNote('old-daemon', h, t)).toBe(strings.terminalActions.oldDaemon('h'));
    expect(relaunchNote('offline', h, t)).toBe(strings.terminalActions.notConnected('h'));
    expect(relaunchNote('ended', h, t)).toBe(strings.terminalActions.ended);
  });
});

describe('labels and errors', () => {
  it('Close for a running Terminal, Remove for an ended one', () => {
    expect(closeLabel(terminal('a'))).toBe(strings.terminalActions.close);
    expect(closeLabel(terminal('a', { exitCode: 1 }))).toBe(strings.terminalActions.remove);
  });

  it('relaunch errors; an unknown outcome invites no retry', () => {
    expect(relaunchError({ kind: 'indeterminate', reason: 'timeout' }, 'h')).toBeNull();
    expect(relaunchError({ kind: 'host-offline' }, 'h')).toBe(strings.terminalActions.notConnected('h'));
    expect(relaunchError({ kind: 'unsupported', capability: 'x' }, 'h')).toBe(
      strings.terminalActions.oldDaemon('h'),
    );
    expect(
      relaunchError({ kind: 'daemon', message: 'already relaunching', forbidden: false, indeterminate: false }, 'h'),
    ).toBe(strings.terminalActions.relaunchFailed('already relaunching'));
    expect(relaunchError({ kind: 'busy' }, 'h')).toBe(strings.terminalActions.relaunchFailed('busy'));
    // Refused by the core before sending: the view was out of date.
    expect(relaunchError({ kind: 'stale', reason: 'session' }, 'h')).toBe(strings.terminalActions.notConnected('h'));
  });

  it('close errors', () => {
    expect(closeError({ kind: 'host-offline' }, 'h')).toBe(strings.newChat.error.offline('h'));
    expect(closeError({ kind: 'stale', reason: 'terminal' }, 'h')).toBe(strings.newChat.error.offline('h'));
    expect(closeError({ kind: 'daemon', message: 'no such terminal', forbidden: false, indeterminate: false }, 'h')).toBe(
      strings.terminalActions.closeFailed('no such terminal'),
    );
    expect(closeError({ kind: 'indeterminate', reason: 'timeout' }, 'h')).toBe(
      strings.terminalActions.closeFailed('timeout'),
    );
  });

  it('a coded refusal never shows its code (a close that owes other Hosts their cleanup)', () => {
    // As the core maps the Daemon's `limit_reached: …` (native.ts daemonFailure).
    const msg =
      'this Host still owes build-box (abcd1234) the cleanup of 4096 closed Terminals; the Terminal is not closed until build-box (abcd1234) is reached or removed from the Ring';
    const owed = { kind: 'daemon' as const, code: 'limit_reached', message: msg, forbidden: false, indeterminate: false };
    expect(closeError(owed, 'h')).toBe(strings.terminalActions.closeFailed(msg));
    // A code whose message is a file error or an internal state has its own text.
    for (const [code, want] of [
      ['save_failed', strings.daemonErrors.saveFailed],
      ['busy', strings.daemonErrors.busy],
      ['reply_lost', strings.daemonErrors.replyLost],
      ['shutting_down', strings.daemonErrors.shuttingDown],
    ] as const) {
      const f = { kind: 'daemon' as const, code, message: 'write peer-rights.json: No space left on device', forbidden: false, indeterminate: false };
      expect(closeError(f, 'h')).toBe(strings.terminalActions.closeFailed(want));
    }
  });
});

describe('OpFence', () => {
  const k = { hostKey: 'h', terminalId: 't', epoch: 1 };

  it('one operation at a time', () => {
    const f = new OpFence();
    const a = f.reserve(k);
    expect(a).not.toBeNull();
    expect(f.reserve(k)).toBeNull();
    expect(f.valid(a!, k)).toBe(true);
    f.finish(a!);
    expect(f.busy()).toBe(false);
    expect(f.reserve(k)).not.toBeNull();
  });

  it('invalidated, it stays reserved until it finishes but never sends', () => {
    const f = new OpFence();
    const a = f.reserve(k)!;
    f.invalidate();
    expect(f.valid(a, k)).toBe(false);
    expect(f.reserve(k)).toBeNull();
    f.finish(a);
    const b = f.reserve(k)!;
    expect(f.valid(b, k)).toBe(true);
    // A stale token, or another key, is never valid.
    expect(f.valid(a, k)).toBe(false);
    expect(f.valid(b, { ...k, epoch: 2 })).toBe(false);
    expect(f.valid(b, { ...k, terminalId: 'u' })).toBe(false);
  });
});
