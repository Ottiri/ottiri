import { chatReducer, chatRows, collapsed, COLLAPSE_LINES, displayText, initialChat, personMessage, senderA11y, senderLabel, wantsMore, withoutSenderLine, type ChatRow } from '../ui/chat';
import type { AgentNow } from '../ui/steps';
import type { ChatEntry } from '../ring/types';
import { strings } from '../strings';
import { BEE, agent, call, entry, fromAgent, result, step, uncertain, user } from '../../test/chat';

const over: AgentNow = { works: false, asks: false, cwd: '/w' };

describe('agent messages', () => {
  it('hide the sender line only when `from` is set', () => {
    const rows = chatRows([fromAgent('please review', 'f'), uncertain('maybe', 'u'), user('[ottiri] typed by me', 'p')], over);
    expect(rows[2]).toEqual({ kind: 'user', key: 'f', text: 'please review', truncated: false, from: BEE });
    expect(rows[1]).toMatchObject({ kind: 'user', key: 'u' });
    expect(rows[1]).not.toHaveProperty('from');
    expect((rows[1] as { text: string }).text).toContain('[ottiri] Message from');
    expect(rows[0]).toEqual({ kind: 'user', key: 'p', text: '[ottiri] typed by me', truncated: false });
    expect(withoutSenderLine('  head:\nbody\nmore')).toBe('body\nmore');
    expect(withoutSenderLine('only the line')).toBe('');
  });

  it('say who sent them', () => {
    const name = (id: string) => (id === 'claude' ? 'Claude Code' : id);
    expect(senderLabel(BEE, name)).toBe(strings.chat.agentMessage.label('Bee', 'Claude Code', 'laptop'));
    expect(senderA11y(BEE, name)).toBe(strings.chat.agentMessage.a11y('Bee', 'Claude Code', 'laptop'));
    expect(senderLabel({ kind: 'user', hostName: 'laptop' }, name)).toBe(strings.chat.agentMessage.user('laptop'));
    expect(senderLabel({ kind: 'other-agent' }, name)).toBe(strings.chat.agentMessage.hidden);
  });

  it('a message left in the input box is noted until a later event for it or a dismissal', () => {
    let m = chatReducer(initialChat, { kind: 'agent-send', reply: 'r1', from: BEE, leftInInput: true });
    expect(m.leftInInput).toEqual({ reply: 'r1', from: BEE });
    expect(chatReducer(m, { kind: 'agent-send', reply: 'r2', from: BEE, leftInInput: false }).leftInInput).toEqual({ reply: 'r1', from: BEE });
    expect(chatReducer(m, { kind: 'agent-send', reply: 'r1', from: BEE, leftInInput: false }).leftInInput).toBeNull();
    m = chatReducer(m, { kind: 'dismiss-left-in-input' });
    expect(m.leftInInput).toBeNull();
  });
});

