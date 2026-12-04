import { renderHook } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { PASSWORD_POLICY_PRESETS } from '@puntovivo/shared/password-policy';

const { fetchMock, updateTenantSettingsMock } = vi.hoisted(() => ({
  fetchMock: vi.fn(),
  updateTenantSettingsMock: vi.fn(),
}));

vi.mock('@/lib/trpc', () => ({
  trpc: { useUtils: () => ({ passwordPolicy: { get: { fetch: fetchMock } } }) },
}));

vi.mock('./AuthProvider', () => ({
  useAuth: () => ({ updateTenantSettings: updateTenantSettingsMock }),
}));

import { usePasswordPolicyRefresh } from './usePasswordPolicyRefresh';

const policyRejection = Object.assign(new Error('Password does not meet security requirements'), {
  data: { errorCode: 'AUTH_PASSWORD_POLICY' },
});

describe('usePasswordPolicyRefresh', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('re-reads the server policy into the session after a policy rejection', async () => {
    fetchMock.mockResolvedValue({ ...PASSWORD_POLICY_PRESETS.standard, defaults: {} });
    const { result } = renderHook(() => usePasswordPolicyRefresh());

    result.current(policyRejection);

    expect(fetchMock).toHaveBeenCalledWith(undefined, { staleTime: 0 });
    await vi.waitFor(() => {
      expect(updateTenantSettingsMock).toHaveBeenCalledWith({
        passwordPolicy: PASSWORD_POLICY_PRESETS.standard,
      });
    });
  });

  it('ignores errors that are not policy rejections', () => {
    const { result } = renderHook(() => usePasswordPolicyRefresh());

    result.current(
      Object.assign(new Error('nope'), { data: { errorCode: 'AUTH_INVALID_PASSWORD' } })
    );
    result.current(null);

    expect(fetchMock).not.toHaveBeenCalled();
  });
});
