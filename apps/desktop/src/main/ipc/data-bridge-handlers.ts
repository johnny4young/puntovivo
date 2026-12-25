/**
 * Electron-free authenticated handler core for the desktop sync bridge.
 * `register.ts` injects the persistence operations and binds the returned
 * methods to ipcMain. Session authorization and renderer tenant-hint handling
 * remain fully testable without Electron or a live database.
 *
 * @module main/ipc/data-bridge-handlers
 */

import {
  withAuthenticatedDesktopSession,
  type DesktopSessionAuthorizer,
} from './session-authorization.ts';
import type { DesktopSyncTriggerResult } from '../server-host/contract.ts';

// Same roles the server allows on sync.push.
const SYNC_PUSH_ROLES = ['admin', 'manager', 'cashier'] as const;

interface DataBridgeLogger {
  warn: (bindings: Record<string, unknown>, message: string) => void;
}

export interface DataBridgeOperations {
  getSyncStatus: (tenantId: string) => Promise<unknown>;
  triggerSync: (tenantId: string) => Promise<DesktopSyncTriggerResult>;
}

export interface DataBridgeHandlerDeps {
  session: DesktopSessionAuthorizer;
  log: DataBridgeLogger;
  operations: DataBridgeOperations;
}

export function resolveActiveTenantId(
  sessionTenantId: string,
  rendererTenantIdHint: unknown,
  log: DataBridgeLogger
): string {
  if (
    typeof rendererTenantIdHint === 'string' &&
    rendererTenantIdHint.length > 0 &&
    rendererTenantIdHint !== sessionTenantId
  ) {
    log.warn(
      { sessionTenantId, rendererTenantId: rendererTenantIdHint },
      'ignored renderer-supplied tenantId — desktop session wins'
    );
  }
  return sessionTenantId;
}

/** Separate calls let a shutdown stop the drain between passes. */
async function syncUntilDrained(
  pass: () => Promise<DesktopSyncTriggerResult>
): Promise<DesktopSyncTriggerResult> {
  let total = await pass();
  while (total.hasMore) {
    const next = await pass();
    total = {
      ...next,
      success: total.success && next.success,
      synced: total.synced + next.synced,
      errors: [...total.errors, ...next.errors],
    };
  }
  return total;
}

/** Only sync status and trigger remain; domain data uses tRPC. */
export function createDataBridgeHandlers(deps: DataBridgeHandlerDeps) {
  const { operations } = deps;
  const activeTenant = (sessionTenantId: string, hint?: unknown) =>
    resolveActiveTenantId(sessionTenantId, hint, deps.log);

  return {
    getSyncStatus: withAuthenticatedDesktopSession(
      deps.session,
      async ({ tenantId }, rendererTenantId?: unknown) =>
        operations.getSyncStatus(activeTenant(tenantId, rendererTenantId))
    ),
    triggerSync: withAuthenticatedDesktopSession(
      deps.session,
      async ({ tenantId }, rendererTenantId?: unknown) => {
        const active = activeTenant(tenantId, rendererTenantId);
        return syncUntilDrained(() => operations.triggerSync(active));
      },
      SYNC_PUSH_ROLES
    ),
  };
}
