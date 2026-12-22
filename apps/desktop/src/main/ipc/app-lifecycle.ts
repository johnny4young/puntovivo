/**
 * app metadata / runtime-config / auto-update IPC handlers,
 * extracted verbatim from the former monolithic `main/index.ts`.
 *
 * @module main/ipc/app-lifecycle
 */

import { app } from 'electron';
import { resolveRuntimeConfig } from '@puntovivo/server/desktop-main';
import {
  checkForAppUpdates,
  evaluateAppUpdateCandidateForE2e,
  getAutoUpdateStatus,
  restartToApplyAppUpdate,
  simulateDownloadedAppUpdateForE2e,
  wasAppUpdateRestartRequestedForE2e,
} from '../auto-updater';
import { scheduleE2eShutdown } from '../e2e-shutdown.js';
import { resolveLocalApiOrigin } from '../renderer-security-headers.js';
import { getServerUrl, whenServerReady } from '../runtime.js';
import type { TrustedIpcRegistrar } from './trusted-ipc.ts';

export function registerAppLifecycleIpc(deps: { ipc: TrustedIpcRegistrar }): void {
  const { handleTrusted, onTrusted } = deps.ipc;
  handleTrusted('get-app-version', () => app.getVersion());

  // Runtime config IPC for the renderer. Resolves once per
  // boot (env vars do not change after Electron starts), so the
  // handler is cheap. The renderer reads this synchronously at module
  // init via `ipcRenderer.sendSync('runtime:get-config')` exposed
  // through the preload bridge — synchronous IPC is the only way to
  // make the tRPC base URL deterministic at module init without a
  // chicken-and-egg between auth init and tRPC client construction.
  const cachedRendererRuntimeConfig = (() => {
    const runtime = resolveRuntimeConfig({ env: process.env });
    return {
      authorityMode: runtime.authorityMode,
      localApiUrl: resolveLocalApiOrigin(runtime),
      hubUrl: runtime.hubUrl,
      siteId: runtime.siteId,
      deviceId: runtime.deviceId,
    };
  })();
  onTrusted('runtime:get-config', event => {
    event.returnValue = cachedRendererRuntimeConfig;
  });
  handleTrusted('runtime:when-server-ready', () => whenServerReady());

  // The fallback string is only returned before the embedded server has
  // started.  — once the server is up, `getUrl()` returns the
  // real bind address resolved from the Authority Node runtime config.
  handleTrusted('get-server-url', () => getServerUrl());
  handleTrusted('get-auto-update-status', () => getAutoUpdateStatus());
  handleTrusted('check-for-app-updates', () => checkForAppUpdates());
  handleTrusted('restart-to-apply-app-update', () => restartToApplyAppUpdate());
  const isE2eBuild = typeof __PUNTOVIVO_E2E_BUILD__ === 'boolean' ? __PUNTOVIVO_E2E_BUILD__ : false;
  if (isE2eBuild && process.env.PUNTOVIVO_E2E === '1') {
    handleTrusted('e2e:request-app-quit', () => {
      scheduleE2eShutdown({ app });
      return { ok: true };
    });
    if (process.env.PUNTOVIVO_E2E_UPDATER === '1') {
      handleTrusted('e2e:simulate-downloaded-app-update', (_event, version: string) =>
        simulateDownloadedAppUpdateForE2e(version)
      );
      handleTrusted(
        'e2e:evaluate-app-update-candidate',
        (_event, version: string, mode: 'normal' | 'rollback') =>
          evaluateAppUpdateCandidateForE2e(version, mode)
      );
      handleTrusted('e2e:was-app-update-restart-requested', () =>
        wasAppUpdateRestartRequestedForE2e()
      );
    }
  }
}
