import { FakeRingClient } from '../ring/fake';
import { UsageStore } from '../ui/useUsage';

const flush = async () => {
  for (let i = 0; i < 10; i++) await Promise.resolve();
};

function client() {
  const f = new FakeRingClient();
  f.usage.set('h:claude', JSON.stringify({ five_hour_pct: 5, seven_day_pct: 1 }));
  return f;
}

it('one refresh per Host at a time; a fresh reading is kept', async () => {
  const f = client();
  const s = new UsageStore();
  s.useRing('r1');
  let now = 1_000;
  f.holdUsage = true;
  const a = s.refresh(f, 'h', 0, () => now);
  const b = s.refresh(f, 'h', 0, () => now);
  expect(s.loading('h')).toBe(true);
  await flush();
  expect(f.calls).toHaveLength(3);
  f.releaseUsage();
  await Promise.all([a, b]);
  expect(s.loading('h')).toBe(false);
  expect(s.get('h')!.claude).toEqual({ ok: true, value: { fiveHour: { percent: 5, resetsAtMs: null, minutes: 300, slot: 0 }, weekly: { percent: 1, resetsAtMs: null, minutes: 10080, slot: 1 }, updatedMs: null } });
  f.holdUsage = false;
  now = 30_000;
  await s.refresh(f, 'h', 60_000, () => now);
  expect(f.calls).toHaveLength(3);
  await s.refresh(f, 'h', 0, () => now);
  expect(f.calls).toHaveLength(6);
});

it('another Ring drops the readings and what is on its way', async () => {
  const f = client();
  const s = new UsageStore();
  s.useRing('r1');
  await s.refresh(f, 'h', 0);
  expect(s.get('h')).toBeDefined();
  f.holdUsage = true;
  const p = s.refresh(f, 'h', 0);
  await flush();
  s.useRing('r2');
  expect(s.get('h')).toBeUndefined();
  f.releaseUsage();
  await p;
  expect(s.get('h')).toBeUndefined();
});

it('a Host that went away mid-read keeps its last good reading', async () => {
  const f = client();
  const s = new UsageStore();
  s.useRing('r1');
  await s.refresh(f, 'h', 0, () => 5);
  for (const r of ['statusline', 'claude', 'codex']) f.failUsage.set(`h:${r}`, { kind: 'host-offline' });
  await s.refresh(f, 'h', 0, () => 10);
  expect(s.get('h')!.readAtMs).toBe(5);
  expect(s.get('h')!.claude.ok).toBe(true);
  expect(s.get('h')!.refreshFailed).toBe(true);
  // A refusal is news, though: it replaces the reading.
  for (const r of ['statusline', 'claude', 'codex']) {
    f.failUsage.set(`h:${r}`, { kind: 'daemon', message: 'unknown method', forbidden: false, indeterminate: false });
  }
  await s.refresh(f, 'h', 0, () => 20);
  expect(s.get('h')!.readAtMs).toBe(20);
  expect(s.get('h')!.claude.ok).toBe(false);
  expect(s.get('h')!.refreshFailed).toBeUndefined();
});
