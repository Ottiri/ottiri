// How much of the agents' limits is used: never a number that nobody measured.
import fc from 'fast-check';
import { session } from '../../test/arbitraries';
import { host } from '../../test/fixtures';
import type { RingClient, RingFailure } from '../ring/types';
import { RingError } from '../ring/types';
import { strings } from '../strings';
import { hostUsageView, parseClaudeLimits, parseCodexUsage, parseStatusline, readOf, SUMMARY_FRESH_MS, usageSummary, type HostReading } from '../ui/usage';
import { UsageStore } from '../ui/useUsage';

const NOW = Date.UTC(2026, 10, 11, 12);
const u = strings.usage;
const online = { kind: 'online' as const };

/** What a computer may send for a number: also nothing, and things that are none. */
const percent = fc.oneof(fc.constantFrom(0, 0.2, 0.49, 0.5, 42.4, 80, 100, 130), fc.constantFrom<unknown>(undefined, null, '50', -1, {}, true));
const resets = fc.oneof(fc.constantFrom(-60, -1, 0, 60, 7200).map((s) => NOW / 1000 + s), fc.constantFrom<unknown>(undefined, null, 'soon', -5));
const window = fc.record({ percent, resets });
const answers = fc.record({ five: window, week: window, first: fc.option(window), second: fc.option(window) });

function reading(a: { five: { percent: unknown; resets: unknown }; week: { percent: unknown; resets: unknown }; first: { percent: unknown; resets: unknown } | null; second: { percent: unknown; resets: unknown } | null }, readAtMs = NOW): HostReading {
  const codex = (w: { percent: unknown; resets: unknown } | null) => (w ? { used_percent: w.percent, resets_at: w.resets } : null);
  return {
    statusline: readOf(JSON.stringify({ has_statusline: true, stats_dir_present: true }), parseStatusline),
    claude: readOf(JSON.stringify({ five_hour_pct: a.five.percent, five_hour_resets_at: a.five.resets, seven_day_pct: a.week.percent, seven_day_resets_at: a.week.resets }), parseClaudeLimits),
    codex: readOf(JSON.stringify({ present: true, primary: codex(a.first), secondary: codex(a.second) }), parseCodexUsage),
    readAtMs,
  };
}

const known = (w: { percent: unknown } | null) => w !== null && typeof w.percent === 'number' && w.percent >= 0;
/** The window still runs as far as anybody knows. */
const runs = (w: { resets: unknown }) => typeof w.resets !== 'number' || w.resets <= 0 || w.resets * 1000 > NOW;

// Bug: a limit the computer had not sent, or one that had started again since the reading, was
// drawn as "0% used", and a little use was rounded to 0 as well.
it('a percentage is shown only for a window that was measured and still runs', () => {
  fc.assert(
    fc.property(answers, (a) => {
      const v = hostUsageView(host('h', online, { kind: 'ready' }), { kind: 'connected', limited: false }, reading(a), NOW);
      const sent = [a.five, a.week, a.first, a.second];
      const bars = v.cards.flatMap((c) => (c.body.kind === 'bars' ? c.body.bars : []));
      const drawn = bars.filter((b) => b.fill !== null);
      const real = sent.filter((w) => w !== null && known(w) && runs(w)) as { percent: number }[];
      expect(drawn.map((b) => b.fill).sort()).toEqual(real.map((w) => Math.min(100, w.percent)).sort());
      bars.forEach((b) => {
        if (b.fill === null) expect(b.value).not.toMatch(/\d/);
        if (/(^|\D)0%/.test(b.value)) expect(b.fill).toBe(0);
        if (b.fill !== null && b.fill > 0) expect(b.a11y).not.toMatch(/\b0 percent/);
      });
    }),
  );
});

// Bug: the values of a computer that is away, or that no longer answers, looked current.
it('old values are marked, and never count in the summary', () => {
  fc.assert(
    fc.property(session, answers, fc.boolean(), fc.constantFrom(0, SUMMARY_FRESH_MS, SUMMARY_FRESH_MS + 1), (s, a, refreshFailed, age) => {
      const ready = s.kind === 'ready';
      const r = { ...reading(a, NOW - age), refreshFailed };
      const v = hostUsageView(host('h', online, s), { kind: 'connected', limited: false }, r, NOW);
      expect(v.notice === null).toBe(ready && !refreshFailed);
      const summary = usageSummary([{ ready, reading: r }], NOW);
      const counts = ready && !refreshFailed && age <= SUMMARY_FRESH_MS && [a.five, a.week, a.first, a.second].some((w) => w !== null && known(w) && runs(w));
      expect(summary !== u.settingsNone).toBe(counts);
    }),
    { numRuns: 500 },
  );
});

/** A computer whose answers come when the test says so. */
class Computer {
  waiting: { host: string; ok(text: string): void; fail(f: RingFailure): void }[] = [];
  client = {
    readUsage: (h: string) => new Promise<string>((ok, no) => this.waiting.push({ host: h, ok, fail: (f) => no(new RingError(f)) })),
  } as unknown as RingClient;
}

const step = fc.oneof(
  fc.record({ do: fc.constant('refresh' as const), host: fc.constantFrom('h', 'k') }),
  fc.record({ do: fc.constant('answer' as const), host: fc.constantFrom('h', 'k'), with: fc.constantFrom('text' as const, 'offline' as const, 'network' as const) }),
  fc.record({ do: fc.constant('ring' as const), ring: fc.constantFrom('r1', 'r2', null) }),
);

// Bug: after pairing with another Ring the numbers of the old one were still there, also from
// a read that was on its way; and a computer that went away lost its last numbers.
it('readings belong to one Ring, one read runs per computer, and a lost answer keeps the last', async () => {
  await fc.assert(
    fc.asyncProperty(fc.array(step, { size: 'max', maxLength: 16 }), async (steps) => {
      const store = new UsageStore();
      const pc = new Computer();
      let ring: string | null = null;
      let now = 1;
      let reads: { host: string; ring: string | null; three: Computer['waiting'] }[] = [];
      const want = new Map<string, { at: number; failed: boolean }>();
      for (const s of steps) {
        now += 1;
        const at = now;
        if (s.do === 'ring') {
          if (s.ring !== ring) want.clear();
          ring = s.ring;
          store.useRing(ring);
          reads.forEach((r) => (r.ring = r.ring === ring ? ring : 'gone'));
        } else if (s.do === 'refresh') {
          const running = reads.some((r) => r.host === s.host && r.ring === ring);
          const n = pc.waiting.length;
          void store.refresh(pc.client, s.host, 0, () => now);
          expect(pc.waiting.length - n).toBe(running ? 0 : 3);
          if (!running) reads.push({ host: s.host, ring, three: pc.waiting.slice(n) });
        } else {
          const r = reads.find((x) => x.host === s.host);
          if (!r) continue;
          reads = reads.filter((x) => x !== r);
          r.three.forEach((q) => (s.with === 'text' ? q.ok('{}') : q.fail(s.with === 'offline' ? { kind: 'host-offline' } : { kind: 'network', message: 'timeout' })));
          for (let i = 0; i < 8; i += 1) await Promise.resolve();
          if (r.ring === ring) {
            const last = want.get(s.host);
            want.set(s.host, s.with !== 'text' && last ? { at: last.at, failed: true } : { at, failed: false });
          }
        }
        for (const h of ['h', 'k']) {
          const got = store.get(h);
          expect(got && { at: got.readAtMs, failed: !!got.refreshFailed }).toEqual(want.get(h));
        }
      }
    }),
  );
});
