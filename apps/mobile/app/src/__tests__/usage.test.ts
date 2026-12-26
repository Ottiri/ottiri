import type { RingFailure } from '../ring/types';
import { strings } from '../strings';
import {
  ageText,
  durationUntil,
  formatPercent,
  hostUsageView,
  parseClaudeLimits,
  parseCodexUsage,
  parseStatusline,
  readOf,
  resetText,
  usageSummary,
  windowLabel,
  type HostReading,
} from '../ui/usage';
import { host } from '../../test/fixtures';

const NOW = Date.UTC(2026, 10, 11, 12, 0, 0);
const MIN = 60_000;
const HOUR = 60 * MIN;
const sec = (ms: number) => Math.floor(ms / 1000);
const u = strings.usage;

const claudeJson = (over: Record<string, unknown> = {}) =>
  JSON.stringify({
    five_hour_pct: 42.4,
    seven_day_pct: 81,
    five_hour_resets_at: sec(NOW + 2 * HOUR),
    seven_day_resets_at: sec(NOW + 3 * 24 * HOUR + 5 * HOUR),
    last_update_iso: new Date(NOW - 5 * MIN).toISOString(),
    source_session_id: 's1',
    ...over,
  });

const codexJson = (over: Record<string, unknown> = {}) =>
  JSON.stringify({
    present: true,
    primary: { used_percent: 12, window_minutes: 300, resets_at: sec(NOW + 90 * MIN) },
    secondary: { used_percent: 33, window_minutes: 10080, resets_at: sec(NOW + 2 * 24 * HOUR) },
    plan_type: 'pro',
    rate_limits_updated_iso: new Date(NOW - 3 * HOUR).toISOString(),
    daily_sessions: [],
    ...over,
  });

const setupJson = (has = true, present = true) =>
  JSON.stringify({ has_statusline: has, stats_dir_present: present, stats_session_count: present ? 2 : 0, home_dir: '/h' });

function reading(over: Partial<Record<'statusline' | 'claude' | 'codex', string | RingFailure>> = {}): HostReading {
  const r = <T,>(v: string | RingFailure, parse: (t: string) => T | null) =>
    typeof v === 'string' ? readOf(v, parse) : { ok: false as const, failure: v };
  return {
    statusline: r(over.statusline ?? setupJson(), parseStatusline),
    claude: r(over.claude ?? claudeJson(), parseClaudeLimits),
    codex: r(over.codex ?? codexJson(), parseCodexUsage),
    readAtMs: NOW - 10 * MIN,
  };
}

const daemonRefusal: RingFailure = { kind: 'daemon', message: 'unknown method `get_codex_usage`', forbidden: false, indeterminate: false };
const offline: RingFailure = { kind: 'host-offline' };
const ready = { kind: 'ready' as const };
const online = { kind: 'online' as const };

