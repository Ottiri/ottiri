// What an agent did between two of its texts, as the Chat View shows it: one card, which three
// steps and more fold into one line of. What failed and what runs stays in view.
// The desktop has the same rules (apps/desktop/app/src/steps.rs).
import { strings } from '../strings';
import type { ChatEntry, ChatStep, StepKind } from '../ring/types';

/** Fewer steps need no line above them. */
const FOLDS = 3;
/** Failures, and steps that run, that a folded group shows. */
const FAILURES = 2;
const RUNNING = 3;
/** Lines of a result, and of a change, before "Show all". A few more are not hidden. */
const RESULT = 12;
const CHANGE = 40;
const MORE = 3;
/** A longer command is shown again below its line. */
const COMMAND = 40;
/** The parts of a path outside the session's folder that are shown. */
const PARTS = 3;

/** What the agent is at. */
export interface AgentNow {
  works: boolean;
  /** It waits for a decision of the person. */
  asks: boolean;
  cwd: string;
}

/** `asks`: what the person is asked about. `wants`: what comes after that. */
export type Stand = 'done' | 'failed' | 'stopped' | 'running' | 'asks' | 'wants';

export interface Step {
  /** The entry's id: of the call, or of a result whose call is not here. */
  key: string;
  /** No call: only a result. */
  name?: string;
  summary: string;
  /** What it does, in the words of the Host. An older Host does not say. */
  told?: ChatStep;
  input?: string;
  inputTruncated: boolean;
  output?: string;
  outputTruncated: boolean;
  stand: Stand;
  atMs?: number;
}

export function stepOf(e: ChatEntry): Step | null {
  const i = e.item;
  const base = { key: e.id, inputTruncated: false, outputTruncated: false, stand: 'done' as const, atMs: e.atMs };
  if (i.kind === 'tool-call') {
    return { ...base, name: i.name, summary: i.summary, told: i.step, input: i.input, inputTruncated: i.truncated };
  }
  return i.kind === 'tool-result' ? withResult({ ...base, summary: '' }, e) : null;
}

export function withResult(s: Step, e: ChatEntry): Step {
  const i = e.item;
  if (i.kind !== 'tool-result') {
    return s;
  }
  const stand = i.declined ? 'stopped' : i.error ? 'failed' : s.stand;
  return { ...s, output: i.text.replace(/^\n+|\n+$/g, ''), outputTruncated: i.truncated, stand };
}

/** The command that a call runs, when its input says one. */
function commandOf(input: string | undefined): string | null {
  const v = fields(input);
  const c = v?.command ?? v?.cmd;
  if (Array.isArray(c)) {
    return c.filter((w) => typeof w === 'string').join(' ');
  }
  return typeof c === 'string' ? c : null;
}

function fields(input: string | undefined): Record<string, unknown> | null {
  if (!input?.trimStart().startsWith('{')) {
    return null;
  }
  try {
    const v: unknown = JSON.parse(input);
    return typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
  } catch {
    return null; // Cut off, or only looks like JSON.
  }
}

/** Whether this is the call that ran `command`, which is one line. */
export function ran(s: Step, command: string): boolean {
  return (
    !!s.told?.target.includes(command) ||
    !!commandOf(s.input)?.split(/\s+/).filter(Boolean).join(' ').includes(command)
  );
}

const live = (s: Step) => s.stand === 'running' || s.stand === 'asks' || s.stand === 'wants';

/** The last steps of the conversation: which of them go on. */
export function goOn(steps: Step[], now: AgentNow): Step[] {
  if (!now.works && !now.asks) {
    return steps;
  }
  const open = (s: Step) => s.name !== undefined && s.output === undefined && s.stand === 'done';
  // Of several, one can run already and another be the one that is asked about.
  const only = steps.filter(open).length === 1;
  const stand: Stand = !now.asks ? 'running' : only ? 'asks' : 'wants';
  return steps.map((s) => (open(s) ? { ...s, stand } : s));
}

