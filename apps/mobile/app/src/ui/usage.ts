// Agent-subscription usage, without React: reading what a Host's Daemon
// answered (defensively: an older or newer Ottiri may leave fields out, add some, or answer
// with something else), and what the Usage screen and its Settings row show for it.
//
// Claude Code's limits come from its statusline hook on the computer (account-wide, as fresh
// as Claude Code's last reply); Codex's from its last run (always marked "as of"). Nothing is
// ever shown as a 0 % gauge unless the computer said 0: a missing, unreadable or reset window
// says so in words.
import type { Host, Link, RingFailure } from '../ring/types';
import { strings } from '../strings';
import { hostStatus } from './hostStatus';
import { relativeTime } from './inbox';

// ---- What the Daemon answered ---------------------------------------------------------------

/** One rate-limit window as read: `percent` used (0 or more), when it resets, its length. */
export interface LimitWindow {
  percent: number | null;
  /** Unix ms; null when unknown. */
  resetsAtMs: number | null;
  /** The window's length in minutes, when the computer said. */
  minutes: number | null;
  /**
   * Which window it is: 0 the short one (Claude's 5-hour, Codex's primary), 1 the long one
   * (weekly, Codex's secondary). Names the window when `minutes` is unknown.
   */
  slot: 0 | 1;
}

/** `probe_statusline_setup`: whether Claude Code's statusline hook writes usage. */
export interface StatuslineSetup {
  hasStatusline: boolean;
  statsPresent: boolean;
  sessionCount: number;
}

/** `get_global_rate_limits`: Claude's account-wide limits. */
export interface ClaudeLimits {
  fiveHour: LimitWindow | null;
  weekly: LimitWindow | null;
  /** Unix ms of the statusline snapshot they came from. */
  updatedMs: number | null;
}

/** `get_codex_usage`: Codex's limits as of its last run. */
export interface CodexLimits {
  /** Codex has a sessions directory on the computer. */
  present: boolean;
  /** primary, then secondary; only those the computer sent. */
  windows: LimitWindow[];
  plan: string | null;
  /** Unix ms of the run the limits came from. */
  updatedMs: number | null;
}

type Obj = Record<string, unknown>;

const obj = (v: unknown): Obj | null => (v !== null && typeof v === 'object' && !Array.isArray(v) ? (v as Obj) : null);
const num = (v: unknown): number | null => (typeof v === 'number' && Number.isFinite(v) ? v : null);
const percentOf = (v: unknown): number | null => {
  const n = num(v);
  return n !== null && n >= 0 ? n : null;
};
/** Unix seconds (or, defensively, ms) to ms; null for anything else. */
const unixMs = (v: unknown): number | null => {
  const n = num(v);
  if (n === null || n <= 0) {
    return null;
  }
  return n > 1e12 ? n : n * 1000;
};
const isoMs = (v: unknown): number | null => {
  if (typeof v !== 'string' || v === '') {
    return null;
  }
  const t = Date.parse(v);
  return Number.isFinite(t) ? t : null;
};
const minutesOf = (v: unknown): number | null => {
  const n = num(v);
  return n !== null && n > 0 ? Math.round(n) : null;
};

/** The JSON object in `text`; null when it is not JSON or not an object. */
function parseObject(text: string): Obj | null {
  try {
    return obj(JSON.parse(text));
  } catch {
    return null;
  }
}

export function parseStatusline(text: string): StatuslineSetup | null {
  const o = parseObject(text);
  if (!o) {
    return null;
  }
  const count = num(o.stats_session_count);
  return {
    hasStatusline: o.has_statusline === true,
    statsPresent: o.stats_dir_present === true,
    sessionCount: count !== null && count > 0 ? Math.floor(count) : 0,
  };
}

export function parseClaudeLimits(text: string): ClaudeLimits | null {
  const o = parseObject(text);
  if (!o) {
    return null;
  }
  const window = (pct: unknown, resets: unknown, minutes: number, slot: 0 | 1): LimitWindow | null => {
    const percent = percentOf(pct);
    return percent === null ? null : { percent, resetsAtMs: unixMs(resets), minutes, slot };
  };
  return {
    fiveHour: window(o.five_hour_pct, o.five_hour_resets_at, 300, 0),
    weekly: window(o.seven_day_pct, o.seven_day_resets_at, 7 * 24 * 60, 1),
    updatedMs: isoMs(o.last_update_iso),
  };
}