describe('parsers', () => {
  it('reads Claude limits, seconds to ms', () => {
    expect(parseClaudeLimits(claudeJson())).toEqual({
      fiveHour: { percent: 42.4, resetsAtMs: sec(NOW + 2 * HOUR) * 1000, minutes: 300, slot: 0 },
      weekly: { percent: 81, resetsAtMs: sec(NOW + 3 * 24 * HOUR + 5 * HOUR) * 1000, minutes: 10080, slot: 1 },
      updatedMs: NOW - 5 * MIN,
    });
  });

  it('missing, null and wrong-typed Claude windows are no data, not 0 %', () => {
    const p = parseClaudeLimits(JSON.stringify({ five_hour_pct: null, seven_day_pct: '50', five_hour_resets_at: null }))!;
    expect(p.fiveHour).toBeNull();
    expect(p.weekly).toBeNull();
    expect(p.updatedMs).toBeNull();
    expect(parseClaudeLimits('{}')).toEqual({ fiveHour: null, weekly: null, updatedMs: null });
    // A negative or non-finite percentage is not data either.
    expect(parseClaudeLimits(JSON.stringify({ five_hour_pct: -1 }))!.fiveHour).toBeNull();
  });

  it('null resets and bad timestamps are unknown', () => {
    const p = parseClaudeLimits(claudeJson({ five_hour_resets_at: null, seven_day_resets_at: -5, last_update_iso: 'yesterday' }))!;
    expect(p.fiveHour!.resetsAtMs).toBeNull();
    expect(p.weekly!.resetsAtMs).toBeNull();
    expect(p.updatedMs).toBeNull();
  });

  it('unknown fields are ignored', () => {
    expect(parseClaudeLimits(claudeJson({ extra: { nested: true }, opus_pct: 3 }))!.fiveHour!.percent).toBe(42.4);
    expect(parseCodexUsage(codexJson({ tertiary: { used_percent: 1 }, credits: 5 }))!.windows).toHaveLength(2);
  });

  it('malformed JSON, arrays and scalars are unreadable', () => {
    for (const t of ['', 'not json', '[1,2]', 'null', '42', '"x"', '{"five_hour_pct":']) {
      expect(parseClaudeLimits(t)).toBeNull();
      expect(parseCodexUsage(t)).toBeNull();
      expect(parseStatusline(t)).toBeNull();
    }
    expect(readOf('nope', parseCodexUsage)).toEqual({ ok: false, failure: 'malformed' });
  });

  it('reads Codex windows, plan and staleness time', () => {
    const p = parseCodexUsage(codexJson())!;
    expect(p.present).toBe(true);
    expect(p.windows.map((w) => [w.percent, w.minutes])).toEqual([[12, 300], [33, 10080]]);
    expect(p.plan).toBe('pro');
    expect(p.updatedMs).toBe(NOW - 3 * HOUR);
  });

  it('Codex with missing or partial windows keeps only those with a percentage', () => {
    expect(parseCodexUsage(codexJson({ primary: null, secondary: { used_percent: 5, window_minutes: null, resets_at: null } }))!.windows).toEqual([
      { percent: 5, resetsAtMs: null, minutes: null, slot: 1 },
    ]);
    const none = parseCodexUsage(JSON.stringify({ present: false, primary: null, secondary: null, plan_type: null }))!;
    expect(none).toEqual({ present: false, windows: [], plan: null, updatedMs: null });
    expect(parseCodexUsage(codexJson({ plan_type: '  ' }))!.plan).toBeNull();
    expect(parseCodexUsage(codexJson({ primary: { used_percent: null } }))!.windows).toHaveLength(1);
  });

  it('reads the statusline probe', () => {
    expect(parseStatusline(setupJson(true, true))).toEqual({ hasStatusline: true, statsPresent: true, sessionCount: 2 });
    expect(parseStatusline('{}')).toEqual({ hasStatusline: false, statsPresent: false, sessionCount: 0 });
  });
});

describe('formatting', () => {
  it('rounds percentages', () => {
    expect(formatPercent(42.4)).toBe('42%');
    expect(formatPercent(99.6)).toBe('100%');
    expect(formatPercent(0)).toBe('0%');
  });

  it('labels windows from their length', () => {
    expect(windowLabel(300)).toBe(u.fiveHour);
    expect(windowLabel(10080)).toBe(u.weekly);
    expect(windowLabel(1440)).toBe(u.daily);
    expect(windowLabel(2880)).toBe(u.days(2));
    expect(windowLabel(60)).toBe(u.hours(1));
    expect(windowLabel(45)).toBe(u.minutes(45));
    expect(windowLabel(null, 0)).toBe(u.fiveHour);
    expect(windowLabel(null, 1)).toBe(u.weekly);
  });

  it('counts down to a reset', () => {
    expect(durationUntil(NOW + 2 * HOUR + 5 * MIN, NOW)).toBe('2h 5m');
    expect(durationUntil(NOW + 2 * HOUR, NOW)).toBe('2h');
    expect(durationUntil(NOW + 3 * 24 * HOUR + 4 * HOUR + 59 * MIN, NOW)).toBe('3d 4h');
    expect(durationUntil(NOW + 12 * MIN + 30_000, NOW)).toBe('12m');
    expect(durationUntil(NOW + 30_000, NOW)).toBe(u.duration.lessThanMinute);
    expect(durationUntil(NOW, NOW)).toBeNull();
    expect(durationUntil(NOW + 2 * HOUR, NOW, true)).toBe('2 hours');
    expect(durationUntil(NOW + HOUR + MIN, NOW, true)).toBe('1 hour 1 minute');
    expect(durationUntil(NOW + 24 * HOUR, NOW, true)).toBe('1 day');
    expect(resetText(NOW + 2 * HOUR, NOW)).toBe(u.resetsIn('2h'));
    expect(resetText(NOW - 1, NOW)).toBe(u.resetSince);
    expect(resetText(null, NOW)).toBe(u.noReset);
  });

  it('says how old a reading is', () => {
    expect(ageText(NOW - 5 * MIN, NOW)).toBe(u.asOf(strings.time.minutesAgo(5)));
    expect(ageText(NOW - 10_000, NOW)).toBe(u.asOf(strings.time.justNow));
    expect(ageText(null, NOW)).toBe(u.asOfUnknown);
  });
});

