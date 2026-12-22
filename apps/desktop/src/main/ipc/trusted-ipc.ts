/**
 * Centralized IPC sender/origin validation for the Electron main process.
 * Every ipcMain channel must register through `createTrustedIpcRegistrar` so
 * only the main window's top frame on the trusted app origin can invoke it.
 */

import type { IpcMainEvent, IpcMainInvokeEvent } from 'electron';
import { PACKAGED_RENDERER_HOST, PACKAGED_RENDERER_SCHEME } from '../renderer-protocol.ts';

export const IPC_UNTRUSTED_SENDER_ERROR = 'IPC_UNTRUSTED_SENDER';

export interface TrustedRendererSender {
  isDestroyed: () => boolean;
  mainFrame: { url: string } | null;
}

export interface TrustedRendererWindow {
  isDestroyed: () => boolean;
  webContents: TrustedRendererSender;
}

export interface TrustedRendererEvent {
  sender: TrustedRendererSender;
  senderFrame: { url: string } | null;
}

export interface RendererTrustConfig {
  getMainWindow: () => TrustedRendererWindow | null;
  isHubClient: boolean;
  isDev: boolean;
  webDevServerUrl: string;
}

export interface TrustedIpcGuardOptions {
  requireLocalAuthority?: boolean;
}

export interface TrustedHandleOptions<TReject = never> extends TrustedIpcGuardOptions {
  onReject?: (event: IpcMainInvokeEvent) => TReject;
}

export interface TrustedIpcLogger {
  warn: (obj: Record<string, unknown>, msg: string) => void;
}

export interface IpcMainLike {
  handle: (
    channel: string,
    listener: (event: IpcMainInvokeEvent, ...args: unknown[]) => unknown
  ) => void;
  on: (channel: string, listener: (event: IpcMainEvent, ...args: unknown[]) => void) => void;
}

export interface TrustedIpcRegistrar {
  handleTrusted: <TArgs extends unknown[], TResult, TReject = never>(
    channel: string,
    handler: (event: IpcMainInvokeEvent, ...args: TArgs) => TResult,
    options?: TrustedHandleOptions<TReject>
  ) => void;
  onTrusted: <TArgs extends unknown[]>(
    channel: string,
    handler: (event: IpcMainEvent, ...args: TArgs) => void,
    options?: TrustedIpcGuardOptions
  ) => void;
}

export function isTrustedRendererOrigin(url: string, trust: RendererTrustConfig): boolean {
  try {
    const target = new URL(url);
    if (!trust.isDev) {
      return (
        target.protocol === `${PACKAGED_RENDERER_SCHEME}:` &&
        target.hostname === PACKAGED_RENDERER_HOST &&
        target.port === '' &&
        target.username === '' &&
        target.password === '' &&
        target.pathname === '/index.html'
      );
    }
    const expected = new URL(trust.webDevServerUrl);
    return (
      ['http:', 'https:'].includes(expected.protocol) &&
      ['localhost', '127.0.0.1', '[::1]'].includes(expected.hostname) &&
      target.origin === expected.origin &&
      target.username === '' &&
      target.password === ''
    );
  } catch {
    return false;
  }
}

/** True only for the live main window's top frame on the trusted renderer origin. */
export function isTrustedRendererEvent(
  event: TrustedRendererEvent,
  trust: RendererTrustConfig,
  options: TrustedIpcGuardOptions = {}
): boolean {
  if (options.requireLocalAuthority && trust.isHubClient) return false;
  const window = trust.getMainWindow();
  if (!window || window.isDestroyed()) return false;
  if (event.sender.isDestroyed()) return false;
  if (event.sender !== window.webContents) return false;
  if (!event.senderFrame || event.senderFrame !== event.sender.mainFrame) return false;
  return isTrustedRendererOrigin(event.senderFrame.url, trust);
}

export function createTrustedIpcRegistrar(deps: {
  ipcMain: IpcMainLike;
  trust: RendererTrustConfig;
  log: TrustedIpcLogger;
}): TrustedIpcRegistrar {
  return {
    handleTrusted<TArgs extends unknown[], TResult, TReject = never>(
      channel: string,
      handler: (event: IpcMainInvokeEvent, ...args: TArgs) => TResult,
      options?: TrustedHandleOptions<TReject>
    ) {
      deps.ipcMain.handle(channel, (event, ...args) => {
        if (!isTrustedRendererEvent(event, deps.trust, options)) {
          deps.log.warn({ channel }, 'rejected IPC handle from untrusted sender');
          if (options?.onReject) return options.onReject(event);
          throw new Error(IPC_UNTRUSTED_SENDER_ERROR);
        }
        return handler(event, ...(args as TArgs));
      });
    },
    onTrusted<TArgs extends unknown[]>(
      channel: string,
      handler: (event: IpcMainEvent, ...args: TArgs) => void,
      options?: TrustedIpcGuardOptions
    ) {
      deps.ipcMain.on(channel, (event, ...args) => {
        if (!isTrustedRendererEvent(event, deps.trust, options)) {
          deps.log.warn({ channel }, 'rejected IPC event from untrusted sender');
          event.returnValue = null;
          return;
        }
        handler(event, ...(args as TArgs));
      });
    },
  };
}
