/**
 * Thin Electron registration layer for the authenticated sync bridge.
 * The handler core in data-bridge-handlers.ts owns every authorization and
 * tenant decision; this file only binds it to ipcMain.
 *
 * @module main/ipc/register
 */

import type { createModuleLogger } from '@puntovivo/server';
import * as desktopSession from '../session/desktopSession.js';
import { createDataBridgeHandlers, type DataBridgeOperations } from './data-bridge-handlers.js';
import { captureDesktopIpcSessionResult } from './session-authorization.js';
import { awaitServerHost, readThroughRestart } from '../runtime.js';
import type { TrustedIpcRegistrar } from './trusted-ipc.ts';

export interface DataBridgeIpcDeps {
  ipc: TrustedIpcRegistrar;
  /** The electron-main module logger owned by index.ts. */
  log: ReturnType<typeof createModuleLogger>;
}

const dataBridgeOperations: DataBridgeOperations = {
  getSyncStatus: tenantId => readThroughRestart(host => host.getSyncStatus(tenantId)),
  triggerSync: tenantId => awaitServerHost().then(host => host.triggerSync(tenantId)),
};

export function registerDataBridgeIpc(deps: DataBridgeIpcDeps): void {
  const handlers = createDataBridgeHandlers({
    session: desktopSession,
    log: deps.log,
    operations: dataBridgeOperations,
  });

  deps.ipc.handleTrusted('sync:getStatus', (_event, rendererTenantId?: unknown) =>
    captureDesktopIpcSessionResult(() => handlers.getSyncStatus(rendererTenantId))
  );
  deps.ipc.handleTrusted('sync:triggerSync', (_event, rendererTenantId?: unknown) =>
    captureDesktopIpcSessionResult(() => handlers.triggerSync(rendererTenantId))
  );
}
