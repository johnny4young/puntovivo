import { trpc } from '@/lib/trpc';

/** Confirms the saved recovery batch and refreshes every surface that reads its status. */
export function useConfirmRecoveryCodes() {
  const utils = trpc.useUtils();
  return trpc.auth.confirmRecoveryCodes.useMutation({
    onSettled: () => utils.auth.recoveryCodeStatus.invalidate(),
  });
}
