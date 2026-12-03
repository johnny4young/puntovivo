import { lazy, Suspense } from 'react';
import { useAuth } from './AuthProvider';

const ChangePasswordModal = lazy(() =>
  import('./ChangePasswordModal').then(module => ({ default: module.ChangePasswordModal }))
);

/** Root-level so touch, kitchen, mobile and companion shells outside MainLayout are covered too. */
export function PasswordExpiredGate() {
  const { user } = useAuth();
  if (user?.passwordExpired !== true) return null;
  return (
    <Suspense fallback={null}>
      <ChangePasswordModal isOpen required onClose={() => {}} />
    </Suspense>
  );
}
