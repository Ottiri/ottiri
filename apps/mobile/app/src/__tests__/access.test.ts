// Agent access, the pure part (src/ui/access.ts): availability, marks, the picker's
// candidates, requests, what each change needs and says, and when a list shows it.
import type { Host, RightsChange, Rights, Terminal } from '../ring/types';
import { strings } from '../strings';
import {
  BIOMETRIC_TITLE_MAX,
  accessAvailability,
  accessMarkLabels,
  accessMarks,
  changeError,
  changeShown,
  describeChange,
  fitTitle,
  grantOf,
  isEnabling,
  linkCandidates,
  nameOfRef,
  requestView,
} from '../ui/access';
import { featuresWithout, host, snap, terminal } from '../../test/fixtures';

const a = strings.access;
const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };

function rights(over: Partial<Rights> = {}): Rights {
  return { links: [], inbound: [], control: false, requests: [], answered: [], ...over };
}

function link(target: string, answerPrompts = false, h?: string) {
  return { target: h ? { host: h, terminal: target } : { terminal: target }, answerPrompts, by: { kind: 'mobile' as const }, atMs: 1 };
}

const holder = terminal('A', { customTitle: 'Holder' });
const b = terminal('B', { customTitle: 'Bee' });
const c = terminal('C', { customTitle: 'Cee' });
const shell = terminal('S', { agent: undefined, customTitle: 'Shell' });
const ended = terminal('E', { customTitle: 'Ended', exitCode: 0 });

function local(ts: Terminal[] = [holder, b, c, shell, ended], over: Partial<Host> = {}): Host {
  return host('h', online, ready, ts, { rightsRevision: 3, ...over });
}

describe('availability', () => {
  it('needs a current list, an agent, agent.control, and term.rights.mobile to change', () => {
    const h = local();
    expect(accessAvailability(h, holder)).toBe('enabled');
    expect(accessAvailability(h, undefined)).toBe('gone');
    expect(accessAvailability(h, shell)).toBe('not-agent');
    expect(accessAvailability(h, ended)).toBe('gone');
    expect(accessAvailability({ ...h, stale: true }, holder)).toBe('offline');
    expect(accessAvailability({ ...h, session: { kind: 'failed', reason: 'x' } }, holder)).toBe('offline');
    expect(accessAvailability({ ...h, features: featuresWithout('rights', 'rightsEdit') }, holder)).toBe('unsupported');
    expect(accessAvailability({ ...h, features: featuresWithout('rightsEdit') }, holder)).toBe('read-only');
    expect(accessAvailability(local([b]), holder)).toBe('gone');
  });
});

describe('marks', () => {
  it('requests, Control and Links; none for an ended Terminal or empty rights', () => {
    expect(accessMarks(terminal('x'))).toBeNull();
    expect(accessMarks(terminal('x', { rights: rights() }))).toBeNull();
    const m = accessMarks(terminal('x', { rights: rights({ control: true, links: [link('B'), link('C')], requests: [{ id: 'q', right: { kind: 'control' }, atMs: 1 }] }) }));
    expect(m).toEqual({ control: true, links: 2, asks: 1 });
    expect(accessMarkLabels(m)).toEqual([a.mark.asks(1), a.mark.control, a.mark.links(2)]);
    expect(accessMarks(terminal('x', { exitCode: 1, rights: rights({ control: true }) }))).toBeNull();
  });
});

describe('the picker', () => {
  it('lists running agent Terminals, local first; never shells, ended ones or the holder', () => {
    const other = host('o', online, ready, [terminal('X', { customTitle: 'Far' })]);
    const h = local();
    const groups = linkCandidates(h, holder, snap([other, h]), 'add');
    expect(groups.map((g) => [g.hostName, g.local])).toEqual([
      ['h', true],
      ['o', false],
    ]);
    expect(groups[0].rows.map((r) => r.terminal.id)).toEqual(['B', 'C']);
    expect(groups[1].rows[0].disabled).toBe('otherHost');
  });

  it('disables an existing Link when adding, marks it when granting', () => {
    const hold = { ...holder, rights: rights({ links: [link('B')] }) };
    const h = local([hold, b, c]);
    const add = linkCandidates(h, hold, snap([h]), 'add')[0].rows;
    expect(add.find((r) => r.terminal.id === 'B')).toMatchObject({ disabled: 'linked', existing: true });
    const grant = linkCandidates(h, hold, snap([h]), 'grant')[0].rows;
    expect(grant.find((r) => r.terminal.id === 'B')).toMatchObject({ existing: true });
    expect(grant.find((r) => r.terminal.id === 'B')?.disabled).toBeUndefined();
  });

  it('disables everything offline or on an older ottiri; filters by the query', () => {
    expect(linkCandidates(local(undefined, { stale: true }), holder, snap([]), 'add')[0].rows[0].disabled).toBe('offline');
    expect(
      linkCandidates(local(undefined, { features: featuresWithout('rightsEdit') }), holder, snap([]), 'add')[0].rows[0].disabled,
    ).toBe('unsupported');
    const h = local();
    expect(linkCandidates(h, holder, snap([h]), 'add', 'cee')[0].rows.map((r) => r.terminal.id)).toEqual(['C']);
    expect(linkCandidates(h, holder, snap([h]), 'add', 'nothing')).toEqual([]);
  });
});

