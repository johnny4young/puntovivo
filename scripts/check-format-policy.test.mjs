import { strict as assert } from 'node:assert';
import { existsSync } from 'node:fs';
import { mkdtemp, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, sep } from 'node:path';
import { format } from 'oxfmt';
import { test } from 'node:test';

const require = createRequire(import.meta.url);
const oxfmtBin = join(dirname(require.resolve('oxfmt/package.json')), 'bin', 'oxfmt');

const rootPackage = JSON.parse(await readFile(new URL('../package.json', import.meta.url), 'utf8'));
const serverPackage = JSON.parse(
  await readFile(new URL('../packages/server/package.json', import.meta.url), 'utf8')
);
const desktopPackage = JSON.parse(
  await readFile(new URL('../apps/desktop/package.json', import.meta.url), 'utf8')
);

test('server CI enforces the source-only Oxfmt contract', () => {
  assert.equal(serverPackage.scripts.format, 'oxfmt --check "src/**/*.ts"');
  assert.equal(serverPackage.scripts['format:fix'], 'oxfmt --write "src/**/*.ts"');
  assert.match(rootPackage.scripts['ci:server:static'], /@puntovivo\/server run format/u);
  assert.match(rootPackage.scripts['ci:server'], /pnpm run ci:server:static/u);
  assert.match(rootPackage.scripts['ci:server:gates'], /pnpm run ci:server:static/u);
  assert.doesNotMatch(serverPackage.scripts.format, /migrations\/meta|pnpm-lock/u);
});

test('desktop CI enforces the source-only Oxfmt contract', () => {
  assert.equal(desktopPackage.scripts.format, 'oxfmt --check "src/**/*.{ts,tsx,js,jsx,json}"');
  assert.equal(
    desktopPackage.scripts['format:fix'],
    'oxfmt --write "src/**/*.{ts,tsx,js,jsx,json}"'
  );
  assert.match(rootPackage.scripts['ci:desktop'], /@puntovivo\/desktop run format/u);
  assert.doesNotMatch(desktopPackage.scripts.format, /pnpm-lock/u);
});

test('la raíz y los paquetes alinean Oxfmt y eliminan dependencias y archivos de Prettier', async () => {
  assert.equal(rootPackage.scripts.format, 'oxfmt --write "**/*.{ts,tsx,js,jsx,json,md}"');
  assert.equal(rootPackage.devDependencies.prettier, undefined);
  assert.equal(serverPackage.devDependencies.prettier, undefined);
  assert.equal(desktopPackage.devDependencies.prettier, undefined);
  assert.ok(rootPackage.devDependencies.oxfmt);
  assert.equal(serverPackage.devDependencies.oxfmt, rootPackage.devDependencies.oxfmt);
  assert.equal(desktopPackage.devDependencies.oxfmt, rootPackage.devDependencies.oxfmt);
  assert.equal(existsSync(new URL('../.prettierrc', import.meta.url)), false);
  assert.equal(existsSync(new URL('../.prettierignore', import.meta.url)), false);

  const config = JSON.parse(await readFile(new URL('../.oxfmtrc.json', import.meta.url), 'utf8'));
  assert.equal(config.endOfLine, 'lf');
  assert.equal(config.sortPackageJson, false);
  assert.ok(
    Array.isArray(config.ignorePatterns) &&
      config.ignorePatterns.includes('packages/server/src/db/migrations/meta/') &&
      config.ignorePatterns.includes('CHANGELOG.md')
  );
});

