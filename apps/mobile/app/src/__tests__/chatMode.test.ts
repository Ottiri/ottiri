import { chatMode } from '../ui/chat';
import { supportsTerminalView } from '../terminal/caps';
import { featuresWithout, host, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const };
const ready = { kind: 'ready' as const };

describe('chatMode', () => {
  it('follows features.chatView', () => {
    expect(chatMode(host('h', online, ready, []), terminal('t'))).toBe('chat');
    const old = host('h', online, ready, [], { features: featuresWithout('chatView') });
    expect(chatMode(old, terminal('t'))).toBe('fallback-daemon');
    // Capabilities are never read directly: only the features count.
    const listed = host('h', online, ready, [], {
      daemon: { version: '1', protocol: 1, capabilities: ['session.stream'] },
      features: featuresWithout('chatView'),
    });
    expect(chatMode(listed, terminal('t'))).toBe('fallback-daemon');
  });

  it('what the Host says has one, and Pi asks for a newer Host', () => {
    const h = host('h', online, ready, []);
    expect(chatMode(h, terminal('t', { agent: 'codex' }))).toBe('chat');
    expect(chatMode(h, terminal('t', { agent: 'pi' }))).toBe('chat');
    const old = host('h', online, ready, [], { features: featuresWithout('pi') });
    expect(chatMode(old, terminal('t', { agent: 'pi', talks: false }))).toBe('fallback-daemon');
    // One this app never heard of, which its computer reads.
    expect(chatMode(h, terminal('t', { agent: 'heron', talks: true }))).toBe('chat');
    expect(chatMode(h, terminal('t', { agent: 'cursor' }))).toBe('fallback-agent');
    expect(chatMode(h, terminal('t', { agent: undefined }))).toBe('fallback-agent');
  });

  it('tries while the Host has not said what it supports', () => {
    const unknown = host('h', { kind: 'unknown' }, { kind: 'offline' }, [], { features: undefined });
    expect(chatMode(unknown, terminal('t'))).toBe('chat');
    expect(chatMode(undefined, terminal('t'))).toBe('chat');
  });
});

describe('supportsTerminalView', () => {
  it('follows features.terminalView, and tries while unknown', () => {
    expect(supportsTerminalView(host('h', online, ready, []))).toBe(true);
    expect(supportsTerminalView(host('h', online, ready, [], { features: featuresWithout('terminalView') }))).toBe(false);
    expect(supportsTerminalView(host('h', online, { kind: 'opening' }, [], { features: undefined }))).toBe(true);
    expect(supportsTerminalView(undefined)).toBe(true);
  });
});