describe('chatRows', () => {
  const steps = (r: ChatRow) => (r.kind === 'steps' ? r.steps : []);

  it('merges results into their calls, newest first', () => {
    const rows = chatRows(
      [user('go', 'u'), call('c1', 'Bash', 'npm test', 'k1', '{"command":"npm test"}'), agent('ok', 'a'), result('c1', '3 passed', false, 'r1')],
      over,
    );
    expect(rows.map((r) => r.key)).toEqual(['a', 'k1', 'u']);
    expect(steps(rows[1])).toMatchObject([{ name: 'Bash', summary: 'npm test', output: '3 passed', stand: 'done' }]);
  });

  it('a turn the person ended is a line of its own, not a message of theirs', () => {
    const notes = ['[Request interrupted by user]', '[Request interrupted by user for tool use]'];
    expect(chatRows(notes.map((t) => user(t, t)), over).map((r) => r.kind)).toEqual(['stopped', 'stopped']);
    expect(chatRows([user('why [Request interrupted by user]?', 'q')], over)[0].kind).toBe('user');
    expect(personMessage(user(notes[0]).item)).toBe(false);
  });

  it('a result without its call stands alone, unless the call is on an older page; errors carry over', () => {
    const entries = [result('gone', 'boom', true, 'r'), call('c2', 'Read', 'a.rs', 'k'), result('c2', 'no file', true, 'r2')];
    expect(steps(chatRows(entries, over)[0])).toMatchObject([
      { key: 'r', output: 'boom', stand: 'failed' },
      { key: 'k', output: 'no file', stand: 'failed' },
    ]);
    expect(steps(chatRows(entries, over, true)[0]).map((s) => s.key)).toEqual(['k']);
  });

  it('a call without a result runs only while the agent works, and waits while it asks', () => {
    const entries = [step('1', 'run', 'sleep 9'), step('2', 'run', 'ls')];
    const stands = (now: Partial<AgentNow>, more: ChatEntry[] = []) =>
      steps(chatRows([...entries, ...more], { ...over, ...now })[0]).map((s) => s.stand);
    expect(stands({ works: true })).toEqual(['running', 'running']);
    expect(stands({ asks: true })).toEqual(['wants', 'wants']);
    expect(stands({ asks: true }, [result('1', 'done', false)])).toEqual(['done', 'asks']);
    expect(stands({})).toEqual(['done', 'done']);
    expect(stands({ works: true }, [result('1', 'done', false)])).toEqual(['done', 'running']);
  });

  it('a failed command is the step that ran it, and no is no failure', () => {
    const failed = (command: string) => entry({ kind: 'command-failed', command });
    const of = (command: string) =>
      steps(chatRows([step('1', 'run', 'npm test'), step('2', 'run', 'ls'), step('3', 'wait', ''), failed(command)], over)[0]).map((s) => s.stand);
    expect(of('npm test')).toEqual(['failed', 'done', 'done']);
    expect(of('something else')).toEqual(['done', 'failed', 'done']);
    const no = entry({ kind: 'tool-result', call: '1', text: 'x', error: true, truncated: false, declined: true });
    expect(steps(chatRows([step('1', 'run', 'x'), no], over)[0])[0].stand).toBe('stopped');
    expect(chatRows([failed('x')], over)).toEqual([]);
  });

  it('the last text of a turn is its answer', () => {
    const entries = [user('go', '1'), agent('I look', '2'), step('3', 'read', 'a'), agent(' ', '3b'), step('3c', 'read', 'b'), agent('Found', '4'), user('more', '5'), agent('Done', '6')];
    const answers = (now: AgentNow) => chatRows(entries, now).flatMap((r) => (r.kind === 'agent' ? [[r.key, r.answer]] : []));
    expect(answers(over)).toEqual([['6', 'latest'], ['4', 'earlier'], ['2', undefined]]);
    expect(answers({ ...over, works: true })[0]).toEqual(['6', undefined]);
    // An empty text does not part the steps.
    expect(steps(chatRows(entries, over)[3])).toHaveLength(2);
  });

  it('asks for more while what is loaded is only a few lines, or nothing of the person', () => {
    const many = Array.from({ length: 50 }, (_, n) => step(`s${n}`, 'run', 'x'));
    const model = (entries: ChatEntry[]) => ({ ...initialChat, entries });
    const wants = (entries: ChatEntry[]) => wantsMore(model(entries), chatRows(entries, over));
    expect(wants(many)).toBe(true);
    const texts = Array.from({ length: 20 }, (_, n) => agent('x', `a${n}`));
    expect(wants(texts)).toBe(true);
    expect(wants([user('go'), ...texts])).toBe(false);
    expect(wants(Array.from({ length: 600 }, (_, n) => step(`s${n}`, 'run', 'x')))).toBe(false);
  });
});

describe('text helpers', () => {
  it('shows the image placeholder in words', () => {
    expect(displayText('look\n[image]')).toBe(`look\n[${strings.chat.image}]`);
  });

  it('collapses long messages', () => {
    expect(collapsed('short')).toBeNull();
    const long = Array.from({ length: COLLAPSE_LINES + 5 }, (_, i) => `line ${i}`).join('\n');
    expect(collapsed(long)?.split('\n')).toHaveLength(COLLAPSE_LINES);
    expect(collapsed('x'.repeat(10_000))?.length).toBe(4000);
  });
});
