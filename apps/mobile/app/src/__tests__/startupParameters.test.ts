import type { Host, ParamCheck, RingFailure, Terminal } from '../ring/types';
import { strings } from '../strings';
import {
  addTyped,
  applyFailure,
  applyList,
  chipLabel,
  confirmationStands,
  displayList,
  followSpec,
  heldByAgent,
  initDraft,
  isDirty,
  paramsNote,
  paramsOf,
  paramsState,
  removable,
  sameSet,
  toggle,
  typedSent,
  type ParamsDraft,
} from '../ui/startupParameters';
import { featuresWithout, host, snap, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const };
const ready = { kind: 'ready' as const };

function setup(t: Partial<Terminal> = {}, over: Partial<Host> = {}) {
  const tt = terminal('t1', { hasSession: true, sessionId: 's1', ...t });
  const h = host('h', online, ready, [tt], { sessionEpoch: 1, ...over });
  return { h, t: tt };
}

const ok = (entry: string): ParamCheck => ({ ok: true, entry });

function draftOf(r: ParamsDraft | { error: string }): ParamsDraft {
  if ('error' in r) {
    throw new Error(r.error);
  }
  return r;
}

describe('paramsState', () => {
  it('enabled for every agent with a session, also an ended one, without a capability', () => {
    for (const agent of ['claude', 'codex', 'pi', 'something-new']) {
      const { h, t } = setup({ agent });
      expect(paramsState(h, t)).toBe('enabled');
    }
    const ended = setup({ exitCode: 3 });
    expect(paramsState(ended.h, ended.t)).toBe('enabled');
    const old = setup({}, { features: featuresWithout('relaunch') });
    expect(paramsState(old.h, old.t)).toBe('enabled');
  });

  it('needs a session; offline otherwise', () => {
    let s = setup({ hasSession: false });
    expect(paramsState(s.h, s.t)).toBe('needs-session');
    s = setup({ sessionId: undefined });
    expect(paramsState(s.h, s.t)).toBe('needs-session');
    s = setup({ agent: undefined });
    expect(paramsState(s.h, s.t)).toBe('needs-session');
    s = setup({}, { stale: true });
    expect(paramsState(s.h, s.t)).toBe('offline');
    s = setup({}, { session: { kind: 'opening' } });
    expect(paramsState(s.h, s.t)).toBe('offline');
    s = setup({}, { features: undefined });
    expect(paramsState(s.h, s.t)).toBe('offline');
    expect(paramsState(undefined, s.t)).toBe('offline');
    const { h } = setup();
    expect(paramsState(h, terminal('gone', { hasSession: true, sessionId: 'x' }))).toBe('offline');
  });

  it('notes', () => {
    const { h } = setup();
    expect(paramsNote('enabled', h)).toBeNull();
    expect(paramsNote('needs-session', h)).toBe(strings.terminalActions.needsSession);
    expect(paramsNote('offline', h)).toBe(strings.terminalActions.notConnected('h'));
  });
});

describe('lists', () => {
  it('paramsOf and sameSet', () => {
    expect(paramsOf(undefined)).toEqual([]);
    expect(paramsOf(terminal('t'))).toEqual([]);
    expect(paramsOf(terminal('t', { startupParameters: [] }))).toEqual([]);
    expect(paramsOf(terminal('t', { startupParameters: ['--a'] }))).toEqual(['--a']);
    expect(sameSet(['--a', '--b'], ['--b', '--a'])).toBe(true);
    expect(sameSet(['--a'], ['--a', '--b'])).toBe(false);
    expect(sameSet([], [])).toBe(true);
  });
});

