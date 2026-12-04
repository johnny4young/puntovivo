import { lazy, Suspense } from 'react';
import { useAuth } from './AuthProvider';

const ChangePasswordModal = lazy(() =>
  import('./ChangePasswordModal').then(module => ({ default: module.ChangePasswordModal }))
);

/** Root-level so touch, kitchen, mobile and companion shells outside MainLayout are covered too. */
export function PasswordExpiredGate() {
  const { user } = useAuth();
  const reason = user?.passwordChangeRequired
    ? 'assigned'
    : user?.passwordExpired
      ? 'expired'
      : null;
  if (!reason) return null;
  return (
    <Suspense fallback={null}>
      <ChangePasswordModal isOpen required requiredReason={reason} onClose={() => {}} />
    </Suspense>
  );
}
