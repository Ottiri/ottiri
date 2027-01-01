// The Chat View's pure logic: what a conversation's events add up to, the rows it shows,
// and whether a Terminal has a Chat View at all.
import { strings } from '../strings';
import {
  type AgentCommand,
  RingError,
  type ChatEntry,
  type ChatEvent,
  type ChatItem,
  type ChatSender,
  type ChatState,
  type Host,
  type RingFailure,
  type Terminal,
} from '../ring/types';
import type { PhotoAttachment } from './photo';
import { promptCard } from './prompt';
import { type AgentNow, goOn, ran, type Step, stepOf, withResult } from './steps';

export interface ChatModel {
  /** Oldest first. */
  entries: ChatEntry[];
  /** The agent session shown; absent while none is linked. */
  session?: string;
  /** A first page arrived (since the view opened). */
  loaded: boolean;
  hasOlder: boolean;
  /** An older page was asked for and has not arrived. */
  loadingOlder: boolean;
  /** The last ask for older entries failed: no more asking until the user retries. */
  olderFailed: boolean;
  state: ChatState;
  /**
   * A message another agent (or `ottirid mcp`) sent may wait in the input box:
   * its Enter was withheld. Cleared by a later event for the same message, or dismissed.
   */
  leftInInput?: { reply: string; from: ChatSender } | null;
}

export const initialChat: ChatModel = {
  entries: [],
  loaded: false,
  hasOlder: false,
  loadingOlder: false,
  olderFailed: false,
  state: { kind: 'connecting' },
};

/** What the reducer takes: the core's events, and the view asking for older entries. */
export type ChatAction = ChatEvent | { kind: 'request-older' } | { kind: 'dismiss-left-in-input' };

const STOPPED = ['[Request interrupted by user]', '[Request interrupted by user for tool use]'];

/** The agent's note, in the person's name, that its turn was ended early. */
export function stoppedNote(i: ChatItem): boolean {
  return i.kind === 'user' && !i.from && STOPPED.includes(i.text.trim());
}

/**
 * A user message this phone may count as one of its own replies: not one the Host typed for
 * an agent (`from`), nor one that begins with a sender line without saying who sent it.
 */
export function personMessage(i: ChatItem): boolean {
  return i.kind === 'user' && !i.from && !i.uncertain && !stoppedNote(i);
}

// ---- Pending replies (pure; kept per Terminal by replyStore.ts) ---------------------------

/**
 * What became of a reply this phone sent from the Chat View: `sending` (uploading, being
 * admitted or typed), `queued` (the computer holds it until the agent can take it), `sent`, `unknown`, `not-sent`.
 */
export type PendingState = 'sending' | 'queued' | 'sent' | 'unknown' | 'not-sent';

export interface PendingReply {
  /** Unique in this app run. */
  key: string;
  /** The caption when there is a photo (may be blank then). */
  text: string;
  /** The photo sent with it: the reply owns it (and its thumbnail file) from Send on. */
  photo?: PhotoAttachment;
  state: PendingState;
  /** The delivery under way or last made: only its outcome counts. */
  attempt: number;
  /** That delivery's reply id (the core's; a retry gets a new one). */
  replyId?: string;
  /** Why it was not sent, or why its outcome is unknown. */
  failure?: RingFailure;
  /**
   * A user message came in while it was `sending` and was credited to it: applied
   * when the outcome arrives. `text`: a reset's message with its text, so it is this reply
   * (sent or unknown: it goes). `order`: an appended message, credited by order only, so
   * provisional: sent, it goes; unknown, the row stays with its warning; not sent or queued
   * again, the credit passes on to the next reply waiting to show.
   */
  seen?: 'order' | 'text';
  /**
   * Whether the agent was working when the reply was typed (recorded when it is typed or
   * sent; unknown: plain "Sent").
   */
  whileWorking?: boolean;
}

/** A reply's text as the conversation shows it (newlines normalized, ends trimmed). */
export function replyKey(text: string): string {
  return text.replace(/\r\n?/g, '\n').trim();
}

