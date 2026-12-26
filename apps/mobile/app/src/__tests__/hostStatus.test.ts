import { strings } from '../strings';
import { hostNotice, hostStale, hostStatus, linkBanner } from '../ui/hostStatus';
import { statusLabel } from '../ui/inbox';
import { host, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const range = { min: 1, max: 1 };

describe('hostStatus', () => {
  it('labels every Host Status', () => {
    expect(hostStatus(host('a', online, { kind: 'ready' })).label).toBe(strings.host.online);
    expect(hostStatus(host('a', online, { kind: 'opening' })).label).toBe(strings.host.connecting);
    expect(hostStatus(host('a', online, { kind: 'offline' })).label).toBe(strings.host.connecting);
    expect(hostStatus(host('a', online, { kind: 'failed', reason: 'x' })).label).toBe(strings.host.sessionFailed);
    expect(hostStatus(host('a', online, { kind: 'refused', reason: 'x' })).label).toBe(strings.host.refused);
    expect(hostStatus(host('a', { kind: 'closed', reason: 'quit' }, { kind: 'offline' })).label).toBe(strings.host.closed);
    expect(hostStatus(host('a', { kind: 'unreachable' }, { kind: 'offline' })).label).toBe(strings.host.unreachable);
    expect(hostStatus(host('a', { kind: 'never-connected' }, { kind: 'offline' })).label).toBe(
      strings.host.neverConnected,
    );
    expect(hostStatus(host('a', { kind: 'unknown' }, { kind: 'offline' })).label).toBe(strings.host.unknown);
  });

  it('says which side needs an update', () => {
    const app = host('a', online, { kind: 'needs-update', update: 'app', ours: range, theirs: { min: 2, max: 2 }, daemonVersion: '2.0.0' });
    const daemon = host('a', online, { kind: 'needs-update', update: 'daemon', ours: range, theirs: { min: 0, max: 0 }, daemonVersion: '0.9.0' });
    expect(hostStatus(app)).toEqual({ label: strings.host.updateApp, tone: 'warn' });
    expect(hostStatus(daemon)).toEqual({ label: strings.host.updateDaemon, tone: 'warn' });
  });
});

describe('hostNotice', () => {
  const needs = (update: 'app' | 'daemon', daemonVersion = '1.4.0') =>
    host('mac', online, { kind: 'needs-update', update, ours: range, theirs: range, daemonVersion });

  it('is null while the session is Ready', () => {
    expect(hostNotice(host('a', online, { kind: 'ready' }))).toBeNull();
  });

  it('says which side to update, how, and the Host\'s ottiri version', () => {
    expect(hostNotice(needs('app'))).toEqual({
      title: strings.host.updateApp,
      detail: strings.host.updateAppDetail,
      version: strings.host.versionDetail('1.4.0'),
      tone: 'warn',
    });
    expect(hostNotice(needs('daemon'))).toEqual({
      title: strings.host.updateDaemon,
      detail: strings.host.updateDaemonDetail('mac'),
      version: strings.host.versionDetail('1.4.0'),
      tone: 'warn',
    });
    expect(hostNotice(needs('daemon', ''))?.version).toBeUndefined();
  });

  it('labels the other states like the Inbox', () => {
    expect(hostNotice(host('a', online, { kind: 'opening' }))).toEqual({ title: strings.host.connecting, tone: 'busy' });
    expect(hostNotice(host('a', online, { kind: 'failed', reason: 'x' }))).toEqual({
      title: strings.host.sessionFailed,
      tone: 'warn',
    });
    expect(hostNotice(host('a', { kind: 'closed', reason: 'quit' }, { kind: 'offline' }))).toEqual({
      title: strings.host.closed,
      tone: 'off',
    });
    expect(hostNotice(host('a', online, { kind: 'refused', reason: 'x' }))?.title).toBe(strings.host.refused);
  });
});

describe('hostStatus before the Relay connection', () => {
  it('says the phone is waiting instead of unknown', () => {
    const h = host('a', { kind: 'unknown' }, { kind: 'offline' });
    expect(hostStatus(h, { kind: 'connecting', attempt: 1 }).label).toBe(strings.host.waiting);
    expect(hostStatus(h, { kind: 'connected', limited: false }).label).toBe(strings.host.unknown);
    expect(hostStatus(h).label).toBe(strings.host.unknown);
  });
});

describe('hostStale', () => {
  const now = 10_000_000;
  const closed = { kind: 'closed' as const, reason: 'quit' };
  it('says when the last known Terminals were updated', () => {
    const at = (syncedAtMs: number) => host('a', closed, { kind: 'offline' }, [], { stale: true, syncedAtMs });
    expect(hostStale(at(now - 5_000), now)).toBe(strings.inbox.staleSince(strings.time.justNow));
    expect(hostStale(at(now - 3 * 60_000), now)).toBe(strings.inbox.staleSince(strings.time.minutesAgo(3)));
    expect(hostStale(at(now - 2 * 3_600_000), now)).toBe(strings.inbox.staleSince(strings.time.hoursAgo(2)));
    expect(hostStale(at(now - 3 * 86_400_000), now)).toBe(strings.inbox.staleSince(strings.time.daysAgo(3)));
  });

  it('says nothing while current or never synced', () => {
    expect(hostStale(host('a', online, { kind: 'ready' }, [], { stale: false, syncedAtMs: now }), now)).toBeNull();
    expect(hostStale(host('a', closed, { kind: 'offline' }, [], { stale: true }), now)).toBeNull();
  });
});

describe('statusLabel and linkBanner', () => {
  it('maps agent states and exits', () => {
    expect(statusLabel(terminal('1', { agentStatus: 'needs-you' }))).toBe(strings.agent['needs-you']);
    expect(statusLabel(terminal('1', { exitCode: 3 }))).toBe(strings.inbox.exited(3));
    expect(statusLabel(terminal('1', { agentStatus: undefined }))).toBe(strings.agent.none);
  });

  it('shows a banner unless connected normally', () => {
    expect(linkBanner({ kind: 'connected', limited: false })).toBeNull();
    expect(linkBanner({ kind: 'connected', limited: true })).toBe(strings.link.limited);
    expect(linkBanner({ kind: 'connecting', attempt: 0 })).toBe(strings.link.connecting);
    expect(linkBanner({ kind: 'waiting', retryInMs: 4000, error: 'x' })).toBe(strings.link.waiting(4));
    expect(linkBanner({ kind: 'removed', error: 'x' })).toBe(strings.link.removed);
    expect(linkBanner({ kind: 'idle' })).toBe(strings.link.idle);
  });

  it('a predicted Hosted hold shows the on-hold notice; connecting and waiting banners win', () => {
    expect(linkBanner({ kind: 'connected', limited: false }, true)).toBe(strings.link.limited);
    expect(linkBanner({ kind: 'connected', limited: false }, false)).toBeNull();
    expect(linkBanner({ kind: 'connecting', attempt: 0 }, true)).toBe(strings.link.connecting);
    expect(linkBanner({ kind: 'waiting', retryInMs: 4000, error: 'x' }, true)).toBe(strings.link.waiting(4));
  });
});
