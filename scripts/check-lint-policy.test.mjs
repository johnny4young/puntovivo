import { strict as assert } from 'node:assert';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { createRequire } from 'node:module';
import { spawnSync } from 'node:child_process';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const root = new URL('../', import.meta.url);
const rootPath = fileURLToPath(root);
const rootPackage = JSON.parse(readFileSync(new URL('package.json', root), 'utf8'));
const webPackage = JSON.parse(readFileSync(new URL('apps/web/package.json', root), 'utf8'));
const serverPackage = JSON.parse(
  readFileSync(new URL('packages/server/package.json', root), 'utf8')
);
const desktopPackage = JSON.parse(readFileSync(new URL('apps/desktop/package.json', root), 'utf8'));
const oxlintConfig = JSON.parse(readFileSync(new URL('.oxlintrc.json', root), 'utf8'));
const parity = JSON.parse(readFileSync(new URL('config/oxlint-parity.json', root), 'utf8'));
const oxlintConfigPath = fileURLToPath(new URL('.oxlintrc.json', root));
const oxlintPackagePath = require.resolve('oxlint/package.json');
const oxlintBin = join(dirname(oxlintPackagePath), 'bin', 'oxlint');

const WORKSPACE_CWD = {
  web: join(rootPath, 'apps', 'web'),
  server: join(rootPath, 'packages', 'server'),
  desktop: join(rootPath, 'apps', 'desktop'),
  root: rootPath,
};

function runWorkspaceFixture({
  workspace,
  parentDir,
  subDir = '',
  fileName = 'fixture.ts',
  source,
}) {
  // Non-dot prefix: TypeScript tsconfig include wildcards skip dot-prefixed directories.
  const fixtureDir = mkdtempSync(join(parentDir, '__oxlint_policy_test__-'));
  const targetDir = subDir ? join(fixtureDir, subDir) : fixtureDir;
  if (subDir) mkdirSync(targetDir, { recursive: true });
  const fixturePath = join(targetDir, fileName);
  writeFileSync(fixturePath, source);

  try {
    const cwd = WORKSPACE_CWD[workspace];
    const configArg = workspace === 'root' ? oxlintConfigPath : join('..', '..', '.oxlintrc.json');
    const result = spawnSync(process.execPath, [oxlintBin, '--config', configArg, fixturePath], {
      cwd,
      encoding: 'utf8',
    });
    return {
      status: result.status,
      output: `${result.stdout}\n${result.stderr}`,
    };
  } finally {
    rmSync(fixtureDir, { recursive: true, force: true });
  }
}

function assertFixtureRejected(opts, diagnostic) {
  const { status, output } = runWorkspaceFixture(opts);
  assert.equal(
    status,
    1,
    `expected rejection for ${opts.fileName ?? 'fixture.ts'}, got:\n${output}`
  );
  assert.match(output, diagnostic);
}

function assertFixtureAccepted(opts) {
  const { status, output } = runWorkspaceFixture(opts);
  assert.equal(
    status,
    0,
    `expected acceptance for ${opts.fileName ?? 'fixture.ts'}, got:\n${output}`
  );
}

function expandRootScript(name) {
  return rootPackage.scripts[name].replace(/pnpm run (ci:[\w:]+)/g, (reference, nested) =>
    rootPackage.scripts[nested] === undefined ? reference : expandRootScript(nested)
  );
}