describe('the draft', () => {
  it('starts from the spec and toggles', () => {
    const d = initDraft(['--a']);
    expect(d).toEqual({ base: ['--a'], ticked: ['--a'], typed: [], touched: false, changedElsewhere: false });
    const off = draftOf(toggle(d, '--a'));
    expect(off.ticked).toEqual([]);
    expect(off.touched).toBe(true);
    const on = draftOf(toggle(off, '--b'));
    expect(on.ticked).toEqual(['--b']);
  });

  it('refuses the 17th tick', () => {
    const sixteen = Array.from({ length: 16 }, (_, i) => `--p${i}`);
    const d = initDraft(sixteen);
    expect(toggle(d, '--p16')).toEqual({ error: 'tooMany' });
    expect(addTyped(d, ok('--new'), sixteen)).toEqual({ error: 'tooMany' });
    // Unticking one makes room.
    expect(draftOf(toggle(draftOf(toggle(d, '--p0')), '--p16')).ticked).toHaveLength(16);
  });

  it('adds a typed entry ticked; a listed one is only ticked', () => {
    const d = initDraft([]);
    const r = addTyped(d, ok('--model opus'), []);
    expect('draft' in r && r.draft.ticked).toEqual(['--model opus']);
    expect('draft' in r && r.draft.typed).toEqual(['--model opus']);
    const listed = addTyped(d, ok('--effort high'), ['--effort high']);
    expect('draft' in listed && listed.draft.typed).toEqual([]);
    expect('draft' in listed && listed.draft.ticked).toEqual(['--effort high']);
    expect(addTyped(d, { ok: false, reason: 'too-long' }, [])).toEqual({ error: 'tooLong' });
    expect(addTyped(d, { ok: false, reason: 'control' }, [])).toEqual({ error: 'control' });
    expect(addTyped(d, { ok: false, reason: 'empty' }, [])).toEqual({ error: null });
  });

  it('follows the spec while untouched; a touched draft keeps its ticks', () => {
    const d = initDraft(['--a']);
    expect(followSpec(d, ['--a'])).toBe(d);
    expect(followSpec(d, ['--b'])).toEqual(initDraft(['--b']));
    const touched = draftOf(toggle(d, '--c'));
    expect(followSpec(touched, ['--a'])).toBe(touched);
    const moved = followSpec(touched, ['--b']);
    expect(moved.ticked).toEqual(['--a', '--c']);
    expect(moved.changedElsewhere).toBe(true);
    // Not a real change (order only): no notice.
    const two = draftOf(toggle(initDraft(['--a', '--b']), '--c'));
    expect(followSpec(two, ['--b', '--a']).changedElsewhere).toBe(false);
  });

  it('isDirty from the payload, applyList keeps spec order, typedSent', () => {
    const spec = ['--b', '--a'];
    let d = initDraft(spec);
    expect(isDirty(d, spec, displayList([], spec, d))).toBe(false);
    d = draftOf(toggle(d, '--a'));
    expect(isDirty(d, spec, displayList([], spec, d))).toBe(true);
    d = draftOf(toggle(d, '--a'));
    // Ticked back: the same set, not dirty, though touched.
    expect(isDirty(d, spec, displayList([], spec, d))).toBe(false);
    const r = addTyped(d, ok('--z'), displayList(['--y'], spec, d));
    const withZ = 'draft' in r ? r.draft : d;
    const withY = draftOf(toggle(withZ, '--y'));
    const rows = displayList(['--y'], spec, withY);
    expect(applyList(withY, spec, rows)).toEqual(['--b', '--a', '--y', '--z']);
    expect(typedSent(withY, ['--b', '--z'])).toEqual(['--z']);
  });

  it('displayList: offered order, spec-only, typed, then a ticked entry missing from the rest', () => {
    const d: ParamsDraft = {
      base: ['--s'],
      ticked: ['--s', '--gone', '--t'],
      typed: ['--t'],
      touched: true,
      changedElsewhere: false,
    };
    expect(displayList(['--o2', '--o1', '--s'], ['--s', '--x'], d)).toEqual([
      '--o2',
      '--o1',
      '--s',
      '--x',
      '--t',
      '--gone',
    ]);
  });
});

describe('the offered list', () => {
  it('heldByAgent over current and stale lists of every Host; removable per agent', () => {
    const a = host('a', online, ready, [
      terminal('1', { agent: 'claude', startupParameters: ['--m'] }),
      terminal('2', { agent: 'codex', startupParameters: ['-m o3'] }),
    ]);
    const b = host('b', online, { kind: 'opening' }, [terminal('3', { agent: 'claude', startupParameters: ['--e'] })], {
      stale: true,
    });
    const held = heldByAgent(snap([a, b]));
    expect([...(held.get('claude') ?? [])].sort()).toEqual(['--e', '--m']);
    expect([...(held.get('codex') ?? [])]).toEqual(['-m o3']);
    expect(removable('--m', 'claude', held)).toBe(false);
    // Held only by another agent: removable.
    expect(removable('-m o3', 'claude', held)).toBe(true);
    expect(removable('--free', 'claude', held)).toBe(true);
  });
});

