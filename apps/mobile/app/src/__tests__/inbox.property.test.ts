// What the Inbox says about the Ring's Hosts and sessions.
import fc from 'fast-check';
import { connected, link, presence, session, snapshot, terminalOver } from '../../test/arbitraries';
import { host, terminal } from '../../test/fixtures';
import type { Host } from '../ring/types';
import { hostNotice, hostStatus } from '../ui/hostStatus';
import { inboxEmpty, inboxRows, lastLineText, priorityRequestText, senderName, SENDER_NAME_MAX } from '../ui/inbox';
import { laneOf, rowState } from '../ui/overview';
import { statusLabel, withBackground } from '../ui/terminalName';
import { strings } from '../strings';

const URGENT = ['needs-you', 'asks-access'];

describe('the Inbox', () => {
  // Bug: a request known from an earlier connection stood above one that waits now, and the two
  // kinds of request did not mix by their time.
  it('current rows come first, then what needs the person, newest first', () => {
    fc.assert(
      fc.property(snapshot, (s) => {
        const rows = inboxRows(s);
        rows.slice(1).forEach((b, i) => {
          const a = rows[i];
          expect(Number(a.stale)).toBeLessThanOrEqual(Number(b.stale));
          if (a.stale !== b.stale) return;
          expect(!URGENT.includes(a.group) && URGENT.includes(b.group)).toBe(false);
          if (URGENT.includes(a.group) && URGENT.includes(b.group)) {
            const at = (r: typeof a) => (r.group === 'asks-access' ? Math.max(...(r.terminal.rights?.requests ?? []).map((q) => q.atMs)) : (r.terminal.statusAtMs ?? -Infinity));
            expect(at(a)).toBeGreaterThanOrEqual(at(b));
          }
        });
      }),
      { numRuns: 300 },
    );
  });

  // Bug: a computer that had refused this phone still showed its sessions.
  it('a computer that refused the phone shows nothing', () => {
    fc.assert(
      fc.property(snapshot, (s) => {
        const refused = new Set(s.hosts.filter((h) => h.session.kind === 'refused').map((h) => h.member.signKey));
        expect(inboxRows(s).filter((r) => refused.has(r.hostKey))).toEqual([]);
      }),
    );
  });

  // Bug: a prompt whose text was not known yet showed the last line of the conversation in its
  // place, and a last known one was offered for review.
  // An open question needs the person whatever the status says: the status can be older.
  it('a request shows its own words, or that there is one, and only while it is current', () => {
    fc.assert(
      fc.property(snapshot, (s) => {
        for (const r of inboxRows(s)) {
          if (r.terminal.prompt && r.group !== 'ended') expect(r.group).toBe('needs-you');
          const text = priorityRequestText(r);
          expect(text !== null).toBe(!r.stale && URGENT.includes(r.group));
          if (text === null) continue;
          const own = r.group === 'needs-you' ? [r.terminal.prompt?.text.trim()] : (r.terminal.rights?.requests ?? []).map((q) => q.reason?.trim());
          expect([...own.filter(Boolean), strings.inbox.promptDetail, strings.inbox.accessDetail]).toContain(text);
          expect(text).not.toBe(r.terminal.lastLine?.text);
        }
      }),
      { numRuns: 200 },
    );
  });

  // Bug: with a computer that was off or could not be used, the empty Inbox waited for it for
  // ever, or said that it had no agents.
  it('while empty it waits only for a computer that can still answer, and names the others', () => {
    fc.assert(
      fc.property(snapshot, (s) => {
        const e = inboxEmpty(s);
        if (s.link.kind !== 'connected' || s.hosts.length === 0) {
          expect(['waiting-relay', 'no-hosts']).toContain(e.kind);
          return;
        }
        const broken = (h: Host) => ['failed', 'refused', 'needs-update'].includes(h.session.kind);
        const answered = (h: Host) => h.session.kind === 'ready' && !h.stale;
        const coming = (h: Host) => !broken(h) && !answered(h) && (h.session.kind === 'ready' || ['online', 'unknown'].includes(h.member.presence.kind));
        const names = (f: (h: Host) => boolean) => s.hosts.filter(f).map((h) => h.member.name);
        expect(e.kind === 'waiting-hosts').toBe(s.hosts.some(coming));
        expect(e.kind === 'no-agents').toBe(!s.hosts.some(coming) && s.hosts.some(answered));
        expect(e).toMatchObject({ unusable: names(broken), offline: names((h) => !broken(h) && !answered(h) && !coming(h)) });
        // "No computer is connected" is never said while one is.
        if (e.kind === 'none-connected') expect(s.hosts.some(broken)).toBe(false);
      }),
      { numRuns: 2000 },
    );
  });

  // Bug: a message another agent had sent stood as "You: [ottiri] Message from …".
  it("another agent's message names the agent and leaves its sender line out", () => {
    const name = fc.string({ unit: 'grapheme', minLength: 1, maxLength: 30 });
    fc.assert(
      fc.property(name, fc.stringMatching(/^[a-z]{1,10}$/), (who, words) => {
        const line = `[ottiri] Message from "${who}": `;
        const sender = { kind: 'terminal' as const, terminal: { terminal: 'b' }, name: who, agent: 'claude', hostName: 'laptop' };
        const t = terminal('t', { lastLine: { from: 'user', text: line + words, sender, senderSkip: [...line].length } });
        expect(lastLineText(t)).toBe(strings.inbox.lastLineFrom(senderName(sender), words));
        expect([...senderName(sender)].length).toBeLessThanOrEqual(SENDER_NAME_MAX);
      }),
    );
  });
});