export function parseCodexUsage(text: string): CodexLimits | null {
  const o = parseObject(text);
  if (!o) {
    return null;
  }
  const windows: LimitWindow[] = [];
  ([[o.primary, 0], [o.secondary, 1]] as const).forEach(([raw, slot]) => {
    const w = obj(raw);
    const percent = w ? percentOf(w.used_percent) : null;
    if (w && percent !== null) {
      windows.push({ percent, resetsAtMs: unixMs(w.resets_at), minutes: minutesOf(w.window_minutes), slot });
    }
  });
  const plan = typeof o.plan_type === 'string' && o.plan_type.trim() !== '' ? o.plan_type.trim() : null;
  return {
    present: o.present === true || windows.length > 0,
    windows,
    plan,
    updatedMs: isoMs(o.rate_limits_updated_iso),
  };
}

/** One read's outcome: its value, or why there is none (`malformed`: not what we expected). */
export type Read<T> = { ok: true; value: T } | { ok: false; failure: RingFailure | 'malformed' };

/** What one refresh read from a Host. */
export interface HostReading {
  statusline: Read<StatuslineSetup>;
  claude: Read<ClaudeLimits>;
  codex: Read<CodexLimits>;
  /** Unix ms (this phone's clock) the reads finished. */
  readAtMs: number;
  /**
   * A later refresh got no answer (the Host went away or the network failed): these values
   * are the last ones read, not current.
   */
  refreshFailed?: boolean;
}

/** `text` parsed by `parse`, as a Read. */
export function readOf<T>(text: string, parse: (t: string) => T | null): Read<T> {
  const v = parse(text);
  return v === null ? { ok: false, failure: 'malformed' } : { ok: true, value: v };
}

// ---- Formatting -----------------------------------------------------------------------------

/** A whole percentage; above 0 but under 1 is `<1%`, never a misleading 0 %. */
export const formatPercent = (p: number): string =>
  p > 0 && p < 0.5 ? strings.usage.underOnePercent : strings.usage.percent(Math.round(p));

/** "42% used", "<1% used". */
export const percentUsed = (p: number): string => strings.usage.used(formatPercent(p));

/** For a screen reader: "42 percent used", "less than 1 percent used". */
const spokenPercent = (p: number): string =>
  p > 0 && p < 0.5 ? strings.usage.underOnePercentSpoken : strings.usage.percentSpoken(Math.round(p));

/** A window's name from its length: 5-hour, Weekly, Daily, n-day, n-hour, n-minute. */
export function windowLabel(minutes: number | null, slot = 0): string {
  const u = strings.usage;
  if (minutes === null) {
    // As the Desktop: Codex's primary window is the 5-hour one, the secondary the weekly.
    return slot === 0 ? u.fiveHour : u.weekly;
  }
  if (minutes === 7 * 24 * 60) {
    return u.weekly;
  }
  if (minutes === 24 * 60) {
    return u.daily;
  }
  if (minutes % (24 * 60) === 0) {
    return u.days(minutes / (24 * 60));
  }
  if (minutes % 60 === 0) {
    return u.hours(minutes / 60);
  }
  return u.minutes(minutes);
}

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

/** The time until `atMs`; null when it has passed. `spoken`: for a screen reader. */
export function durationUntil(atMs: number, now: number, spoken = false): string | null {
  const diff = atMs - now;
  if (diff <= 0) {
    return null;
  }
  const f = spoken ? strings.usage.spoken : strings.usage.duration;
  if (diff < MINUTE) {
    return f.lessThanMinute;
  }
  const d = Math.floor(diff / DAY);
  const h = Math.floor((diff % DAY) / HOUR);
  const m = Math.floor((diff % HOUR) / MINUTE);
  if (d > 0) {
    return f.days(d, h);
  }
  if (h > 0) {
    return f.hours(h, m);
  }
  return f.minutes(m);
}

/** "Resets in 2h 5m", "Reset since this reading", or "Reset time unknown". */
export function resetText(resetsAtMs: number | null, now: number): string {
  if (resetsAtMs === null) {
    return strings.usage.noReset;
  }
  const t = durationUntil(resetsAtMs, now);
  return t === null ? strings.usage.resetSince : strings.usage.resetsIn(t);
}

/** "As of 5m ago". */
export function ageText(atMs: number | null, now: number): string {
  return atMs === null ? strings.usage.asOfUnknown : strings.usage.asOf(relativeTime(atMs, now));
}

// ---- The screen's view ----------------------------------------------------------------------

export type AgentId = 'claude' | 'codex';