test('Oxlint es la única autoridad de lint y los paquetes de ESLint fueron retirados', () => {
  assert.equal(rootPackage.devDependencies.oxlint, '^1.99.0');
  assert.equal(rootPackage.devDependencies['oxlint-tsgolint'], '^7.1.2000');
  assert.equal(rootPackage.devDependencies['oxlint-plugin-eslint'], '^1.99.0');
  assert.equal(rootPackage.devDependencies['eslint-plugin-oxlint'], undefined);

  for (const legacyScript of [
    'lint:fast',
    'lint:fast:web',
    'lint:fast:server',
    'lint:fast:desktop',
    'lint:fast:e2e',
  ]) {
    assert.equal(rootPackage.scripts[legacyScript], undefined, legacyScript);
  }
  assert.equal(rootPackage.scripts['lint:e2e'], 'oxlint e2e');
  assert.ok(rootPackage.scripts.lint.includes('pnpm --filter @puntovivo/web run lint'));
  assert.ok(rootPackage.scripts.lint.includes('pnpm --filter @puntovivo/server run lint'));
  assert.ok(rootPackage.scripts.lint.includes('pnpm --filter @puntovivo/desktop run lint'));
  assert.ok(rootPackage.scripts.lint.includes('pnpm run lint:e2e'));

  assert.equal(
    webPackage.scripts.lint,
    'oxlint --config ../../.oxlintrc.json src vite.config.ts vitest.config.ts'
  );
  assert.equal(serverPackage.scripts.lint, 'oxlint --config ../../.oxlintrc.json src');
  assert.equal(desktopPackage.scripts.prelint, 'node ../../scripts/ensure-server-build.mjs');
  assert.equal(desktopPackage.scripts.lint, 'oxlint --config ../../.oxlintrc.json src');

  const ciWeb = expandRootScript('ci:web');
  const ciServer = expandRootScript('ci:server');
  const ciDesktop = expandRootScript('ci:desktop');
  assert.ok(ciWeb.includes('pnpm run lint:e2e'));
  assert.ok(ciWeb.includes('pnpm --filter @puntovivo/web run lint'));
  assert.ok(ciServer.includes('pnpm --filter @puntovivo/server run lint'));
  assert.ok(ciDesktop.includes('pnpm --filter @puntovivo/desktop run lint'));
  assert.ok(
    ciDesktop.indexOf('pnpm --filter @puntovivo/server run build') <
      ciDesktop.indexOf('pnpm --filter @puntovivo/desktop run lint'),
    'desktop lint must run after @puntovivo/server build'
  );

  for (const legacyConfig of [
    'apps/web/eslint.config.js',
    'packages/server/eslint.config.js',
    'apps/desktop/eslint.config.js',
  ]) {
    assert.equal(existsSync(new URL(legacyConfig, root)), false, legacyConfig);
  }

  for (const manifest of [rootPackage, webPackage, serverPackage, desktopPackage]) {
    for (const removedDep of [
      'eslint',
      '@eslint/js',
      'typescript-eslint',
      'eslint-plugin-react-hooks',
      'eslint-plugin-react-refresh',
      'globals',
      '@typescript/native',
    ]) {
      assert.equal(manifest.devDependencies?.[removedDep], undefined, removedDep);
    }
  }
});

test('config/oxlint-parity.json registra autoridad Oxlint, type-aware y brechas aceptadas', () => {
  assert.equal(parity.authority, 'oxlint');
  assert.equal(parity.fastGate, null);
  assert.equal(parity.typeAware, true);
  assert.equal(parity.typeAwareEngine, 'oxlint-tsgolint');
  assert.deepEqual(parity.compiler, {
    package: 'typescript',
    version: '7.1.2',
  });
  assert.deepEqual(parity.toolingApi, {
    package: 'typescript',
    subpaths: ['typescript/sync', 'typescript/ast'],
    version: '7.1.2',
  });
  assert.deepEqual(parity.eslintOnlyContracts, []);
  assert.deepEqual(
    parity.acceptedGaps.map(gap => gap.eslint),
    ['react-hooks/config', 'react-hooks/gating']
  );

  assert.equal(oxlintConfig.options.typeAware, true);
  assert.equal(oxlintConfig.options.denyWarnings, true);
  assert.equal(oxlintConfig.options.respectEslintDisableDirectives, true);
  assert.deepEqual(oxlintConfig.plugins, ['typescript', 'react']);
  assert.deepEqual(oxlintConfig.jsPlugins, [
    { name: 'eslint-js', specifier: 'oxlint-plugin-eslint' },
  ]);
  assert.equal(oxlintConfig.categories.correctness, 'error');
  assert.equal(oxlintConfig.rules['react/unsupported-syntax'], 'error');
  assert.equal(oxlintConfig.rules['typescript/ban-ts-comment'], 'error');
  assert.equal(oxlintConfig.rules['prefer-const'], 'error');
});

