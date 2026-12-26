import { lazy, Suspense, useState } from 'react';
import {
  recoveryGuardrailBlocks,
  recoveryGuardrailBlocksFirstStaff,
  type RecoveryGuardrailState,
} from '@puntovivo/shared/account-recovery';
import type { DataTableColumnDef } from '@/components/tables/DataTable';
import {
  AlertTriangle,
  Clock,
  Fingerprint,
  KeyRound,
  Pencil,
  Plus,
  ShieldAlert,
  UserRound,
} from 'lucide-react';
import { useForm, useWatch } from 'react-hook-form';
import { useTranslation } from 'react-i18next';
import { Modal, ModalButton } from '@/components/form-controls/Modal';
import { useToast } from '@/components/feedback/ToastProvider';
import { DataTable } from '@/components/tables/DataTable';
import { TableErrorState } from '@/components/tables/TableErrorState';
import { TableLoadingState } from '@/components/tables/TableLoadingState';
import type { User, UserRole } from '@/types';
import { trpc } from '@/lib/trpc';
import { useCriticalMutation } from '@/lib/useCriticalMutation';
import { useAuth } from '@/features/auth/AuthProvider';
import { useResolvedLocale } from '@/features/locale/LocaleProvider';
import type { CloseEmployeeShiftFormValues } from '@/features/staff/CloseEmployeeShiftModal';
import {
  formatPasswordPolicyRequirements,
  getPasswordRequirementMessage,
  normalizePasswordPolicy,
  translatePasswordRequirement,
  type PasswordPolicy,
} from '@/features/auth/passwordPolicy';
import { usePasswordPolicyRefresh } from '@/features/auth/usePasswordPolicyRefresh';
import { onErrorToast } from '@/lib/mutationHelpers';
import { translateServerError } from '@/lib/translateServerError';
import { RolePermissionAudit } from './RolePermissionAudit';
import { StaffPinModal } from './StaffPinModal';
import { Badge } from '@/components/ui';

const RecoveryCodeModal = lazy(() =>
  import('@/features/auth/RecoveryCodeModal').then(module => ({
    default: module.RecoveryCodeModal,
  }))
);
const CloseEmployeeShiftModal = lazy(() =>
  import('@/features/staff/CloseEmployeeShiftModal').then(module => ({
    default: module.CloseEmployeeShiftModal,
  }))
);
interface OpenShiftSummary {
  id: string;
  siteId: string;
  siteName: string;
  clockedInAt: string;
  hasOpenBreak: boolean;
  openBreakStartedAt: string | null;
  hasOpenCashSession: boolean;
  earliestLegalCloseAt: string;
}

type ManagedUser = User & {
  hasPin: boolean;
  openShift: OpenShiftSummary | null;
};