describe('a computer\'s view', () => {
  const work = (session: Parameters<typeof host>[2] = ready, presence: Parameters<typeof host>[1] = online) =>
    host('work', presence, session);

  it('shows Claude and Codex bars with labels, resets, age, plan and stale marking', () => {
    const v = hostUsageView(work(), undefined, reading(), NOW);
    expect(v.notice).toBeNull();
    expect(v.message).toBeNull();
    const [claude, codex] = v.cards;
    expect(claude.body.kind).toBe('bars');
    if (claude.body.kind !== 'bars' || codex.body.kind !== 'bars') throw new Error('bars');
    const [five, week] = claude.body.bars;
    expect(five).toMatchObject({ label: u.limit(u.fiveHour), value: '42% used', reset: u.resetsIn('2h'), high: false, fill: 42.4 });
    expect(five.a11y).toBe('Claude Code 5-hour limit, 42 percent used, resets in 2 hours');
    expect(week).toMatchObject({ label: u.limit(u.weekly), value: '81% used', high: true });
    expect(week.a11y).toBe('Claude Code weekly limit, 81 percent used, resets in 3 days 5 hours');
    expect(claude.body.foot).toBe(u.asOf(strings.time.minutesAgo(5)));
    expect(codex.body.bars.map((b) => b.label)).toEqual([u.limit(u.fiveHour), u.limit(u.weekly)]);
    expect(codex.body.plan).toBe(u.plan('pro'));
    expect(codex.body.foot).toBe(u.codexAsOf(strings.time.hoursAgo(3)));
  });

  it('a window that reset since the reading shows no gauge', () => {
    const v = hostUsageView(work(), undefined, reading({ claude: claudeJson({ five_hour_resets_at: sec(NOW - MIN) }) }), NOW);
    const c = v.cards[0].body;
    if (c.kind !== 'bars') throw new Error('bars');
    expect(c.bars[0]).toMatchObject({ fill: null, value: u.resetSince, reset: null });
    expect(c.bars[0].a11y).toContain(u.resetSinceSpoken);
  });

  it('one missing Claude window says no data, the other shows', () => {
    const v = hostUsageView(work(), undefined, reading({ claude: claudeJson({ seven_day_pct: null }) }), NOW);
    const c = v.cards[0].body;
    if (c.kind !== 'bars') throw new Error('bars');
    expect(c.bars[1]).toMatchObject({ fill: null, value: u.windowNoData });
  });

  it('a 0 % reading is a real 0 % bar', () => {
    const v = hostUsageView(work(), undefined, reading({ claude: claudeJson({ five_hour_pct: 0 }) }), NOW);
    const c = v.cards[0].body;
    if (c.kind !== 'bars') throw new Error('bars');
    expect(c.bars[0]).toMatchObject({ fill: 0, value: '0% used' });
  });

  it('Claude without the statusline hook says how to turn it on', () => {
    const empty = JSON.stringify({ five_hour_pct: null, seven_day_pct: null });
    for (const setup of [setupJson(false, false), setupJson(true, false)]) {
      const v = hostUsageView(work(), undefined, reading({ statusline: setup, claude: empty }), NOW);
      expect(v.cards[0].body).toEqual({ kind: 'message', text: u.claudeSetup('work'), tone: 'info' });
    }
    // Set up, but nothing yet.
    const v = hostUsageView(work(), undefined, reading({ claude: empty }), NOW);
    expect(v.cards[0].body).toEqual({ kind: 'message', text: u.claudeNoData('work'), tone: 'info' });
  });

  it('Codex absent or without limits says so', () => {
    const absent = hostUsageView(work(), undefined, reading({ codex: JSON.stringify({ present: false }) }), NOW);
    expect(absent.cards[1].body).toEqual({ kind: 'message', text: u.codexAbsent('work'), tone: 'info' });
    const none = hostUsageView(work(), undefined, reading({ codex: JSON.stringify({ present: true, primary: null }) }), NOW);
    expect(none.cards[1].body).toEqual({ kind: 'message', text: u.codexNoData('work'), tone: 'info' });
  });

  it('an older ottiri refusing one method: update, per card', () => {
    const v = hostUsageView(work(), undefined, reading({ codex: daemonRefusal }), NOW);
    expect(v.cards[0].body.kind).toBe('bars');
    expect(v.cards[1].body).toEqual({ kind: 'message', text: u.updateHost('work'), tone: 'warn' });
  });

  it('an older ottiri refusing everything: one update message, no cards', () => {
    const v = hostUsageView(work(), undefined, reading({ statusline: daemonRefusal, claude: daemonRefusal, codex: daemonRefusal }), NOW);
    expect(v.cards).toEqual([]);
    expect(v.message).toBe(u.updateHost('work'));
  });

  it('nothing came back: one read-failed message', () => {
    const v = hostUsageView(work(), undefined, reading({ statusline: offline, claude: offline, codex: 'garbage' }), NOW);
    expect(v.cards).toEqual([]);
    expect(v.message).toBe(u.readFailed('work'));
  });

  it('a malformed answer is a read failure, never 0 %', () => {
    const v = hostUsageView(work(), undefined, reading({ claude: '<html>' }), NOW);
    expect(v.cards[0].body).toEqual({ kind: 'message', text: u.readFailed('work'), tone: 'warn' });
  });

  it('connected, not read yet: loading', () => {
    const v = hostUsageView(work(), undefined, undefined, NOW);
    expect(v).toMatchObject({ message: u.loading, cards: [], notice: null });
  });

  it('not connected without a reading: says so, no cards', () => {
    const v = hostUsageView(work({ kind: 'offline' }, { kind: 'unreachable' }), { kind: 'connected', limited: false }, undefined, NOW);
    expect(v.cards).toEqual([]);
    expect(v.message).toBeNull();
    expect(v.notice).toBe(u.notConnected('work', strings.host.unreachable));
  });

  it('not connected with a reading: last known values, marked', () => {
    const v = hostUsageView(work({ kind: 'offline' }, { kind: 'closed', reason: 'quit' }), { kind: 'connected', limited: false }, reading(), NOW);
    expect(v.cards).toHaveLength(2);
    expect(v.notice).toBe(`${u.notConnected('work', strings.host.closed)} ${u.lastKnown}`);
  });

  it('a computer that needs an update says so', () => {
    const v = hostUsageView(work({ kind: 'needs-update', update: 'daemon', ours: { min: 1, max: 2 }, theirs: { min: 0, max: 0 }, daemonVersion: '1.0.0' }), undefined, undefined, NOW);
    expect(v.notice).toBe(u.notConnected('work', strings.host.updateDaemon));
  });
});

