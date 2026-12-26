// In-memory native filesystem boundary. move deliberately deletes the destination BEFORE
// a failure, matching Expo's native overwrite semantics (not an atomic-rename fiction).
export const appearanceFiles = {
  data: new Map<string, string>(),
  failRead: new Set<string>(),
  failWrite: new Set<string>(),
  failMoveBefore: new Set<string>(),
  failMoveAfterDeletion: new Set<string>(),
  failDelete: new Set<string>(),
  moves: [] as string[],
  reset() {
    this.data.clear(); this.failRead.clear(); this.failWrite.clear();
    this.failMoveBefore.clear(); this.failMoveAfterDeletion.clear(); this.failDelete.clear(); this.moves = [];
  },
};
export const Paths = { document: 'document' };
export class File {
  uri: string;
  constructor(...parts: (string | File)[]) {
    this.uri = parts.map((part) => typeof part === 'string' ? part : part.uri).join('/');
  }
  get exists() { return appearanceFiles.data.has(this.uri); }
  textSync() {
    if (appearanceFiles.failRead.has(this.uri)) throw new Error('read failed');
    const content = appearanceFiles.data.get(this.uri);
    if (content === undefined) throw new Error('missing');
    return content;
  }
  write(content: string) {
    if (appearanceFiles.failWrite.has(this.uri)) throw new Error('write failed');
    appearanceFiles.data.set(this.uri, content);
  }
  async move(destination: File, options: { overwrite: boolean }) {
    appearanceFiles.moves.push(destination.uri);
    if (appearanceFiles.failMoveBefore.has(destination.uri)) throw new Error('move failed');
    if (options.overwrite) appearanceFiles.data.delete(destination.uri);
    if (appearanceFiles.failMoveAfterDeletion.has(destination.uri)) throw new Error('move failed after deletion');
    appearanceFiles.data.set(destination.uri, this.textSync());
    appearanceFiles.data.delete(this.uri);
    this.uri = destination.uri;
  }
  delete() {
    if (appearanceFiles.failDelete.has(this.uri)) throw new Error('delete failed');
    appearanceFiles.data.delete(this.uri);
  }
}
