import { strict as assert } from 'node:assert';
import { createHash } from 'node:crypto';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path, { join } from 'node:path';
import { Readable } from 'node:stream';
import { test } from 'node:test';
import { createPackageFromStreams, extractFile, getRawHeader } from '@electron/asar';
import { scanAsarBundles } from './lib/e2e-build-markers.mjs';

test('@electron/asar hashes the stream bytes written for transformed entries', async t => {
  const scratch = await mkdtemp(join(tmpdir(), 'puntovivo-asar-integrity-'));
  t.after(() => rm(scratch, { recursive: true, force: true }));

  const archive = join(scratch, 'app.asar');
  const payload = Buffer.from('{"transformed":true}\n');

  // package.json deliberately exists in the test process cwd with different
  // bytes. createPackageFromStreams must hash the supplied stream, not that
  // same-named filesystem entry.
  await createPackageFromStreams(archive, [
    {
      path: 'package.json',
      type: 'file',
      unpacked: false,
      stat: { mode: 0o644, size: payload.length },
      streamGenerator: () => Readable.from(payload),
    },
  ]);

  const entry = getRawHeader(archive).header.files['package.json'];
  const extracted = extractFile(archive, 'package.json');
  const actualHash = createHash('sha256').update(extracted).digest('hex');

  assert.deepEqual(extracted, payload);
  assert.equal(entry.integrity.hash, actualHash);
  assert.deepEqual(entry.integrity.blocks, [actualHash]);
});

test('the packaged bundle scan reads nested entries with POSIX and Windows separators', async t => {
  const scratch = await mkdtemp(join(tmpdir(), 'puntovivo-asar-scan-'));
  t.after(() => rm(scratch, { recursive: true, force: true }));
  const archive = join(scratch, 'app.asar');
  const directory = name => ({ path: name, type: 'directory', unpacked: false });
  const file = (name, text) => ({
    path: name,
    type: 'file',
    unpacked: false,
    stat: { mode: 0o644, size: Buffer.byteLength(text) },
    streamGenerator: () => Readable.from(Buffer.from(text)),
  });
  await createPackageFromStreams(archive, [
    directory('.vite'),
    directory(join('.vite', 'build')),
    file(join('.vite', 'build', 'index.cjs'), 'handle(`e2e:request-app-quit`)'),
    file(join('.vite', 'build', 'server-worker.cjs'), 'serve()'),
  ]);

  // @electron/asar reads the shared path object, so swapping it reproduces the other OS.
  const native = { ...path };
  try {
    for (const flavor of [native.posix, native.win32]) {
      const { sep, join: joinPath, dirname, basename, normalize, relative } = flavor;
      Object.assign(path, { sep, join: joinPath, dirname, basename, normalize, relative });
      assert.deepEqual(scanAsarBundles(archive), [
        { entry: joinPath('.vite', 'build', 'index.cjs'), markers: ['e2e:request-app-quit'] },
        { entry: joinPath('.vite', 'build', 'server-worker.cjs'), markers: [] },
      ]);
    }
  } finally {
    Object.assign(path, native);
  }
});
