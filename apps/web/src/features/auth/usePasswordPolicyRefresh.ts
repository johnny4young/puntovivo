import { useCallback } from 'react';
import { trpc } from '@/lib/trpc';
import { useAuth } from './AuthProvider';
import { normalizePasswordPolicy } from './passwordPolicy';

/**
 * After the server rejects a password, re-read the tenant policy so the hint
 * next to the field matches the rule it enforced (an admin may have changed it).
 */
export function usePasswordPolicyRefresh(): (error: unknown) => void {
  const { updateTenantSettings } = useAuth();
  const utils = trpc.useUtils();

  return useCallback(
    (error: unknown) => {
      const code = (error as { data?: { errorCode?: unknown } } | null)?.data?.errorCode;
      if (code !== 'AUTH_PASSWORD_POLICY') return;
      utils.passwordPolicy.get.fetch(undefined, { staleTime: 0 }).then(
        policy => updateTenantSettings({ passwordPolicy: normalizePasswordPolicy(policy) }),
        () => undefined
      );
    },
    [updateTenantSettings, utils]
  );
}
