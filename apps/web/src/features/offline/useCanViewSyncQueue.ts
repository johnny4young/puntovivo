import { useContext } from 'react';
import { AuthContext } from '@/features/auth/AuthContext';
import { canAccessRole, managerOrAdminRoles } from '@/features/auth/roleAccess';

/** The queue read is manager/admin only on the server; any other role would get a permanent FORBIDDEN card. */
export function useCanViewSyncQueue(): boolean {
  const role = useContext(AuthContext)?.user?.role;
  return canAccessRole(role, managerOrAdminRoles);
}
