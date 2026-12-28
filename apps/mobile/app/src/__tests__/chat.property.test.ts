// The Chat View's rules: what the events add up to, the rows, and when a reply can go.
import fc from 'fast-check';
import { agent, BEE, call, fromAgent, result, uncertain, user } from '../../test/chat';
import { terminalOver } from '../../test/arbitraries';
import { host, terminal } from '../../test/fixtures';
import type { ChatEntry, InvalidReply, ReplyRefusal, RingFailure } from '../ring/types';
import {
  beginsCommand,
  canLoadOlder,
  chatReducer,
  chatRows,
  type ChatAction,
  type ChatModel,
  collapsed,
  COLLAPSE_CHARS,
  completions,
  failureSaysNotSent,
  initialChat,
  pendingReset,
  type PendingReply,
  personMessage,
  replyFailureText,
  replyGate,
  stoppedNote,
  withoutSenderLine,
} from '../ui/chat';
import { groupOf, stepCounts, type Stand, type Step } from '../ui/steps';
import { promptCard } from '../ui/prompt';

const quiet = { works: false, asks: false, cwd: '/p' };

// ---- The conversation -----------------------------------------------------------------------

const page = fc.array(fc.integer({ min: 0, max: 12 }).map((n) => agent(`text ${n}`, `e${n}`)), { maxLength: 6 });
const action: fc.Arbitrary<ChatAction> = fc.oneof(
  fc.record({ kind: fc.constant('reset' as const), session: fc.constant('s'), entries: page, hasOlder: fc.boolean() }),
  fc.record({ kind: fc.constant('append' as const), entries: page }),
  fc.record({ kind: fc.constant('older' as const), entries: page, hasOlder: fc.boolean() }),
  fc.constantFrom<ChatAction>({ kind: 'older-failed' }, { kind: 'request-older' }, { kind: 'state', state: { kind: 'live' } }, { kind: 'state', state: { kind: 'connecting' } }),
);
const turn = fc.constantFrom<ChatAction>({ kind: 'request-older' }, { kind: 'state', state: { kind: 'live' } }, { kind: 'state', state: { kind: 'connecting' } });
const actions = fc.array(action, { maxLength: 20, size: 'max' });

describe('a conversation', () => {
  // Bug: entries that a page and the stream both brought were shown twice.
  it('shows every entry once, whatever pages overlap', () => {
    fc.assert(
      fc.property(actions, (list) => {
        const m = list.reduce(chatReducer, initialChat);
        const ids = m.entries.map((e) => e.id);
        expect(new Set(ids).size).toBe(ids.length);
      }),
    );
  });

  // Bug: a refused page of older entries was asked for again and again by itself, and one asked
  // for on a connection that ended blocked every later ask.
  it('asks for older entries by itself except after a failure, and never waits for a lost answer', () => {
    fc.assert(
      fc.property(fc.array(fc.oneof(action, turn), { maxLength: 20, size: 'max' }), (list) => {
        let m: ChatModel = initialChat;
        let failed = false;
        let waits = false;
        for (const a of list) {
          m = chatReducer(m, a);
          if (a.kind === 'older-failed') [failed, waits] = [true, false];
          if (a.kind === 'reset' || a.kind === 'older') [failed, waits] = [false, false];
          if (a.kind === 'request-older') [failed, waits] = [false, true];
          if (a.kind === 'state' && a.state.kind !== 'live') waits = false;
          const can = m.loaded && m.hasOlder && m.state.kind === 'live' && !waits;
          expect(canLoadOlder(m, true)).toBe(can);
          expect(canLoadOlder(m)).toBe(can && !failed);
        }
      }),
    );
  });

  // Bug: the notice that an agent's message still waits in the input box went with the state of
  // another message, or came back after it was dismissed.
  it('the left-in-input notice ends with its own message or the person', () => {
    const send = fc.record({ kind: fc.constant('agent-send' as const), reply: fc.constantFrom('a', 'b'), from: fc.constant(BEE), leftInInput: fc.boolean() });
    fc.assert(
      fc.property(fc.array(fc.oneof({ weight: 4, arbitrary: send }, { weight: 1, arbitrary: fc.constant<ChatAction>({ kind: 'dismiss-left-in-input' }) }, { weight: 1, arbitrary: action })), (list) => {
        let m = initialChat;
        let left: string | null = null;
        for (const a of list) {
          m = chatReducer(m, a);
          if (a.kind === 'agent-send') left = a.leftInInput ? a.reply : left === a.reply ? null : left;
          if (a.kind === 'dismiss-left-in-input') left = null;
          expect(m.leftInInput?.reply ?? null).toBe(left);
        }
      }),
    );
  });
});

// ---- Whose message it is ---------------------------------------------------------------------

