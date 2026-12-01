import { cpSync, existsSync, mkdirSync, rmSync } from 'node:fs';
import { relative, resolve, sep } from 'node:path';

const sourceDir = resolve(import.meta.dirname, '..', 'src', 'db', 'migrations');
const targetDir = resolve(import.meta.dirname, '..', 'dist', 'db', 'migrations');

if (!existsSync(sourceDir)) {
  throw new Error(`Missing migrations source directory: ${sourceDir}`);
}

// Start clean so a snapshot copied by an older build cannot linger in dist.
rmSync(targetDir, { recursive: true, force: true });
mkdirSync(targetDir, { recursive: true });
// The runtime migrator reads only the SQL files and the journal; snapshots are generator input.
const isRuntimeFile = source => {
  const path = relative(sourceDir, source);
  return (
    path === '' || path === 'meta' || path.endsWith('.sql') || path === `meta${sep}_journal.json`
  );
};
cpSync(sourceDir, targetDir, { recursive: true, filter: isRuntimeFile });
