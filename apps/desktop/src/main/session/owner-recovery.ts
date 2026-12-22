import type {
  EmbeddedServerHost,
  OwnerRecoveryResult,
  OwnerRecoveryStatus,
} from '../server-host/contract.ts';
import { isTrustedMainFrame, type MainFrameTrust, type SetupEvent } from './installation-claim.ts';
import type { OsAuthProvider } from './os-auth-prompt.ts';

type OwnerRecoveryHost = Pick<EmbeddedServerHost, 'getOwnerRecoveryStatus' | 'recoverOwner'> &
  Partial<Pick<EmbeddedServerHost, 'getOsAuthRecoveryStatus' | 'recoverOwnerViaOsAuth'>>;

interface OwnerRecoveryDependencies extends MainFrameTrust {
  getServerHost: () => OwnerRecoveryHost | null;
  osAuth?: OsAuthProvider;
  getOsAuthPromptReason?: () => string;
}

export type { OwnerRecoveryResult, OwnerRecoveryStatus };

export const OWNER_RECOVERY_UNAVAILABLE_STATUS: OwnerRecoveryStatus = {
  available: false,
  mode: 'none',
  osAuthSupported: false,
  osAuthEnabled: false,
};

const UNAVAILABLE_STATUS = OWNER_RECOVERY_UNAVAILABLE_STATUS;

const DEFAULT_PASSWORD_MIN_LENGTH = 4;

function validateOsAuthPayload(input: unknown, minLength: number): string | null {
  if (typeof input !== 'object' || input === null || Array.isArray(input)) {
    return 'AUTH_OS_AUTH_EMAIL_MISMATCH';
  }
  const record = input as Record<string, unknown>;
  if (typeof record.email !== 'string' || !record.email.trim().includes('@')) {
    return 'AUTH_OS_AUTH_EMAIL_MISMATCH';
  }
  if (typeof record.newPassword !== 'string' || record.newPassword.length < minLength) {
    return 'AUTH_PASSWORD_POLICY';
  }
  return null;
}

/**
 * Local owner recovery stays strictly inside the trusted main window: single-owner
 * installs recover directly, and opted-in businesses can recover an administrator
 * after main-process OS authentication (Touch ID / Windows Hello) succeeds.
 */
export function createOwnerRecoveryHandlers(options: OwnerRecoveryDependencies) {
  const osAuth = options.osAuth;
  const promptReason = () =>
    options.getOsAuthPromptReason?.() ?? 'reset your Puntovivo administrator password';
  let verifyInFlight = false;

  return {
    status: async (event: SetupEvent): Promise<OwnerRecoveryStatus> => {
      if (!isTrustedMainFrame(event, options)) return UNAVAILABLE_STATUS;
      try {
        const host = options.getServerHost();
        if (!host) return UNAVAILABLE_STATUS;
        const [singleStatus, osAuthStatus, osAuthSupported] = await Promise.all([
          host.getOwnerRecoveryStatus(),
          host.getOsAuthRecoveryStatus?.() ?? Promise.resolve({ enabled: false as const }),
          osAuth?.isSupported() ?? Promise.resolve(false),
        ]);

        if (singleStatus.available) {
          return {
            available: true,
            mode: 'single_owner',
            osAuthSupported,
            osAuthEnabled: osAuthStatus.enabled,
            ...(singleStatus.passwordPolicy ? { passwordPolicy: singleStatus.passwordPolicy } : {}),
          };
        }

        if (osAuthSupported && osAuthStatus.enabled) {
          return {
            available: true,
            mode: 'os_auth',
            osAuthSupported: true,
            osAuthEnabled: true,
            ...(osAuthStatus.passwordPolicy ? { passwordPolicy: osAuthStatus.passwordPolicy } : {}),
          };
        }

        return {
          available: false,
          mode: 'none',
          osAuthSupported,
          osAuthEnabled: osAuthStatus.enabled,
        };
      } catch {
        return UNAVAILABLE_STATUS;
      }
    },
    recover: async (event: SetupEvent, input: unknown): Promise<OwnerRecoveryResult> => {
      if (!isTrustedMainFrame(event, options)) {
        return { ok: false, errorCode: 'AUTH_LOCAL_RECOVERY_UNAVAILABLE' };
      }
      const host = options.getServerHost();
      if (!host) return { ok: false, errorCode: 'AUTH_LOCAL_RECOVERY_UNAVAILABLE' };
      try {
        return await host.recoverOwner(input);
      } catch {
        return { ok: false, errorCode: 'INTERNAL_SERVER_ERROR' };
      }
    },
    recoverWithOsAuth: async (event: SetupEvent, input: unknown): Promise<OwnerRecoveryResult> => {
      if (!isTrustedMainFrame(event, options)) {
        return { ok: false, errorCode: 'AUTH_OS_AUTH_UNAVAILABLE' };
      }
      const host = options.getServerHost();
      if (!host?.getOsAuthRecoveryStatus || !host.recoverOwnerViaOsAuth || !osAuth) {
        return { ok: false, errorCode: 'AUTH_OS_AUTH_UNAVAILABLE' };
      }
      if (verifyInFlight) {
        return { ok: false, errorCode: 'AUTH_LOCAL_RECOVERY_BUSY' };
      }
      verifyInFlight = true;
      try {
        const status = await host.getOsAuthRecoveryStatus();
        if (!status.enabled) {
          return { ok: false, errorCode: 'AUTH_OS_AUTH_DISABLED' };
        }
        const minLength = status.passwordPolicy?.minLength ?? DEFAULT_PASSWORD_MIN_LENGTH;
        const validationError = validateOsAuthPayload(input, minLength);
        if (validationError) {
          return {
            ok: false,
            errorCode: validationError,
            ...(validationError === 'AUTH_PASSWORD_POLICY' && status.passwordPolicy
              ? { passwordPolicy: status.passwordPolicy }
              : {}),
          };
        }
        const verified = await osAuth.verify(promptReason());
        if (!verified.verified) {
          return { ok: false, errorCode: verified.errorCode };
        }
        return await host.recoverOwnerViaOsAuth(input);
      } catch {
        return { ok: false, errorCode: 'INTERNAL_SERVER_ERROR' };
      } finally {
        verifyInFlight = false;
      }
    },
  };
}