/** One limit as a row: a bar only when there is a current percentage. */
export interface BarView {
  key: string;
  /** "5-hour limit". */
  label: string;
  /** The bar's fill, 0 to 100; null: no bar (no data, or the window has reset since). */
  fill: number | null;
  /** "42% used", "No data yet" or "Reset since this reading". */
  value: string;
  /** "Resets in 2h" (absent with `fill` null). */
  reset: string | null;
  /** At or past 80 %. */
  high: boolean;
  a11y: string;
}

export type CardBody =
  | { kind: 'bars'; bars: BarView[]; foot: string; plan: string | null }
  | { kind: 'message'; text: string; tone: 'info' | 'warn' };

export interface CardView {
  agent: AgentId;
  title: string;
  body: CardBody;
}

export interface HostUsageView {
  hostKey: string;
  name: string;
  /** Why the values are not current (not connected), with their age when shown anyway. */
  notice: string | null;
  /** A message in place of the cards (loading, update Ottiri, couldn't read). */
  message: string | null;
  cards: CardView[];
}

const isCurrent = (w: LimitWindow, now: number): boolean => w.resetsAtMs === null || w.resetsAtMs > now;

function barView(agent: string, w: LimitWindow | null, slot: 0 | 1, minutes: number | null, now: number): BarView {
  const u = strings.usage;
  const window = windowLabel(w ? w.minutes : minutes, w ? w.slot : slot);
  const label = u.limit(window);
  const spokenWindow = window.toLowerCase();
  const key = `${w ? w.slot : slot}`;
  if (!w || w.percent === null) {
    return { key, label, fill: null, value: u.windowNoData, reset: null, high: false, a11y: `${agent} ${spokenWindow} limit, ${u.windowNoData.toLowerCase()}` };
  }
  if (!isCurrent(w, now)) {
    return { key, label, fill: null, value: u.resetSince, reset: null, high: false, a11y: `${agent} ${spokenWindow} limit, ${u.resetSinceSpoken}` };
  }
  const spokenReset =
    w.resetsAtMs === null ? u.noResetSpoken : u.resetsInSpoken(durationUntil(w.resetsAtMs, now, true) ?? '');
  return {
    key,
    label,
    fill: Math.min(100, Math.max(0, w.percent)),
    value: percentUsed(w.percent),
    reset: resetText(w.resetsAtMs, now),
    high: w.percent >= 80,
    a11y: u.barA11y(agent, spokenWindow, spokenPercent(w.percent), spokenReset),
  };
}

/** Every window there is has reset since the reading: one line, not a row per window. */
function noCurrent(windows: LimitWindow[], updatedMs: number | null, now: number): CardBody | null {
  if (windows.length === 0 || windows.some((w) => isCurrent(w, now))) {
    return null;
  }
  const u = strings.usage;
  return {
    kind: 'message',
    text: updatedMs === null ? u.noCurrentData : u.noCurrentDataSince(relativeTime(updatedMs, now)),
    tone: 'info',
  };
}

const isDaemon = (f: RingFailure | 'malformed'): boolean => f !== 'malformed' && f.kind === 'daemon';

function failedText(f: RingFailure | 'malformed', host: string): string {
  return isDaemon(f) ? strings.usage.updateHost(host) : strings.usage.readFailed(host);
}

function claudeCard(r: HostReading, host: string, now: number): CardView {
  const u = strings.usage;
  const title = u.claude;
  const c = r.claude;
  if (!c.ok) {
    return { agent: 'claude', title, body: { kind: 'message', text: failedText(c.failure, host), tone: 'warn' } };
  }
  const { fiveHour, weekly, updatedMs } = c.value;
  if (fiveHour || weekly) {
    const stale = noCurrent([fiveHour, weekly].filter((w): w is LimitWindow => w !== null), updatedMs, now);
    return {
      agent: 'claude',
      title,
      body: stale ?? {
        kind: 'bars',
        bars: [barView(title, fiveHour, 0, 300, now), barView(title, weekly, 1, 7 * 24 * 60, now)],
        foot: ageText(updatedMs, now),
        plan: null,
      },
    };
  }
  const s = r.statusline;
  let text: string;
  if (!s.ok) {
    // Whether the hook is set up is unknown: promise nothing.
    text = u.claudeNoDataUnknown(host);
  } else if (s.value.hasStatusline && s.value.statsPresent) {
    text = u.claudeNoData(host);
  } else {
    text = u.claudeSetup(host);
  }
  return { agent: 'claude', title, body: { kind: 'message', text, tone: 'info' } };
}

