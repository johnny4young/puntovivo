import { randomBytes } from 'node:crypto';
import type { EmbeddedServerHost } from '../server-host/contract.ts';

/** Only well-formed code strings may cross to the renderer; the server owns the real alphabet. */
const RECOVERY_CODE_SHAPE = /^[0-9A-Z]{5}(?:-[0-9A-Z]{5}){3}$/;
const MAX_FORWARDED_RECOVERY_CODES = 20;

/** Structural Electron-free identity guard: object equality is intentional, not renderer IDs. */
interface SetupSender {
  isDestroyed: () => boolean;
  mainFrame: { url: string };
}
/** Minimal main-window handle; native object identity binds the setup capability. */
interface SetupWindow {
  isDestroyed: () => boolean;
  webContents: SetupSender;
}
/** Invoking frame and sender identities supplied by Electron, never by renderer input. */
export interface SetupEvent {
  sender: SetupSender;
  senderFrame: { url: string } | null;
}
/** Trust configuration shared by every fixed local-owner command. */
export interface MainFrameTrust {
  getMainWindow: () => SetupWindow | null;
  isHubClient: boolean;
  isDev: boolean;
  webDevServerUrl: string;
}
/** Runtime-owned handles and trust configuration for the fixed first-use command. */
interface SetupClaimDependencies extends MainFrameTrust {
  getServerHost: () => Pick<EmbeddedServerHost, 'getSetupToken' | 'inject'> | null;
}

/** Safe renderer result: no transport detail or internal capability crosses this boundary. */
export type InstallationClaimResult =
  { ok: true; recoveryCodes?: string[] } | { ok: false; errorCode: string };

function trustedOrigin(url: string, options: MainFrameTrust): boolean {
  try {
    const target = new URL(url);
    if (!options.isDev) {
      return (
        target.protocol === 'puntovivo-app:' &&
        target.hostname === 'app' &&
        target.port === '' &&
        target.username === '' &&
        target.password === '' &&
        target.pathname === '/index.html'
      );
    }
    const expected = new URL(options.webDevServerUrl);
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

/** True only for the local main window's top frame on the packaged (or dev) origin. */
export function isTrustedMainFrame(event: SetupEvent, options: MainFrameTrust): boolean {
  const window = options.getMainWindow();
  return Boolean(
    !options.isHubClient &&
    window &&
    !window.isDestroyed() &&
    !event.sender.isDestroyed() &&
    event.sender === window.webContents &&
    event.senderFrame === event.sender.mainFrame &&
    trustedOrigin(event.sender.mainFrame.url, options)
  );
}

/**
 * The packaged renderer cannot read a localhost CSRF cookie. Keep both the
 * one-use proof and cookie in main, and dispatch the fixed tRPC mutation via
 * Fastify's in-process transport. No general-purpose request proxy is exposed.
 */
export function createInstallationClaimHandler(options: SetupClaimDependencies) {
  return async (event: SetupEvent, input: unknown): Promise<InstallationClaimResult> => {
    if (!isTrustedMainFrame(event, options)) {
      return { ok: false, errorCode: 'SETUP_LOCAL_ACCESS_REQUIRED' };
    }
    try {
      const host = options.getServerHost();
      const token = host ? await host.getSetupToken() : null;
      if (!host || !token) return { ok: false, errorCode: 'SETUP_ALREADY_COMPLETED' };
      if (!input || typeof input !== 'object' || Array.isArray(input)) {
        return { ok: false, errorCode: 'VALIDATION_ERROR' };
      }
      const csrf = randomBytes(32).toString('base64url');
      const response = await host.inject({
        method: 'POST',
        url: '/api/trpc/auth.completeSetup?batch=1',
        remoteAddress: '127.0.0.1',
        headers: {
          origin: 'puntovivo-app://app',
          'content-type': 'application/json',
          'x-csrf-token': csrf,
        },
        cookies: { puntovivo_csrf: csrf },
        payload: { '0': { ...input, token } },
      });
      const data = JSON.parse(response.body)[0];
      if (response.statusCode === 200 && data?.result?.data?.created === true) {
        const rawCodes: unknown = data.result.data.recoveryCodes;
        const recoveryCodes =
          Array.isArray(rawCodes) &&
          rawCodes.length <= MAX_FORWARDED_RECOVERY_CODES &&
          rawCodes.every(item => typeof item === 'string' && RECOVERY_CODE_SHAPE.test(item))
            ? rawCodes
            : undefined;
        return recoveryCodes ? { ok: true, recoveryCodes } : { ok: true };
      }
      // Never forward SQL messages, paths, stack traces, secrets or invoke errors.
      const code: unknown = data?.error?.data?.errorCode;
      return {
        ok: false,
        errorCode:
          typeof code === 'string' && /^SETUP_[A-Z_]+$/.test(code)
            ? code
            : response.statusCode === 400
              ? 'VALIDATION_ERROR'
              : 'INTERNAL_SERVER_ERROR',
      };
    } catch {
      return { ok: false, errorCode: 'INTERNAL_SERVER_ERROR' };
    }
  };
}