test('Git checkouts preserve the LF formatting contract even with autocrlf enabled', async () => {
  const attributes = await readFile(new URL('../.gitattributes', import.meta.url), 'utf8');
  const config = JSON.parse(await readFile(new URL('../.oxfmtrc.json', import.meta.url), 'utf8'));
  assert.equal(config.endOfLine, 'lf');
  const { $schema: _schema, ignorePatterns: _ignorePatterns, ...formatOptions } = config;
  const root = await mkdtemp(join(tmpdir(), 'puntovivo-format-checkout-'));
  const source = 'export const value = 1;\n';
  const binary = Buffer.from([0, 13, 10, 255, 1]);
  const git = (...args) => {
    const result = spawnSync(
      'git',
      [
        '-c',
        'core.autocrlf=true',
        '-c',
        'core.safecrlf=false',
        '-c',
        'core.attributesFile=' + join(root, 'no-global-attributes'),
        ...args,
      ],
      { cwd: root, encoding: 'utf8' }
    );
    assert.equal(result.status, 0, result.stderr);
  };
  try {
    git('init', '--initial-branch=main');
    await writeFile(join(root, 'sample.ts'), source);
    await writeFile(join(root, 'sample.bin'), binary);
    git('add', 'sample.ts', 'sample.bin');
    await mkdir(join(root, 'before'));
    git('checkout-index', '--all', '--prefix=' + join(root, 'before') + sep);
    const before = await readFile(join(root, 'before', 'sample.ts'), 'utf8');
    assert.match(before, /\r\n/u);
    const beforeFormatted = await format('sample.ts', before, formatOptions);
    assert.deepEqual(beforeFormatted.errors, []);
    assert.notEqual(beforeFormatted.code, before);
    assert.deepEqual(await readFile(join(root, 'before', 'sample.bin')), binary);

    await writeFile(join(root, '.gitattributes'), attributes);
    git('add', '.gitattributes');
    await mkdir(join(root, 'after'));
    git('checkout-index', '--all', '--prefix=' + join(root, 'after') + sep);
    const after = await readFile(join(root, 'after', 'sample.ts'), 'utf8');
    assert.equal(after, source);
    const afterFormatted = await format('sample.ts', after, formatOptions);
    assert.deepEqual(afterFormatted.errors, []);
    assert.equal(afterFormatted.code, after);
    assert.deepEqual(await readFile(join(root, 'after', 'sample.bin')), binary);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('el CLI de Oxfmt respeta ignorePatterns, sortPackageJson en false y el contrato LF', async () => {
  const rawConfig = await readFile(new URL('../.oxfmtrc.json', import.meta.url), 'utf8');
  const parsedConfig = JSON.parse(rawConfig);
  const { ignorePatterns: _ignored, ...configWithoutIgnore } = parsedConfig;
  const rawConfigWithoutIgnore = JSON.stringify(configWithoutIgnore, null, 2) + '\n';

  const setupFixture = async (dir, configText) => {
    await mkdir(join(dir, 'packages', 'server', 'src', 'db', 'migrations', 'meta'), {
      recursive: true,
    });
    await writeFile(join(dir, '.oxfmtrc.json'), configText);
    await writeFile(join(dir, 'package.json'), '{\n  "version": "1.0.0",\n  "name": "test"\n}\n');
    await writeFile(
      join(dir, 'packages', 'server', 'src', 'db', 'migrations', 'meta', 'latest_snapshot.json'),
      '{"b":2,"a":1}'
    );
    await writeFile(
      join(dir, 'CHANGELOG.md'),
      '# Changelog\n\n## 1.0.0 (2026-01-01)\n\n* **feat:** release-please bullet\n'
    );
    await writeFile(
      join(dir, 'packages', 'server', 'src', 'sample.ts'),
      'export const value = 1;\n'
    );
  };

  const root = await mkdtemp(join(tmpdir(), 'puntovivo-oxfmt-cli-'));
  const control = await mkdtemp(join(tmpdir(), 'puntovivo-oxfmt-cli-control-'));
  try {
    await setupFixture(root, rawConfig);
    const positive = spawnSync(process.execPath, [oxfmtBin, '--check', '**/*.{ts,json,md}'], {
      cwd: root,
      encoding: 'utf8',
    });
    assert.equal(positive.status, 0, `${positive.stdout}\n${positive.stderr}`);

    await setupFixture(control, rawConfigWithoutIgnore);
    const negative = spawnSync(process.execPath, [oxfmtBin, '--check', '**/*.{ts,json,md}'], {
      cwd: control,
      encoding: 'utf8',
    });
    assert.notEqual(
      negative.status,
      0,
      'expected unformatted snapshot and changelog to fail without ignorePatterns'
    );
    assert.match(`${negative.stdout}\n${negative.stderr}`, /latest_snapshot\.json/u);
    assert.match(`${negative.stdout}\n${negative.stderr}`, /CHANGELOG\.md/u);

    const serverDir = join(root, 'packages', 'server');
    const samplePath = join(serverDir, 'src', 'sample.ts');
    await writeFile(samplePath, 'export const value = 1;\r\n');
    const crlf = spawnSync(process.execPath, [oxfmtBin, '--check', 'src/**/*.ts'], {
      cwd: serverDir,
      encoding: 'utf8',
    });
    assert.notEqual(crlf.status, 0, 'expected CRLF file to fail Oxfmt check');
    assert.match(`${crlf.stdout}\n${crlf.stderr}`, /sample\.ts/u);

    await writeFile(samplePath, 'export const value = 1;\n');
    const lf = spawnSync(process.execPath, [oxfmtBin, '--check', 'src/**/*.ts'], {
      cwd: serverDir,
      encoding: 'utf8',
    });
    assert.equal(lf.status, 0, `${lf.stdout}\n${lf.stderr}`);
  } finally {
    await rm(root, { recursive: true, force: true });
    await rm(control, { recursive: true, force: true });
  }
});
