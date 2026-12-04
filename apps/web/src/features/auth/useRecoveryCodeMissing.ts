import { trpc } from '@/lib/trpc';

/** True once the server confirms this admin has no confirmed codes or is running low. */
export function useRecoveryCodeMissing(isAdmin: boolean): boolean {
  const status = trpc.auth.recoveryCodeStatus.useQuery(undefined, {
    enabled: isAdmin,
    staleTime: 5 * 60_000,
  });
  if (!isAdmin || !status.data) return false;
  // Mirrors RECOVERY_CODE_LOW_THRESHOLD without pulling the parser into app-shell.
  return !status.data.confirmed || status.data.remainingCount <= 1;
}
