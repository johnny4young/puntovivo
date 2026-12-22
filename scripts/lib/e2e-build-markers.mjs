// Matching any quoted e2e:* channel also catches channels added later.
const E2E_BUILD_MARKERS = /(["'`])(e2e:[a-z-]+)\1|PUNTOVIVO_SOAK\w*/g;

/** Test-only IPC channels and soak variables found in a bundle; empty for a published one. */
export function findE2eBuildMarkers(source) {
  return [...new Set([...source.matchAll(E2E_BUILD_MARKERS)].map(match => match[2] ?? match[0]))];
}
