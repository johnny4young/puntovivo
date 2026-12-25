import { readFileSync } from 'node:fs';
import { createModuleLogger, type PuntovivoLogger } from '../logging/logger.js';

const MANIFEST_URL = new URL('../../package.json', import.meta.url);

const moduleLog = createModuleLogger('node-floor');

function parseRelease(version: string): { parts: number[]; prerelease: boolean } {
  const match = /^v?(\d+)\.(\d+)\.(\d+)(-.+)?$/.exec(version);
  if (!match) {
    throw new Error(`Unrecognized Node.js version: ${version}`);
  }
  return { parts: match.slice(1, 4).map(Number), prerelease: match[4] !== undefined };
}

/** Whether a Node.js version satisfies a `>=X.Y.Z` range. A prerelease never does. */
export function meetsNodeFloor(version: string, range: string): boolean {
  if (!/^>=\d/.test(range)) {
    throw new Error(`Unsupported engines.node range: ${range}`);
  }
  const floor = parseRelease(range.slice(2)).parts;
  const { parts, prerelease } = parseRelease(version);
  if (prerelease) return false;
  for (const [index, required] of floor.entries()) {
    const actual = parts[index] ?? 0;
    if (actual !== required) return actual > required;
  }
  return true;
}

interface NodeFloorOptions {
  version?: string;
  manifestPath?: string | URL;
  log?: Pick<PuntovivoLogger, 'warn'>;
}

/** Log one warning when Node.js is below `engines.node`. Never throws: it must not stop startup. */
export function warnIfNodeBelowFloor({
  version = process.version,
  manifestPath = MANIFEST_URL,
  log = moduleLog,
}: NodeFloorOptions = {}): void {
  try {
    const manifest = JSON.parse(readFileSync(manifestPath, 'utf8')) as {
      engines: { node: string };
    };
    const requiredNode = manifest.engines.node;
    if (!meetsNodeFloor(version, requiredNode)) {
      log.warn(
        { nodeVersion: version, requiredNode },
        'this Node.js version does not meet the required version; upgrade Node.js'
      );
    }
  } catch (err) {
    log.warn({ err, nodeVersion: version }, 'could not check the Node.js version');
  }
}