/** A path as people name it: from the session's folder, or its last parts. */
export function shortPath(path: string, cwd: string): string {
  const dir = cwd.replace(/[/\\]+$/, '');
  if (dir !== '' && path.startsWith(dir) && /^[/\\]./.test(path.slice(dir.length))) {
    return path.slice(dir.length + 1);
  }
  if (!/^([/~…]|.:\\)/.test(path)) {
    return path;
  }
  const cuts = [...path.matchAll(/[/\\]/g)].map((m) => m.index);
  const at = cuts[cuts.length - PARTS];
  return at === undefined || at === 0 || path.slice(0, at) === '…' ? path : `…${path.slice(at)}`;
}

/** Agents often go to the folder where they already are. */
export function fromHere(command: string, cwd: string): string {
  const m = /^cd (.*?) && ([\s\S]*)$/.exec(command);
  const to = m?.[1].trim().replace(/^["']+|["']+$/g, '').replace(/\/+$/, '');
  return m && cwd !== '' && to === cwd.replace(/\/+$/, '') ? m[2].trimStart() : command;
}

const FILES: readonly StepKind[] = ['read', 'edit', 'write'];
const oneLine = (text: string) => text.replace(/\s+/g, ' ').trim();

/** The verb and the rest of a step's line. */
export function stepWords(s: Step, cwd: string): { verb: string; target: string } {
  const w = strings.chat.steps;
  if (s.name === undefined) {
    return { verb: w.result, target: oneLine((s.output ?? '').split('\n')[0]) };
  }
  if (!s.told) {
    return { verb: s.name, target: oneLine(s.summary) };
  }
  const { kind, target } = s.told;
  const [done, does] = w.verbs[kind];
  const shown = FILES.includes(kind)
    ? target.split(', ').map((p) => shortPath(p, cwd)).join(', ')
    : kind === 'run'
      ? fromHere(target, cwd)
      : target;
  const verb =
    s.stand === 'done'
      ? done
      : s.stand === 'asks' || s.stand === 'wants'
        ? w.wantsTo(does)
        : // "Failed npm test" needs no verb between.
          kind === 'run'
          ? ''
          : does;
  return { verb, target: oneLine(shown) };
}

/** The word before a step that is not simply done. */
export function standWord(stand: Stand): string {
  const w = strings.chat.steps;
  return stand === 'failed' ? w.failed : stand === 'stopped' ? w.stopped : stand === 'running' ? w.running : '';
}

/** "3 edits · 1 command", in the order of what matters. An older Host does not say it. */
export function stepCounts(steps: Step[]): string {
  const bad = steps.filter((s) => s.stand === 'failed').length;
  const failed = bad > 0 ? [`${bad} ${strings.chat.steps.failed.toLowerCase()}`] : [];
  if (!steps.some((s) => s.told)) {
    return failed.join();
  }
  const n = (...of: StepKind[]) => steps.filter((s) => s.told && of.includes(s.told.kind)).length;
  const c = strings.chat.steps.count;
  const known: [number, readonly [string, string]][] = [
    [n('edit'), c.edit],
    [n('write'), c.write],
    [n('run'), c.run],
    [n('read'), c.read],
    [n('search'), c.search],
    [n('web', 'web-search'), c.web],
    [n('agent'), c.agent],
  ];
  const rest = steps.length - known.reduce((sum, [k]) => sum + k, 0);
  const kinds = [...known, [rest, c.other] as const].filter(([k]) => k > 0);
  return [...failed, ...kinds.map(([k, [one, more]]) => `${k} ${k === 1 ? one : more}`)].join(' · ');
}

/** The line that says why it failed. */
export function stepCause(s: Step): string | null {
  const lines = (s.output ?? '').split('\n').map((l) => l.trim()).filter((l) => /[\p{L}\p{N}]/u.test(l));
  return lines.find((l) => l.includes('Error') || l.includes('error:')) ?? lines.at(-1) ?? null;
}

/** What is open, by name: a step is its key. */
export const foldKey = (key: string) => `fold ${key}`;
export const allKey = (key: string) => `all ${key}`;

export interface Group {
  /** `null`: too few steps for a line above them. */
  head: { done: number; steps: Step[]; working: boolean; open: boolean } | null;
  shown: Step[];
}

/** `said`: what somebody opened or closed. `expand`: what was not touched is open. */
export function groupOf(steps: Step[], said: (id: string) => boolean | undefined, expand = false): Group {
  if (steps.length < FOLDS) {
    return { head: null, shown: steps };
  }
  const visible = new Set([
    ...steps.filter((s) => s.stand === 'failed').slice(-FAILURES),
    ...steps.filter(live).slice(-RUNNING),
  ]);
  // A step that somebody reads does not go away when more of them come.
  const folds = steps.map((s) => said(foldKey(s.key))).filter((f) => f !== undefined);
  const open =
    folds.includes(true) || steps.some((s) => said(s.key) && !visible.has(s)) || (expand && folds.length === 0);
  const done = steps.filter((s) => !live(s));
  return {
    head: { done: done.length || steps.length, steps: done, working: done.length === 0, open },
    shown: open ? steps : steps.filter((s) => visible.has(s)),
  };
}

/** Lines to show, and how many there are when that is not all of them. */
export interface Part {
  lines: string[];
  total: number | null;
}

function part(text: string, most: number, last: boolean, whole: boolean): Part {
  const lines = text.split('\n');
  if (lines.length <= most + MORE) {
    return { lines, total: null };
  }
  const shown = whole ? lines : last ? lines.slice(-most) : lines.slice(0, most);
  const from = shown.findIndex((l) => l !== '');
  return { lines: from > 0 ? shown.slice(from) : shown, total: lines.length };
}

/** What an open step shows, from its top. */
export interface Detail {
  about?: string;
  /** Whole paths, when the line above does not say them. */
  paths?: string;
  command?: string;
  fields?: { label: string; value: string }[];
  change?: Part;
  result?: Part;
  /** Instead of a result. */
  note?: string;
  truncated: boolean;
}

export function stepDetail(s: Step, cwd: string, whole: boolean): Detail {
  const w = strings.chat.steps;
  const kind = s.told?.kind;
  const d: Detail = { about: s.told?.about, truncated: s.inputTruncated };
  if (s.told && kind && FILES.includes(kind) && s.told.target !== '') {
    const whole = s.told.target.split(', ');
    if (whole.some((p) => shortPath(p, cwd) !== p)) {
      d.paths = whole.join('\n');
    }
  }
  const changes = s.told?.added !== undefined;
  if (s.input !== undefined) {
    const command = commandOf(s.input);
    if (changes) {
      d.change = part(s.input, CHANGE, false, whole);
    } else if (command !== null) {
      const text = command.trim();
      if (kind !== 'run' || text.includes('\n') || fromHere(text, cwd).length > COMMAND) {
        d.command = text;
      }
    } else if (!kind || !['read', 'web', 'web-search', 'wait'].includes(kind)) {
      const v = fields(s.input);
      d.fields = v
        ? Object.entries(v).map(([k, x]) => ({
            label: k.replace(/_/g, ' '),
            value: typeof x === 'string' ? x : JSON.stringify(x, null, 2),
          }))
        : [{ label: '', value: s.input }];
    }
  }
  if (s.output === undefined) {
    d.note = live(s) ? w.noResultYet : w.noResult;
  } else if (changes && s.stand === 'done') {
    // That a file was changed is what the change says.
  } else if (s.output.trim() === '') {
    d.note = w.noOutput;
  } else {
    d.result = part(s.output, RESULT, s.stand === 'failed', whole);
    d.truncated ||= s.outputTruncated;
  }
  return d;
}

/** "0:07", "12:40" or "1:02:03". */
export function lasted(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  const two = (n: number) => String(n).padStart(2, '0');
  const [h, m] = [Math.floor(s / 3600), Math.floor(s / 60) % 60];
  return h > 0 ? `${h}:${two(m)}:${two(s % 60)}` : `${m}:${two(s % 60)}`;
}