describe('Settings summary', () => {
  const fresh = (r: HostReading): HostReading => ({ ...r, readAtMs: NOW - MIN });
  const on = (r: HostReading | undefined, ready = true) => ({ ready, reading: r });

  it('the fullest current window per agent across computers, named, with "used"', () => {
    const a = fresh(reading());
    const b = fresh(reading({ claude: claudeJson({ five_hour_pct: 70, seven_day_pct: 20 }), codex: JSON.stringify({ present: false }) }));
    // a's weekly 81 % is fuller than b's 5-hour 70 %; Codex's weekly 33 % beats its 5-hour 12 %.
    expect(usageSummary([on(a), on(b), on(undefined)], NOW)).toBe('Claude Code weekly 81% used · Codex weekly 33% used');
  });

  it('an exhausted weekly limit shows even when the 5-hour one is low', () => {
    const r = fresh(reading({ claude: claudeJson({ five_hour_pct: 4, seven_day_pct: 100 }), codex: JSON.stringify({ present: false }) }));
    expect(usageSummary([on(r)], NOW)).toBe('Claude Code weekly 100% used');
  });

  it('a Codex secondary window without a length is named weekly', () => {
    const r = fresh(reading({
      claude: JSON.stringify({}),
      codex: codexJson({ primary: null, secondary: { used_percent: 60, window_minutes: null, resets_at: null } }),
    }));
    expect(usageSummary([on(r)], NOW)).toBe('Codex weekly 60% used');
  });

  it('leaves out computers that are not connected, old readings and failed refreshes', () => {
    const r = reading();
    expect(usageSummary([on(fresh(r), false)], NOW)).toBe(u.settingsNone);
    expect(usageSummary([on({ ...r, readAtMs: NOW - 2 * HOUR })], NOW)).toBe(u.settingsNone);
    expect(usageSummary([on({ ...fresh(r), refreshFailed: true })], NOW)).toBe(u.settingsNone);
  });

  it('no data, reset windows or failures: a plain description', () => {
    expect(usageSummary([], NOW)).toBe(u.settingsNone);
    const reset = fresh(reading({
      claude: claudeJson({ five_hour_resets_at: sec(NOW - MIN), seven_day_resets_at: sec(NOW - MIN) }),
      codex: daemonRefusal,
    }));
    expect(usageSummary([on(reset)], NOW)).toBe(u.settingsNone);
  });

  it('under 1 % is "<1% used", never 0', () => {
    const r = fresh(reading({ claude: claudeJson({ five_hour_pct: 0.4, seven_day_pct: 0.2 }), codex: JSON.stringify({ present: false }) }));
    expect(usageSummary([on(r)], NOW)).toBe('Claude Code 5-hour <1% used');
  });
});

