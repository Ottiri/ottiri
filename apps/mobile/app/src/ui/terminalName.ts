import type { Terminal } from '../ring/types';
import { strings } from '../strings';

/** The folder a Terminal works in, by its last part. */
export function folderLabel(t: Terminal): string {
  const parts = t.cwd.split(/[\\/]+/).filter((p) => p !== '');
  return parts[parts.length - 1] ?? (t.cwd || '~');
}

/** The Project a Terminal has. */
export function projectLabel(t: Terminal): string {
  return t.projectName || strings.project.none;
}

export function agentName(id: string | undefined): string {
  if (!id) {
    return '';
  }
  return strings.agentName[id] ?? id;
}

/** The agent, with its role when it has one. */
export function agentAndRole(t: Terminal, between = ' · '): string {
  return [agentName(t.agent), t.roleName].filter(Boolean).join(between);
}

/** The status a row shows. */
export function statusLabel(t: Terminal): string {
  if (t.notices?.some((n) => n.kind === 'stopped' && !n.seen)) {
    return strings.overview.state.stopped;
  }
  if (t.exitCode !== undefined && t.exitCode !== null) {
    return strings.inbox.exited(t.exitCode);
  }
  if (t.prompt && t.agentStatus !== 'ended') {
    return strings.agent['needs-you'];
  }
  if (t.agentStatus !== 'needs-you' && t.notices?.some((n) => n.kind === 'needed')) {
    return strings.overview.state.needsYou;
  }
  if (t.agentStatus === 'finished' && t.waitsFor) {
    return t.waitsFor;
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

/** Where the Terminal runs: agent and role, Project and Host (the status is shown on its own). */
export function terminalPlace(t: Terminal, host: string): string {
  return strings.terminalName.place(agentAndRole(t), projectLabel(t), host);
}

export function terminalNameA11y(t: Terminal, host: string): string {
  const name = t.persistent ? `${terminalName(t)}, ${strings.terminalActions.persistent}` : terminalName(t);
  return strings.terminalName.rowA11y(name, agentAndRole(t, ', '), projectLabel(t), host, statusLabel(t));
}
