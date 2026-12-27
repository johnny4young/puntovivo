import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { runInNewContext } from 'node:vm';
import {
  ScriptKind,
  SyntaxKind,
  getModifiers,
  isFunctionDeclaration,
  isStringLiteralLike,
  transpileToCommonJs,
  withSourceFile,
  withTsApi,
} from './lib/ts-ast.mjs';

describe('helper AST de TypeScript 7 (scripts/lib/ts-ast.mjs)', () => {
  it('analiza múltiples archivos en una sola sesión con withTsApi y libera sus recursos', () => {
    const found = withTsApi(session => {
      const names = [];
      for (const [fileName, source] of [
        ['a.ts', 'export async function alpha() { return `ok`; }\n'],
        ['b.tsx', 'export function beta() { return <div>{"hola"}</div>; }\n'],
      ]) {
        const sf = session.parseFile(
          fileName,
          source,
          fileName.endsWith('.tsx') ? ScriptKind.TSX : ScriptKind.TS
        );
        const visit = node => {
          if (isFunctionDeclaration(node) && node.name) {
            const mods = getModifiers(node);
            const isAsync = mods?.some(m => m.kind === SyntaxKind.AsyncKeyword) ?? false;
            names.push({ name: node.name.text, isAsync });
          }
          if (isStringLiteralLike(node)) {
            names.push({ literal: node.text });
          }
          node.forEachChild(visit);
        };
        visit(sf);
      }
      return names;
    });

    assert.deepEqual(found, [
      { name: 'alpha', isAsync: true },
      { literal: 'ok' },
      { name: 'beta', isAsync: false },
      { literal: 'hola' },
    ]);
  });

  it('analiza un archivo individual con withSourceFile', () => {
    const lineCount = withSourceFile(
      'single.ts',
      'const a = 1;\nconst b = 2;\n',
      ScriptKind.TS,
      sf => {
        return sf.statements.length;
      }
    );
    assert.equal(lineCount, 2);
  });

  it('transpila TypeScript a CommonJS ejecutable con transpileToCommonJs', () => {
    const compiled = transpileToCommonJs(
      'export function sum(a: number, b: number): number { return a + b; }\n'
    );
    const exports = {};
    runInNewContext(compiled, { exports });
    assert.equal(typeof exports.sum, 'function');
    assert.equal(exports.sum(2, 3), 5);
  });

  it('cierra el worker nativo limpiamente sin dejar handles colgados al terminar el proceso', () => {
    const helperPath = fileURLToPath(new URL('./lib/ts-ast.mjs', import.meta.url));
    const helperUrl = pathToFileURL(helperPath).href;
    assert.ok(helperUrl.startsWith('file://'));
    const script = `
      import { ScriptKind, withSourceFile } from ${JSON.stringify(helperUrl)};
      const count = withSourceFile('probe.ts', 'export const x: number = 42;', ScriptKind.TS, sf => sf.statements.length);
      if (count !== 1) process.exit(2);
    `;
    const result = spawnSync(process.execPath, ['--input-type=module', '-e', script], {
      encoding: 'utf8',
      timeout: 10_000,
    });
    assert.equal(result.signal, null, 'el proceso hijo no debe expirar por handles abiertos');
    assert.equal(result.status, 0, result.stderr);
  });

  it('cierra el worker y libera todos los handles aunque dispose() lance un error', () => {
    const events = [];
    const disposeError = new Error('fallo al liberar handle 1');
    const fakeApi = {
      createSourceFile(fileName) {
        return {
          sourceFile: { fileName },
          dispose() {
            events.push(`dispose:${fileName}`);
            if (fileName === 'a.ts') throw disposeError;
          },
        };
      },
      close() {
        events.push('close');
      },
    };

    assert.throws(
      () =>
        withTsApi(
          session => {
            session.parseFile('a.ts', 'export const a = 1;');
            session.parseFile('b.ts', 'export const b = 2;');
          },
          () => fakeApi
        ),
      error => error === disposeError
    );

    assert.deepEqual(events, ['dispose:a.ts', 'dispose:b.ts', 'close']);
  });

  it('preserva el error principal y cierra el worker si dispose() también falla', () => {
    const events = [];
    const primaryError = new Error('error principal en el callback');
    const fakeApi = {
      createSourceFile(fileName) {
        return {
          sourceFile: { fileName },
          dispose() {
            events.push(`dispose:${fileName}`);
            if (fileName === 'a.ts') throw new Error('fallo secundario de dispose');
          },
        };
      },
      close() {
        events.push('close');
      },
    };

    assert.throws(
      () =>
        withTsApi(
          session => {
            session.parseFile('a.ts', 'export const a = 1;');
            session.parseFile('b.ts', 'export const b = 2;');
            throw primaryError;
          },
          () => fakeApi
        ),
      error => error === primaryError
    );

    assert.deepEqual(events, ['dispose:a.ts', 'dispose:b.ts', 'close']);
  });

  it('no enmascara el error principal ni el primer error de dispose si api.close() también falla', () => {
    const primaryError = new Error('error principal');
    const disposeError = new Error('primer error de dispose');
    const closeError = new Error('error al cerrar api');

    const makeFakeApi = failDispose => ({
      createSourceFile() {
        return {
          sourceFile: {},
          dispose() {
            if (failDispose) throw disposeError;
          },
        };
      },
      close() {
        throw closeError;
      },
    });

    assert.throws(
      () =>
        withTsApi(
          session => {
            session.parseFile('a.ts', 'export const a = 1;');
            throw primaryError;
          },
          () => makeFakeApi(true)
        ),
      error => error === primaryError
    );

    assert.throws(
      () =>
        withTsApi(
          session => {
            session.parseFile('a.ts', 'export const a = 1;');
          },
          () => makeFakeApi(true)
        ),
      error => error === disposeError
    );

    assert.throws(
      () =>
        withTsApi(
          session => {
            session.parseFile('a.ts', 'export const a = 1;');
          },
          () => makeFakeApi(false)
        ),
      error => error === closeError
    );
  });
});
