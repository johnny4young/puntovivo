import assert from 'node:assert/strict';
import { mkdir, mkdtemp, rm, utimes, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, it } from 'node:test';
import {
  buildIsFresh,
  ensureServerBuild,
  runtimeSourceEntries,
  runtimeSourceFiles,
  serverBuildInvocation,
} from './ensure-server-build.mjs';

const tempRoots = [];
const requiredDeclarations = [
  path.join('dist', 'index.d.ts'),
  path.join('dist', 'services', 'audit-anchor.d.ts'),
  path.join('dist', 'desktop-main.d.ts'),
];

async function createWorkspaceFixture() {
  const workspace = await mkdtemp(path.join(tmpdir(), 'puntovivo-server-build-'));
  tempRoots.push(workspace);
  const serverDir = path.join(workspace, 'packages', 'server');
  const sharedDir = path.join(workspace, 'packages', 'shared');

  await mkdir(path.join(serverDir, 'src', 'services', '__tests__'), { recursive: true });
  await mkdir(path.join(serverDir, 'dist', 'services'), { recursive: true });
  await mkdir(path.join(sharedDir, 'src'), { recursive: true });

  await writeFile(path.join(serverDir, 'package.json'), '{"name":"@puntovivo/server"}');
  await writeFile(
    path.join(serverDir, 'tsconfig.json'),
    JSON.stringify({
      compilerOptions: {
        target: 'ES2022',
        module: 'ESNext',
        moduleResolution: 'bundler',
        outDir: './dist',
        rootDir: './src',
        strict: true,
        declaration: true,
      },
      include: ['src/**/*'],
      exclude: ['dist', '**/*.test.ts', '**/__tests__/**'],
    })
  );
  await writeFile(path.join(serverDir, 'src', 'index.ts'), 'export const ok = true;\n');
  await writeFile(path.join(serverDir, 'src', 'desktop-main.ts'), 'export const main = true;\n');
  await writeFile(path.join(serverDir, 'src', 'index.test.ts'), 'throw new Error();\n');
  await writeFile(
    path.join(serverDir, 'src', 'services', 'audit-anchor.ts'),
    'export const anchor = 1;\n'
  );
  await writeFile(
    path.join(serverDir, 'src', 'services', '__tests__', 'audit-anchor.spec.ts'),
    'throw new Error();\n'
  );

  await writeFile(path.join(sharedDir, 'package.json'), '{"name":"@puntovivo/shared"}');
  await writeFile(path.join(sharedDir, 'tsconfig.json'), '{}');
  await writeFile(path.join(sharedDir, 'src', 'money.ts'), 'export type Cents = number;\n');

  for (const rel of requiredDeclarations) {
    await writeFile(path.join(serverDir, rel), 'export {};\n');
  }
  return { workspace, serverDir, sharedDir };
}

async function setFreshTimestamps({ serverDir, sharedDir }, oldTime, newTime) {
  const inputs = [
    path.join(serverDir, 'package.json'),
    path.join(serverDir, 'tsconfig.json'),
    ...runtimeSourceEntries(path.join(serverDir, 'src')),
    path.join(sharedDir, 'package.json'),
    path.join(sharedDir, 'tsconfig.json'),
    ...runtimeSourceEntries(path.join(sharedDir, 'src')),
  ];
  // Touch leaf files before parent directories so directory mtimes stay pinned to oldTime.
  for (const input of [...inputs].reverse()) {
    await utimes(input, oldTime, oldTime);
  }
  for (const rel of requiredDeclarations) {
    await utimes(path.join(serverDir, rel), newTime, newTime);
  }
}

afterEach(async () => {
  await Promise.all(tempRoots.splice(0).map(root => rm(root, { recursive: true, force: true })));
});