describe('a message another agent sent', () => {
  // Bug: a reply of this phone went from the list when an agent's message had the same words, and
  // the note "[Request interrupted by user]" counted as one of the person's messages.
  it('never stands for a reply of this phone', () => {
    const text = fc.constantFrom('go on', 'yes', '[Request interrupted by user]');
    const entry = fc.tuple(text, fc.constantFrom('person', 'agent', 'uncertain')).map(([t, who]): ChatEntry => {
      if (who === 'person') return user(t);
      const e = who === 'agent' ? fromAgent(t) : uncertain(t);
      // The worst case: exactly the words of the reply.
      return { ...e, item: { ...e.item, text: t } as ChatEntry['item'] };
    });
    fc.assert(
      fc.property(fc.array(text, { minLength: 1, maxLength: 3 }), fc.array(entry, { maxLength: 4 }), (texts, entries) => {
        const pending = texts.map((t, i): PendingReply => ({ key: `${i}`, text: t, state: 'sent', attempt: i }));
        const after = pendingReset(pending, entries);
        const person = new Set(entries.flatMap((e) => (e.item.kind === 'user' && !e.item.from && !e.item.uncertain && !e.item.text.startsWith('[') ? [e.item.text] : [])));
        expect(after.map((p) => p.key)).toEqual(pending.filter((p) => !person.has(p.text)).map((p) => p.key));
        entries.filter((e) => personMessage(e.item)).forEach((e) => expect(person.has((e.item as { text: string }).text)).toBe(true));
      }),
    );
  });

  // Bug: the line the computer puts before such a message was shown as if the agent had said it.
  it('shows without its sender line and keeps every other line', () => {
    const line = fc.string().map((s) => s.replace(/[\r\n]/g, ''));
    fc.assert(
      fc.property(fc.array(line, { maxLength: 5 }), fc.constantFrom('', ' ', '\n', ' \n '), (lines, space) => {
        const body = lines.join('\n');
        const e = { id: 'x', item: { kind: 'user' as const, text: `${space}[ottiri] Message from "Bee":\n${body}`, truncated: false, from: BEE } };
        expect(withoutSenderLine(e.item.text)).toBe(body);
        expect(chatRows([e], quiet)).toEqual([{ kind: 'user', key: 'x', text: body, truncated: false, from: BEE }]);
      }),
    );
  });
});

// ---- The rows ----------------------------------------------------------------------------------

type Raw = { what: 'text' | 'person' | 'empty' | 'stopped' } | { what: 'call' | 'result'; call: number; error: boolean };
const raw: fc.Arbitrary<Raw> = fc.oneof(
  { weight: 2, arbitrary: fc.record({ what: fc.constantFrom('text' as const, 'person' as const, 'empty' as const, 'stopped' as const) }) },
  { weight: 5, arbitrary: fc.record({ what: fc.constantFrom('call' as const, 'result' as const), call: fc.nat(6), error: fc.boolean() }) },
);
/** Each call and each result at most once, as an agent's log has them. */
const log = fc.array(raw, { maxLength: 25, size: 'max' }).map((all) => {
  const seen = new Set<string>();
  return all.flatMap((r, i): ChatEntry[] => {
    if (r.what === 'text') return [agent(`t${i}`, `e${i}`)];
    if (r.what === 'empty') return [agent(' \n', `e${i}`)];
    if (r.what === 'person') return [user(`p${i}`, `e${i}`)];
    if (r.what === 'stopped') return [user('[Request interrupted by user]', `e${i}`)];
    if (!('call' in r) || seen.has(`${r.what}${r.call}`)) return [];
    seen.add(`${r.what}${r.call}`);
    return [r.what === 'call' ? call(`c${r.call}`, 'Bash', 'ls', `e${i}`) : result(`c${r.call}`, `out ${r.call}`, r.error, `e${i}`)];
  });
});