test('los 5 selectores AST personalizados rechazan violaciones en apps/web/src y permiten usos válidos y tests', () => {
  const webSrc = join(rootPath, 'apps', 'web', 'src');

  // 1-3: hardcoded title, placeholder, aria-label
  for (const [attr, sample] of [
    ['title', 'export const A = () => <button title="Save changes" />;\n'],
    ['placeholder', 'export const A = () => <input placeholder="Search products" />;\n'],
    ['aria-label', 'export const A = () => <button aria-label="Close modal" />;\n'],
  ]) {
    assertFixtureRejected(
      { workspace: 'web', parentDir: webSrc, fileName: 'fixture.tsx', source: sample },
      new RegExp(`Hardcoded JSX \`${attr}\` attribute`)
    );
    assertFixtureAccepted({
      workspace: 'web',
      parentDir: webSrc,
      fileName: 'fixture.test.tsx',
      source: sample,
    });
    assertFixtureAccepted({
      workspace: 'web',
      parentDir: webSrc,
      subDir: '__tests__',
      fileName: 'fixture.tsx',
      source: sample,
    });
  }

  assertFixtureAccepted({
    workspace: 'web',
    parentDir: webSrc,
    fileName: 'fixture.tsx',
    source: [
      'declare function t(key: string): string;',
      'export const A = () => (',
      '  <button title={t("common:save")} aria-label={t("common:close")}>',
      '    <input placeholder={t("common:search")} />',
      '  </button>',
      ');',
      '',
    ].join('\n'),
  });

  // 4: inline onError calling toast.* vs onErrorToast
  assertFixtureRejected(
    {
      workspace: 'web',
      parentDir: webSrc,
      fileName: 'fixture.ts',
      source: [
        'declare const toast: { error: (v: unknown) => void };',
        'export const opts = { onError: () => toast.error("boom") };',
        '',
      ].join('\n'),
    },
    /onErrorToast/
  );
  assertFixtureAccepted({
    workspace: 'web',
    parentDir: webSrc,
    fileName: 'fixture.ts',
    source: [
      'declare function onErrorToast(a: unknown, b: unknown, c: unknown): () => void;',
      'export const opts = { onError: onErrorToast(null, null, { titleKey: "x" }) };',
      '',
    ].join('\n'),
  });

  // 5: void mutation.mutateAsync(...) vs mutation.mutate(...)
  assertFixtureRejected(
    {
      workspace: 'web',
      parentDir: webSrc,
      fileName: 'fixture.ts',
      source: [
        'declare const mutation: { mutateAsync: () => Promise<void> };',
        'export function run() { void mutation.mutateAsync(); }',
        '',
      ].join('\n'),
    },
    /mutation\.mutate/
  );
  assertFixtureAccepted({
    workspace: 'web',
    parentDir: webSrc,
    fileName: 'fixture.ts',
    source: [
      'declare const mutation: { mutate: () => void };',
      'export function run() { mutation.mutate(); }',
      '',
    ].join('\n'),
  });
});

