import { entry, result, step } from '../../test/chat';
import { strings } from '../strings';
import type { AgentNow, Step } from '../ui/steps';
import { allKey, foldKey, fromHere, goOn, groupOf, lasted, shortPath, stepCause, stepCounts, stepDetail, stepOf, stepWords, withResult } from '../ui/steps';

const now: AgentNow = { works: false, asks: false, cwd: '/w' };
const of = (e: Parameters<typeof stepOf>[0], out?: string, error = false) => {
  const s = stepOf(e) as Step;
  return out === undefined ? s : withResult(s, result(undefined, out, error));
};
const line = (s: Step) => Object.values(stepWords(s, '/w')).filter(Boolean).join('|');

describe('steps', () => {
  it('say what was done, and what is to be done', () => {
    expect(line(of(step('1', 'edit', '/w/src/a.rs, /w/b.rs')))).toBe('Edited|src/a.rs, b.rs');
    expect(line(of(step('1', 'run', 'cd /w && npm\n test'), 'ok'))).toBe('Ran|npm test');
    expect(line(of(step('1', 'run', 'npm test'), 'no', true))).toBe('npm test');
    expect(line(of(step('1', 'read', 'gone.txt'), 'no', true))).toBe('Read|gone.txt');
    expect(line(goOn([of(step('1', 'run', 'rm x'))], { ...now, asks: true })[0])).toBe('Wants to run|rm x');
    // An older Host says only the tool.
    expect(line(of(entry({ kind: 'tool-call', name: 'Bash', summary: 'npm test', truncated: false })))).toBe('Bash|npm test');
    expect(line(stepOf(result('gone', 'first\nsecond')) as Step)).toBe('Result|first');
  });

  it('name paths and commands from the folder of the session', () => {
    expect(shortPath('/w/src/a.rs', '/w/')).toBe('src/a.rs');
    expect(shortPath('/wide/a.rs', '/w')).toBe('/wide/a.rs');
    expect(shortPath('/home/me/other/src/a.rs', '/w')).toBe('…/other/src/a.rs');
    expect(shortPath('C:\\w\\src\\a.rs', 'C:\\w')).toBe('src\\a.rs');
    expect(shortPath('src/deep/er/than/that.rs', '/w')).toBe('src/deep/er/than/that.rs');
    expect(fromHere('cd "/w/" && ls', '/w')).toBe('ls');
    expect(fromHere('cd /x && ls', '/w')).toBe('cd /x && ls');
    expect(fromHere('cd /w && ls', '')).toBe('cd /w && ls');
  });

  it('are counted in the order of what matters', () => {
    const some = [step('1', 'read', 'a'), step('2', 'edit', 'a'), step('3', 'edit', 'b'), step('4', 'web-search', 'x'), step('5', 'wait', '')];
    expect(stepCounts(some.map((e) => of(e)))).toBe('2 edits · 1 file read · 1 web page · 1 other');
    expect(stepCounts([of(entry({ kind: 'tool-call', name: 'Bash', summary: '', truncated: false }))])).toBe('');
  });

  it('fold from three on, and what failed or runs stays', () => {
    const open = new Set<string>();
    const isOpen = (id: string) => open.has(id) || undefined;
    const keys = (steps: Step[]) => groupOf(steps, isOpen).shown.map((s) => s.key);
    const fail = (id: string) => of(step(id, 'run', id), 'Error: x', true);
    const two = [of(step('1', 'run', 'a'), 'ok'), fail('2')];
    expect(groupOf(two, isOpen).head).toBeNull();
    const all = goOn([...two, fail('3'), fail('4'), of(step('5', 'run', 'b'), 'ok'), of(step('6', 'run', 'c'))], { ...now, works: true });
    expect(groupOf(all, isOpen).head).toMatchObject({ done: 5, open: false });
    expect(keys(all)).toEqual(['3', '4', '6']);
    // One that is in view anyway opens nothing else.
    open.add('4');
    expect(keys(all)).toHaveLength(3);
    open.add('1');
    expect(keys(all)).toHaveLength(6);
    open.clear();
    open.add(foldKey('5'));
    expect(keys(all)).toHaveLength(6);
    // Open by the setting, until somebody closes it: a step that comes later changes nothing.
    expect(groupOf(all, () => undefined, true).head?.open).toBe(true);
    expect(groupOf(all, (id) => (id === foldKey('1') ? false : undefined), true).head?.open).toBe(false);
  });

  it('show the start of a result, the end of a failure, and all of it when asked', () => {
    const text = Array.from({ length: 30 }, (_, n) => `line ${n}`).join('\n');
    const lines = (s: Step, whole = false) => stepDetail(s, '/w', whole).result;
    expect(lines(of(step('1', 'run', 'x'), text))).toMatchObject({ total: 30 });
    expect(lines(of(step('1', 'run', 'x'), text))?.lines.at(-1)).toBe('line 11');
    expect(lines(of(step('1', 'run', 'x'), text, true))?.lines[0]).toBe('line 18');
    expect(lines(of(step('1', 'run', 'x'), text), true)?.lines).toHaveLength(30);
    expect(lines(of(step('1', 'run', 'x'), 'a\nb'))).toEqual({ lines: ['a', 'b'], total: null });
    expect(stepCause(of(step('1', 'run', 'x'), 'start\nTypeError: no\n  at x', true))).toBe('TypeError: no');
    expect(stepCause(of(step('1', 'run', 'x'), 'one\ntwo\n---', true))).toBe('two');
    expect(allKey('1')).not.toBe(foldKey('1'));
  });

  it('show a change instead of the note that it was made', () => {
    const s = of(step('1', 'edit', '/w/a.rs', { added: 1, removed: 1 }, '-old\n+new'), 'The file was updated');
    expect(stepDetail(s, '/w', false)).toMatchObject({ paths: '/w/a.rs', change: { lines: ['-old', '+new'] } });
    expect(stepDetail(s, '/w', false).result).toBeUndefined();
    expect(stepDetail(of(step('1', 'edit', 'a.rs', { added: 1 }, '+x'), 'no', true), '/w', false)).toMatchObject({ result: { lines: ['no'] } });
    expect(stepDetail(of(step('1', 'run', 'x'), ''), '/w', false).note).toBe(strings.chat.steps.noOutput);
    const long = `{"command":"echo one\\necho two"}`;
    expect(stepDetail(of(step('1', 'run', 'echo one', {}, long)), '/w', false).command).toBe('echo one\necho two');
  });

  it('say how long one runs', () => {
    expect([7_000, 760_000, 3_723_000, -5].map(lasted)).toEqual(['0:07', '12:40', '1:02:03', '0:00']);
  });
});
