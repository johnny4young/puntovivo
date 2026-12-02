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
// The runtime migrator reads only top-level SQL files and the journal; snapshots and stray files stay out.
const isRuntimeFile = source => {
  const path = relative(sourceDir, source);
  return (
    path === '' ||
    path === 'meta' ||
    path === `meta${sep}_journal.json` ||
    (!path.includes(sep) && path.endsWith('.sql'))
  );
};
cpSync(sourceDir, targetDir, { recursive: true, filter: isRuntimeFile });
