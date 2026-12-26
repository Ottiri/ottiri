import { FakeRingClient } from '../ring/fake';

const mockDeleted: string[] = [];
jest.mock('../photo/files', () => ({ deletePhotoFile: (uri: string) => mockDeleted.push(uri) }));
import {
  cancelReply,
  clearReplies,
  editReply,
  getReplies,
  noteChat,
  noteWorking,
  retryReply,
  sendDraft,
  setDraft,
  setDraftPhoto,
  type ReplyTarget,
} from '../ui/replyStore';
import { fromAgent, uncertain, user } from '../../test/chat';

const settle = () => new Promise((r) => setTimeout(r, 0));
const replies = (fake: FakeRingClient) => fake.calls.filter((c) => c.startsWith('reply:'));
const states = () => getReplies('h', 't').pending.map((p) => `${p.key}:${p.state}`);

function setup() {
  const fake = new FakeRingClient();
  const target: ReplyTarget = { client: fake, hostKey: 'h', terminalId: 't', sessionEpoch: 3 };
  return { fake, target };
}

describe('the reply store', () => {
  beforeEach(() => {
    clearReplies();
    mockDeleted.length = 0;
  });

  it('two presses of Send before a render send once', async () => {
    const { fake, target } = setup();
    setDraft('h', 't', 'once');
    expect(sendDraft(target)).toBe(true);
    expect(sendDraft(target)).toBe(false);
    await settle();
    expect(replies(fake)).toEqual(['reply:h:t:once:3']);
    expect(getReplies('h', 't').draft).toBe('');
  });

  it('two presses of Try again send once; a reply on its way is not retried', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = { failure: { kind: 'host-offline' } };
    setDraft('h', 't', 'again');
    sendDraft(target);
    await settle();
    const key = getReplies('h', 't').pending[0].key;
    fake.sendReplyResult = 'hold';
    expect(retryReply(target, key)).toBe(true);
    expect(retryReply(target, key)).toBe(false);
    expect(replies(fake)).toHaveLength(2);
    // The restored draft went with the retry.
    expect(getReplies('h', 't').draft).toBe('');
    fake.releaseReply();
    await settle();
    expect(states()).toEqual([`${key}:sent`]);
  });

  it.each([
    ['ok' as const, 'sent'],
    [{ failure: { kind: 'indeterminate' as const, reason: 'ended' } }, 'unknown'],
  ])('a restored draft sent from the box is its reply\'s retry (then %s): the old Retry is gone', async (then, state) => {
    const { fake, target } = setup();
    fake.sendReplyResult = { failure: { kind: 'reply-refused', reason: 'not-ready', returned: true } };
    setDraft('h', 't', 'hello');
    sendDraft(target);
    await settle();
    const key = getReplies('h', 't').pending[0].key;
    expect(getReplies('h', 't')).toMatchObject({ draft: 'hello', draftOf: key });
    expect(getReplies('h', 't').notice).toEqual({
      failure: { kind: 'reply-refused', reason: 'not-ready', returned: true },
      toTerminal: true,
      key,
    });
    fake.sendReplyResult = then;
    expect(sendDraft(target)).toBe(true);
    await settle();
    expect(states()).toEqual([`${key}:${state}`]);
    expect(getReplies('h', 't').notice).toBeNull();
    expect(retryReply(target, key)).toBe(false);
    await settle();
    expect(replies(fake)).toHaveLength(2);
  });

  it('an edited restored draft replaces its reply', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = { failure: { kind: 'busy' } };
    setDraft('h', 't', 'helo');
    sendDraft(target);
    await settle();
    const old = getReplies('h', 't').pending[0].key;
    setDraft('h', 't', 'hello');
    fake.sendReplyResult = 'ok';
    sendDraft(target);
    await settle();
    const ps = getReplies('h', 't').pending;
    expect(ps.map((p) => [p.text, p.state])).toEqual([['hello', 'sent']]);
    expect(ps[0].key).not.toBe(old);
    // Emptied, the box belongs to no reply any more.
    fake.sendReplyResult = { failure: { kind: 'busy' } };
    setDraft('h', 't', 'x');
    sendDraft(target);
    await settle();
    setDraft('h', 't', '');
    expect(getReplies('h', 't').draftOf).toBeUndefined();
  });

  it('Edit puts the text into the box once and removes the reply', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = { failure: { kind: 'indeterminate', reason: 'timeout' } };
    setDraft('h', 't', 'maybe');
    sendDraft(target);
    await settle();
    expect(getReplies('h', 't').draft).toBe('');
    const key = getReplies('h', 't').pending[0].key;
    editReply('h', 't', key);
    expect(getReplies('h', 't')).toMatchObject({ draft: 'maybe', pending: [] });
  });

  it('a late outcome after Forget brings nothing back', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = 'hold';
    setDraft('h', 't', 'secret');
    sendDraft(target);
    setDraft('h', 't', 'next draft');
    clearReplies();
    expect(getReplies('h', 't')).toMatchObject({ draft: '', pending: [] });
    fake.releaseReply({ failure: { kind: 'host-offline' } });
    await settle();
    expect(getReplies('h', 't')).toMatchObject({ draft: '', pending: [], notice: null });
  });

  it('the conversation\'s user messages take the replies; a repeated append counts once', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = 'hold';
    setDraft('h', 't', 'a');
    sendDraft(target);
    setDraft('h', 't', 'b');
    sendDraft(target);
    noteChat('h', 't', { kind: 'reset', session: 's', hasOlder: false, entries: [user('old', 'u0')] });
    const m = user('a', 'u1');
    noteChat('h', 't', { kind: 'append', entries: [m] });
    noteChat('h', 't', { kind: 'append', entries: [m] });
    expect(getReplies('h', 't').pending.map((p) => !!p.seen)).toEqual([true, false]);
    fake.releaseReply();
    fake.releaseReply();
    await settle();
    expect(getReplies('h', 't').pending.map((p) => [p.text, p.state])).toEqual([['b', 'sent']]);
  });

  it('a message an agent sent, or an uncertain one, never takes a reply', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = 'hold';
    setDraft('h', 't', 'a');
    sendDraft(target);
    noteChat('h', 't', { kind: 'reset', session: 's', hasOlder: false, entries: [] });
    // Appended after this reply, by order alone they would take it.
    noteChat('h', 't', { kind: 'append', entries: [fromAgent('a', 'x1'), uncertain('a', 'x2')] });
    expect(getReplies('h', 't').pending.map((p) => !!p.seen)).toEqual([false]);
    // A reset with the same text from an agent does not take it either.
    noteChat('h', 't', { kind: 'reset', session: 's', hasOlder: false, entries: [fromAgent('a', 'x1'), uncertain('a', 'x2')] });
    expect(getReplies('h', 't').pending.map((p) => !!p.seen)).toEqual([false]);
    // The person's own message does.
    noteChat('h', 't', { kind: 'append', entries: [user('a', 'u1')] });
    expect(getReplies('h', 't').pending.map((p) => !!p.seen)).toEqual([true]);
    fake.releaseReply();
    await settle();
  });

  // ---- Held by the computer -------------------------------------------

  it('each attempt has its own reply id, and its progress makes it queued', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = 'queue';
    setDraft('h', 't', 'later');
    sendDraft(target);
    const key = getReplies('h', 't').pending[0].key;
    expect(states()).toEqual([`${key}:queued`]);
    expect(getReplies('h', 't').pending[0].replyId).toBe(fake.replyIds[0]);
    // Being typed: on its way again.
    fake.progress('typing');
    expect(states()).toEqual([`${key}:sending`]);
    fake.progress('queued');
    expect(states()).toEqual([`${key}:queued`]);
    fake.releaseReply();
    await settle();
    expect(states()).toEqual([`${key}:sent`]);
    // Progress after the outcome changes nothing.
    fake.progress('queued');
    expect(states()).toEqual([`${key}:sent`]);
  });

  it('queued, then sent', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = 'queue';
    setDraft('h', 't', 'go on');
    sendDraft(target);
    expect(getReplies('h', 't').pending[0].state).toBe('queued');
    fake.releaseReply();
    await settle();
    expect(getReplies('h', 't').pending.map((p) => [p.text, p.state])).toEqual([['go on', 'sent']]);
  });

  it('a waiting reply that came back is not sent: its text refills the box, tied to it', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = 'queue';
    setDraft('h', 't', 'fix it');
    sendDraft(target);
    const key = getReplies('h', 't').pending[0].key;
    fake.releaseReply({ failure: { kind: 'reply-refused', reason: 'needs-you', returned: true } });
    await settle();
    expect(states()).toEqual([`${key}:not-sent`]);
    expect(getReplies('h', 't')).toMatchObject({ draft: 'fix it', draftOf: key, notice: null });
    // Its retry is a new attempt with a new reply id.
    fake.sendReplyResult = 'ok';
    sendDraft(target);
    await settle();
    expect(fake.replyIds).toHaveLength(2);
    expect(fake.replyIds[1]).not.toBe(fake.replyIds[0]);
    expect(states()).toEqual([`${key}:sent`]);
  });

  it('Cancel (and Edit) on a queued reply takes it back: the text goes back into an empty box', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = 'queue';
    setDraft('h', 't', 'never mind');
    sendDraft(target);
    const key = getReplies('h', 't').pending[0].key;
    expect(cancelReply(fake, 'h', 't', key)).toBe(true);
    expect(fake.calls).toContain(`reply-cancel:h:t:${fake.replyIds[0]}`);
    await settle();
    expect(getReplies('h', 't')).toMatchObject({ draft: 'never mind', pending: [], notice: null });
    // Edit does the same.
    setDraft('h', 't', '');
    setDraft('h', 't', 'second');
    sendDraft(target);
    const k2 = getReplies('h', 't').pending[0].key;
    editReply('h', 't', k2, fake);
    // Nothing changes until it was taken back.
    expect(getReplies('h', 't').pending.map((p) => p.state)).toEqual(['queued']);
    await settle();
    expect(getReplies('h', 't')).toMatchObject({ draft: 'second', pending: [] });
  });

  it('taken back while the box holds something else: it stays a not-sent reply with its photo', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = 'queue';
    const a = { uri: 'file:///a.jpg', b64: 'QQ==', width: 1, height: 1 };
    const b = { uri: 'file:///b.jpg', b64: 'Qg==', width: 1, height: 1 };
    setDraft('h', 't', 'with A');
    setDraftPhoto('h', 't', a);
    sendDraft(target);
    const key = getReplies('h', 't').pending[0].key;
    // A newer draft with photo B.
    setDraftPhoto('h', 't', b);
    setDraft('h', 't', 'newer');
    expect(cancelReply(fake, 'h', 't', key)).toBe(true);
    await settle();
    const s = getReplies('h', 't');
    // The box is as it was; the cancelled reply is a not-sent row holding A.
    expect(s).toMatchObject({ draft: 'newer', photo: b, notice: null });
    expect(s.pending.map((p) => [p.key, p.state, p.text, p.photo])).toEqual([[key, 'not-sent', 'with A', a]]);
    expect(mockDeleted).toEqual([]);
    // Try again takes it (a new attempt), the box stays.
    fake.sendReplyResult = 'ok';
    expect(retryReply(target, key)).toBe(true);
    await settle();
    expect(getReplies('h', 't')).toMatchObject({ draft: 'newer', photo: b });
    expect(fake.replyIds).toHaveLength(2);
  });

  it('"sent while it was working" only when the agent worked when it was typed', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = 'queue';
    noteWorking('h', 't', false);
    setDraft('h', 't', 'first');
    sendDraft(target);
    // Typed while idle; the agent works by the time it is sent.
    fake.progress('typing');
    noteWorking('h', 't', true);
    fake.releaseReply();
    await settle();
    expect(getReplies('h', 't').pending.map((p) => [p.state, p.whileWorking])).toEqual([['sent', false]]);
    // Typed while it worked.
    clearReplies();
    fake.sendReplyResult = 'queue';
    noteWorking('h', 't', true);
    setDraft('h', 't', 'second');
    sendDraft(target);
    fake.progress('typing', fake.replyIds[1]);
    fake.releaseReply();
    await settle();
    expect(getReplies('h', 't').pending.map((p) => p.whileWorking)).toEqual([true]);
    // Not known: plain "Sent".
    clearReplies();
    fake.sendReplyResult = 'ok';
    setDraft('h', 't', 'third');
    sendDraft(target);
    await settle();
    expect(getReplies('h', 't').pending.map((p) => [p.state, p.whileWorking])).toEqual([['sent', undefined]]);
  });

  it('a reply already being typed is not taken back', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = 'queue';
    setDraft('h', 't', 'now');
    sendDraft(target);
    const key = getReplies('h', 't').pending[0].key;
    fake.progress('typing');
    expect(cancelReply(fake, 'h', 't', key)).toBe(false);
    expect(fake.calls.some((c) => c.startsWith('reply-cancel:'))).toBe(false);
    // The core says no (it started typing meanwhile): it stays on its way.
    fake.progress('queued');
    fake.cancelReplyResult = false;
    expect(cancelReply(fake, 'h', 't', key)).toBe(true);
    await settle();
    expect(states()).toEqual([`${key}:queued`]);
  });

  it('progress from an old attempt is ignored', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = 'queue';
    setDraft('h', 't', 'x');
    sendDraft(target);
    const key = getReplies('h', 't').pending[0].key;
    const first = fake.replyIds[0];
    fake.releaseReply({ failure: { kind: 'host-offline' } });
    await settle();
    fake.sendReplyResult = 'hold';
    expect(retryReply(target, key)).toBe(true);
    expect(states()).toEqual([`${key}:sending`]);
    // The first attempt's listener reports late: the retry is still sending.
    fake.sendReplyResult = 'queue';
    fake.progress('queued', first);
    expect(states()).toEqual([`${key}:sending`]);
  });

  it('clearReplies drops later progress', async () => {
    const { fake, target } = setup();
    fake.sendReplyResult = 'hold';
    setDraft('h', 't', 'secret');
    sendDraft(target);
    clearReplies();
    fake.progress('queued');
    expect(getReplies('h', 't').pending).toEqual([]);
    fake.releaseReply();
    await settle();
    expect(getReplies('h', 't').pending).toEqual([]);
  });
});