describe('frescura de compilación de @puntovivo/server', () => {
  it('descubre fuentes TypeScript excluyendo *.test.ts y __tests__', async () => {
    const { serverDir } = await createWorkspaceFixture();
    const files = runtimeSourceFiles(path.join(serverDir, 'src')).map(file =>
      path.relative(serverDir, file)
    );

    assert.deepEqual(files.sort(), [
      path.join('src', 'desktop-main.ts'),
      path.join('src', 'index.ts'),
      path.join('src', 'services', 'audit-anchor.ts'),
    ]);
  });

  it('requiere los tres archivos .d.ts exportados del servidor', async () => {
    for (const missing of requiredDeclarations) {
      const { serverDir } = await createWorkspaceFixture();
      await rm(path.join(serverDir, missing));
      assert.equal(buildIsFresh(serverDir), false, `debe invalidar si falta ${missing}`);
    }
  });

  it('invalida la compilación cuando alguna declaración es más antigua que una entrada', async () => {
    const oldTime = new Date('2026-01-01T00:00:00.000Z');
    const newTime = new Date('2026-01-02T00:00:00.000Z');

    for (const touchedInput of [
      'package.json',
      'tsconfig.json',
      path.join('src', 'services', 'audit-anchor.ts'),
    ]) {
      const fixture = await createWorkspaceFixture();
      await setFreshTimestamps(fixture, oldTime, oldTime);
      await utimes(path.join(fixture.serverDir, touchedInput), newTime, newTime);
      assert.equal(
        buildIsFresh(fixture.serverDir),
        false,
        `debe invalidar al modificar ${touchedInput}`
      );
    }
  });

  it('invalida la compilación al eliminar un archivo fuente en packages/server/src', async () => {
    const oldTime = new Date('2026-01-01T00:00:00.000Z');
    const outputTime = new Date('2026-01-02T00:00:00.000Z');
    const fixture = await createWorkspaceFixture();
    const removable = path.join(fixture.serverDir, 'src', 'services', 'obsolete.ts');
    await writeFile(removable, 'export const obsolete = 1;\n');
    await setFreshTimestamps(fixture, oldTime, outputTime);
    assert.equal(buildIsFresh(fixture.serverDir), true);

    await rm(removable);
    assert.equal(
      buildIsFresh(fixture.serverDir),
      false,
      'eliminar un archivo fuente actualiza el mtime del directorio y debe invalidar la caché'
    );
  });

  it('invalida la compilación cuando cambian o se eliminan fuentes en packages/shared/src', async () => {
    const oldTime = new Date('2026-01-01T00:00:00.000Z');
    const outputTime = new Date('2026-01-02T00:00:00.000Z');
    const newerTime = new Date('2026-01-03T00:00:00.000Z');

    const editFixture = await createWorkspaceFixture();
    await setFreshTimestamps(editFixture, oldTime, outputTime);
    assert.equal(buildIsFresh(editFixture.serverDir), true);
    await utimes(path.join(editFixture.sharedDir, 'src', 'money.ts'), newerTime, newerTime);
    assert.equal(
      buildIsFresh(editFixture.serverDir),
      false,
      'modificar packages/shared/src debe invalidar las declaraciones del servidor'
    );

    const deleteFixture = await createWorkspaceFixture();
    const sharedExtra = path.join(deleteFixture.sharedDir, 'src', 'extra.ts');
    await writeFile(sharedExtra, 'export const extra = 1;\n');
    await setFreshTimestamps(deleteFixture, oldTime, outputTime);
    assert.equal(buildIsFresh(deleteFixture.serverDir), true);
    await rm(sharedExtra);
    assert.equal(
      buildIsFresh(deleteFixture.serverDir),
      false,
      'eliminar un archivo en packages/shared/src debe invalidar las declaraciones del servidor'
    );
  });

  it('omite la recompilación cuando las tres declaraciones son más recientes que todas las entradas', async () => {
    const fixture = await createWorkspaceFixture();
    const oldTime = new Date('2026-01-01T00:00:00.000Z');
    const newTime = new Date('2026-01-02T00:00:00.000Z');
    await setFreshTimestamps(fixture, oldTime, newTime);

    assert.equal(buildIsFresh(fixture.serverDir), true);
    let spawned = false;
    const status = ensureServerBuild(fixture.serverDir, () => {
      spawned = true;
      return { status: 0 };
    });
    assert.equal(status, 0);
    assert.equal(spawned, false);
  });

  it('recompila mediante el compilador de TypeScript con --noEmitOnError y sin shell de plataforma', async () => {
    const { serverDir } = await createWorkspaceFixture();
    await rm(path.join(serverDir, 'dist', 'desktop-main.d.ts'));
    let observed;

    const status = ensureServerBuild(serverDir, (command, args, options) => {
      observed = { command, args, options };
      return { status: 0 };
    });
    const expected = serverBuildInvocation(serverDir);

    assert.equal(status, 0);
    assert.equal(observed.command, process.execPath);
    assert.deepEqual(observed.args, expected.args);
    assert.equal(observed.args[1], '-p');
    assert.equal(observed.args[2], path.join(serverDir, 'tsconfig.json'));
    assert.equal(observed.args.includes('--noEmitOnError'), true);
    assert.equal(observed.options.cwd, serverDir);
    assert.equal(observed.options.stdio, 'inherit');
  });

  it('no envenena la caché de frescura cuando tsc falla con un error de tipos', async () => {
    const oldTime = new Date('2026-01-01T00:00:00.000Z');
    const staleOutputTime = new Date('2026-01-01T12:00:00.000Z');
    const fixture = await createWorkspaceFixture();
    await setFreshTimestamps(fixture, oldTime, staleOutputTime);
    await writeFile(
      path.join(fixture.serverDir, 'src', 'index.ts'),
      'export const broken: number = "not-a-number";\n'
    );

    const firstStatus = ensureServerBuild(fixture.serverDir);
    assert.notEqual(firstStatus, 0, 'la primera compilación con error de tipos debe fallar');
    assert.equal(
      buildIsFresh(fixture.serverDir),
      false,
      'un fallo de tsc no debe actualizar los mtimes de dist/*.d.ts ni marcar caché fresca'
    );

    const secondStatus = ensureServerBuild(fixture.serverDir);
    assert.notEqual(
      secondStatus,
      0,
      'una segunda ejecución tras el fallo debe volver a fallar en lugar de devolver 0'
    );
  });
});