/** Whether `f` leaves a reply's outcome unknown (it may have been typed). */
export function replyIndeterminate(f: RingFailure): boolean {
  return f.kind === 'indeterminate' || (f.kind === 'daemon' && f.indeterminate);
}

/** Whether a user message may be this reply (not-sent and queued replies were not typed). */
function mayShow(p: PendingReply): boolean {
  return p.state !== 'not-sent' && p.state !== 'queued';
}

/**
 * `users` new user messages: each is credited to the oldest reply waiting to show (sent: it
 * goes; still sending: provisionally, A8). Not-sent and queued replies take none; nor does
 * an unknown one: a message matched by order alone never dismisses its warning.
 */
export function pendingAppend(pending: PendingReply[], users: number): PendingReply[] {
  let out = pending;
  for (let n = 0; n < users; n++) {
    const i = out.findIndex((p) => !p.seen && (p.state === 'sending' || p.state === 'sent'));
    if (i < 0) {
      break;
    }
    const p = out[i];
    out =
      p.state === 'sending'
        ? out.map((x, k) => (k === i ? { ...x, seen: 'order' as const } : x))
        : out.filter((_, k) => k !== i);
  }
  return out;
}

/** An image in a user message as the Daemon shows it (`[image]`), or the agent's chip. */
const IMAGE_MARKER = /^\s*\[image\]\s*$|\[Image #\d+\]/gm;

/**
 * A user message with an image, as a photo reply's caption would match it: the message's
 * text without its image markers. `null` for a message without an image.
 */
export function photoMessageKey(text: string): string | null {
  const stripped = text.replace(IMAGE_MARKER, '');
  return stripped === text ? null : replyKey(stripped);
}

/** A reset: a reply whose text is a user message of the page has shown. */
export function pendingReset(pending: PendingReply[], entries: ChatEntry[]): PendingReply[] {
  const user = entries.flatMap((e) => (e.item.kind === 'user' && personMessage(e.item) ? [e.item.text] : []));
  const users = new Set(user.map(replyKey));
  // A photo reply shows as a message with an image and its caption.
  const photos = new Set(user.flatMap((t) => photoMessageKey(t) ?? []));
  return pending.flatMap((p) => {
    const shown = p.photo ? photos.has(replyKey(p.text)) : users.has(replyKey(p.text));
    if (!mayShow(p) || !shown) {
      return [p];
    }
    return p.state === 'sending' ? [{ ...p, seen: 'text' as const }] : [];
  });
}

/** Whether reply `p` is on its way (sending or held by the computer). */
export function onItsWay(p: PendingReply): boolean {
  return p.state === 'sending' || p.state === 'queued';
}

/**
 * Delivery `attempt` of reply `key` waits on the computer (again): `queued`. A message
 * credited to it meanwhile was not it (it was not typed): the credit passes on.
 */
export function pendingQueued(pending: PendingReply[], key: string, attempt: number): PendingReply[] {
  const at = pending.findIndex((p) => p.key === key);
  const p = at >= 0 ? pending[at] : undefined;
  if (!p || p.attempt !== attempt || !onItsWay(p) || (p.state === 'queued' && !p.seen)) {
    return pending;
  }
  const next = pending.map((x, k) => (k === at ? { ...x, state: 'queued' as const, seen: undefined } : x));
  return p.seen === 'order' ? pendingAppend(next, 1) : next;
}

/**
 * The outcome of delivery `attempt` of reply `key` (`null`: typed). A stale attempt, or a
 * reply no longer on its way, changes nothing.
 */
export function pendingOutcome(
  pending: PendingReply[],
  key: string,
  attempt: number,
  failure: RingFailure | null,
): PendingReply[] {
  const at = pending.findIndex((p) => p.key === key);
  const p = at >= 0 ? pending[at] : undefined;
  if (!p || p.attempt !== attempt || !onItsWay(p)) {
    return pending;
  }
  const without = pending.filter((_, k) => k !== at);
  const put = (next: PendingReply) => pending.map((x, k) => (k === at ? next : x));
  if (failure === null) {
    return p.seen ? without : put({ ...p, state: 'sent', failure: undefined });
  }
  if (replyIndeterminate(failure)) {
    // It may have been typed. A message with its text says it was; one credited by order
    // alone may be someone else's: the row stays with its warning.
    return p.seen === 'text' ? without : put({ ...p, state: 'unknown', failure, seen: undefined });
  }
  const notSent = put({ ...p, state: 'not-sent', failure, seen: undefined });
  // The message credited to it was someone else's reply: credit it again.
  return p.seen ? pendingAppend(notSent, 1) : notSent;
}

function dedupe(entries: ChatEntry[], seen: Set<string> = new Set()): ChatEntry[] {
  const out: ChatEntry[] = [];
  for (const e of entries) {
    if (!seen.has(e.id)) {
      seen.add(e.id);
      out.push(e);
    }
  }
  return out;
}

export function chatReducer(m: ChatModel, a: ChatAction): ChatModel {
  switch (a.kind) {
    case 'reset':
      return {
        ...m,
        entries: dedupe(a.entries),
        session: a.session,
        loaded: true,
        hasOlder: a.hasOlder,
        loadingOlder: false,
        olderFailed: false,
      };
    case 'append': {
      const fresh = dedupe(a.entries, new Set(m.entries.map((e) => e.id)));
      return fresh.length === 0 ? m : { ...m, entries: [...m.entries, ...fresh] };
    }
    case 'older': {
      const fresh = dedupe(a.entries, new Set(m.entries.map((e) => e.id)));
      return {
        ...m,
        entries: [...fresh, ...m.entries],
        hasOlder: a.hasOlder,
        loadingOlder: false,
        olderFailed: false,
      };
    }
    case 'older-failed':
      return { ...m, loadingOlder: false, olderFailed: true };
    case 'state':
      return {
        ...m,
        state: a.state,
        // A page asked for on a session that ended never comes.
        loadingOlder: a.state.kind === 'live' ? m.loadingOlder : false,
      };
    case 'request-older':
      return { ...m, loadingOlder: true, olderFailed: false };
    case 'agent-send':
      if (a.leftInInput) {
        return { ...m, leftInInput: { reply: a.reply, from: a.from } };
      }
      return m.leftInInput?.reply === a.reply ? { ...m, leftInInput: null } : m;
    case 'dismiss-left-in-input':
      return m.leftInInput ? { ...m, leftInInput: null } : m;
  }
}

/**
 * A message the Host typed for an agent without its first line (the sender line the Host
 * put there, `from` says the same). Only called when `from` is set.
 */
export function withoutSenderLine(text: string): string {
  // As ottiri-protocol's starts_with_sender_line reads it: the first line after leading space.
  const t = text.trimStart();
  const nl = t.indexOf('\n');
  return nl < 0 ? '' : t.slice(nl + 1);
}

/** Who sent an agent message, as its row's label. */
export function senderLabel(from: ChatSender, agentLabel: (id: string) => string): string {
  switch (from.kind) {
    case 'terminal':
      return strings.chat.agentMessage.label(from.name, agentLabel(from.agent), from.hostName);
    case 'user':
      return strings.chat.agentMessage.user(from.hostName);
    default:
      return strings.chat.agentMessage.hidden;
  }
}

/** The row's accessibility label prefix for an agent message. */
export function senderA11y(from: ChatSender, agentLabel: (id: string) => string): string {
  switch (from.kind) {
    case 'terminal':
      return strings.chat.agentMessage.a11y(from.name, agentLabel(from.agent), from.hostName);
    case 'user':
      return strings.chat.agentMessage.user(from.hostName);
    default:
      return strings.chat.agentMessage.hidden;
  }
}

/**
 * Whether the view should ask for older entries now. After a failure only the user asks
 * again (`retry`), so a refusal never turns into a loop.
 */
export function canLoadOlder(m: ChatModel, retry = false): boolean {
  return m.loaded && m.hasOlder && !m.loadingOlder && m.state.kind === 'live' && (retry || !m.olderFailed);
}

export type ChatRow =
  /**
   * `from`: the Host typed it for an agent: `text` is without its sender line, the row says
   * who sent it. Without `from` the text is shown whole (also an uncertain one).
   */
  | { kind: 'user'; key: string; text: string; truncated: boolean; from?: ChatSender; atMs?: number }
  /** `answer`: the last text of a turn, which the person waited for. `latest`: nothing came after it. */
  | { kind: 'agent'; key: string; text: string; truncated: boolean; answer?: 'latest' | 'earlier' }
  /** The person ended the agent's turn. */
  | { kind: 'stopped'; key: string }
  /** The agent made room. `summary` (may be blank): what it kept. */
  | { kind: 'compacted'; key: string; summary: string; truncated: boolean }
  /** What was done between two texts. `key`: the first step's. */
  | { kind: 'steps'; key: string; steps: Step[] };

/**
 * The rows of a conversation, newest first (for an inverted list). A tool result goes into
 * its call; a result without its call stands alone, unless the call is on an older page.
 */
export function chatRows(entries: ChatEntry[], now: AgentNow, hasOlder = false): ChatRow[] {
  const rows: ChatRow[] = [];
  const byCall = new Map<string, [Step[], number]>();
  const calls = new Set(entries.flatMap((e) => (e.item.kind === 'tool-call' && e.item.call ? [e.item.call] : [])));
  const add = (step: Step): [Step[], number] => {
    const last = rows.at(-1);
    if (last?.kind === 'steps') {
      last.steps.push(step);
      return [last.steps, last.steps.length - 1];
    }
    const steps = [step];
    rows.push({ kind: 'steps', key: step.key, steps });
    return [steps, 0];
  };
  for (const e of entries) {
    const i = e.item;
    switch (i.kind) {
      case 'user': {
        if (stoppedNote(i)) {
          rows.push({ kind: 'stopped', key: e.id });
          break;
        }
        const at = e.atMs === undefined ? {} : { atMs: e.atMs };
        rows.push(
          i.from
            ? { kind: 'user', key: e.id, text: withoutSenderLine(i.text), truncated: i.truncated, from: i.from, ...at }
            : { kind: 'user', key: e.id, text: i.text, truncated: i.truncated, ...at },
        );
        break;
      }
      case 'agent':
        // An empty text does not part what was done before it from what comes after.
        if (i.text.trim() !== '') {
          rows.push({ kind: 'agent', key: e.id, text: i.text, truncated: i.truncated });
        }
        break;
      case 'tool-call': {
        const place = add(stepOf(e) as Step);
        if (i.call) {
          byCall.set(i.call, place);
        }
        break;
      }
      case 'tool-result': {
        const place = i.call !== undefined ? byCall.get(i.call) : undefined;
        if (place) {
          const [steps, at] = place;
          steps[at] = withResult(steps[at], e);
        } else if (!hasOlder && !(i.call && calls.has(i.call))) {
          add(stepOf(e) as Step);
        }
        break;
      }
      case 'command-failed':
        blame(rows, i.command);
        break;
      case 'compacted':
        rows.push({ kind: 'compacted', key: e.id, summary: i.summary, truncated: i.truncated });
        break;
    }
  }
  const last = rows.at(-1);
  if (last?.kind === 'steps') {
    last.steps = goOn(last.steps, now);
  }
  for (let k = 0; k < rows.length; k++) {
    const r = rows[k];
    if (r.kind === 'agent') {
      // A compaction after it does not change whose turn ended.
      const next = rows.slice(k + 1).find((x) => x.kind !== 'compacted');
      if (next?.kind === 'user') {
        r.answer = 'earlier';
      } else if (!next && !now.works && !now.asks) {
        r.answer = 'latest';
      }
    }
  }
  return rows.reverse();
}

/** The nearest step before that ran `command` failed; when none says so, the nearest that did anything. */
function blame(rows: ChatRow[], command: string) {
  const places = rows.flatMap((r) => (r.kind === 'steps' ? r.steps.map((s, at) => ({ steps: r.steps, at, s })) : []));
  const found =
    places.findLast(({ s }) => s.name !== undefined && ran(s, command)) ??
    places.findLast(({ s }) => s.told?.kind !== 'wait');
  if (found && found.s.stand === 'done') {
    found.steps[found.at] = { ...found.s, stand: 'failed' };
  }
}

/** Older entries come by themselves up to this many. */
const ENOUGH = 600;
const FEW_ROWS = 12;

/** Whether what is loaded folds into a few lines, or none of it is the person's. */
export function wantsMore(m: ChatModel, rows: ChatRow[]): boolean {
  return m.entries.length < ENOUGH && (rows.length < FEW_ROWS || !rows.some((r) => r.kind === 'user'));
}

export type ChatMode = 'chat' | 'fallback-daemon' | 'fallback-agent';

/**
 * Whether a Terminal gets the Chat View: its Host says so, and its Ottiri has it
 * (`features.chatView`). Before the Host has said (no session so far) it tries; the core
 * reports `unsupported` if the Host turns out not to have it.
 */
export function chatMode(host: Host | undefined, t: Terminal): ChatMode {
  // A newer Ottiri on the computer reads this one.
  const old = t.agent === 'pi' && host?.features?.pi === false;
  if (!t.talks && !old) {
    return 'fallback-agent';
  }
  if (old || (host?.features && !host.features.chatView)) {
    return 'fallback-daemon';
  }
  return 'chat';
}

/** Text as shown: the Daemon's image placeholder in words. */
export function displayText(text: string): string {
  return text
    .split('\n')
    .map((l) => (l.trim() === '[image]' ? `[${strings.chat.image}]` : l))
    .join('\n');
}

/** Agent messages longer than this many lines (or characters) show collapsed. */
export const COLLAPSE_LINES = 40;
export const COLLAPSE_CHARS = 4000;

/** The start of a long `text` to show collapsed, or `null` when it is short enough. */
export function collapsed(text: string): string | null {
  const lines = text.split('\n');
  let head = lines.length > COLLAPSE_LINES ? lines.slice(0, COLLAPSE_LINES).join('\n') : text;
  if (head.length > COLLAPSE_CHARS) {
    head = head.slice(0, COLLAPSE_CHARS);
    // Never half of a surrogate pair.
    if (/[\uD800-\uDBFF]$/.test(head)) {
      head = head.slice(0, -1);
    }
  }
  return head.length < text.length ? head : null;
}

// ---- Replies ------------------------------------------------------------------------------

/**
 * Whether the Chat View's composer can send now: `offline` (no session with the Host),
 * `stale` (the list is from an earlier session), `needs-you` (a Permission Prompt or question
 * is current: the prompt card shows, and Enter would answer it), `ended` (the agent exited),
 * `screen` (the agent shows a screen of its own, which only the Terminal View has),
 * `held` (the agent's own input has text that nobody sent, and a reply would wait for it),
 * `unsupported` (the Host has no replies), `gone` (the Terminal was closed).
 */
export type ReplyGate = 'ok' | 'offline' | 'stale' | 'needs-you' | 'screen' | 'held' | 'ended' | 'unsupported' | 'gone';

export function replyGate(host: Host | undefined, t: Terminal, gone: boolean): ReplyGate {
  if (gone) {
    return 'gone';
  }
  if ((host?.features && !host.features.reply) || t.takesReplies === false) {
    return 'unsupported';
  }
  if (t.exitCode !== undefined && t.exitCode !== null) {
    return 'ended';
  }
  if (t.agentStatus === 'ended') {
    return 'ended';
  }
  if (!host || host.session.kind !== 'ready' || !host.features) {
    return 'offline';
  }
  if (host.stale) {
    return 'stale';
  }
  // The reply gate is "a prompt is current": the same test as the prompt card's.
  if (promptCard(host, t) !== null) {
    return 'needs-you';
  }
  if (t.ownScreen) {
    return 'screen';
  }
  if (t.inputHeld) {
    return 'held';
  }
  return 'ok';
}

/** Whether `draft` is the start of a command and nothing else: only then something completes it. */
export function beginsCommand(draft: string): boolean {
  return /^[/$]\S*$/.test(draft);
}

/** The commands that `draft` can become, the best first. An exact one needs nothing more. */
export function completions(list: readonly AgentCommand[], draft: string): AgentCommand[] {
  if (!beginsCommand(draft)) {
    return [];
  }
  // Codex calls its skills with another sign.
  const typed = draft.replace(/^[/$]+/, '').toLowerCase();
  if (typed !== '' && list.some((c) => c.name.toLowerCase() === typed)) {
    return [];
  }
  const rank = (c: AgentCommand) => {
    const name = c.name.toLowerCase();
    if (name.startsWith(typed)) {
      return 0;
    }
    if (name.split(/[:\-_.]/).some((part) => part.startsWith(typed))) {
      return 1;
    }
    return name.includes(typed) ? 2 : 3;
  };
  return [0, 1, 2].flatMap((r) => list.filter((c) => rank(c) === r));
}

/** A send's error as a RingFailure. */
export function replyFailureOf(e: unknown): RingFailure {
  return e instanceof RingError ? e.failure : { kind: 'internal', message: String(e) };
}

/**
 * What a pending reply's state line says about `f` (not sent or unknown). `photo`: the reply
 * has a photo (a Host without photos says so).
 */
/**
 * Whether `f`'s text (`replyFailureText`) already says the reply was not sent: a reply that
 * waited and came back, or the queue-full refusal. Its row then shows that text alone, not
 * the "not sent" line above it as well.
 */
export function failureSaysNotSent(f: RingFailure | undefined): boolean {
  if (f?.kind !== 'reply-refused') {
    return false;
  }
  if (f.returned) {
    return ['needs-you', 'ended', 'expired', 'not-ready', 'stopping', 'stuck'].includes(f.reason);
  }
  return f.reason === 'queue-full';
}

export function replyFailureText(
  f: RingFailure | undefined,
  agent: string,
  hostName: string,
  photo = false,
): string | null {
  const r = strings.chat.reply;
  if (!f) {
    return null;
  }
  switch (f.kind) {
    case 'reply-refused':
      if (f.returned) {
        // It waited on the computer and came back.
        switch (f.reason) {
          case 'needs-you':
            return r.returnedNeedsYou(agent);
          case 'ended':
            return r.returnedEnded(agent);
          case 'expired':
            return r.returnedExpired;
          case 'not-ready':
            return r.returnedNotReady(agent);
          case 'stopping':
            return r.returnedStopping;
          case 'stuck':
            return r.returnedStuck;
          // `cancelled`: no notice, the reply is back in the box.
        }
        return null;
      }
      switch (f.reason) {
        case 'needs-you':
          return r.needsYou(agent);
        case 'queue-full':
          return r.tooManyWaiting(agent);
        case 'not-chat':
          return r.error.not_chat_terminal;
        case 'ended':
          return r.ended;
        case 'backlog-full':
          return r.error.input_backlog_full;
        case 'stuck':
          return r.error.terminal_input_is_stuck;
        case 'no-nonblock':
          return r.error.terminal_input_does_not_take_replies;
        case 'unsupported':
          return r.unsupported(hostName);
        case 'gone':
          return r.error.unknown_terminal;
      }
      return null;
    case 'invalid-reply':
      switch (f.reason) {
        case 'blank':
          return r.error.reply_is_blank;
        case 'too-long':
          return r.tooLong;
        case 'photo':
          return strings.chat.photo.failed;
        case 'photo-too-large':
          return strings.chat.photo.tooLarge;
        default:
          return r.invalid;
      }
    case 'unsupported':
      // A Host with replies but no photos refuses only the photo.
      return photo ? strings.chat.photo.unsupported(hostName) : r.unsupported(hostName);
    case 'host-offline':
    case 'unknown-host':
      return r.offline(hostName);
    case 'indeterminate':
      return r.unknown;
    case 'daemon':
      return f.forbidden ? r.error.forbidden : null;
    default:
      return null;
  }
}
