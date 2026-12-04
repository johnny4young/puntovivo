import { useForm } from 'react-hook-form';
import { useTranslation } from 'react-i18next';
import { Modal, ModalButton } from '@/components/form-controls/Modal';
import { useToast } from '@/components/feedback/ToastProvider';
import { translateServerError } from '@/lib/translateServerError';
import { useCriticalMutation } from '@/lib/useCriticalMutation';
import { useAuth } from './AuthProvider';
import { usePasswordPolicyRefresh } from './usePasswordPolicyRefresh';
import {
  formatPasswordPolicyRequirements,
  getPasswordRequirementMessage,
  normalizePasswordPolicy,
  translatePasswordRequirement,
} from './passwordPolicy';

interface ChangePasswordFormValues {
  currentPassword: string;
  newPassword: string;
  confirmPassword: string;
}

interface ChangePasswordModalProps {
  isOpen: boolean;
  onClose: () => void;
  /** When true (expired password), the modal cannot be dismissed without changing password or signing out. */
  required?: boolean;
  /** Why the change is required: the window ran out, or an administrator assigned the password. */
  requiredReason?: 'expired' | 'assigned';
}

const defaultValues: ChangePasswordFormValues = {
  currentPassword: '',
  newPassword: '',
  confirmPassword: '',
};

export function ChangePasswordModal({
  isOpen,
  onClose,
  required = false,
  requiredReason = 'expired',
}: ChangePasswordModalProps) {
  const { runSessionRevocation, tenant, logout } = useAuth();
  const { t, i18n } = useTranslation(['auth', 'common', 'errors']);
  const toast = useToast();
  const form = useForm<ChangePasswordFormValues>({
    defaultValues,
  });
  const changePasswordMutation = useCriticalMutation('auth.changePassword');
  const refreshPasswordPolicy = usePasswordPolicyRefresh();
  const activePolicy = normalizePasswordPolicy(tenant?.settings?.passwordPolicy);

  const handleClose = () => {
    if (required) return;
    form.reset(defaultValues);
    onClose();
  };

  const handleSubmit = form.handleSubmit(async values => {
    try {
      const closed = await runSessionRevocation(() =>
        changePasswordMutation.mutateAsync({
          currentPassword: values.currentPassword,
          newPassword: values.newPassword,
        })
      );
      if (!closed) return;
    } catch (error) {
      refreshPasswordPolicy(error);
      return;
    }

    form.reset(defaultValues);
    onClose();
    toast.success({
      title: t('changePassword.success'),
      description: t('changePassword.successDescription'),
    });
  });

  return (
    <Modal
      isOpen={isOpen}
      onClose={handleClose}
      closeOnBackdrop={!required}
      closeOnEsc={!required}
      showCloseButton={!required}
      title={
        required && requiredReason === 'expired'
          ? t('changePassword.expiredTitle')
          : t('changePassword.title')
      }
      footer={
        <>
          {required ? (
            <ModalButton onClick={() => void logout()} disabled={changePasswordMutation.isPending}>
              {t('changePassword.signOutInstead')}
            </ModalButton>
          ) : (
            <ModalButton onClick={handleClose} disabled={changePasswordMutation.isPending}>
              {t('changePassword.cancel')}
            </ModalButton>
          )}
          <ModalButton
            variant="primary"
            onClick={handleSubmit}
            disabled={changePasswordMutation.isPending}
          >
            {changePasswordMutation.isPending
              ? t('changePassword.updating')
              : t('changePassword.submit')}
          </ModalButton>
        </>
      }
    >
      <form className="space-y-4" onSubmit={handleSubmit}>
        {required && (
          <p
            role="status"
            className="rounded-xl border border-warning-500/30 bg-warning-50 px-3.5 py-2.5 text-sm text-warning-800"
          >
            {t('changePassword.expiredDescription')}
          </p>
        )}
        <p className="text-sm text-secondary-600">
          {formatPasswordPolicyRequirements(activePolicy, t, i18n.language)}
        </p>

        <div>
          <label htmlFor="current-password" className="label">
            {t('changePassword.currentPassword')}
          </label>
          <input
            id="current-password"
            type="password"
            autoComplete="current-password"
            className="input mt-1"
            {...form.register('currentPassword', {
              required: t('changePassword.currentRequired'),
            })}
          />
          {form.formState.errors.currentPassword && (
            <p className="mt-1 text-sm text-danger-600">
              {form.formState.errors.currentPassword.message}
            </p>
          )}
        </div>

        <div>
          <label htmlFor="new-password" className="label">
            {t('changePassword.newPassword')}
          </label>
          <input
            id="new-password"
            type="password"
            autoComplete="new-password"
            className="input mt-1"
            {...form.register('newPassword', {
              required: t('changePassword.newRequired'),
              validate: value =>
                getPasswordRequirementMessage(
                  value,
                  (key, params) => translatePasswordRequirement(t, key, params),
                  activePolicy
                ) ?? true,
            })}
          />
          {form.formState.errors.newPassword && (
            <p className="mt-1 text-sm text-danger-600">
              {form.formState.errors.newPassword.message}
            </p>
          )}
        </div>

        <div>
          <label htmlFor="confirm-password" className="label">
            {t('changePassword.confirmPassword')}
          </label>
          <input
            id="confirm-password"
            type="password"
            autoComplete="new-password"
            className="input mt-1"
            {...form.register('confirmPassword', {
              required: t('changePassword.confirmRequired'),
              validate: value =>
                value === form.getValues('newPassword') || t('changePassword.passwordMismatch'),
            })}
          />
          {form.formState.errors.confirmPassword && (
            <p className="mt-1 text-sm text-danger-600">
              {form.formState.errors.confirmPassword.message}
            </p>
          )}
        </div>

        {changePasswordMutation.error && (
          <p className="text-sm text-danger-600">
            {translateServerError(
              changePasswordMutation.error,
              t,
              t('auth:changePassword.updateError')
            )}
          </p>
        )}
      </form>
    </Modal>
  );
}
