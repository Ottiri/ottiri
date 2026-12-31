import type { Terminal } from '../ring/types';
import { strings } from '../strings';

function basename(path: string): string {
  const parts = path.split(/[\\/]+/).filter((p) => p !== '');
  return parts[parts.length - 1] ?? '';
}

/** The Project a Terminal works in: the Desktop's Project name, else its folder's name. */
export function projectLabel(t: Terminal): string {
  if (t.projectName) {
    return t.projectName;
  }
  return basename(t.cwd) || '~';
}

export function agentName(id: string | undefined): string {
  if (!id) {
    return '';
  }
  return strings.agentName[id] ?? id;
}

/** The status a row shows. */
export function statusLabel(t: Terminal): string {
  if (t.exitCode !== undefined && t.exitCode !== null) {
    return strings.inbox.exited(t.exitCode);
  }
  if (t.prompt && t.agentStatus !== 'ended') {
    return strings.agent['needs-you'];
  }
  return withBackground(t, t.agentStatus ? strings.agent[t.agentStatus] : strings.agent.none);
}

/** `state` of a working or finished agent, with what it left running. */
export function withBackground(t: Terminal, state: string): string {
  const b = t.background;
  if (!b || t.prompt || (t.agentStatus !== 'working' && t.agentStatus !== 'finished')) {
    return state;
  }
  return strings.terminalName.background(state, b.label, b.more, b.works);
}


/** Display only: the Daemon supplies the canonical optional custom name. */
export function terminalName(t: Terminal): string {
  return t.customTitle || t.title || strings.terminal.title(agentName(t.agent), projectLabel(t));
}

/** Where the Terminal runs: agent, Project and Host (the status is shown on its own). */
export function terminalPlace(t: Terminal, host: string): string {
  return strings.terminalName.place(agentName(t.agent), projectLabel(t), host);
}

export function terminalNameA11y(t: Terminal, host: string): string {
  const name = t.persistent ? `${terminalName(t)}, ${strings.terminalActions.persistent}` : terminalName(t);
  return strings.terminalName.rowA11y(name, agentName(t.agent), projectLabel(t), host, statusLabel(t));
}
