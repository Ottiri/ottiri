import { chatReducer, chatRows, collapsed, COLLAPSE_LINES, displayText, initialChat, personMessage, senderA11y, senderLabel, withoutSenderLine } from '../ui/chat';
import { strings } from '../strings';
import { BEE, agent, call, fromAgent, result, uncertain, user } from '../../test/chat';

describe('agent messages', () => {
  it('hide the sender line only when `from` is set', () => {
    const rows = chatRows([fromAgent('please review', 'f'), uncertain('maybe', 'u'), user('[ottiri] typed by me', 'p')], false);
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
  it('merges results into their calls, newest first', () => {
    const rows = chatRows(
      [user('go', 'u'), call('c1', 'Bash', 'npm test', 'k1', '{"command":"npm test"}'), agent('ok', 'a'), result('c1', '3 passed', false, 'r1')],
      false,
    );
    expect(rows.map((r) => r.key)).toEqual(['a', 'k1', 'u']);
    const tool = rows[1];
    expect(tool).toMatchObject({ kind: 'tool', name: 'Bash', summary: 'npm test', output: '3 passed', error: false, running: false });
  });

  it('a turn the person ended is a line of its own, not a message of theirs', () => {
    const notes = ['[Request interrupted by user]', '[Request interrupted by user for tool use]'];
    expect(chatRows(notes.map((t) => user(t, t)), false).map((r) => r.kind)).toEqual(['stopped', 'stopped']);
    expect(chatRows([user('why [Request interrupted by user]?', 'q')], false)[0].kind).toBe('user');
    expect(personMessage(user(notes[0]).item)).toBe(false);
  });

  it('an orphan result stands alone; errors carry over', () => {
    const rows = chatRows([result('gone', 'boom', true, 'r'), call('c2', 'Read', 'a.rs', 'k'), result('c2', 'no file', true, 'r2')], false);
    expect(rows.map((r) => r.key)).toEqual(['k', 'r']);
    expect(rows[0]).toMatchObject({ error: true, output: 'no file' });
    expect(rows[1]).toMatchObject({ kind: 'tool', name: '', output: 'boom', error: true });
  });

  it('a call without a result runs only while the agent works', () => {
    const entries = [call('c', 'Bash', 'sleep 9', 'k')];
    expect(chatRows(entries, true)[0]).toMatchObject({ running: true });
    expect(chatRows(entries, false)[0]).toMatchObject({ running: false });
    expect(chatRows([...entries, result('c', 'done', false, 'r')], true)[0]).toMatchObject({ running: false });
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
