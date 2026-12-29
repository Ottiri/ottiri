// The Chat View's replies under any order of presses, answers and conversation events.
import fc from 'fast-check';

const mockDeleted: string[] = [];
jest.mock('../photo/files', () => ({ deletePhotoFile: (uri: string) => mockDeleted.push(uri) }));
import { RingError, type ReplyProgress, type RingClient, type RingFailure } from '../ring/types';
import {
  cancelReply,
  clearReplies,
  editReply,
  getReplies,
  noteChat,
  replyGeneration,
  retryReply,
  sendDraft,
  setDraft,
  setDraftPhoto,
  type ReplyTarget,
} from '../ui/replyStore';
import { pendingAppend, pendingOutcome, pendingQueued, type PendingReply } from '../ui/chat';
import { agent, fromAgent, uncertain, user } from '../../test/chat';

const flush = async () => {
  for (let n = 0; n < 4; n++) {
    await Promise.resolve();
  }
};

type End = 'sent' | 'unknown' | 'refused' | 'not-ready' | 'cancelled';
const FAILURES: Record<Exclude<End, 'sent'>, RingFailure> = {
  unknown: { kind: 'indeterminate', reason: 'timeout' },
  refused: { kind: 'host-offline' },
  'not-ready': { kind: 'reply-refused', reason: 'not-ready', returned: true },
  cancelled: { kind: 'reply-refused', reason: 'cancelled', returned: true },
};

/** One call of `sendReply`, answered when the test says so. */
interface Delivery {
  text: string;
  photo?: string;
  progress: (p: ReplyProgress) => void;
  settle: (e: End) => void;
  end?: End;
}

function setup() {
  const out: Delivery[] = [];
  let id = 0;
  const client = {
    newReplyId: () => `id${++id}`,
    cancelReply: async () => {},
    sendReply: (_h: string, _t: string, text: string, _e: number, photo: { b64: string } | undefined, _c: unknown, _r: string, progress: (p: ReplyProgress) => void) =>
      new Promise<void>((ok, no) => {
        const d: Delivery = {
          text,
          photo: photo?.b64,
          progress,
          settle: (e) => {
            d.end = e;
            if (e === 'sent') ok();
            else no(new RingError(FAILURES[e]));
          },
        };
        out.push(d);
      }),
  } as unknown as RingClient;
  const target: ReplyTarget = { client, hostKey: 'h', terminalId: 't', sessionEpoch: 1 };
  return { out, target, client };
}

type Op =
  | { op: 'type' | 'attach' | 'send' | 'send-twice' | 'message' | 'repeat' | 'others' | 'forget' }
  | { op: 'retry' | 'retry-twice' | 'edit' | 'cancel' | 'queued' | 'typing'; at: number }
  | { op: 'settle'; at: number; end: End };

const at = fc.nat(5);
const ops = fc.array(
  fc.oneof(
    { weight: 5, arbitrary: fc.constant<Op>({ op: 'type' }) },
    { weight: 5, arbitrary: fc.constantFrom<Op>({ op: 'send' }, { op: 'send-twice' }) },
    { weight: 6, arbitrary: fc.record({ op: fc.constant('settle' as const), at, end: fc.constantFrom<End>('sent', 'unknown', 'refused', 'not-ready', 'cancelled') }) },
    { weight: 6, arbitrary: fc.record({ op: fc.constantFrom('retry' as const, 'retry-twice' as const, 'edit' as const, 'cancel' as const, 'queued' as const, 'typing' as const), at }) },
    { weight: 3, arbitrary: fc.constantFrom<Op>({ op: 'message' }, { op: 'repeat' }, { op: 'others' }, { op: 'attach' }) },
  ) as fc.Arbitrary<Op>,
  { maxLength: 24, size: 'max' },
);

/**
 * Runs `list`; `check` after each step, with every text and photo the person ever made.
 * `join`: Edit also while the box holds the text of another returned reply.
 */