describe('requests', () => {
  const time = () => '1m ago';
  const h = local();
  it('Control; a named Link; a missing one; a hint; reason and time', () => {
    expect(requestView({ id: 'q', right: { kind: 'control' }, atMs: 1 }, h, holder, snap([h]), time)).toMatchObject({
      title: a.request.control,
      needsTarget: false,
      lines: [a.request.at('1m ago')],
    });
    const named = requestView(
      { id: 'q', right: { kind: 'link', target: { terminal: 'B' }, answerPrompts: true }, reason: 'tests', atMs: 1 },
      h,
      holder,
      snap([h]),
      time,
    );
    expect(named).toMatchObject({ title: a.request.link('Bee'), needsTarget: false, answerPrompts: true });
    expect(named.lines).toEqual([a.request.answerPrompts, a.request.reason('tests'), a.request.at('1m ago')]);
    const gone = requestView({ id: 'q', right: { kind: 'link', target: { terminal: 'E' }, answerPrompts: false }, atMs: 1 }, h, holder, snap([h]), time);
    expect(gone.kind.kind).toBe('link-missing');
    expect(gone.needsTarget).toBe(true);
    expect(gone.lines).toContain(a.request.targetMissing);
    const hint = requestView({ id: 'q', right: { kind: 'link', targetHint: 'the frontend', answerPrompts: false }, atMs: 1 }, h, holder, snap([h]), time);
    expect(hint).toMatchObject({ title: a.request.linkHint('the frontend'), needsTarget: true });
  });

  it('a grant takes the named target or the picked one; answers off unless turned on', () => {
    const v = requestView({ id: 'q', right: { kind: 'link', target: { terminal: 'B' }, answerPrompts: true }, atMs: 1 }, h, holder, snap([h]), time);
    expect(grantOf(v, undefined, false)).toEqual({ op: 'grant', request: 'q', target: 'B', answerPrompts: false });
    expect(grantOf(v, 'C', true)).toEqual({ op: 'grant', request: 'q', target: 'C', answerPrompts: true });
    const ctl = requestView({ id: 'r', right: { kind: 'control' }, atMs: 1 }, h, holder, snap([h]), time);
    expect(grantOf(ctl, undefined, true)).toEqual({ op: 'grant', request: 'r', answerPrompts: false });
  });

  it('names a ref by its Tab name, else its id', () => {
    expect(nameOfRef({ terminal: 'B' }, h, snap([h]))).toBe('Bee');
    expect(nameOfRef({ terminal: '0123456789abcdef' }, h, snap([h]))).toBe('01234567');
  });
});

