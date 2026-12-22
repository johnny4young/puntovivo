/** Embedded server state for the renderer: current value, pushes and restart stats. */
import { BrowserWindow } from 'electron';
import type { WorkerRestartStats } from '../server-host/crash-log.ts';
import type { EmbeddedServerState } from '../server-lifecycle.ts';
import { getServerHost } from '../runtime.js';
import type { TrustedIpcRegistrar } from './trusted-ipc.ts';

export const SERVER_STATE_CHANNEL = 'server:state';

export function registerServerStateIpc(deps: {
  ipc: TrustedIpcRegistrar;
  getState: () => EmbeddedServerState;
  getRestartStats: () => Promise<WorkerRestartStats>;
}): void {
  const { handleTrusted } = deps.ipc;
  handleTrusted('server:get-state', () => deps.getState());
  handleTrusted('server:get-restart-stats', () => deps.getRestartStats());
  const isE2eBuild = typeof __PUNTOVIVO_E2E_BUILD__ === 'boolean' ? __PUNTOVIVO_E2E_BUILD__ : false;
  if (isE2eBuild && process.env.PUNTOVIVO_E2E === '1') {
    handleTrusted('e2e:crash-server-worker', () => {
      const host = getServerHost();
      if (!host?.simulateCrash) return { ok: false };
      host.simulateCrash();
      return { ok: true };
    });
    handleTrusted('e2e:exhaust-server-worker-heap', () => {
      const host = getServerHost();
      if (!host?.simulateOutOfMemory) return { ok: false };
      host.simulateOutOfMemory();
      return { ok: true };
    });
  }
}

export function broadcastServerState(
  state: EmbeddedServerState,
  targetWindow?: BrowserWindow | null
): void {
  const targets =
    targetWindow !== undefined
      ? targetWindow
        ? [targetWindow]
        : []
      : BrowserWindow.getAllWindows();
  for (const window of targets) {
    if (!window.isDestroyed()) window.webContents.send(SERVER_STATE_CHANNEL, state);
  }
}
