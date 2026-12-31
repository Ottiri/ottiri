import { useRef, useState } from 'react';
import { useRing } from '../ring/context';
import type { Host, NamedProject, Terminal } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { projectError, ProjectPicker, type PickerOption } from './ProjectPicker';

/** The Projects a Terminal can go to: the one its folder suggests is always one of them. */
export function moveOptions(projects: readonly (NamedProject & { changeable: boolean })[], suggested?: NamedProject): PickerOption[] {
  const all = projects.filter((x) => x.changeable).map(({ id, name }) => ({ id, name }));
  if (!suggested) return all;
  const rest = all.filter((x) => x.id !== suggested.id);
  return [{ id: suggested.id, name: suggested.name, detail: strings.project.suggested }, ...rest];
}

/** "Move to project…" in the Terminal actions sheet. */
export function MoveForm({ host, terminal, onDone, onCancel }: { host: Host; terminal: Terminal; onDone: () => void; onCancel: () => void }) {
  const { client, snapshot } = useRing();
  const { isLocked } = useAppLock();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Made for a move that then failed: the next try does not make another one.
  const made = useRef<{ name: string; id: string } | null>(null);
  const move = async (project: () => Promise<string>) => {
    if (busy || isLocked()) return;
    setBusy(true);
    setError(null);
    try {
      await client.moveTerminal(host.member.signKey, terminal.id, await project(), host.sessionEpoch ?? 0);
      onDone();
    } catch (e) {
      setError(projectError(e, host.member.name));
      setBusy(false);
    }
  };
  const create = async (name: string) => {
    if (made.current?.name !== name) made.current = { name, id: await client.createProject(name) };
    return made.current.id;
  };
  return (
    <ProjectPicker title={strings.project.moveTitle} options={moveOptions(snapshot.projects ?? [], terminal.suggestedProject)}
      selected={terminal.project ?? ''} busy={busy} error={error} onPick={(id) => void move(async () => id)}
      onCreate={(name) => void move(() => create(name))} onCancel={onCancel} />
  );
}