describe('what a computer and its sessions say', () => {
  // Bug: a computer that had refused the phone, or whose connection had failed, stood on
  // "Connecting…" for ever, and one that needs an update did not say so.
  it('says "connecting" only while a connection is on its way', () => {
    fc.assert(
      fc.property(presence, session, fc.option(link, { nil: undefined }), (p, s, l) => {
        const h = host('h', p, s);
        const { label } = hostStatus(h, l);
        if (s.kind === 'needs-update') {
          expect([strings.host.updateApp, strings.host.updateDaemon]).toContain(label);
          expect(hostNotice(h, l)?.detail).toBeTruthy();
          return;
        }
        if (l && l.kind !== 'connected') {
          expect(label).toBe(strings.host.waiting);
          return;
        }
        expect(label === strings.host.connecting).toBe(p.kind === 'online' && ['offline', 'opening'].includes(s.kind));
        if (p.kind === 'online' && s.kind === 'refused') expect(label).toBe(strings.host.refused);
        if (p.kind === 'online' && s.kind === 'failed') expect(label).toBe(strings.host.sessionFailed);
        expect(hostNotice(h, l) === null).toBe(s.kind === 'ready');
      }),
      { numRuns: 400 },
    );
  });

  // Bug: an agent that waited for its own compile stood as finished, without a word about it.
  it('background work is named while the agent works or has finished, and never over a prompt', () => {
    fc.assert(
      fc.property(terminalOver, (over) => {
        const t = terminal('t', over);
        const named = !!t.background && !t.prompt && ['working', 'finished'].includes(t.agentStatus ?? '');
        expect(withBackground(t, 'State').includes('cargo build')).toBe(named);
        if (t.exitCode !== undefined) expect(statusLabel(t)).toBe(strings.inbox.exited(t.exitCode));
      }),
      { numRuns: 300 },
    );
  });

  // Bug: last known rows were counted and coloured as if they needed the person now.
  it('a row from an earlier connection is never a request, work or a result', () => {
    fc.assert(
      fc.property(snapshot, (s) => {
        for (const r of inboxRows(s)) {
          const current = s.hosts.some((h) => h.member.signKey === r.hostKey && h.session.kind === 'ready' && !h.stale) && s.link.kind === connected.kind;
          if (!current) {
            expect(laneOf(r)).toBe('other');
            expect(rowState(r).label).toBe(strings.overview.state.offline);
          }
        }
      }),
      { numRuns: 200 },
    );
  });
});