describe('edge cases', () => {
  const work = () => host('work', online, ready);

  it('Codex windows keep their slot: secondary only, without a length, is weekly', () => {
    const v = hostUsageView(work(), undefined, reading({
      codex: codexJson({ primary: null, secondary: { used_percent: 60, window_minutes: null, resets_at: sec(NOW + HOUR) } }),
    }), NOW);
    const b = v.cards[1].body;
    if (b.kind !== 'bars') throw new Error('bars');
    expect(b.bars.map((x) => [x.key, x.label])).toEqual([['1', u.limit(u.weekly)]]);
  });

  it('Codex primary only, without a length, is 5-hour', () => {
    const v = hostUsageView(work(), undefined, reading({
      codex: codexJson({ primary: { used_percent: 7, window_minutes: null, resets_at: null }, secondary: null }),
    }), NOW);
    const b = v.cards[1].body;
    if (b.kind !== 'bars') throw new Error('bars');
    expect(b.bars.map((x) => [x.key, x.label])).toEqual([['0', u.limit(u.fiveHour)]]);
  });

  it('under 1 % reads "<1% used" and is spoken as less than 1 percent', () => {
    const v = hostUsageView(work(), undefined, reading({ claude: claudeJson({ five_hour_pct: 0.4 }) }), NOW);
    const b = v.cards[0].body;
    if (b.kind !== 'bars') throw new Error('bars');
    expect(b.bars[0].value).toBe('<1% used');
    expect(b.bars[0].a11y).toBe('Claude Code 5-hour limit, less than 1 percent used, resets in 2 hours');
    expect(formatPercent(0.6)).toBe('1%');
  });

  it('every Claude window reset since an old reading: one "no current data" line', () => {
    const old = claudeJson({
      five_hour_resets_at: sec(NOW - 20 * 24 * HOUR),
      seven_day_resets_at: sec(NOW - 15 * 24 * HOUR),
      last_update_iso: new Date(NOW - 21 * 24 * HOUR).toISOString(),
    });
    const v = hostUsageView(work(), undefined, reading({ claude: old }), NOW);
    expect(v.cards[0].body).toEqual({ kind: 'message', text: u.noCurrentDataSince(strings.time.daysAgo(21)), tone: 'info' });
  });

  it('every Codex window reset: one line too', () => {
    const v = hostUsageView(work(), undefined, reading({
      codex: codexJson({
        primary: { used_percent: 50, window_minutes: 300, resets_at: sec(NOW - HOUR) }, secondary: null,
        rate_limits_updated_iso: null,
      }),
    }), NOW);
    expect(v.cards[1].body).toEqual({ kind: 'message', text: u.noCurrentData, tone: 'info' });
  });

  it('a failed statusline probe promises nothing', () => {
    const v = hostUsageView(work(), undefined, reading({ statusline: offline, claude: JSON.stringify({}) }), NOW);
    expect(v.cards[0].body).toEqual({ kind: 'message', text: u.claudeNoDataUnknown('work'), tone: 'info' });
  });

  it('a connected computer whose refresh got no answer shows its last values, marked', () => {
    const v = hostUsageView(work(), undefined, { ...reading(), refreshFailed: true }, NOW);
    expect(v.notice).toBe(u.refreshFailed);
    expect(v.cards).toHaveLength(2);
  });
});