describe('the rows of a conversation', () => {
  // Bug: a result whose call was on an older page stood in the conversation as a step of its own,
  // and the same step came a second time when that page was loaded.
  it('has every call once with its result, and a lone result only when its call is nowhere', () => {
    fc.assert(
      fc.property(log, fc.boolean(), (entries, hasOlder) => {
        const rows = chatRows(entries, quiet, hasOlder);
        const steps = rows.flatMap((r) => (r.kind === 'steps' ? r.steps : []));
        const at = (kind: string, c: string) => entries.findIndex((e) => e.item.kind === kind && (e.item as { call?: string }).call === c);
        for (let n = 0; n <= 6; n++) {
          const [c, r] = [at('tool-call', `c${n}`), at('tool-result', `c${n}`)];
          const mine = steps.filter((s) => s.key === entries[c]?.id || s.key === entries[r]?.id);
          const shown = c >= 0 ? 1 : r >= 0 && !hasOlder ? 1 : 0;
          expect(mine).toHaveLength(shown);
          if (shown === 1 && r > c) {
            const item = entries[r].item as { error: boolean; text: string };
            expect(mine[0]).toMatchObject({ output: item.text, stand: item.error ? 'failed' : 'done' });
          }
        }
        expect(new Set(rows.map((r) => r.key)).size).toBe(rows.length);
      }),
      { numRuns: 200 },
    );
  });

  // Bug: the note an agent writes when its turn is ended was shown as a message of the person.
  it('says "stopped" for the note about it, never as a message', () => {
    fc.assert(
      fc.property(log, (entries) => {
        const rows = chatRows(entries, quiet);
        entries.filter((e) => stoppedNote(e.item)).forEach((e) => expect(rows.find((r) => r.key === e.id)?.kind).toBe('stopped'));
        expect(rows.filter((r) => r.kind === 'user' && r.text.includes('interrupted'))).toEqual([]);
      }),
    );
  });

  const stands = fc.array(fc.constantFrom<Stand>('done', 'done', 'done', 'failed', 'stopped', 'running', 'asks'), { maxLength: 12, size: 'max' });
  const stepsOf = (all: Stand[]) => all.map((stand, i): Step => ({ key: `s${i}`, name: 'Bash', summary: 'ls', told: { kind: 'run', target: 'ls' }, inputTruncated: false, outputTruncated: false, stand }));

  // Bug: a group that folds hid the step that failed and the one that runs, and did not say how
  // many had failed.
  it('a folded group keeps the last failure and what runs in view, and counts every failure', () => {
    fc.assert(
      fc.property(stands, (all) => {
        const steps = stepsOf(all);
        const g = groupOf(steps, () => undefined);
        const live = steps.filter((s) => ['running', 'asks'].includes(s.stand));
        const failed = steps.filter((s) => s.stand === 'failed');
        [...live.slice(-1), ...failed.slice(-1)].forEach((s) => expect(g.shown).toContain(s));
        // In their order, and nothing hidden without a line that says so.
        expect(steps.filter((s) => g.shown.includes(s))).toEqual(g.shown);
        if (g.head === null) expect(g.shown).toEqual(steps);
        expect(stepCounts(steps).startsWith(`${failed.length} failed`)).toBe(failed.length > 0);
      }),
    );
  });

  // Bug: a step the person had opened went away under their finger when the next one came.
  it('a step that somebody opened stays when more come', () => {
    fc.assert(
      fc.property(stands.filter((s) => s.length > 0), stands, fc.nat(), (first, more, n) => {
        const read = `s${n % first.length}`;
        const g = groupOf(stepsOf([...first, ...more]), (id) => (id === read ? true : undefined));
        expect(g.shown.map((s) => s.key)).toContain(read);
      }),
    );
  });

  // Bug: a long message ended in half an emoji, shown as a broken character.
  it('a long text is cut at a whole character', () => {
    fc.assert(
      fc.property(fc.integer({ min: -3, max: 3 }), fc.constantFrom('😀', 'é', 'a\n'), fc.integer({ min: 1, max: 4 }), (off, end, n) => {
        const text = 'x'.repeat(COLLAPSE_CHARS + off) + end.repeat(n);
        const head = collapsed(text);
        expect(text.startsWith(head ?? text)).toBe(true);
        expect((head ?? '').isWellFormed?.() ?? !/[\uD800-\uDBFF]$/.test(head ?? '')).toBe(true);
      }),
    );
  });
});

// ---- Replies ------------------------------------------------------------------------------------

const REFUSALS: ReplyRefusal[] = ['needs-you', 'queue-full', 'not-ready', 'not-chat', 'ended', 'backlog-full', 'stuck', 'no-nonblock', 'unsupported', 'gone', 'expired', 'cancelled', 'stopping', 'other'];
/** What the computer says for a reply it does not take, and for one that comes back. */
const AT_ONCE: ReplyRefusal[] = ['needs-you', 'queue-full', 'not-chat', 'ended', 'backlog-full', 'stuck', 'no-nonblock', 'unsupported', 'gone'];
const LATER: ReplyRefusal[] = ['needs-you', 'ended', 'expired', 'not-ready', 'stopping', 'stuck'];

