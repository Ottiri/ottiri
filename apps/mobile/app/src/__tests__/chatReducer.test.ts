import { canLoadOlder, chatReducer, initialChat, type ChatModel } from '../ui/chat';
import { agent, user } from '../../test/chat';

const ids = (m: ChatModel) => m.entries.map((e) => e.id);

describe('chatReducer', () => {
  it('reset replaces, append adds after, older adds before', () => {
    let m = chatReducer(initialChat, { kind: 'reset', session: 's', entries: [user('a', 'a'), agent('b', 'b')], hasOlder: true });
    expect(ids(m)).toEqual(['a', 'b']);
    expect(m.loaded).toBe(true);
    expect(m.session).toBe('s');
    m = chatReducer(m, { kind: 'append', entries: [user('c', 'c')] });
    expect(ids(m)).toEqual(['a', 'b', 'c']);
    m = chatReducer(m, { kind: 'request-older' });
    expect(m.loadingOlder).toBe(true);
    m = chatReducer(m, { kind: 'older', entries: [user('y', 'y'), user('z', 'z')], hasOlder: false });
    expect(ids(m)).toEqual(['y', 'z', 'a', 'b', 'c']);
    expect(m.hasOlder).toBe(false);
    expect(m.loadingOlder).toBe(false);
    m = chatReducer(m, { kind: 'reset', entries: [user('n', 'n')], hasOlder: false });
    expect(ids(m)).toEqual(['n']);
    expect(m.session).toBeUndefined();
  });

  it('ignores duplicate ids', () => {
    let m = chatReducer(initialChat, { kind: 'reset', entries: [user('a', 'a'), user('a', 'a')], hasOlder: true });
    expect(ids(m)).toEqual(['a']);
    const same = chatReducer(m, { kind: 'append', entries: [user('a', 'a')] });
    expect(same).toBe(m);
    m = chatReducer(m, { kind: 'older', entries: [user('a', 'a'), user('o', 'o')], hasOlder: true });
    expect(ids(m)).toEqual(['o', 'a']);
  });

  it('tracks the state; a session ending drops a pending older page', () => {
    let m = chatReducer(initialChat, { kind: 'state', state: { kind: 'live' } });
    m = chatReducer(m, { kind: 'reset', entries: [user('a', 'a')], hasOlder: true });
    expect(canLoadOlder(m)).toBe(true);
    m = chatReducer(m, { kind: 'request-older' });
    expect(canLoadOlder(m)).toBe(false);
    m = chatReducer(m, { kind: 'state', state: { kind: 'connecting' } });
    expect(m.loadingOlder).toBe(false);
    expect(canLoadOlder(m)).toBe(false);
    expect(ids(m)).toEqual(['a']);
    m = chatReducer(m, { kind: 'state', state: { kind: 'gone' } });
    expect(m.state).toEqual({ kind: 'gone' });
  });

  it('older-failed stops automatic asking; a retry or a page clears it', () => {
    let m = chatReducer(initialChat, { kind: 'state', state: { kind: 'live' } });
    m = chatReducer(m, { kind: 'reset', entries: [], hasOlder: true });
    m = chatReducer(m, { kind: 'request-older' });
    m = chatReducer(m, { kind: 'older-failed' });
    expect(m.loadingOlder).toBe(false);
    expect(m.olderFailed).toBe(true);
    expect(canLoadOlder(m)).toBe(false);
    expect(canLoadOlder(m, true)).toBe(true);
    m = chatReducer(m, { kind: 'request-older' });
    expect(m.olderFailed).toBe(false);
    m = chatReducer(m, { kind: 'older-failed' });
    m = chatReducer(m, { kind: 'reset', entries: [], hasOlder: true });
    expect(canLoadOlder(m)).toBe(true);
  });
});
