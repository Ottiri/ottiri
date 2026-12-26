import type { ProjectChoice } from '../ring/types';
import { strings } from '../strings';
import {
  startHint,
  FIRST_MESSAGE_MAX_BYTES,
  LoadFence,
  defaultAgent,
  defaultHost,
  filterProjects,
  selectableHosts,
  startError,
  utf8Length,
  validMessage,
} from '../ui/newChat';
import { featuresWithout, host, snap } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const able = {};
const old = { features: featuresWithout('newChat') };

const project = (name: string, agents: string[], lastActive = ''): ProjectChoice => ({
  path: `/home/dev/${name}`,
  name,
  lastActive,
  agents,
});

describe('new chat logic', () => {
  it('Hosts that are not Ready or lack the capability are disabled with a reason', () => {
    const s = snap([
      host('one', online, ready, [], able),
      host('old', online, ready, [], old),
      host('away', { kind: 'closed', reason: 'quit' }, { kind: 'offline' }, [], able),
      host('opening', online, { kind: 'opening' }, [], able),
    ]);
    const c = selectableHosts(s);
    expect(c.map((x) => [x.host.member.name, x.enabled, x.reason])).toEqual([
      ['one', true, null],
      ['old', false, strings.newChat.hostUnsupported('old')],
      ['away', false, strings.host.closed],
      ['opening', false, strings.host.connecting],
    ]);
  });

  it('defaults to the last used Host, else the first selectable one', () => {
    const c = selectableHosts(
      snap([
        host('old', online, ready, [], { features: undefined }),
        host('one', online, ready, [], able),
        host('two', online, ready, [], able),
      ]),
    );
    expect(defaultHost(c, 'key-two')).toBe('key-two');
    expect(defaultHost(c, undefined)).toBe('key-one');
    // The last one is not selectable now.
    expect(defaultHost(c, 'key-old')).toBe('key-one');
    expect(defaultHost(c, 'key-gone')).toBe('key-one');
    expect(defaultHost(selectableHosts(snap([host('old', online, ready, [], old)])), 'key-old')).toBeUndefined();
  });

  it('the default agent is the one that used the Project last', () => {
    expect(defaultAgent(project('api', ['codex', 'claude']))).toBe('codex');
    expect(defaultAgent(project('web', ['claude']))).toBe('claude');
    expect(defaultAgent(project('x', []))).toBe('claude');
    expect(defaultAgent(undefined)).toBe('claude');
  });

  it('a first message must not be blank or over 16 KiB (UTF-8)', () => {
    expect(validMessage('')).toBe('empty');
    expect(validMessage(' \n\t')).toBe('empty');
    expect(validMessage('hello')).toBeNull();
    expect(validMessage('x'.repeat(FIRST_MESSAGE_MAX_BYTES))).toBeNull();
    expect(validMessage('x'.repeat(FIRST_MESSAGE_MAX_BYTES + 1))).toBe('too-long');
    // 3 bytes each.
    expect(utf8Length('€')).toBe(3);
    expect(utf8Length('😀')).toBe(4);
    expect(validMessage('€'.repeat(FIRST_MESSAGE_MAX_BYTES / 2))).toBe('too-long');
  });

  it('maps start failures', () => {
    const daemon = (message: string, forbidden = false, indeterminate = false) =>
      ({ kind: 'daemon', message, forbidden, indeterminate }) as const;
    expect(startError(daemon('forbidden for mobile: x', true), 'box')).toBe(strings.newChat.error.unknownProject);
    expect(startError(daemon('open-indeterminate: x', false, true), 'box')).toBe(strings.newChat.error.indeterminate);
    expect(startError({ kind: 'indeterminate', reason: 'timeout' }, 'box')).toBe(strings.newChat.error.indeterminate);
    expect(startError({ kind: 'indeterminate', reason: 'ended' }, 'box')).toBe(strings.newChat.error.indeterminate);
    expect(startError({ kind: 'host-offline' }, 'box')).toBe(strings.newChat.error.offline('box'));
    expect(startError({ kind: 'network', message: 'timeout' }, 'box')).toBe(strings.newChat.error.timeout);
    expect(startError({ kind: 'unsupported', capability: 'term.first-message' }, 'box')).toBe(
      strings.newChat.hostUnsupported('box'),
    );
    expect(startError(daemon('a first message needs a new chat'), 'box')).toBe(
      strings.newChat.error.generic('a first message needs a new chat'),
    );
  });

  it('filters Projects by name or path', () => {
    const list = [project('web', []), project('api', []), { ...project('docs', []), path: '/srv/Manuals' }];
    expect(filterProjects(list, '').map((p) => p.name)).toEqual(['web', 'api', 'docs']);
    expect(filterProjects(list, 'AP').map((p) => p.name)).toEqual(['api']);
    expect(filterProjects(list, 'manuals').map((p) => p.name)).toEqual(['docs']);
    expect(filterProjects(list, 'zzz')).toEqual([]);
  });

  it('only the newest Project load of the current Host is applied', () => {
    const f = new LoadFence();
    const a = f.begin('A');
    const b = f.begin('B');
    expect(f.accepts(a, 'A')).toBe(false);
    expect(f.accepts(b, 'B')).toBe(true);
    expect(f.accepts(b, 'A')).toBe(false);
    const b2 = f.begin('B');
    expect(f.accepts(b, 'B')).toBe(false);
    expect(f.accepts(b2, 'B')).toBe(true);
    f.end();
    expect(f.accepts(b2, 'B')).toBe(false);
  });
});

describe('startHint', () => {
  const base = { hostEnabled: true, hasProject: true, message: null, starting: false, unknownStart: false } as const;
  it('names the first missing step', () => {
    expect(startHint({ ...base, hostEnabled: false, hasProject: false, message: 'empty' })).toBe(strings.newChat.needHost);
    expect(startHint({ ...base, hasProject: false, message: 'empty' })).toBe(strings.newChat.needProject);
    expect(startHint({ ...base, message: 'empty' })).toBe(strings.newChat.needMessage);
    expect(startHint(base)).toBeNull();
  });
  it('stays quiet where another line already says why', () => {
    expect(startHint({ ...base, message: 'too-long' })).toBeNull();
    expect(startHint({ ...base, hasProject: false, starting: true })).toBeNull();
    expect(startHint({ ...base, hasProject: false, unknownStart: true })).toBeNull();
  });
});