function codexCard(r: HostReading, host: string, now: number): CardView {
  const u = strings.usage;
  const title = u.codex;
  const c = r.codex;
  if (!c.ok) {
    return { agent: 'codex', title, body: { kind: 'message', text: failedText(c.failure, host), tone: 'warn' } };
  }
  const { present, windows, plan, updatedMs } = c.value;
  if (windows.length === 0) {
    return {
      agent: 'codex',
      title,
      body: { kind: 'message', text: present ? u.codexNoData(host) : u.codexAbsent(host), tone: 'info' },
    };
  }
  return {
    agent: 'codex',
    title,
    body: noCurrent(windows, updatedMs, now) ?? {
      kind: 'bars',
      bars: windows.map((w) => barView(title, w, w.slot, null, now)),
      // Codex refreshes its limits only while it runs: always "as of".
      foot: updatedMs === null ? u.codexAsOfUnknown : u.codexAsOf(relativeTime(updatedMs, now)),
      plan: plan ? u.plan(plan) : null,
    },
  };
}

/** The cards for a reading; a single message instead when nothing could be read. */
function readingView(r: HostReading, host: string, now: number): { cards: CardView[]; message: string | null } {
  const fails = [r.statusline, r.claude, r.codex].flatMap((x) => (x.ok ? [] : [x.failure]));
  if (fails.length === 3) {
    // One message for the whole computer: an older Ottiri, or nothing came back.
    return { cards: [], message: fails.every(isDaemon) ? strings.usage.updateHost(host) : strings.usage.readFailed(host) };
  }
  return { cards: [claudeCard(r, host, now), codexCard(r, host, now)], message: null };
}

/**
 * What the Usage screen shows for `host`: its cards from the newest reading, or why there are
 * none. A Host that is not connected shows its last reading (if this phone has one), marked;
 * so does a connected one whose last refresh got no answer.
 */
export function hostUsageView(
  host: Host,
  link: Link | undefined,
  reading: HostReading | undefined,
  now: number,
): HostUsageView {
  const name = host.member.name;
  const base = { hostKey: host.member.signKey, name };
  if (host.session.kind !== 'ready') {
    const status = hostStatus(host, link).label;
    const notConnected = strings.usage.notConnected(name, status);
    if (!reading) {
      return { ...base, notice: notConnected, message: null, cards: [] };
    }
    const v = readingView(reading, name, now);
    return {
      ...base,
      notice: `${notConnected} ${strings.usage.lastKnown}`,
      message: v.message,
      cards: v.cards,
    };
  }
  if (!reading) {
    return { ...base, notice: null, message: strings.usage.loading, cards: [] };
  }
  const v = readingView(reading, name, now);
  const notice = reading.refreshFailed ? strings.usage.refreshFailed : null;
  return { ...base, notice, message: v.message, cards: v.cards };
}

/** How old a reading may be and still count in the Settings summary. */
export const SUMMARY_FRESH_MS = 5 * 60_000;

/** One computer as the Settings summary sees it. */
export interface SummaryEntry {
  /** Its session is Ready now. */
  ready: boolean;
  reading: HostReading | undefined;
}

/**
 * The Settings row's summary: per agent, the fullest current window across the computers
 * ("Claude Code weekly 100% used · Codex 5-hour 12% used"); a plain description without
 * any. Only current values count: a computer that is not connected, a reading older than
 * SUMMARY_FRESH_MS or one whose refresh failed is left out (the Usage screen shows those,
 * marked).
 */
export function usageSummary(entries: SummaryEntry[], now: number): string {
  const u = strings.usage;
  const best = new Map<AgentId, LimitWindow>();
  const consider = (agent: AgentId, w: LimitWindow | null | undefined) => {
    if (!w || w.percent === null || !isCurrent(w, now)) {
      return;
    }
    const cur = best.get(agent);
    if (!cur || cur.percent === null || w.percent > cur.percent) {
      best.set(agent, w);
    }
  };
  for (const { ready, reading: r } of entries) {
    if (!ready || !r || r.refreshFailed || now - r.readAtMs > SUMMARY_FRESH_MS) {
      continue;
    }
    if (r.claude.ok) {
      consider('claude', r.claude.value.fiveHour);
      consider('claude', r.claude.value.weekly);
    }
    if (r.codex.ok) {
      r.codex.value.windows.forEach((w) => consider('codex', w));
    }
  }
  const parts: string[] = [];
  for (const [agent, title] of [['claude', u.claude], ['codex', u.codex]] as const) {
    const w = best.get(agent);
    if (w && w.percent !== null) {
      parts.push(u.settingsPart(title, windowLabel(w.minutes, w.slot).toLowerCase(), percentUsed(w.percent)));
    }
  }
  return parts.length > 0 ? u.settingsSummary(parts) : u.settingsNone;
}
