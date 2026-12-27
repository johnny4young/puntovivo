import assert from 'node:assert/strict';
import { mkdir, mkdtemp, rm, utimes, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, it } from 'node:test';
import {
  buildIsFresh,
  ensureServerBuild,
  runtimeSourceFiles,
  serverBuildInvocation,
} from './ensure-server-build.mjs';

const tempRoots = [];
const requiredDeclarations = [
  path.join('dist', 'index.d.ts'),
  path.join('dist', 'services', 'audit-anchor.d.ts'),
  path.join('dist', 'desktop-main.d.ts'),
];

async function createServerFixture() {
  const root = await mkdtemp(path.join(tmpdir(), 'puntovivo-server-build-'));
  tempRoots.push(root);
  await mkdir(path.join(root, 'src', 'services', '__tests__'), { recursive: true });
  await mkdir(path.join(root, 'dist', 'services'), { recursive: true });
  await writeFile(path.join(root, 'package.json'), '{}');
  await writeFile(path.join(root, 'tsconfig.json'), '{}');
  await writeFile(path.join(root, 'src', 'index.ts'), 'export const ok = true;\n');
  await writeFile(path.join(root, 'src', 'index.test.ts'), 'throw new Error();\n');
  await writeFile(
    path.join(root, 'src', 'services', 'audit-anchor.ts'),
    'export const anchor = 1;\n'
  );
  await writeFile(
    path.join(root, 'src', 'services', '__tests__', 'audit-anchor.spec.ts'),
    'throw new Error();\n'
  );
  for (const rel of requiredDeclarations) {
    await writeFile(path.join(root, rel), 'export {};\n');
  }
  return root;
}

afterEach(async () => {
  await Promise.all(tempRoots.splice(0).map(root => rm(root, { recursive: true, force: true })));
});

describe('frescura de compilación de @puntovivo/server', () => {
  it('descubre fuentes TypeScript excluyendo *.test.ts y __tests__', async () => {
    const root = await createServerFixture();
    const files = runtimeSourceFiles(path.join(root, 'src')).map(file => path.relative(root, file));

    assert.deepEqual(files.sort(), [
      path.join('src', 'index.ts'),
      path.join('src', 'services', 'audit-anchor.ts'),
    ]);
  });

  it('requiere los tres archivos .d.ts exportados del servidor', async () => {
    for (const missing of requiredDeclarations) {
      const root = await createServerFixture();
      await rm(path.join(root, missing));
      assert.equal(buildIsFresh(root), false, `debe invalidar si falta ${missing}`);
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
      const root = await createServerFixture();
      for (const rel of requiredDeclarations) {
        await utimes(path.join(root, rel), oldTime, oldTime);
      }
      await utimes(path.join(root, touchedInput), newTime, newTime);
      assert.equal(buildIsFresh(root), false, `debe invalidar al modificar ${touchedInput}`);
    }
  });

  it('omite la recompilación cuando las tres declaraciones son más recientes que todas las entradas', async () => {
    const root = await createServerFixture();
    const oldTime = new Date('2026-01-01T00:00:00.000Z');
    const newTime = new Date('2026-01-02T00:00:00.000Z');

    for (const input of [
      path.join(root, 'package.json'),
      path.join(root, 'tsconfig.json'),
      ...runtimeSourceFiles(path.join(root, 'src')),
    ]) {
      await utimes(input, oldTime, oldTime);
    }
    for (const rel of requiredDeclarations) {
      await utimes(path.join(root, rel), newTime, newTime);
    }

    assert.equal(buildIsFresh(root), true);
    let spawned = false;
    const status = ensureServerBuild(root, () => {
      spawned = true;
      return { status: 0 };
    });
    assert.equal(status, 0);
    assert.equal(spawned, false);
  });

  it('recompila mediante el compilador de TypeScript en Node sin shell de plataforma', async () => {
    const root = await createServerFixture();
    await rm(path.join(root, 'dist', 'desktop-main.d.ts'));
    let observed;

    const status = ensureServerBuild(root, (command, args, options) => {
      observed = { command, args, options };
      return { status: 0 };
    });
    const expected = serverBuildInvocation(root);

    assert.equal(status, 0);
    assert.equal(observed.command, process.execPath);
    assert.deepEqual(observed.args, expected.args);
    assert.equal(observed.args[1], '-p');
    assert.equal(observed.args[2], path.join(root, 'tsconfig.json'));
    assert.equal(observed.options.cwd, root);
    assert.equal(observed.options.stdio, 'inherit');
  });
});
