import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import test from 'node:test';

// The handler needs the electron module, so it runs in a child process whose
// hooks stub electron and resolve the bundler-style imports.
test('the listing flags copies that do not open with the current key and keeps the files', () => {
  const source = `
    import assert from 'node:assert/strict';
    import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
    import { registerHooks } from 'node:module';
    import { tmpdir } from 'node:os';
    import { join } from 'node:path';
    import { fileURLToPath, pathToFileURL } from 'node:url';

    const scratch = mkdtempSync(join(tmpdir(), 'puntovivo-premig-listing-'));
    globalThis.electronStub = { app: { getPath: () => scratch }, dialog: {} };
    registerHooks({
      resolve(specifier, context, nextResolve) {
        if (specifier === 'electron') {
          return {
            url: 'data:text/javascript,export const { app, dialog } = globalThis.electronStub;',
            shortCircuit: true,
          };
        }
        if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
          const target = fileURLToPath(new URL(specifier, context.parentURL));
          for (const candidate of [target.replace(/\\.js$/, '.ts'), join(target, 'index.ts')]) {
            if (candidate !== target && existsSync(candidate)) {
              return nextResolve(pathToFileURL(candidate).href, context);
            }
          }
        }
        return nextResolve(specifier, context);
      },
      load(url, context, nextLoad) {
        if (url.includes('/i18n/locales/')) {
          const json = readFileSync(fileURLToPath(url), 'utf8');
          return { format: 'module', source: 'export default ' + json, shortCircuit: true };
        }
        return nextLoad(url, context);
      },
    });

    const load = path => import(new URL(path, ${JSON.stringify(import.meta.url)}).href);
    const { default: Database } = await import(
      ${JSON.stringify(import.meta.resolve('better-sqlite3'))}
    );
    const { handleListPreMigrationBackups } = await load('../ipc/backup/restore.ts');
    const { applySqlCipherKey } = await load('../backup/backup-bundle/encryption.ts');
    const { makeBackupIpcDeps } = await load('./helpers/backup-ipc-deps.ts');
    const { registerRole } = await load('./helpers/desktop-session.ts');

    try {
      const currentKey = 'b'.repeat(64);
      const backupDir = join(scratch, 'pre-migration');
      mkdirSync(backupDir);
      const write = (applied, key) => {
        const filename =
          'puntovivo-pre-migration-m' + applied + '-v1.22.0-2026-06-01T12-00-00-000Z-abcd1234.db';
        const db = new Database(join(backupDir, filename));
        applySqlCipherKey(db, key);
        db.exec('CREATE TABLE t (id INTEGER)');
        db.close();
      };
      write(1, currentKey);
      write(2, 'a'.repeat(64));
      write(3, undefined);
      await registerRole('admin');

      const before = readdirSync(backupDir).sort();
      const result = await handleListPreMigrationBackups(
        makeBackupIpcDeps({
          dbPath: join(scratch, 'local.db'),
          resolveDatabaseEncryptionKey: async () => currentKey,
        })
      );
      assert.equal(result.success, true, result.error);
      assert.deepEqual(
        result.backups.map(entry => [entry.filename.slice(24, 26), entry.restorable]),
        [['m3', false], ['m2', false], ['m1', true]]
      );
      assert.deepEqual(readdirSync(backupDir).sort(), before);
    } finally {
      rmSync(scratch, { recursive: true, force: true });
    }
  `;
  const child = spawnSync(
    process.execPath,
    ['--experimental-strip-types', '--input-type=module', '-e', source],
    {
      encoding: 'utf8',
      timeout: 20_000,
      env: { ...process.env, NODE_ENV: 'test', PUNTOVIVO_LOG_LEVEL: 'silent' },
    }
  );
  assert.equal(child.error, undefined);
  assert.equal(child.status, 0, `${child.stderr}\n${child.stdout}`);
});
