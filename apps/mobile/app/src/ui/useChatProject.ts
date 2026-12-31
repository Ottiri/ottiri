// The Project of a new chat: what its folder suggests until the user chooses another one.
import { useCallback, useEffect, useRef, useState } from 'react';
import { useRing } from '../ring/context';
import type { NamedProject } from '../ring/types';
import { strings } from '../strings';

/** A Project, none (empty), or a new one that is made when the chat starts. */
export type Choice = { id: string } | { create: string };

export interface ChatProject {
  /** What the field shows; `null` while the computer is asked. */
  name: string | null;
  /** It is the folder's own, nobody chose it. */
  followed: boolean;
  suggested?: NamedProject;
  choice: Choice | null;
  choose(c: Choice): void;
  /** What `startChat` gets; `undefined`: the chat follows its folder. */
  resolve(): Promise<string | undefined>;
}

export function useChatProject(hostKey: string | undefined, folder: string | undefined, supported: boolean, from: string): ChatProject {
  const { client, snapshot } = useRing();
  const [choice, setChoice] = useState<Choice | null>(from ? { id: from } : null);
  const [asked, setAsked] = useState<{ of: string; project?: NamedProject } | null>(null);
  // Made for a start that then failed: the next one does not make another.
  const made = useRef<{ name: string; id: string } | null>(null);
  const key = supported && hostKey && folder ? `${hostKey} ${folder}` : null;
  useEffect(() => {
    if (!key || !hostKey || !folder) return undefined;
    const abort = new AbortController();
    const done = (project?: NamedProject) => { if (!abort.signal.aborted) setAsked({ of: key, project }); };
    // Without an answer the chat still follows its folder.
    client.projectsAt(hostKey, [folder], abort.signal).then(([project]) => done(project), () => done());
    return () => abort.abort();
  }, [client, key, hostKey, folder]);
  const suggested = asked?.of === key ? asked?.project : undefined;
  const nameOf = (id: string) => (id === '' ? strings.project.none
    : snapshot.projects?.find((p) => p.id === id)?.name ?? (suggested?.id === id ? suggested.name : strings.project.none));
  const name = !choice ? (asked?.of === key ? suggested?.name ?? strings.project.none : null)
    : 'create' in choice ? choice.create : nameOf(choice.id);
  const resolve = useCallback(async () => {
    if (!choice || !supported) return undefined;
    if ('create' in choice) {
      if (made.current?.name !== choice.create) made.current = { name: choice.create, id: await client.createProject(choice.create) };
      return made.current.id;
    }
    return choice.id !== '' && choice.id === suggested?.id ? undefined : choice.id;
  }, [client, choice, supported, suggested]);
  return { name, followed: choice === null, suggested, choice, choose: setChoice, resolve };
}
