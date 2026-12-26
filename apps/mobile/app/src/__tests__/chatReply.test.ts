import { RingError, type Host, type ReplyRefusal, type RingFailure } from '../ring/types';
import { strings } from '../strings';
import {
  failureSaysNotSent,
  pendingAppend,
  pendingOutcome,
  pendingQueued,
  pendingReset,
  replyFailureOf,
  replyFailureText,
  replyGate,
  type PendingReply,
} from '../ui/chat';
import { agent, user } from '../../test/chat';
import { featuresWithout, host, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const prompt = { id: 3, text: 'Run it?', options: ['Yes', 'No'] };


describe('replyGate', () => {
  const t = terminal('t1');
  const h = (over: Partial<Host> = {}) => host('h', online, ready, [t], over);
  it.each<[string, Host | undefined, Parameters<typeof terminal>[1], boolean, string]>([
    ['ready, working', h(), {}, false, 'ok'],
    ['finished', h(), { agentStatus: 'finished' }, false, 'ok'],
    ['no Host', undefined, {}, false, 'offline'],
    ['opening', h({ session: { kind: 'opening' } }), {}, false, 'offline'],
    ['offline', h({ session: { kind: 'offline' } }), {}, false, 'offline'],
    ['before the Host said what it supports', h({ features: undefined }), {}, false, 'offline'],
    ['an earlier session\'s list', h({ stale: true }), {}, false, 'stale'],
    ['needs you', h(), { agentStatus: 'needs-you' }, false, 'needs-you'],
    ['a prompt is listed', h(), { agentStatus: 'working', prompt }, false, 'needs-you'],
    ['exited', h(), { exitCode: 0 }, false, 'ended'],
    ['ended', h(), { agentStatus: 'ended' }, false, 'ended'],
    ['no replies on this Host', h({ features: featuresWithout('reply') }), {}, false, 'unsupported'],
    ['closed', h(), {}, true, 'gone'],
  ])('%s', (_, hst, over, gone, want) => {
    expect(replyGate(hst, terminal('t1', over), gone)).toBe(want);
  });
});

describe('pending replies (pure)', () => {
  let attempt = 0;
  const sending = (key: string, text = key): PendingReply => ({ key, text, state: 'sending', attempt: ++attempt });
  const states = (ps: PendingReply[]) => ps.map((p) => `${p.key}:${p.state}${p.seen ? '*' : ''}`);
  const out = (ps: PendingReply[], key: string, f: RingFailure | null) =>
    pendingOutcome(ps, key, ps.find((p) => p.key === key)!.attempt, f);

  it('sending → sent → removed by a user message', () => {
    let ps = [sending('r1')];
    ps = out(ps, 'r1', null);
    expect(states(ps)).toEqual(['r1:sent']);
    ps = pendingAppend(ps, 0);
    expect(states(ps)).toEqual(['r1:sent']);
    expect(pendingAppend(ps, 1)).toEqual([]);
  });

  it('messages take the oldest first; not-sent and unknown replies take none', () => {
    let ps = [sending('r1'), sending('r2'), sending('r3')];
    ps = out(ps, 'r1', null);
    ps = out(ps, 'r2', { kind: 'host-offline' });
    ps = out(ps, 'r3', { kind: 'indeterminate', reason: 'ended' });
    expect(states(ps)).toEqual(['r1:sent', 'r2:not-sent', 'r3:unknown']);
    ps = pendingAppend(ps, 1);
    expect(states(ps)).toEqual(['r2:not-sent', 'r3:unknown']);
    // A message matched by order alone never dismisses an unknown outcome's warning; one with its
    // text does (a reset).
    ps = pendingAppend(ps, 3);
    expect(states(ps)).toEqual(['r2:not-sent', 'r3:unknown']);
    expect(states(pendingReset(ps, [user('r3', 'u3')]))).toEqual(['r2:not-sent']);
  });

  it('a message during sending is applied when the outcome comes', () => {
    const ps = pendingAppend([sending('r1')], 1);
    expect(states(ps)).toEqual(['r1:sending*']);
    expect(out(ps, 'r1', null)).toEqual([]);
    // Ambiguous: the message credited by order may be someone else's, so the row stays with
    // its warning; one matched by its text goes.
    expect(states(out(ps, 'r1', { kind: 'indeterminate', reason: 'timeout' }))).toEqual(['r1:unknown']);
    const byText = pendingReset([sending('r9', 'mine')], [user('mine', 'u9')]);
    expect(pendingOutcome(byText, 'r9', byText[0].attempt, { kind: 'indeterminate', reason: 'timeout' })).toEqual([]);
    // Pasted but not submitted, nothing seen: unknown.
    expect(states(out([sending('r2')], 'r2', { kind: 'indeterminate', reason: 'unconfirmed' }))).toEqual(['r2:unknown']);
  });

  it('a credited reply that proves not sent passes its credit on', () => {
    // r1 sending, r2 sent (typed), r3 sending: the message is r2's but r1 is older.
    let ps = [sending('r1'), sending('r2'), sending('r3')];
    ps = out(ps, 'r2', null);
    ps = pendingAppend(ps, 1);
    expect(states(ps)).toEqual(['r1:sending*', 'r2:sent', 'r3:sending']);
    ps = out(ps, 'r1', { kind: 'reply-refused', reason: 'not-ready', returned: true });
    // The credit goes to r2 (sent): it is shown.
    expect(states(ps)).toEqual(['r1:not-sent', 'r3:sending']);
    // And to a reply still sending, provisionally.
    let qs = [sending('a'), sending('b')];
    qs = pendingAppend(qs, 2);
    expect(states(qs)).toEqual(['a:sending*', 'b:sending*']);
    qs = out(qs, 'a', { kind: 'busy' });
    // b already holds a credit; a's has nobody else to go to.
    expect(states(qs)).toEqual(['a:not-sent', 'b:sending*']);
    qs = out(qs, 'b', null);
    expect(states(qs)).toEqual(['a:not-sent']);
  });

  it('only the latest attempt\'s outcome counts', () => {
    const ps = [sending('r1')];
    const old = ps[0].attempt;
    const again = [{ ...ps[0], attempt: old + 100 }];
    expect(pendingOutcome(again, 'r1', old, null)).toBe(again);
    expect(pendingOutcome(again, 'nope', old, null)).toBe(again);
  });

  it('queued replies are not credited by a message: they were not typed', () => {
    const queued = (key: string, text = key): PendingReply => ({ ...sending(key, text), state: 'queued' });
    // An append: the message goes to the next reply that may show, never to a queued one.
    let ps = [queued('q1'), sending('r2')];
    ps = pendingAppend(ps, 1);
    expect(states(ps)).toEqual(['q1:queued', 'r2:sending*']);
    expect(states(pendingAppend([queued('q1')], 3))).toEqual(['q1:queued']);
    // A reset whose page has the same text: still queued (someone else's message).
    ps = pendingReset([queued('q1', 'fix it'), sending('r2', 'fix it')], [user('fix it', 'u1')]);
    expect(states(ps)).toEqual(['q1:queued', 'r2:sending*']);
    // Its outcome still applies: queued → sent, queued → not-sent.
    const q = [queued('q3')];
    expect(states(out(q, 'q3', null))).toEqual(['q3:sent']);
    expect(states(out(q, 'q3', { kind: 'reply-refused', reason: 'expired', returned: true }))).toEqual(['q3:not-sent']);
  });

  it('queued (again) takes back a credit by order and passes it on', () => {
    // The message came while r1 was sending; then the computer said it waits: not r1's.
    let ps = pendingAppend([sending('r1'), sending('r2')], 1);
    expect(states(ps)).toEqual(['r1:sending*', 'r2:sending']);
    ps = pendingQueued(ps, 'r1', ps[0].attempt);
    expect(states(ps)).toEqual(['r1:queued', 'r2:sending*']);
    // A requeue (typing, then queued again) does the same.
    let qs = pendingAppend([{ ...sending('q1'), state: 'sending' as const }], 1);
    qs = pendingQueued(qs, 'q1', qs[0].attempt);
    expect(states(qs)).toEqual(['q1:queued']);
    // Then unconfirmed: the warning shows, nothing took it away.
    qs = out(qs, 'q1', { kind: 'indeterminate', reason: 'unconfirmed' });
    expect(states(qs)).toEqual(['q1:unknown']);
    // An old attempt's queued changes nothing.
    expect(pendingQueued(ps, 'r2', -1)).toBe(ps);
  });

  it('a reset whose page has the reply\'s text drops it; others stay', () => {
    let ps = [sending('r1', 'fix it\r\n'), sending('r2', 'other'), sending('r3', 'fix it'), sending('r4', 'pending')];
    ps = out(ps, 'r1', null);
    ps = out(ps, 'r2', null);
    ps = out(ps, 'r3', { kind: 'host-offline' });
    ps = pendingReset(ps, [user('fix it', 'u1'), user('pending', 'u2'), agent('x', 'a')]);
    expect(states(ps)).toEqual(['r2:sent', 'r3:not-sent', 'r4:sending*']);
  });
});

describe('reply failure text', () => {
  const t = (f: RingFailure) => replyFailureText(f, 'Claude Code', 'Desk');
  const r = strings.chat.reply;
  it('maps every refusal', () => {
    const refused = (reason: ReplyRefusal) => t({ kind: 'reply-refused', reason, returned: false });
    expect(refused('needs-you')).toBe(r.needsYou('Claude Code'));
    expect(refused('queue-full')).toBe(r.tooManyWaiting('Claude Code'));
    expect(refused('not-chat')).toBe(r.error.not_chat_terminal);
    expect(refused('ended')).toBe(r.ended);
    expect(refused('backlog-full')).toBe(r.error.input_backlog_full);
    expect(refused('stuck')).toBe(r.error.terminal_input_is_stuck);
    expect(refused('no-nonblock')).toBe(r.error.terminal_input_does_not_take_replies);
    expect(refused('unsupported')).toBe(r.unsupported('Desk'));
    expect(refused('gone')).toBe(r.error.unknown_terminal);
    // Only a reply that waited comes back for this.
    expect(refused('not-ready')).toBeNull();
    expect(t({ kind: 'invalid-reply', reason: 'blank' })).toBe(r.error.reply_is_blank);
    expect(t({ kind: 'invalid-reply', reason: 'too-long' })).toBe(r.tooLong);
    expect(t({ kind: 'invalid-reply', reason: 'control' })).toBe(r.invalid);
    expect(t({ kind: 'indeterminate', reason: 'unconfirmed' })).toBe(r.unknown);
    expect(t({ kind: 'indeterminate', reason: 'ended' })).toBe(r.unknown);
    expect(t({ kind: 'indeterminate', reason: 'unknown' })).toBe(r.unknown);
    expect(t({ kind: 'unsupported', capability: 'x' })).toBe(r.unsupported('Desk'));
    expect(t({ kind: 'host-offline' })).toBe(r.offline('Desk'));
    expect(t({ kind: 'daemon', message: 'forbidden for mobile: x', forbidden: true, indeterminate: false })).toBe(r.error.forbidden);
    expect(t({ kind: 'busy' })).toBeNull();
    expect(replyFailureText(undefined, 'a', 'h')).toBeNull();
  });

  it('knows which reasons already say the reply was not sent, so a row says it once', () => {
    const all: [RingFailure, boolean][] = [
      ...(['needs-you', 'ended', 'expired', 'not-ready', 'stopping', 'stuck'] as const).map(
        (reason): [RingFailure, boolean] => [{ kind: 'reply-refused', reason, returned: true }, true],
      ),
      ...(['cancelled', 'other'] as const).map(
        (reason): [RingFailure, boolean] => [{ kind: 'reply-refused', reason, returned: true }, false],
      ),
      [{ kind: 'reply-refused', reason: 'queue-full', returned: false }, true],
      ...(['needs-you', 'not-chat', 'ended', 'backlog-full', 'stuck', 'no-nonblock', 'unsupported', 'gone'] as const).map(
        (reason): [RingFailure, boolean] => [{ kind: 'reply-refused', reason, returned: false }, false],
      ),
      [{ kind: 'host-offline' }, false],
      [{ kind: 'indeterminate', reason: 'unknown' }, false],
    ];
    for (const [f, says] of all) {
      expect([f, failureSaysNotSent(f)]).toEqual([f, says]);
      // The predicate follows the texts: a text that says it is the only line.
      const text = t(f);
      if (says) expect(text).toMatch(/wasn’t sent/);
    }
    expect(failureSaysNotSent(undefined)).toBe(false);
  });

  it('maps every reason a waiting reply comes back for', () => {
    const back = (reason: ReplyRefusal) => t({ kind: 'reply-refused', reason, returned: true });
    expect(back('needs-you')).toBe(r.returnedNeedsYou('Claude Code'));
    expect(back('ended')).toBe(r.returnedEnded('Claude Code'));
    expect(back('expired')).toBe(r.returnedExpired);
    expect(back('not-ready')).toBe(r.returnedNotReady('Claude Code'));
    expect(back('stopping')).toBe(r.returnedStopping);
    expect(back('stuck')).toBe(r.returnedStuck);
    // Taken back: no notice (the text is back in the box).
    expect(back('cancelled')).toBeNull();
    // A reason this app does not know: the row says "not sent", no reason.
    expect(back('other')).toBeNull();
    // The texts as written for them.
    expect(r.returnedNeedsYou('Codex')).toBe('Your reply wasn’t sent. Answer Codex’s question first.');
    expect(r.waiting('Codex')).toBe('Your reply is queued on the computer until Codex is ready.');
  });

  it('turns thrown values into failures', () => {
    expect(replyFailureOf(new RingError({ kind: 'busy' }))).toEqual({ kind: 'busy' });
    expect(replyFailureOf('boom')).toEqual({ kind: 'internal', message: 'boom' });
  });
});