describe('applyFailure', () => {
  const refused = (entry: string, code: string, reason = 'english'): RingFailure => ({
    kind: 'parameter-refused',
    entry,
    code,
    reason,
  });

  it('each code to its text, the row when the entry was sent', () => {
    const codes: [string, (e: string) => string][] = [
      ['managed', strings.params.refusal.managed],
      ['skipPermissions', strings.params.refusal.skipPermissions],
      ['bareSeparator', strings.params.refusal.bareSeparator],
      ['cannotSplit', strings.params.refusal.cannotSplit],
      ['notOption', strings.params.refusal.notOption],
      ['movesSession', strings.params.refusal.movesSession],
      ['tooMany', strings.params.refusal.tooMany],
      ['duplicate', strings.params.refusal.duplicate],
    ];
    for (const [code, text] of codes) {
      expect(applyFailure(refused('--x y', code), 'Claude Code', 'h', ['--x y'])).toEqual({
        row: '--x y',
        message: strings.params.refused('Claude Code', text('--x y')),
      });
    }
    // Whole-panel refusals: never on a row, even when the entry equals a sent row.
    const sheet: [string, (e: string) => string][] = [
      ['inlineConfig', strings.params.refusal.inlineConfig],
      ['shellValue', strings.params.refusal.shellValue],
      ['secret', strings.params.refusal.secret],
    ];
    for (const [code, text] of sheet) {
      expect(applyFailure(refused('--x y', code), 'Claude Code', 'h', ['--x y'])).toEqual({
        row: null,
        message: strings.params.refused('Claude Code', text('--x y')),
      });
    }
    expect(applyFailure(refused('--x', 'tooLong'), 'Pi', 'h', ['--x'])?.message).toBe(
      strings.params.refused('Pi', strings.params.invalid.tooLong),
    );
    expect(applyFailure(refused('--x', 'control'), 'Pi', 'h', ['--x'])?.message).toBe(
      strings.params.refused('Pi', strings.params.invalid.control),
    );
    // An unknown code: the computer's English reason.
    expect(applyFailure(refused('--x', 'future', 'is odd'), 'Pi', 'h', ['--x'])?.message).toBe(
      strings.params.refused('Pi', 'is odd'),
    );
  });

  it('a shortened entry (a credential) is shown at panel level', () => {
    const r = applyFailure(refused('--api-key …', 'secret'), 'Pi', 'h', ['--api-key sk-1']);
    expect(r?.row).toBeNull();
    // Also when the user typed the shortened text itself.
    expect(applyFailure(refused('--api-key …', 'secret'), 'Pi', 'h', ['--api-key …'])?.row).toBeNull();
    expect(r?.message).toBe(strings.params.refused('Pi', strings.params.refusal.secret('--api-key …')));
    expect(r?.message).not.toContain('sk-1');
  });

  it('the phone’s own check, unknown outcomes, offline kinds, the rest', () => {
    expect(applyFailure({ kind: 'invalid-parameter', reason: 'too-many' }, 'Pi', 'h', [])).toEqual({
      row: null,
      message: strings.params.invalid.tooMany,
    });
    expect(applyFailure({ kind: 'invalid-parameter', reason: 'duplicate' }, 'Pi', 'h', ['--a', ' --a'])?.message).toBe(
      strings.params.refusal.duplicate('--a'),
    );
    expect(applyFailure({ kind: 'invalid-parameter', reason: 'control' }, 'Pi', 'h', [])?.message).toBe(
      strings.params.invalid.control,
    );
    expect(applyFailure({ kind: 'indeterminate', reason: 'timeout' }, 'Pi', 'h', [])).toBeNull();
    expect(applyFailure({ kind: 'indeterminate', reason: 'not-durable' }, 'Pi', 'h', [])).toBeNull();
    for (const f of [{ kind: 'host-offline' }, { kind: 'unknown-host' }, { kind: 'stale', reason: 'session' }] as RingFailure[]) {
      expect(applyFailure(f, 'Pi', 'box', [])?.message).toBe(strings.terminalActions.notConnected('box'));
    }
    expect(applyFailure({ kind: 'daemon', message: 'boom', forbidden: false, indeterminate: false }, 'Pi', 'h', [])?.message).toBe(
      strings.params.failed('boom'),
    );
  });
});

describe('chipLabel', () => {
  it('names the agent and lists one entry per line', () => {
    expect(chipLabel('Claude Code', ['--model opus', '--effort high'])).toBe(
      'Startup parameters for Claude Code:\n--model opus\n--effort high',
    );
  });
});

describe('confirmationStands', () => {
  it('iOS: a background during the prompt voids it', () => {
    expect(confirmationStands('ios', ['inactive', 'active'], [], 'active')).toBe(true);
    expect(confirmationStands('ios', ['inactive', 'background', 'active'], [], 'active')).toBe(false);
  });

  it('Android: a system dialog (no background) stands; any background voids it', () => {
    // The biometric prompt and Android 11+'s credential fallback: dialogs over the app.
    expect(confirmationStands('android', ['inactive', 'active'], [], 'active')).toBe(true);
    expect(confirmationStands('android', [], [], 'active')).toBe(true);
    // Home during the fallback and back (or an older credential activity): void.
    expect(confirmationStands('android', ['background', 'active'], [], 'active')).toBe(false);
    expect(confirmationStands('android', ['background'], [], 'active')).toBe(false);
  });

  it('anywhere: away after the prompt, or not active now', () => {
    expect(confirmationStands('android', [], ['background', 'active'], 'active')).toBe(false);
    expect(confirmationStands('ios', [], [], 'background')).toBe(false);
  });
});