interface ClosingShiftTarget {
  userName: string;
  shift: OpenShiftSummary;
}
interface UserFormValues {
  email: string;
  name: string;
  role: UserRole;
  isActive: boolean;
  password: string;
}
const createDefaultValues: UserFormValues = {
  email: '',
  name: '',
  role: 'cashier',
  isActive: true,
  password: '',
};
function mapUserToForm(user: User | null): UserFormValues {
  if (!user) {
    return createDefaultValues;
  }
  return {
    email: user.email,
    name: user.name,
    role: user.role,
    isActive: user.isActive ?? true,
    password: '',
  };
}
interface UserFormModalProps {
  isOpen: boolean;
  user: ManagedUser | null;
  currentUserId: string | undefined;
  passwordPolicy: PasswordPolicy;
  isSaving: boolean;
  error: string | null;
  recoveryGuardrailState: RecoveryGuardrailState | null;
  onOpenRecoveryCodes: () => void;
  onRequestCloseShift: (target: ClosingShiftTarget) => void;
  onClose: () => void;
  onSubmit: (values: UserFormValues) => Promise<void>;
}
function UserFormModal({
  isOpen,
  user,
  currentUserId,
  passwordPolicy,
  isSaving,
  error,
  recoveryGuardrailState,
  onOpenRecoveryCodes,
  onRequestCloseShift,
  onClose,
  onSubmit,
}: UserFormModalProps) {
  const { t, i18n } = useTranslation(['settings', 'common', 'recovery', 'schedule']);
  const form = useForm<UserFormValues>({
    defaultValues: mapUserToForm(user),
  });
  const isCreate = !user;
  const selectedRole = useWatch({ control: form.control, name: 'role' });
  const selectedIsActive = useWatch({ control: form.control, name: 'isActive' });
  const isActivatingNonAdmin =
    selectedIsActive && selectedRole !== 'admin' && (isCreate || user?.isActive === false);
  // Same predicates the server enforces: first staff on create, any activation on update.
  const blockedByRecoveryCodes =
    isActivatingNonAdmin &&
    recoveryGuardrailState !== null &&
    (isCreate
      ? recoveryGuardrailBlocksFirstStaff(recoveryGuardrailState)
      : recoveryGuardrailBlocks({
          ...recoveryGuardrailState,
          activeUserCount: recoveryGuardrailState.activeUserCount + 1,
        }));
  const handleSubmit = form.handleSubmit(async values => {
    if (blockedByRecoveryCodes) return;
    await onSubmit(values);
  });
  return (
    <Modal
      isOpen={isOpen}
      onClose={onClose}
      title={isCreate ? t('users.form.createTitle') : t('users.form.editTitle')}
      footer={
        <>
          <ModalButton onClick={onClose} disabled={isSaving}>
            {t('users.form.cancel')}
          </ModalButton>
          <ModalButton
            variant="primary"
            onClick={handleSubmit}
            disabled={isSaving || blockedByRecoveryCodes}
          >
            {isSaving
              ? t('users.form.submitting')
              : isCreate
                ? t('users.form.create')
                : t('users.form.save')}
          </ModalButton>
        </>
      }
    >
      <form className="space-y-4" onSubmit={handleSubmit}>
        {blockedByRecoveryCodes && (
          <div
            role="alert"
            data-testid="users-recovery-guardrail"
            className="space-y-2.5 rounded-xl border border-warning-500/30 bg-warning-50 p-3.5 text-sm text-warning-900"
          >
            <div className="flex items-start gap-2">
              <ShieldAlert
                className="mt-0.5 h-4 w-4 shrink-0 text-warning-700"
                aria-hidden="true"
              />
              <p>{t('recovery:card.staffGuardrailDescription')}</p>
            </div>
            <button
              type="button"
              className="btn-secondary text-xs"
              data-testid="users-recovery-guardrail-action"
              onClick={onOpenRecoveryCodes}
            >
              <KeyRound className="h-3.5 w-3.5" aria-hidden="true" />
              {t('recovery:card.staffGuardrailAction')}
            </button>
          </div>
        )}
        <div>
          <label htmlFor="user-name" className="label">
            {t('users.form.name')}
          </label>
          <input
            id="user-name"
            className="input mt-1"
            {...form.register('name', {
              required: t('users.form.nameRequired'),
            })}
          />
        </div>

        <div>
          <label htmlFor="user-email" className="label">
            {t('users.form.email')}
          </label>
          <input
            id="user-email"
            type="email"
            className="input mt-1"
            {...form.register('email', {
              required: t('users.form.emailRequired'),
            })}
          />
        </div>

        <div>
          <label htmlFor="user-role" className="label">
            {t('users.form.role')}
          </label>
          <select id="user-role" className="input mt-1" {...form.register('role')}>
            <option value="admin">{t('users.roles.admin')}</option>
            <option value="manager">{t('users.roles.manager')}</option>
            <option value="cashier">{t('users.roles.cashier')}</option>
            <option value="viewer">{t('users.roles.viewer')}</option>
          </select>
        </div>

        <label className="flex items-center gap-3 text-sm text-secondary-700">
          <input
            type="checkbox"
            className="h-4 w-4 rounded border-secondary-300"
            {...form.register('isActive')}
          />
          {t('users.form.isActive')}
        </label>

        {user?.isActive && !selectedIsActive && user.openShift && (
          <div
            role="alert"
            data-testid="users-open-shift-warning"
            className="space-y-2.5 rounded-xl border border-warning-300 bg-warning-50 p-3.5 text-sm text-warning-900"
          >
            <div className="flex items-start gap-2">
              <AlertTriangle
                className="mt-0.5 h-4 w-4 shrink-0 text-warning-700"
                aria-hidden="true"
              />
              <p>
                {user.openShift.hasOpenCashSession
                  ? t('schedule:attendance.adminClose.usersCashSessionWarning', {
                      site: user.openShift.siteName,
                    })
                  : t('schedule:attendance.adminClose.usersDeactivateWarning', {
                      site: user.openShift.siteName,
                    })}
              </p>
            </div>
            {!user.openShift.hasOpenCashSession && user.id !== currentUserId && (
              <button
                type="button"
                className="btn-secondary text-xs"
                onClick={() => onRequestCloseShift({ userName: user.name, shift: user.openShift! })}
              >
                <Clock className="h-3.5 w-3.5" aria-hidden="true" />
                {t('schedule:attendance.adminClose.action')}
              </button>
            )}
          </div>
        )}

        {isCreate && (
          <div>
            <label htmlFor="user-password" className="label">
              {t('users.form.initialPassword')}
            </label>
            <input
              id="user-password"
              type="password"
              className="input mt-1"
              {...form.register('password', {
                required: t('users.form.passwordRequired'),
                validate: value =>
                  getPasswordRequirementMessage(
                    value,
                    (key, params) => translatePasswordRequirement(t, key, params),
                    passwordPolicy
                  ) ?? true,
              })}
            />
            <p className="mt-1 text-xs text-fg2">
              {formatPasswordPolicyRequirements(passwordPolicy, t, i18n.language)}
            </p>
            {form.formState.errors.password && (
              <p className="mt-1 text-sm text-danger-500">
                {form.formState.errors.password.message}
              </p>
            )}
          </div>
        )}

        {error && <p className="text-sm text-danger-500">{error}</p>}
      </form>
    </Modal>
  );
}
interface ResetPasswordModalProps {
  isOpen: boolean;
  user: User | null;
  passwordPolicy: PasswordPolicy;
  isSaving: boolean;
  error: string | null;
  onClose: () => void;
  onSubmit: (password: string) => Promise<void>;
}
function ResetPasswordModal({
  isOpen,
  user,
  passwordPolicy,
  isSaving,
  error,
  onClose,
  onSubmit,
}: ResetPasswordModalProps) {
  const { t, i18n } = useTranslation(['settings', 'common']);
  const form = useForm<{
    password: string;
  }>({
    defaultValues: {
      password: '',
    },
  });
  const handleSubmit = form.handleSubmit(async values => {
    await onSubmit(values.password);
  });
  return (
    <Modal
      isOpen={isOpen}
      onClose={onClose}
      title={t('users.resetPassword.title')}
      footer={
        <>
          <ModalButton onClick={onClose} disabled={isSaving}>
            {t('users.form.cancel')}
          </ModalButton>
          <ModalButton variant="primary" onClick={handleSubmit} disabled={isSaving}>
            {isSaving ? t('users.form.submitting') : t('users.resetPassword.submit')}
          </ModalButton>
        </>
      }
    >
      <form className="space-y-4" onSubmit={handleSubmit}>
        <p className="text-sm text-secondary-600">
          {t('users.resetPassword.description')}{' '}
          {user?.name ?? t('users.resetPassword.fallbackUser')}.
        </p>
        <div>
          <label htmlFor="reset-password" className="label">
            {t('users.resetPassword.newPassword')}
          </label>
          <input
            id="reset-password"
            type="password"
            className="input mt-1"
            {...form.register('password', {
              required: t('users.form.passwordRequired'),
              validate: value =>
                getPasswordRequirementMessage(
                  value,
                  (key, params) => translatePasswordRequirement(t, key, params),
                  passwordPolicy
                ) ?? true,
            })}
          />
          <p className="mt-1 text-xs text-fg2">
            {formatPasswordPolicyRequirements(passwordPolicy, t, i18n.language)}
          </p>
          {form.formState.errors.password && (
            <p className="mt-1 text-sm text-danger-500">{form.formState.errors.password.message}</p>
          )}
        </div>
        {error && <p className="text-sm text-danger-500">{error}</p>}
      </form>
    </Modal>
  );
}
function canManageUsers(role: UserRole | undefined): boolean {
  return role === 'admin';
}
export function UsersPage() {
  const { t } = useTranslation(['settings', 'errors', 'schedule']);
  const { user: currentUser, tenant, logout } = useAuth();
  const locale = useResolvedLocale();
  const passwordPolicy = normalizePasswordPolicy(tenant?.settings?.passwordPolicy);
  const toast = useToast();
  const utils = trpc.useUtils();
  const refreshPasswordPolicy = usePasswordPolicyRefresh();
  const usersQuery = trpc.users.list.useQuery({
    page: 1,
    perPage: 50,
  });
  const [isUserModalOpen, setIsUserModalOpen] = useState(false);
  const [isRecoveryCodeOpen, setIsRecoveryCodeOpen] = useState(false);
  const [editingUserId, setEditingUserId] = useState<string | null>(null);
  const [closingShift, setClosingShift] = useState<ClosingShiftTarget | null>(null);
  const [passwordUser, setPasswordUser] = useState<User | null>(null);
  const [pinUser, setPinUser] = useState<ManagedUser | null>(null);
  const canManage = canManageUsers(currentUser?.role);
  const recoveryStatusQuery = trpc.auth.recoveryCodeStatus.useQuery(undefined, {
    enabled: canManage,
    staleTime: 60_000,
  });
  const recoveryStatus = recoveryStatusQuery.data;
  const recoveryGuardrailState: RecoveryGuardrailState | null = recoveryStatus
    ? {
        activeUserCount: recoveryStatus.activeUserCount,
        activeAdminCount: recoveryStatus.activeAdminCount,
        hasConfirmedCode: recoveryStatus.confirmed,
      }
    : null;
  const users: ManagedUser[] = (usersQuery.data?.items ?? []).map(user => ({
    ...user,
    isActive: user.isActive ?? true,
    hasPin: user.hasPin,
    openShift: user.openShift ?? null,
  }));
  const editingUser = editingUserId
    ? (users.find(item => item.id === editingUserId) ?? null)
    : null;
  const createMutation = useCriticalMutation('users.create', {
    onSuccess: async () => {
      await utils.users.list.invalidate();
      await utils.auth.recoveryCodeStatus.invalidate();
      setIsUserModalOpen(false);
      setEditingUserId(null);
      toast.success({
        title: t('users.toast.created'),
      });
    },
    onError: error => {
      refreshPasswordPolicy(error);
      onErrorToast(toast, t, { titleKey: 'settings:users.toast.createError' })(error);
    },
  });
  const updateMutation = useCriticalMutation('users.update', {
    onSuccess: async (data, variables) => {
      const previousUser = users.find(item => item.id === variables.id);
      const wasDeactivated = previousUser?.isActive === true && variables.isActive === false;
      await utils.users.list.invalidate();
      await utils.auth.recoveryCodeStatus.invalidate();
      setIsUserModalOpen(false);
      setEditingUserId(null);
      const updatedOwnClaims =
        variables.id === currentUser?.id &&
        ((variables.email !== undefined && variables.email !== currentUser.email) ||
          (variables.role !== undefined && variables.role !== currentUser.role));
      if (updatedOwnClaims) {
        toast.success({
          title: t('users.toast.updated'),
          description: t('users.toast.claimsChanged'),
        });
        await logout();
        return;
      }
      if (wasDeactivated && data.openShift !== null) {
        if (data.openShift.hasOpenCashSession) {
          toast.warning({
            title: t('schedule:attendance.adminClose.usersDeactivatedCashSession'),
          });
        } else {
          const targetName = data.name ?? previousUser?.name ?? '';
          toast.warning({
            title: t('schedule:attendance.adminClose.usersDeactivatedOpenShift'),
          });
          if (variables.id !== currentUser?.id) {
            closeShiftMutation.reset();
            setClosingShift({ userName: targetName, shift: data.openShift });
          }
        }
        return;
      }
      toast.success({
        title: t('users.toast.updated'),
      });
    },
    onError: error => {
      refreshPasswordPolicy(error);
      onErrorToast(toast, t, { titleKey: 'settings:users.toast.updateError' })(error);
    },
  });
  const closeShiftMutation = useCriticalMutation('employeeShifts.closeForEmployee', {
    onSuccess: async result => {
      await Promise.all([
        utils.users.list.invalidate(),
        utils.employeeShifts.attendance.list.invalidate(),
        utils.workforce.payroll.runs.preparation.invalidate(),
      ]);
      setClosingShift(null);
      if (result.requiresCorrection) {
        toast.warning({
          title: t('schedule:attendance.adminClose.savedNeedsCorrection'),
        });
      } else {
        toast.success({
          title: t('schedule:attendance.adminClose.saved'),
        });
      }
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'schedule:attendance.adminClose.saveError',
    }),
  });
  const resetPasswordMutation = trpc.users.resetPassword.useMutation({
    onSuccess: async (_data, variables) => {
      setPasswordUser(null);
      if (variables.id === currentUser?.id) {
        toast.success({
          title: t('users.toast.passwordReset'),
          description: t('users.toast.passwordChanged'),
        });
        await logout();
        return;
      }
      toast.success({
        title: t('users.toast.passwordReset'),
      });
    },
    onError: error => {
      refreshPasswordPolicy(error);
      onErrorToast(toast, t, { titleKey: 'settings:users.toast.updateError' })(error);
    },
  });
  const setStaffPinMutation = useCriticalMutation('users.setStaffPin', {
    onSuccess: async data => {
      await utils.users.list.invalidate();
      await utils.auth.recoveryCodeStatus.invalidate();
      setPinUser(null);
      toast.success({
        title: data.hasPin ? t('users.toast.pinSaved') : t('users.toast.pinCleared'),
      });
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'settings:users.toast.pinError',
    }),
  });
  const columns: DataTableColumnDef<ManagedUser>[] = [
    {
      accessorKey: 'name',
      header: t('users.columns.user'),
      size: 220,
      cell: ({ row }) => (
        <div className="flex items-center gap-3">
          <div className="flex h-9 w-9 items-center justify-center rounded-full bg-primary-100">
            <UserRound className="h-4 w-4 text-primary-700" />
          </div>
          <div>
            <p className="font-medium text-secondary-900">{row.original.name}</p>
            <p className="text-xs text-secondary-500">{row.original.email}</p>
          </div>
        </div>
      ),
    },
    {
      accessorKey: 'role',
      header: t('users.columns.role'),
      size: 120,
      cell: ({ row }) => <span>{t(`users.roles.${row.original.role}`)}</span>,
    },
    {
      accessorKey: 'hasPin',
      header: t('users.columns.pin'),
      size: 140,
      cell: ({ row }) => (
        <Badge variant={row.original.hasPin ? 'success' : 'neutral'}>
          {row.original.hasPin ? t('users.columns.pinConfigured') : t('users.columns.pinMissing')}
        </Badge>
      ),
    },
    {
      accessorKey: 'isActive',
      header: t('users.columns.status'),
      size: 210,
      cell: ({ row }) => (
        <div className="flex flex-wrap items-center gap-1.5">
          <Badge variant={row.original.isActive ? 'success' : 'neutral'}>
            {row.original.isActive ? t('users.columns.active') : t('users.columns.inactive')}
          </Badge>
          {!row.original.isActive &&
            row.original.openShift &&
            row.original.id !== currentUser?.id && (
              <button
                type="button"
                className="btn-secondary px-2 py-0.5 text-xs"
                disabled={row.original.openShift.hasOpenCashSession}
                title={
                  row.original.openShift.hasOpenCashSession
                    ? t('schedule:attendance.adminClose.usersCloseBlocked')
                    : t('schedule:attendance.adminClose.action')
                }
                onClick={() => {
                  closeShiftMutation.reset();
                  setClosingShift({
                    userName: row.original.name,
                    shift: row.original.openShift!,
                  });
                }}
              >
                <Clock className="h-3 w-3" aria-hidden="true" />
                {t('schedule:attendance.adminClose.action')}
              </button>
            )}
        </div>
      ),
    },
    {
      id: 'actions',
      size: 120,
      cell: ({ row }) => (
        <div className="flex items-center gap-1">
          <button
            className="btn-ghost btn-icon h-8 w-8"
            aria-label={t('users.actions.edit', {
              name: row.original.name,
            })}
            title={t('users.actions.edit', {
              name: row.original.name,
            })}
            onClick={() => {
              setEditingUserId(row.original.id);
              setIsUserModalOpen(true);
            }}
            disabled={!canManage}
          >
            <Pencil className="h-4 w-4" />
          </button>
          <button
            className="btn-ghost btn-icon h-8 w-8"
            aria-label={t('users.actions.resetPassword', {
              name: row.original.name,
            })}
            title={t('users.actions.resetPassword', {
              name: row.original.name,
            })}
            onClick={() => setPasswordUser(row.original)}
            disabled={!canManage}
          >
            <KeyRound className="h-4 w-4" />
          </button>
          <button
            className="btn-ghost btn-icon h-8 w-8"
            aria-label={t('users.actions.managePin', {
              name: row.original.name,
            })}
            title={t('users.actions.managePin', {
              name: row.original.name,
            })}
            onClick={() => setPinUser(row.original)}
            disabled={!canManage}
          >
            <Fingerprint className="h-4 w-4" />
          </button>
        </div>
      ),
    },
  ];
  const handleSubmitUser = async (values: UserFormValues) => {
    if (editingUser) {
      await updateMutation.mutateAsync({
        id: editingUser.id,
        email: values.email,
        name: values.name,
        role: values.role,
        isActive: values.isActive,
      });
      return;
    }
    await createMutation.mutateAsync({
      email: values.email,
      name: values.name,
      password: values.password,
      role: values.role,
      isActive: values.isActive,
    });
  };
  if (!canManage) {
    return (
      <div className="space-y-6">
        <div>
          <h1 data-shell-title className="text-2xl font-bold text-secondary-900">
            {t('users.title')}
          </h1>
          <p className="mt-1 text-sm text-secondary-500">{t('users.description')}</p>
        </div>
        <div className="rounded-xl border border-warning-200 bg-warning-50 px-4 py-3 text-sm text-warning-700">
          {t('users.permissionNote')}
        </div>
      </div>
    );
  }
  return (
    <div className="space-y-6">
      <div className="flex items-center justify-between">
        <div>
          <h1 data-shell-title className="text-2xl font-bold text-secondary-900">
            {t('users.title')}
          </h1>
          <p className="mt-1 text-sm text-secondary-500">{t('users.description')}</p>
        </div>
        <button
          className="btn-primary flex items-center gap-2"
          onClick={() => {
            setEditingUserId(null);
            setIsUserModalOpen(true);
          }}
          disabled={!canManage}
        >
          <Plus className="h-5 w-5" />
          {t('users.add')}
        </button>
      </div>

      <div className="card p-6">
        {usersQuery.isLoading && <TableLoadingState message={t('users.loading')} />}
        {usersQuery.error && (
          <TableErrorState
            title={t('users.error')}
            message={usersQuery.error.message}
            onRetry={() => {
              void usersQuery.refetch();
            }}
          />
        )}
        {!usersQuery.isLoading && !usersQuery.error && (
          <DataTable
            columns={columns}
            data={users}
            searchKey="name"
            searchPlaceholder={t('users.search')}
            pageSize={10}
          />
        )}
      </div>

      <RolePermissionAudit />

      {isUserModalOpen && (
        <UserFormModal
          key={editingUser?.id ?? 'new-user'}
          isOpen={!isRecoveryCodeOpen && !closingShift}
          user={editingUser}
          currentUserId={currentUser?.id}
          passwordPolicy={passwordPolicy}
          isSaving={createMutation.isPending || updateMutation.isPending}
          recoveryGuardrailState={recoveryGuardrailState}
          onOpenRecoveryCodes={() => setIsRecoveryCodeOpen(true)}
          onRequestCloseShift={target => {
            closeShiftMutation.reset();
            setClosingShift(target);
          }}
          error={
            createMutation.error || updateMutation.error
              ? translateServerError(
                  createMutation.error ?? updateMutation.error,
                  t,
                  t('errors:server.unknown')
                )
              : null
          }
          onClose={() => {
            setIsUserModalOpen(false);
            setEditingUserId(null);
          }}
          onSubmit={handleSubmitUser}
        />
      )}

      {closingShift && (
        <Suspense fallback={null}>
          <CloseEmployeeShiftModal
            key={closingShift.shift.id}
            isOpen
            isSaving={closeShiftMutation.isPending}
            employeeName={closingShift.userName}
            siteName={closingShift.shift.siteName}
            clockedInAt={closingShift.shift.clockedInAt}
            hasOpenBreak={closingShift.shift.hasOpenBreak}
            openBreakStartedAt={closingShift.shift.openBreakStartedAt}
            hasOpenCashSession={closingShift.shift.hasOpenCashSession}
            earliestLegalCloseAt={closingShift.shift.earliestLegalCloseAt}
            timeZone={locale.timezone}
            error={
              closeShiftMutation.error
                ? translateServerError(
                    closeShiftMutation.error,
                    t,
                    t('schedule:attendance.adminClose.saveError')
                  )
                : null
            }
            onClose={() => setClosingShift(null)}
            onSubmit={(values: CloseEmployeeShiftFormValues) => {
              closeShiftMutation.mutate({
                employeeShiftId: closingShift.shift.id,
                endDate: values.endDate,
                endTime: values.endTime,
                reason: values.reason,
              });
            }}
          />
        </Suspense>
      )}

      <ResetPasswordModal
        key={passwordUser?.id ?? 'reset-user'}
        isOpen={!!passwordUser}
        user={passwordUser}
        passwordPolicy={passwordPolicy}
        isSaving={resetPasswordMutation.isPending}
        error={
          resetPasswordMutation.error
            ? translateServerError(resetPasswordMutation.error, t, t('errors:server.unknown'))
            : null
        }
        onClose={() => setPasswordUser(null)}
        onSubmit={async password => {
          if (!passwordUser) {
            return;
          }
          await resetPasswordMutation.mutateAsync({
            id: passwordUser.id,
            newPassword: password,
          });
        }}
      />

      <StaffPinModal
        key={pinUser?.id ?? 'staff-pin-closed'}
        user={pinUser}
        isSaving={setStaffPinMutation.isPending}
        error={setStaffPinMutation.error?.message ?? null}
        onClose={() => setPinUser(null)}
        onSubmit={async pin => {
          if (!pinUser) {
            return;
          }
          try {
            await setStaffPinMutation.mutateAsync({
              id: pinUser.id,
              pin,
            });
          } catch {
            // The mutation error remains rendered in the modal and toast.
          }
        }}
      />
      {isRecoveryCodeOpen && (
        <Suspense fallback={null}>
          <RecoveryCodeModal onClose={() => setIsRecoveryCodeOpen(false)} />
        </Suspense>
      )}
    </div>
  );
}
