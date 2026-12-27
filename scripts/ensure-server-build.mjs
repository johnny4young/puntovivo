#!/usr/bin/env node

import { spawnSync } from 'node:child_process';
import { existsSync, readdirSync, statSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { resolveTypescriptCompiler } from './ensure-shared-build.mjs';

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const serverRoot = path.join(repoRoot, 'packages', 'server');
const REQUIRED_DECLARATIONS = [
  path.join('dist', 'index.d.ts'),
  path.join('dist', 'services', 'audit-anchor.d.ts'),
  path.join('dist', 'desktop-main.d.ts'),
];

export function runtimeSourceEntries(directory) {
  const entries = [directory];
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const entryPath = path.join(directory, entry.name);
    if (entry.isDirectory()) {
      if (entry.name !== '__tests__') {
        entries.push(...runtimeSourceEntries(entryPath));
      }
      continue;
    }
    if (entry.isFile() && entry.name.endsWith('.ts') && !entry.name.endsWith('.test.ts')) {
      entries.push(entryPath);
    }
  }
  return entries;
}

export function runtimeSourceFiles(directory) {
  return readdirSync(directory, { withFileTypes: true }).flatMap(entry => {
    const entryPath = path.join(directory, entry.name);
    if (entry.isDirectory()) {
      return entry.name === '__tests__' ? [] : runtimeSourceFiles(entryPath);
    }
    return entry.isFile() && entry.name.endsWith('.ts') && !entry.name.endsWith('.test.ts')
      ? [entryPath]
      : [];
  });
}

export function buildIsFresh(
  packageRoot = serverRoot,
  sharedPackageRoot = path.resolve(packageRoot, '..', 'shared')
) {
  const sourceRoot = path.join(packageRoot, 'src');
  const requiredOutputs = REQUIRED_DECLARATIONS.map(rel => path.join(packageRoot, rel));
  if (requiredOutputs.some(output => !existsSync(output))) return false;

  const inputs = [
    path.join(packageRoot, 'package.json'),
    path.join(packageRoot, 'tsconfig.json'),
    ...runtimeSourceEntries(sourceRoot),
  ];

  const sharedSourceRoot = path.join(sharedPackageRoot, 'src');
  if (existsSync(sharedSourceRoot)) {
    for (const manifest of ['package.json', 'tsconfig.json']) {
      const manifestPath = path.join(sharedPackageRoot, manifest);
      if (existsSync(manifestPath)) inputs.push(manifestPath);
    }
    inputs.push(...runtimeSourceEntries(sharedSourceRoot));
  }

  const latestInput = Math.max(...inputs.map(input => statSync(input).mtimeMs));
  const oldestOutput = Math.min(...requiredOutputs.map(output => statSync(output).mtimeMs));
  return oldestOutput >= latestInput;
}

export function serverBuildInvocation(
  packageRoot = serverRoot,
  compiler = resolveTypescriptCompiler()
) {
  return {
    command: process.execPath,
    args: [compiler, '-p', path.join(packageRoot, 'tsconfig.json'), '--noEmitOnError'],
  };
}

export function ensureServerBuild(
  packageRoot = serverRoot,
  spawn = spawnSync,
  sharedPackageRoot = path.resolve(packageRoot, '..', 'shared')
) {
  if (buildIsFresh(packageRoot, sharedPackageRoot)) {
    console.log('[server-build] up to date');
    return 0;
  }

  console.log('[server-build] rebuilding @puntovivo/server declarations');
  const invocation = serverBuildInvocation(packageRoot);
  const result = spawn(invocation.command, invocation.args, {
    cwd: packageRoot,
    env: process.env,
    stdio: 'inherit',
  });

  if (result.error) throw result.error;
  return result.status ?? 1;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : undefined;
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exit(ensureServerBuild());
}
