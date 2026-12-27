import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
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
    const script = `
      import { ScriptKind, withSourceFile } from ${JSON.stringify(helperPath)};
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
});
