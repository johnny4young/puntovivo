import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import test from 'node:test';

// The handler needs the electron module, so it runs in a child process whose
// hooks stub electron and resolve the bundler-style imports.
test('a restore refuses a backup from a newer app version before stopping the server', () => {
  const source = `
    import assert from 'node:assert/strict';
    import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
    import { registerHooks } from 'node:module';
    import { tmpdir } from 'node:os';
    import { join } from 'node:path';
    import { fileURLToPath, pathToFileURL } from 'node:url';

    const scratch = mkdtempSync(join(tmpdir(), 'puntovivo-newer-backup-'));
    const backupPath = join(scratch, 'backup.db');
    globalThis.electronStub = {
      app: { getPath: () => scratch },
      dialog: { showOpenDialog: async () => ({ canceled: false, filePaths: [backupPath] }) },
    };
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
    const { handleRestoreDatabaseBackup } = await load('../ipc/backup/restore.ts');
    const { makeBackupIpcDeps } = await load('./helpers/backup-ipc-deps.ts');
    const { registerRole } = await load('./helpers/desktop-session.ts');

    try {
      const db = new Database(backupPath);
      db.exec('CREATE TABLE __drizzle_migrations (id INTEGER PRIMARY KEY)');
      db.exec('INSERT INTO __drizzle_migrations DEFAULT VALUES');
      db.exec('INSERT INTO __drizzle_migrations DEFAULT VALUES');
      db.close();
      await registerRole('admin');

      const restore = async bundled => {
        const migrationsPath = join(scratch, 'migrations-' + bundled);
        mkdirSync(join(migrationsPath, 'meta'), { recursive: true });
        const entries = Array.from({ length: bundled }, (_, idx) => ({ idx, tag: 'm' + idx }));
        writeFileSync(join(migrationsPath, 'meta', '_journal.json'), JSON.stringify({ entries }));
        let restarts = 0;
        const result = await handleRestoreDatabaseBackup(
          makeBackupIpcDeps({
            migrationsPath,
            runWithServerRestart: async () => { restarts++; },
          })
        );
        return { result, restarts };
      };

      const newer = await restore(1);
      assert.equal(newer.result.success, false);
      assert.match(newer.result.error, /newer version of Puntovivo/);
      assert.equal(newer.restarts, 0);

      const same = await restore(2);
      assert.equal(same.result.success, true, same.result.error);
      assert.equal(same.restarts, 1);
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