describe('a reply that cannot go', () => {
  // Bug: a returned reply said twice that it was not sent, and a computer that takes no pasted
  // text refused without any reason shown.
  it('has a reason, and says "not sent" once', () => {
    const invalid = fc.constantFrom<InvalidReply>('blank', 'too-long', 'control', 'photo', 'photo-too-large').map((reason): RingFailure => ({ kind: 'invalid-reply', reason }));
    const refused = fc.record({ kind: fc.constant('reply-refused' as const), reason: fc.constantFrom(...REFUSALS), returned: fc.boolean() });
    fc.assert(
      fc.property(fc.oneof(refused, invalid), fc.boolean(), (f, photo) => {
        const text = replyFailureText(f, 'Codex', 'laptop', photo);
        if (f.kind === 'invalid-reply' || (f.kind === 'reply-refused' && (f.returned ? LATER : AT_ONCE).includes(f.reason))) {
          expect(text).toBeTruthy();
        }
        // The row leaves out its own "not sent" exactly when the reason says it.
        expect(failureSaysNotSent(f)).toBe(!!text && f.kind === 'reply-refused' && /not sent|wasn.t sent|Not sent/i.test(text));
      }),
      { numRuns: 300 },
    );
  });

  // Bug: the box let a message go that then waited unseen: the agent's input had text, or it
  // showed a screen of its own, or a question was open that Enter would have answered.
  it('the box sends only when nothing stands between it and the agent', () => {
    fc.assert(
      fc.property(terminalOver, fc.boolean(), fc.boolean(), fc.constantFrom('ready', 'opening', 'offline'), (over, stale, gone, kind) => {
        const t = terminal('t', over);
        const h = host('h', { kind: 'online' }, { kind: kind as 'ready' }, [t], { stale });
        const free = !gone && t.exitCode === undefined && t.agentStatus !== 'ended' && kind === 'ready' && !stale && promptCard(h, t) === null && !t.ownScreen && !t.inputHeld;
        expect(replyGate(h, t, gone) === 'ok').toBe(free);
        if (t.agentStatus === 'needs-you') expect(replyGate(h, t, gone)).not.toBe('ok');
        // Nothing but this one thing in the way.
        const calm = { ...t, agentStatus: 'finished' as const, prompt: undefined, exitCode: undefined, rights: undefined };
        const now = { ...h, stale: false, session: { kind: 'ready' as const }, terminals: [calm] };
        expect(replyGate(now, calm, false) === 'ok').toBe(!t.ownScreen && !t.inputHeld);
      }),
      { numRuns: 300 },
    );
  });

  // Bug: a list of commands opened over ordinary text with a slash in it, and one that was typed
  // in full could not be sent for the list.
  it('commands complete only the start of one, and never a whole one', () => {
    const name = fc.stringMatching(/^[a-z][a-z:\-_.]{0,6}$/);
    const words = fc.stringMatching(/^[a-z/$ \n]{0,8}$/);
    fc.assert(
      fc.property(fc.array(name, { minLength: 1, maxLength: 6 }), words, fc.nat(), fc.nat(8), fc.constantFrom('/', '$'), (names, text, n, cut, sign) => {
        const list = names.map((x) => ({ name: x, text: `/${x}`, about: '' }));
        // Text that is no command, whatever it has in it.
        if (!/^[/$]/.test(text) || /\s/.test(text)) {
          expect(beginsCommand(text)).toBe(false);
          expect(completions(list, text)).toEqual([]);
        }
        const whole = names[n % names.length];
        expect(completions(list, sign + whole)).toEqual([]);
        // Its start brings it up.
        const start = whole.slice(0, cut);
        if (!names.includes(start)) expect(completions(list, sign + start).map((c) => c.name)).toContain(whole);
      }),
      { numRuns: 300 },
    );
  });
});

describe('a compaction', () => {
  // Bug: the summary an agent writes when it compacts showed as a long message of the person, and
  // could settle a reply that was still on its way.
  it('is a line of its own that changes nothing about what was said around it', () => {
    const said = fc.array(fc.tuple(fc.constantFrom('user', 'agent', 'compacted'), fc.constantFrom('one', 'two')), { maxLength: 12 });
    fc.assert(
      fc.property(said, fc.constantFrom('one', 'two'), (list, text) => {
        const entries = list.map(([kind, t], n): ChatEntry =>
          kind === 'user' ? user(t, `${n}`)
            : kind === 'agent' ? agent(t, `${n}`)
              : { id: `${n}`, item: { kind: 'compacted', summary: t, truncated: false } },
        );
        const without = entries.filter((e) => e.item.kind !== 'compacted');
        const rows = chatRows(entries, quiet);
        expect(rows.filter((r) => r.kind === 'compacted')).toHaveLength(entries.length - without.length);
        expect(rows.filter((r) => r.kind !== 'compacted')).toEqual(chatRows(without, quiet));
        const sent: PendingReply[] = [{ key: 'k', text, state: 'sent', attempt: 1 }];
        expect(pendingReset(sent, entries)).toEqual(pendingReset(sent, without));
      }),
    );
  });
});