test('no-restricted-imports protege packages/server/src/services/sequential-allocation.ts', () => {
  const targetRel = 'packages/server/src/services/sequential-allocation.ts';
  assert.equal(existsSync(join(rootPath, targetRel)), true);

  const override = oxlintConfig.overrides.find(({ files }) => files.includes(targetRel));
  assert.ok(override, 'expected sequential-allocation.ts override in .oxlintrc.json');
  assert.ok(override.rules['no-restricted-imports'], 'expected no-restricted-imports rule');

  // Exercise the exact committed override rule in an isolated temp root mirroring the tracked path.
  const tempRoot = mkdtempSync(join(tmpdir(), 'puntovivo-seq-alloc-'));
  try {
    const targetFile = join(tempRoot, targetRel);
    mkdirSync(dirname(targetFile), { recursive: true });
    const configPath = join(tempRoot, '.oxlintrc.json');
    writeFileSync(
      configPath,
      JSON.stringify({
        plugins: ['typescript'],
        overrides: [override],
        options: { denyWarnings: true },
      })
    );

    const serverCwd = join(tempRoot, 'packages', 'server');
    const relativeConfig = join('..', '..', '.oxlintrc.json');

    for (const badImport of [
      '../application',
      '../trpc',
      '../application/sales',
      '../trpc/routers/sales',
    ]) {
      writeFileSync(targetFile, `import { x } from '${badImport}';\nexport const y = x;\n`);
      const res = spawnSync(process.execPath, [oxlintBin, '--config', relativeConfig, 'src'], {
        cwd: serverCwd,
        encoding: 'utf8',
      });
      assert.equal(
        res.status,
        1,
        `expected rejection for ${badImport}:\n${res.stdout}\n${res.stderr}`
      );
      assert.match(`${res.stdout}\n${res.stderr}`, /no-restricted-imports/);
    }

    writeFileSync(targetFile, `import { x } from '../lib/foo';\nexport const y = x;\n`);
    const okRes = spawnSync(process.execPath, [oxlintBin, '--config', relativeConfig, 'src'], {
      cwd: serverCwd,
      encoding: 'utf8',
    });
    assert.equal(okRes.status, 0, `${okRes.stdout}\n${okRes.stderr}`);
  } finally {
    rmSync(tempRoot, { recursive: true, force: true });
  }
});

test('las reglas recomendadas portadas y avisos promovidos bloquean en packages/server/src', () => {
  const serverSrc = join(rootPath, 'packages', 'server', 'src');
  const cases = [
    ['// @ts-ignore\nexport const x = 1;\n', /ban-ts-comment/],
    ['let x = 1;\nexport { x };\n', /prefer-const/],
    ['var x = 1;\nexport { x };\n', /no-var/],
    ['export function f(flag: boolean) { if (flag) {} }\n', /no-empty/],
    ['export const arr = new Array();\n', /no-array-constructor/],
    ['export namespace Bad { export const x = 1; }\n', /no-namespace/],
    ['export const oct = 071;\n', /octal/i],
  ];
  for (const [source, pattern] of cases) {
    assertFixtureRejected({ workspace: 'server', parentDir: serverSrc, source }, pattern);
  }
});

test('las reglas nativas de React Compiler bloquean violaciones y aceptan componentes puros en apps/web/src', () => {
  const webSrc = join(rootPath, 'apps', 'web', 'src');
  assertFixtureRejected(
    {
      workspace: 'web',
      parentDir: webSrc,
      fileName: 'fixture.tsx',
      source: 'export function Bad() { return <div>{new Date().toISOString()}</div>; }\n',
    },
    /react\(purity\)/
  );
  assertFixtureRejected(
    {
      workspace: 'web',
      parentDir: webSrc,
      fileName: 'fixture.tsx',
      source: [
        'import { useRef } from "react";',
        'export function Bad() {',
        '  const ref = useRef(0);',
        '  return <div>{ref.current}</div>;',
        '}',
        '',
      ].join('\n'),
    },
    /react\(refs\)/
  );
  assertFixtureRejected(
    {
      workspace: 'web',
      parentDir: webSrc,
      fileName: 'fixture.tsx',
      source: 'export function Bad() { const x = eval("1"); return <div>{String(x)}</div>; }\n',
    },
    /react\(unsupported-syntax\)/
  );
  assertFixtureAccepted({
    workspace: 'web',
    parentDir: webSrc,
    fileName: 'fixture.tsx',
    source: [
      'import { useState } from "react";',
      'export function Good() {',
      '  const [iso] = useState(() => new Date().toISOString());',
      '  return <div>{iso}</div>;',
      '}',
      '',
    ].join('\n'),
  });
});

