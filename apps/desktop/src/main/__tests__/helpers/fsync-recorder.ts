import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';

export interface SyncedPath {
  path: string;
  /** Open flags of the descriptor that was synced; Windows needs a writable one. */
  flags: string;
}

/** Records every path fsynced through `node:fs` until `restore()` runs. */
export function recordSyncedPaths(): { synced: SyncedPath[]; restore: () => void } {
  const original = { openSync: fs.openSync, fsyncSync: fs.fsyncSync };
  const opened = new Map<number, SyncedPath>();
  const synced: SyncedPath[] = [];
  fs.openSync = ((path: fs.PathLike, flags?: fs.OpenMode, mode?: fs.Mode | null) => {
    const descriptor = original.openSync(path, flags ?? 'r', mode);
    opened.set(descriptor, { path: String(path), flags: String(flags ?? 'r') });
    return descriptor;
  }) as typeof fs.openSync;
  fs.fsyncSync = ((descriptor: number) => {
    synced.push(opened.get(descriptor) ?? { path: `fd:${descriptor}`, flags: '?' });
    original.fsyncSync(descriptor);
  }) as typeof fs.fsyncSync;
  syncBuiltinESMExports();
  return {
    synced,
    restore: () => {
      Object.assign(fs, original);
      syncBuiltinESMExports();
    },
  };
}
