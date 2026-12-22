declare const __PUNTOVIVO_E2E_BUILD__: boolean | undefined;

/**
 * True only in test builds. Vite replaces the flag, so published bundles drop
 * every branch behind it; plain Node (unit tests, CLIs) reads the global.
 */
export const E2E_BUILD = typeof __PUNTOVIVO_E2E_BUILD__ === 'boolean' && __PUNTOVIVO_E2E_BUILD__;