async function play(list: Op[], check: (w: ReturnType<typeof setup> & { texts: Set<string>; photos: Set<string> }) => void, join = false) {
  clearReplies();
  mockDeleted.length = 0;
  const w = { ...setup(), texts: new Set<string>(), photos: new Set<string>() };
  let n = 0;
  let last = user('nothing yet', 'm0');
  const state = () => getReplies('h', 't');
  const pick = (i: number) => state().pending[i % Math.max(1, state().pending.length)]?.key ?? 'none';
  const delivery = (i: number) => w.out[i % Math.max(1, w.out.length)];
  for (const o of list) {
    switch (o.op) {
      case 'type': {
        // Typed into an empty box only: what the person overwrites is theirs to lose.
        if (state().draft === '') {
          const text = `<${++n}>`;
          w.texts.add(text);
          setDraft('h', 't', text);
        }
        break;
      }
      case 'attach':
        if (!state().photo) {
          const uri = `file:///p${++n}`;
          w.photos.add(uri);
          setDraftPhoto('h', 't', { b64: uri, uri, width: 1, height: 1 });
        }
        break;
      case 'send-twice':
        sendDraft(w.target);
        sendDraft(w.target);
        break;
      case 'send':
        sendDraft(w.target);
        break;
      case 'retry-twice': {
        const key = pick(o.at);
        retryReply(w.target, key);
        retryReply(w.target, key);
        break;
      }
      case 'retry':
        retryReply(w.target, pick(o.at));
        break;
      case 'edit': {
        // The rows offer Edit on these only.
        const p = state().pending.find((x) => x.key === pick(o.at));
        const returned = state().draftOf;
        const joins = returned !== undefined && returned !== p?.key;
        if (p && ['queued', 'not-sent', 'unknown'].includes(p.state) && (join || !joins)) editReply('h', 't', p.key, w.client);
        break;
      }
      case 'cancel':
        cancelReply(w.client, 'h', 't', pick(o.at));
        break;
      case 'queued':
      case 'typing':
        delivery(o.at)?.progress(o.op === 'queued' ? 'queued' : ('typing'));
        break;
      case 'settle': {
        const d = delivery(o.at);
        if (d && !d.end) d.settle(o.end);
        break;
      }
      case 'message':
        last = user('words that are no reply of this phone', `m${++n}`);
        noteChat('h', 't', { kind: 'append', entries: [last] });
        break;
      case 'repeat':
        noteChat('h', 't', { kind: 'append', entries: [last] });
        break;
      case 'others':
        noteChat('h', 't', { kind: 'append', entries: [fromAgent('x', `o${++n}`), uncertain('y', `u${n}`), agent('z', `a${n}`), user('[Request interrupted by user]', `s${n}`)] });
        break;
      case 'forget':
        clearReplies();
        break;
    }
    await flush();
    check(w);
  }
}

const marks = (text: string): string[] => text.match(/<\d+>/g) ?? [];

