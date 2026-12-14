import type { OsAuthProvider } from './session/os-auth-prompt.js';

export type DowngradeRestoreAuthorization = 'verified' | 'denied' | 'unavailable';

/**
 * A boot-time downgrade restore runs before any app session exists, so the
 * operating system sign-in is its only proof of authority. Without it, refuse.
 */
export async function authorizeDowngradeRestore(
  osAuth: OsAuthProvider,
  reason: string
): Promise<DowngradeRestoreAuthorization> {
  if (!(await osAuth.isSupported())) return 'unavailable';
  const result = await osAuth.verify(reason);
  return result.verified ? 'verified' : 'denied';
}
