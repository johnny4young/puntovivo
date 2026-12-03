import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

let passwordExpired = false;
let passwordChangeRequired = false;

vi.mock('./AuthProvider', () => ({
  useAuth: () => ({ user: { id: 'cashier-1', passwordExpired, passwordChangeRequired } }),
}));

vi.mock('./ChangePasswordModal', () => ({
  ChangePasswordModal: ({
    required,
    requiredReason,
  }: {
    required?: boolean;
    requiredReason?: string;
  }) => (
    <div data-testid="change-password-modal">
      {required ? `required:${requiredReason}` : 'optional'}
    </div>
  ),
}));

import { PasswordExpiredGate } from './PasswordExpiredGate';

describe('PasswordExpiredGate', () => {
  beforeEach(() => {
    passwordExpired = false;
    passwordChangeRequired = false;
  });

  it('renders nothing while the password is current', () => {
    const { container } = render(<PasswordExpiredGate />);
    expect(container).toBeEmptyDOMElement();
  });

  it('forces the change-password modal once the password expired', async () => {
    passwordExpired = true;
    render(<PasswordExpiredGate />);
    expect(await screen.findByTestId('change-password-modal')).toHaveTextContent(
      'required:expired'
    );
  });

  it('explains an administrator-assigned password instead of calling it expired', async () => {
    passwordChangeRequired = true;
    passwordExpired = true;
    render(<PasswordExpiredGate />);
    expect(await screen.findByTestId('change-password-modal')).toHaveTextContent(
      'required:assigned'
    );
  });
});
