import { isCustomerDisplayAccessId } from '../renderer-protocol.js';
import * as desktopSession from '../session/desktopSession.js';
import { createWindowHandlers } from './window-handlers.js';
import { captureDesktopIpcSessionResult } from './session-authorization.js';
import type { TrustedIpcRegistrar } from './trusted-ipc.ts';

/** Register the bounded auxiliary-window capabilities exposed to the renderer. */
export function registerWindowIpc(deps: {
  ipc: TrustedIpcRegistrar;
  openCustomerDisplay: (accessId: string) => Promise<void>;
}): void {
  const handlers = createWindowHandlers({
    session: desktopSession,
    isCustomerDisplayAccessId,
    openCustomerDisplay: deps.openCustomerDisplay,
  });

  deps.ipc.handleTrusted('window:open-customer-display', async (_event, accessId: unknown) => {
    return captureDesktopIpcSessionResult(() => handlers.openCustomerDisplay(accessId));
  });
}