describe('replies from the phone', () => {
  // Bug: a double press sent a reply twice, and a returned reply whose text was back in the box
  // went out again as a second, independent message. The agent then got it twice.
  it('a text is never on its way twice, nor sent again once it was typed', async () => {
    await fc.assert(
      fc.asyncProperty(ops, async (list) => {
        await play(list, ({ out }) => {
          const ends = new Map<string, (End | undefined)[]>();
          out.forEach((d) => marks(d.text).forEach((m) => ends.set(m, [...(ends.get(m) ?? []), d.end])));
          ends.forEach((all) => {
            const busy = all.filter((e) => e === undefined || e === 'sent').length;
            expect(busy).toBeLessThanOrEqual(1);
          });
        });
      }),
      { numRuns: 200 },
    );
  });

  it('Edit joins a reply to one that came back: neither text goes twice', async () => {
    await play(
      [{ op: 'type' }, { op: 'send' }, { op: 'type' }, { op: 'send' }, { op: 'settle', at: 1, end: 'refused' }, { op: 'settle', at: 0, end: 'unknown' }, { op: 'edit', at: 0 }, { op: 'retry', at: 0 }, { op: 'send' }],
      ({ out }) => {
        const busy = out.filter((d) => d.end === undefined).flatMap((d) => marks(d.text));
        expect(new Set(busy).size).toBe(busy.length);
      },
      true,
    );
  });

  // Bug: a reply that was refused, came back or was cancelled while the box held something else
  // was gone, and so was one with an unknown outcome when any message came in.
  it('a text is in the box or in the list until it was sent', async () => {
    await fc.assert(
      fc.asyncProperty(ops, async (list) => {
        await play(list, ({ out, texts }) => {
          const s = getReplies('h', 't');
          const kept = new Set([...marks(s.draft), ...s.pending.flatMap((p) => marks(p.text))]);
          texts.forEach((t) => {
            const sent = out.some((d) => d.end === 'sent' && marks(d.text).includes(t));
            expect(sent || kept.has(t)).toBe(true);
          });
        });
      }),
      { numRuns: 200 },
    );
  });

  // Only Edit may let a photo go: it says so on the row.
  it('a photo is in the box or with its reply until it may have been sent', async () => {
    const photoAlone: Op[] = [{ op: 'type' }, { op: 'send' }, { op: 'attach' }, { op: 'settle', at: 0, end: 'refused' }];
    await fc.assert(
      fc.asyncProperty(ops, async (list) => {
        await play(list.filter((o) => o.op !== 'edit'), ({ out, photos }) => {
          const s = getReplies('h', 't');
          const kept = new Set([s.photo?.uri, ...s.pending.map((p) => p.photo?.uri)]);
          photos.forEach((uri) => {
            const gone = out.some((d) => d.photo === uri && d.end === 'sent');
            expect([uri, gone || kept.has(uri)]).toEqual([uri, true]);
          });
        });
      }),
      { numRuns: 200, examples: [[photoAlone]] },
    );
  });

  // Bug: a late answer of an earlier attempt changed the reply that was already on its way
  // again, and a cancelled reply still showed as waiting.
  it('a row says what became of its last delivery', async () => {
    await fc.assert(
      fc.asyncProperty(ops, async (list) => {
        await play(list, ({ out }) => {
          for (const p of getReplies('h', 't').pending) {
            // Ids are given in the order of the deliveries.
            const end = out[Number(p.replyId?.slice(2)) - 1].end;
            const states = end === undefined ? ['sending', 'queued'] : end === 'sent' ? ['sent'] : end === 'unknown' ? ['unknown'] : ['not-sent'];
            expect(states).toContain(p.state);
          }
        });
      }),
      { numRuns: 200 },
    );
  });

  // Bug: the photo of a reply was deleted while a row still showed it, or stayed in the cache
  // for good after its reply had gone.
  it('a photo file is deleted once, when nothing holds it any more', async () => {
    await fc.assert(
      fc.asyncProperty(ops, async (list) => {
        await play(list, ({ photos }) => {
          const s = getReplies('h', 't');
          const held = new Set([s.photo?.uri, ...s.pending.map((p) => p.photo?.uri)]);
          photos.forEach((uri) => expect([uri, mockDeleted.filter((d) => d === uri).length]).toEqual([uri, held.has(uri) ? 0 : 1]));
        });
      }),
      { numRuns: 200 },
    );
  });

  // Bug: the reason above the composer stayed after Edit or Try again had taken its reply away.
  it('a notice about a reply goes with that reply', async () => {
    await fc.assert(
      fc.asyncProperty(ops, async (list) => {
        await play(list, () => {
          const s = getReplies('h', 't');
          if (s.notice?.key) {
            expect(s.pending.find((p) => p.key === s.notice?.key)?.state).toBe('not-sent');
          }
        });
      }),
      { numRuns: 200 },
    );
  });

  // Bug: after Forget the answer of a reply that was still on its way brought its text back.
  it('nothing comes back after Forget', async () => {
    await fc.assert(
      fc.asyncProperty(ops, fc.array(fc.constantFrom<End>('sent', 'unknown', 'refused', 'not-ready', 'cancelled'), { minLength: 1, maxLength: 4 }), async (list, late) => {
        let world: ReturnType<typeof setup> | undefined;
        await play([{ op: 'type' }, { op: 'send' }, ...list], (w) => (world = w));
        const before = replyGeneration();
        clearReplies();
        let n = 0;
        for (const d of world?.out ?? []) {
          d.progress('queued');
          if (!d.end) d.settle(late[n++ % late.length]);
        }
        await flush();
        const photo = { b64: '', uri: 'file:///late', width: 1, height: 1 };
        setDraftPhoto('h', 't', photo, before);
        expect(getReplies('h', 't')).toMatchObject({ draft: '', pending: [], notice: null });
        expect(getReplies('h', 't').photo).toBeUndefined();
        expect(mockDeleted.filter((d) => d === photo.uri)).toHaveLength(1);
      }),
      { numRuns: 100 },
    );
  });
});

