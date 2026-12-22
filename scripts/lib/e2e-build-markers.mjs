import { extractFile, listPackage } from '@electron/asar';

// Matching any quoted e2e:* channel also catches channels added later.
const E2E_BUILD_MARKERS = /(["'`])(e2e:[a-z-]+)\1|PUNTOVIVO_SOAK\w*/g;

/** Test-only IPC channels and soak variables found in a bundle; empty for a published one. */
export function findE2eBuildMarkers(source) {
  return [...new Set([...source.matchAll(E2E_BUILD_MARKERS)].map(match => match[2] ?? match[0]))];
}

/** Maps every `.vite` bundle inside an app.asar to the test-only markers it carries. */
export function scanAsarBundles(archive) {
  // extractFile splits on the native separator, so the listed names stay as they are.
  return listPackage(archive, { isPack: false })
    .map(entry => entry.replace(/^[\\/]/, ''))
    .filter(entry => /^\.vite[\\/].*\.cjs$/.test(entry))
    .map(entry => ({
      entry,
      markers: findE2eBuildMarkers(extractFile(archive, entry).toString('utf8')),
    }));
}
