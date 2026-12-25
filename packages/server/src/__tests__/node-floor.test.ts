import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { meetsNodeFloor, warnIfNodeBelowFloor } from '../config/node-floor.js';

const RANGE = '>=26.15.1';

describe('meetsNodeFloor', () => {
  it.each(['v26.15.1', 'v26.16.0', 'v27.0.0'])('accepts %s', version => {
    expect(meetsNodeFloor(version, RANGE)).toBe(true);
  });

  it.each(['v26.15.0', 'v26.9.0', 'v26.15.1-rc.1', 'v27.0.0-alpha.0.3.0', 'v24.24.0'])(
    'rejects %s',
    version => {
      expect(meetsNodeFloor(version, RANGE)).toBe(false);
    }
  );

  it.each([
    ['not-a-version', RANGE],
    ['v26.15.1', '^26.15.1'],
  ])('throws on an unparseable input (%s, %s)', (version, range) => {
    expect(() => meetsNodeFloor(version, range)).toThrow();
  });
});

describe('warnIfNodeBelowFloor', () => {
  let dir: string;
  let manifestPath: string;

  beforeEach(() => {
    dir = mkdtempSync(join(tmpdir(), 'node-floor-'));
    manifestPath = join(dir, 'package.json');
    writeFileSync(manifestPath, JSON.stringify({ engines: { node: RANGE } }));
  });

  afterEach(() => {
    rmSync(dir, { recursive: true, force: true });
  });

  it('warns once with both versions below the floor', () => {
    const log = { warn: vi.fn() };
    warnIfNodeBelowFloor({ version: 'v26.15.0', manifestPath, log });
    expect(log.warn).toHaveBeenCalledTimes(1);
    expect(log.warn).toHaveBeenCalledWith(
      { nodeVersion: 'v26.15.0', requiredNode: RANGE },
      expect.any(String)
    );
  });

  it('stays silent at the floor', () => {
    const log = { warn: vi.fn() };
    warnIfNodeBelowFloor({ version: 'v26.15.1', manifestPath, log });
    expect(log.warn).not.toHaveBeenCalled();
  });

  it.each([
    ['an unreadable manifest', 'v26.15.1', 'missing.json'],
    ['an unparseable version', 'not-a-version', 'package.json'],
  ])('warns instead of throwing on %s', (_label, version, file) => {
    const log = { warn: vi.fn() };
    warnIfNodeBelowFloor({ version, manifestPath: join(dir, file), log });
    expect(log.warn).toHaveBeenCalledTimes(1);
    expect(log.warn).toHaveBeenCalledWith(
      { err: expect.any(Error), nodeVersion: version },
      expect.any(String)
    );
  });

  it('reads the floor from the server manifest by default', () => {
    const manifest = JSON.parse(
      readFileSync(new URL('../../package.json', import.meta.url), 'utf8')
    ) as { engines: { node: string } };
    const log = { warn: vi.fn() };
    warnIfNodeBelowFloor({ version: 'v26.15.0', log });
    expect(log.warn).toHaveBeenCalledWith(
      { nodeVersion: 'v26.15.0', requiredNode: manifest.engines.node },
      expect.any(String)
    );
  });
});
