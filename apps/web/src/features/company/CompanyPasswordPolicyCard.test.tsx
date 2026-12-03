import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_PASSWORD_POLICY, type PasswordPolicy } from '@puntovivo/shared/password-policy';
import i18n from '@/i18n';

const toastSuccess = vi.fn();
const toastError = vi.fn();
const updateMutate = vi.fn();
const updateTenantSettings = vi.fn();
const invalidateGet = vi.fn(async () => undefined);

let getResponse: PasswordPolicy & { defaults: PasswordPolicy } = {
  ...DEFAULT_PASSWORD_POLICY,
  defaults: DEFAULT_PASSWORD_POLICY,
};

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: toastSuccess,
    error: toastError,
    info: vi.fn(),
    warning: vi.fn(),
  }),
}));

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: () => ({
    updateTenantSettings,
  }),
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      passwordPolicy: {
        get: {
          setData: vi.fn(),
          invalidate: invalidateGet,
        },
      },
    }),
    passwordPolicy: {
      get: {
        useQuery: () => ({
          data: getResponse,
          isLoading: false,
          error: null,
        }),
      },
      update: {
        useMutation: (options: { onSuccess?: (saved: PasswordPolicy) => void }) => ({
          mutate: (input: PasswordPolicy) => {
            updateMutate(input);
            options.onSuccess?.(input);
          },
          isPending: false,
        }),
      },
    },
  },
}));

import { CompanyPasswordPolicyCard } from './CompanyPasswordPolicyCard';

describe('CompanyPasswordPolicyCard', () => {
  beforeEach(async () => {
    vi.clearAllMocks();
    getResponse = {
      ...DEFAULT_PASSWORD_POLICY,
      defaults: DEFAULT_PASSWORD_POLICY,
    };
    await i18n.changeLanguage('es');
  });

  it('renders the starter 4-character policy by default and applies the strict preset', () => {
    render(<CompanyPasswordPolicyCard />);

    expect(screen.getByTestId('password-policy-min-length')).toHaveValue(4);
    expect(screen.getByTestId('password-policy-summary')).toHaveTextContent(
      'Use una contraseña de al menos 4 caracteres.'
    );
    expect(screen.getByTestId('password-policy-save')).toBeDisabled();

    fireEvent.click(screen.getByTestId('password-policy-preset-strict'));
    expect(screen.getByTestId('password-policy-min-length')).toHaveValue(12);
    expect(screen.getByTestId('password-policy-expiration-days')).toHaveValue(90);

    fireEvent.click(screen.getByTestId('password-policy-save'));
    expect(updateMutate).toHaveBeenCalledWith({
      minLength: 12,
      requireUppercase: true,
      requireLowercase: true,
      requireNumber: true,
      requireSpecialChar: true,
      expirationDays: 90,
      requireChangeAfterAdminSet: true,
    });
    expect(updateTenantSettings).toHaveBeenCalledWith({
      passwordPolicy: {
        minLength: 12,
        requireUppercase: true,
        requireLowercase: true,
        requireNumber: true,
        requireSpecialChar: true,
        expirationDays: 90,
        requireChangeAfterAdminSet: true,
      },
    });
    expect(toastSuccess).toHaveBeenCalledTimes(1);
  });

  it('validates custom minLength and expirationDays bounds before submitting', () => {
    render(<CompanyPasswordPolicyCard />);

    fireEvent.change(screen.getByTestId('password-policy-min-length'), { target: { value: '2' } });
    fireEvent.click(screen.getByTestId('password-policy-save'));
    expect(updateMutate).not.toHaveBeenCalled();
    expect(toastError).toHaveBeenCalledTimes(1);

    fireEvent.change(screen.getByTestId('password-policy-min-length'), { target: { value: '8' } });
    fireEvent.click(screen.getByTestId('password-policy-number'));
    fireEvent.click(screen.getByTestId('password-policy-expiration-toggle'));
    fireEvent.change(screen.getByTestId('password-policy-expiration-days'), {
      target: { value: '60' },
    });
    fireEvent.click(screen.getByTestId('password-policy-change-after-admin-set'));
    fireEvent.click(screen.getByTestId('password-policy-save'));

    expect(updateMutate).toHaveBeenCalledWith({
      minLength: 8,
      requireUppercase: false,
      requireLowercase: false,
      requireNumber: true,
      requireSpecialChar: false,
      expirationDays: 60,
      requireChangeAfterAdminSet: true,
    });
  });
});
