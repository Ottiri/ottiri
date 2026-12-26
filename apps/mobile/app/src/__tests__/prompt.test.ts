// The prompt card's table: buttons only for a current Host whose Ottiri takes answers,
// the text when they cannot be given here, a waiting note without details, nothing otherwise.
import { promptCard } from '../ui/prompt';
import type { Host, Terminal } from '../ring/types';
import { featuresWithout, host, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const prompt = { id: 42, text: 'Bash command\nls\nDo you want to proceed?', options: ['Yes', 'No'] };
const needs = (over: Partial<Terminal> = {}) => terminal('t1', { agentStatus: 'needs-you', ...over });
const h = (over: Partial<Host> = {}) => host('h', online, ready, [], over);

describe('promptCard', () => {
  it('buttons for a prompt with options on a current Host that takes answers', () => {
    expect(promptCard(h(), needs({ prompt }))).toEqual({
      kind: 'buttons',
      id: 42,
      text: prompt.text,
      options: ['Yes', 'No'],
    });
  });

  it('a prompt is shown even when the status lags behind it', () => {
    expect(promptCard(h(), terminal('t1', { agentStatus: 'working', prompt }))?.kind).toBe('buttons');
  });

  it('text only for a prompt without options', () => {
    const p = { ...prompt, options: [] };
    expect(promptCard(h(), needs({ prompt: p }))).toEqual({
      kind: 'text',
      id: 42,
      text: prompt.text,
      why: 'unrecognised',
      toTerminal: true,
    });
  });

  it('text only, no buttons, when the Host is offline or the list stale', () => {
    for (const over of [
      { session: { kind: 'offline' as const } },
      { session: { kind: 'opening' as const } },
      { stale: true },
    ]) {
      expect(promptCard(h(over), needs({ prompt }))).toEqual({
        kind: 'text',
        id: 42,
        text: prompt.text,
        why: 'offline',
        toTerminal: true,
      });
    }
    expect(promptCard(undefined, needs({ prompt }))?.kind).toBe('text');
  });

  it('no buttons from an ottiri without prompt answers', () => {
    const m = promptCard(h({ features: featuresWithout('promptButtons') }), needs({ prompt }));
    expect(m).toMatchObject({ kind: 'text', why: 'unrecognised' });
  });

  it('waiting on an older ottiri (or before the prompt was read)', () => {
    expect(promptCard(h({ features: featuresWithout('promptButtons') }), needs())).toEqual({
      kind: 'waiting',
      toTerminal: true,
    });
    expect(promptCard(h(), needs())).toEqual({ kind: 'waiting', toTerminal: true });
  });

  it('no Terminal View: no button to it', () => {
    const old = h({ features: featuresWithout('promptButtons', 'terminalView') });
    expect(promptCard(old, needs())).toEqual({ kind: 'waiting', toTerminal: false });
    expect(promptCard(h({ features: undefined }), needs({ prompt: { ...prompt, options: [] } }))).toMatchObject({
      kind: 'text',
      toTerminal: false,
    });
  });

  it('nothing when the agent does not need you', () => {
    for (const s of ['working', 'finished', 'ended', undefined] as const) {
      expect(promptCard(h(), terminal('t1', { agentStatus: s }))).toBeNull();
    }
  });
});
