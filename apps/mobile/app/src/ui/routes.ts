// The routes of an opened Terminal (both views of one Terminal live under the same prefix;
// switching between them replaces the screen, so Back returns to the Inbox), a Project's
// past sessions and a new chat.

const seg = (s: string) => encodeURIComponent(s);

/** The Chat View of a Terminal. */
export function chatRoute(hostKey: string, id: string): string {
  return `/terminal/${seg(hostKey)}/${seg(id)}`;
}

/** The Terminal View of a Terminal. */
export function terminalViewRoute(hostKey: string, id: string): string {
  return `/terminal/${seg(hostKey)}/${seg(id)}/raw`;
}

/** The Agent access screen of an agent Terminal. */
export function accessRoute(hostKey: string, id: string): string {
  return `/terminal/${seg(hostKey)}/${seg(id)}/access`;
}

/** The Artifacts of an agent Terminal. */
export function artifactsRoute(hostKey: string, id: string): string {
  return `/terminal/${seg(hostKey)}/${seg(id)}/artifacts`;
}

/** One Artifact, opened from an agent Terminal. */
export function artifactRoute(hostKey: string, id: string, artifact: string): string {
  return `/terminal/${seg(hostKey)}/${seg(id)}/artifact?artifact=${seg(artifact)}`;
}

/** Whether the Terminal View route exists: the Chat View shows its "Terminal" button. */
export const terminalViewAvailable = true;

const q = (s: string) => encodeURIComponent(s);

/** A Project's past sessions. The path and name go in the query string, encoded. */
export function projectRoute(hostKey: string, path: string, name: string): string {
  return `/project/${seg(hostKey)}?path=${q(path)}&name=${q(name)}`;
}

/** A new chat, with the Host and Project picked when they can be ("New chat here"). */
export function newChatRoute(hostKey?: string, path?: string): string {
  if (!hostKey) {
    return '/new';
  }
  return path ? `/new?host=${q(hostKey)}&path=${q(path)}` : `/new?host=${q(hostKey)}`;
}

/** A new chat in a Project, on one of the computers that have it. */
export function newProjectChatRoute(project: string): string {
  return `/new?project=${q(project)}`;
}