describe('what a change needs', () => {
  const enabling: RightsChange[] = [
    { op: 'control', on: true },
    { op: 'link-add', target: 'B', answerPrompts: false },
    { op: 'link-set-answer', target: 'B', answerPrompts: true },
    { op: 'grant', request: 'q', target: 'B', answerPrompts: false },
    { op: 'grant', request: 'q', answerPrompts: false },
  ];
  const taking: RightsChange[] = [
    { op: 'control', on: false },
    { op: 'link-set-answer', target: 'B', answerPrompts: false },
    { op: 'link-remove', target: 'B' },
    { op: 'decline', request: 'q' },
  ];

  it('enabling changes need a confirmation; taking access away does not', () => {
    for (const ch of enabling) {
      expect(isEnabling(ch)).toBe(true);
      expect(describeChange(ch, { holder: 'Holder', target: 'Bee' })).not.toBeNull();
    }
    for (const ch of taking) {
      expect(isEnabling(ch)).toBe(false);
      expect(describeChange(ch, { holder: 'Holder', target: 'Bee' })).toBeNull();
    }
  });

  it('each names its exact change in the sheet and the biometric title', () => {
    // The Control sheet names the holder; the Answer-prompts sheet names holder and target.
    expect(describeChange({ op: 'control', on: true }, { holder: 'Holder' })).toEqual({
      title: a.biometric.control('Holder'),
      body: a.control.confirm.body,
      ok: a.control.confirm.ok,
      biometric: a.biometric.control('Holder'),
    });
    expect(describeChange({ op: 'link-add', target: 'B', answerPrompts: false }, { holder: 'Holder', target: 'Bee' })?.biometric).toBe(
      a.biometric.linkAdd('Holder', 'Bee'),
    );
    expect(describeChange({ op: 'link-set-answer', target: 'B', answerPrompts: true }, { holder: 'Holder', target: 'Bee' })).toMatchObject({
      title: a.biometric.answerOn('Holder', 'Bee'),
      biometric: a.biometric.answerOn('Holder', 'Bee'),
    });
    const g = { op: 'grant' as const, request: 'q', target: 'B', answerPrompts: false };
    expect(describeChange(g, { holder: 'Holder', target: 'Bee' })).toMatchObject({
      body: a.grant.confirm.body.link('Holder', 'Bee'),
      biometric: a.biometric.grantLink('Holder', 'Bee'),
    });
    expect(describeChange({ ...g, answerPrompts: true }, { holder: 'Holder', target: 'Bee' })).toMatchObject({
      body: a.grant.confirm.body.linkAnswer('Holder', 'Bee'),
      biometric: a.biometric.grantLinkAnswer('Holder', 'Bee'),
    });
    expect(describeChange(g, { holder: 'Holder', target: 'Bee', existing: true })?.body).toBe(a.grant.confirm.body.existing('Holder', 'Bee'));
    expect(describeChange({ ...g, answerPrompts: true }, { holder: 'Holder', target: 'Bee', existing: true })?.body).toBe(
      a.grant.confirm.body.existingAnswer('Holder', 'Bee'),
    );
    expect(describeChange({ op: 'grant', request: 'q', answerPrompts: false }, { holder: 'Holder', control: true })).toMatchObject({
      title: a.biometric.grantControl('Holder'),
      biometric: a.biometric.grantControl('Holder'),
    });
  });

  it('a long biometric title shortens the names, keeping both', () => {
    const long = 'x'.repeat(60);
    const t = fitTitle(a.biometric.grantLinkAnswer, long, 'Bee');
    expect([...t].length).toBeLessThanOrEqual(BIOMETRIC_TITLE_MAX);
    expect(t).toContain('Bee');
    expect(t).toContain('…');
    expect(fitTitle(a.biometric.control, 'Short')).toBe(a.biometric.control('Short'));
  });
});

describe('when a list shows a change', () => {
  const h = local();
  it('each op by its own state', () => {
    const r = rights({ control: true, links: [link('B', true)], requests: [{ id: 'q', right: { kind: 'control' }, atMs: 1 }] });
    expect(changeShown({ op: 'link-add', target: 'B', answerPrompts: false }, r, h)).toBe(true);
    expect(changeShown({ op: 'link-add', target: 'C', answerPrompts: false }, r, h)).toBe(false);
    expect(changeShown({ op: 'link-set-answer', target: 'B', answerPrompts: true }, r, h)).toBe(true);
    expect(changeShown({ op: 'link-set-answer', target: 'B', answerPrompts: false }, r, h)).toBe(false);
    expect(changeShown({ op: 'link-remove', target: 'B' }, r, h)).toBe(false);
    expect(changeShown({ op: 'link-remove', target: 'C' }, r, h)).toBe(true);
    expect(changeShown({ op: 'control', on: true }, r, h)).toBe(true);
    expect(changeShown({ op: 'control', on: false }, undefined, h)).toBe(true);
    expect(changeShown({ op: 'grant', request: 'q', answerPrompts: false }, r, h)).toBe(false);
    expect(changeShown({ op: 'decline', request: 'gone' }, r, h)).toBe(true);
  });
});

describe('errors', () => {
  it('maps the codes; sent-without-answer waits; a withdrawal and a lock say so', () => {
    expect(changeError({ kind: 'rights', code: 'limit_reached', message: 'x' })).toBe(a.err.limit);
    expect(changeError({ kind: 'rights', code: 'not_found', message: 'x' })).toBe(a.err.requestGone);
    // The Daemon's file error and a stop are not shown as they come.
    expect(changeError({ kind: 'rights', code: 'save_failed', message: 'write: EIO' })).toBe(a.err.saveFailed);
    expect(changeError({ kind: 'rights', code: 'shutting_down', message: 'x' })).toBe(a.err.shuttingDown);
    expect(changeError({ kind: 'rights', code: 'remote_unsupported', message: 'x' })).toBe(a.err.remote);
    expect(changeError({ kind: 'rights', code: 'new_code', message: 'the reason' })).toBe(a.err.failed('the reason'));
    expect(changeError({ kind: 'indeterminate', reason: 'timeout' })).toBeNull();
    expect(changeError({ kind: 'stale', reason: 'rights' })).toBe(a.err.stale);
    expect(changeError({ kind: 'stale', reason: 'locked' })).toBe(a.unavailable.locked);
    expect(changeError({ kind: 'unsupported', capability: 'x' })).toBe(a.updateNeeded);
    expect(changeError({ kind: 'host-offline' })).toBe(a.unavailable.offline);
  });
});