describe('which reply a message in the conversation belongs to', () => {
  type Ev = { i: number; what: 'queued' | 'shows' | 'ends' };
  // Bug: a message counted for a reply that then came back stayed used up, and a sent reply
  // kept its "Sent" bubble under its own message for ever.
  it('every reply that was typed goes when all of them have shown', () => {
    const life = fc.record({ typed: fc.boolean(), waits: fc.boolean(), late: fc.boolean() });
    fc.assert(
      fc.property(fc.array(life, { minLength: 1, maxLength: 5 }), fc.array(fc.nat(99), { minLength: 20, maxLength: 20 }), (lives, order) => {
        let pending: PendingReply[] = lives.map((_, i) => ({ key: `${i}`, text: `${i}`, state: 'sending', attempt: i }));
        const todo: Ev[][] = lives.map((l, i) => [
          ...(l.waits ? [{ i, what: 'queued' as const }] : []),
          ...(l.typed ? (l.late ? ['shows' as const, 'ends' as const] : ['ends' as const, 'shows' as const]) : ['ends' as const]).map((what) => ({ i, what })),
        ]);
        for (let n = 0; todo.some((t) => t.length > 0); n++) {
          const open = todo.filter((t) => t.length > 0);
          const e = open[order[n % order.length] % open.length].shift() as Ev;
          if (e.what === 'queued') {
            pending = pendingQueued(pending, `${e.i}`, e.i);
            expect(pending.find((p) => p.key === `${e.i}`)?.state).toBe('queued');
            // The computer types it before its outcome.
            pending = pending.map((p) => (p.key === `${e.i}` ? { ...p, state: 'sending' } : p));
          } else if (e.what === 'shows') {
            pending = pendingAppend(pending, 1);
          } else {
            pending = pendingOutcome(pending, `${e.i}`, e.i, lives[e.i].typed ? null : e.i % 2 ? FAILURES.refused : FAILURES['not-ready']);
          }
        }
        expect(pending.map((p) => p.key)).toEqual(lives.flatMap((l, i) => (l.typed ? [] : [`${i}`])));
        expect(pending.every((p) => p.state === 'not-sent' && !p.seen)).toBe(true);
      }),
    );
  });

  // Bug: any message that came in dismissed the warning of a reply whose outcome was unknown.
  it('messages matched by their order alone go to the oldest replies that may show, and leave unknown and unsent ones alone', () => {
    const states = fc.constantFrom<PendingReply['state']>('sending', 'queued', 'sent', 'unknown', 'not-sent');
    fc.assert(
      fc.property(fc.array(states, { maxLength: 8 }), fc.nat(10), (list, users) => {
        const pending = list.map((state, i): PendingReply => ({ key: `${i}`, text: `${i}`, state, attempt: i }));
        const after = pendingAppend(pending, users);
        let left = users;
        const want = pending.flatMap((p) => {
          if (!['sending', 'sent'].includes(p.state) || left === 0) return [p];
          left -= 1;
          return p.state === 'sent' ? [] : [{ ...p, seen: 'order' as const }];
        });
        expect(after).toEqual(want);
      }),
    );
  });

  // Bug: an answer of an earlier attempt, come late, ended the attempt that was on its way.
  it('an answer counts only for the attempt it belongs to, and only once', () => {
    const states = fc.constantFrom<PendingReply['state']>('sending', 'queued', 'sent', 'unknown', 'not-sent');
    fc.assert(
      fc.property(states, fc.nat(3), fc.nat(3), fc.constantFrom<RingFailure | null>(null, ...Object.values(FAILURES)), (state, attempt, asked, end) => {
        const pending: PendingReply[] = [{ key: 'k', text: 'x', state, attempt }];
        if (asked !== attempt || !['sending', 'queued'].includes(state)) {
          expect(pendingOutcome(pending, 'k', asked, end)).toBe(pending);
          expect(pendingQueued(pending, 'k', asked)).toBe(pending);
        }
      }),
    );
  });

  // The same, when the credited reply's outcome turns out unknown only later.
  it('a reply credited while it was sending keeps its warning when its outcome is unknown', () => {
    fc.assert(
      fc.property(fc.integer({ min: 1, max: 5 }), fc.nat(5), fc.nat(4), (n, users, at0) => {
        const pending = Array.from({ length: n }, (_, i): PendingReply => ({ key: `${i}`, text: `${i}`, state: 'sending', attempt: i }));
        const i = at0 % n;
        const after = pendingOutcome(pendingAppend(pending, users), `${i}`, i, FAILURES.unknown);
        expect(after.find((p) => p.key === `${i}`)?.state).toBe('unknown');
      }),
    );
  });
});