test('el motor type-aware (oxlint-tsgolint) aplica reglas tipadas, alias tsconfig y excepciones seguras', () => {
  const webSrc = join(rootPath, 'apps', 'web', 'src');
  const serverSrc = join(rootPath, 'packages', 'server', 'src');

  // Floating promise rejected vs awaited accepted (web & server)
  assertFixtureRejected(
    {
      workspace: 'web',
      parentDir: webSrc,
      source: 'export function bad() { Promise.resolve(1); }\n',
    },
    /no-floating-promises/
  );
  assertFixtureAccepted({
    workspace: 'web',
    parentDir: webSrc,
    source: 'export async function good() { await Promise.resolve(1); }\n',
  });
  assertFixtureRejected(
    {
      workspace: 'server',
      parentDir: serverSrc,
      source: 'export function bad() { Promise.resolve(1); }\n',
    },
    /no-floating-promises/
  );

  // React Router NavigateFunction allowlisted
  assertFixtureAccepted({
    workspace: 'web',
    parentDir: webSrc,
    fileName: 'fixture.tsx',
    source: [
      'import { useNavigate } from "react-router";',
      'export function NavButton() {',
      '  const navigate = useNavigate();',
      '  return <button type="button" onClick={() => navigate("/sales")}>ok</button>;',
      '}',
      '',
    ].join('\n'),
  });

  // require-array-sort-compare on number[]
  assertFixtureRejected(
    {
      workspace: 'web',
      parentDir: webSrc,
      source: 'export function bad(xs: number[]) { return [...xs].sort(); }\n',
    },
    /require-array-sort-compare/
  );
  assertFixtureAccepted({
    workspace: 'web',
    parentDir: webSrc,
    source: 'export function good(xs: number[]) { return [...xs].sort((a, b) => a - b); }\n',
  });

  // Workspace tsconfig paths (@/*) resolved by oxlint-tsgolint
  assertFixtureRejected(
    {
      workspace: 'web',
      parentDir: webSrc,
      source: [
        'import { calendarDayAt } from "@/lib/utils";',
        'export async function bad() { return await calendarDayAt(new Date(), "UTC"); }',
        '',
      ].join('\n'),
    },
    /await-thenable/
  );
});

test('reglas preservadas: no-console en server/desktop-main, no-explicit-any y excepción E2E aislada', () => {
  const webSrc = join(rootPath, 'apps', 'web', 'src');
  const serverSrc = join(rootPath, 'packages', 'server', 'src');
  const desktopMain = join(rootPath, 'apps', 'desktop', 'src', 'main');
  const e2eDir = join(rootPath, 'e2e');

  assertFixtureRejected(
    { workspace: 'server', parentDir: serverSrc, source: 'console.log("unsafe");\n' },
    /eslint\(no-console\)/
  );
  assertFixtureRejected(
    { workspace: 'desktop', parentDir: desktopMain, source: 'console.log("unsafe");\n' },
    /eslint\(no-console\)/
  );
  assertFixtureRejected(
    { workspace: 'web', parentDir: webSrc, source: 'export const unsafe: any = 1;\n' },
    /typescript\(no-explicit-any\)/
  );

  const hookSource =
    'import { useState } from "react";\nexport function fixture() { useState(0); }\n';
  assertFixtureRejected(
    { workspace: 'web', parentDir: webSrc, source: hookSource },
    /rules-of-hooks/
  );
  assertFixtureAccepted({
    workspace: 'root',
    parentDir: e2eDir,
    source: hookSource,
  });
});
