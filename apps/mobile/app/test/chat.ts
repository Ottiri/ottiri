import type { ChatEntry, ChatItem, ChatSender, ChatStep, StepKind } from '../src/ring/types';

let n = 0;

export function entry(item: ChatItem, id?: string): ChatEntry {
  n += 1;
  return { id: id ?? `0:${n}`, item };
}

export const user = (text: string, id?: string) => entry({ kind: 'user', text, truncated: false }, id);
/** A user message the Host typed for an agent: its sender line, then the text. */
export const fromAgent = (text: string, id?: string, from: ChatSender = BEE) =>
  entry({ kind: 'user', text: `[ottiri] Message from "Bee" (claude, laptop, 0123abcd):\n${text}`, truncated: false, from }, id);
/** A user message that begins with a sender line without saying who sent it. */
export const uncertain = (text: string, id?: string) =>
  entry({ kind: 'user', text: `[ottiri] Message from "Bee" (claude, laptop, 0123abcd):\n${text}`, truncated: false, uncertain: true }, id);
export const BEE: ChatSender = { kind: 'terminal', terminal: { terminal: 'B' }, name: 'Bee', agent: 'claude', hostName: 'laptop' };
export const agent = (text: string, id?: string, truncated = false) => entry({ kind: 'agent', text, truncated }, id);
export const call = (c: string, name: string, summary: string, id?: string, input?: string) =>
  entry({ kind: 'tool-call', call: c, name, summary, input, truncated: false }, id);
export const result = (c: string | undefined, text: string, error = false, id?: string) =>
  entry({ kind: 'tool-result', call: c, text, error, truncated: false }, id);
/** A call as a Host of today describes it: its id is also the call's. */
export const step = (id: string, kind: StepKind, target: string, over: Partial<ChatStep> = {}, input?: string) =>
  entry({ kind: 'tool-call', call: id, name: 'Tool', summary: target, input, truncated: false, step: { kind, target, ...over } }, id);
