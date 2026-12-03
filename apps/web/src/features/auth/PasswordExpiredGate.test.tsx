import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

let passwordExpired = false;

vi.mock('./AuthProvider', () => ({
  useAuth: () => ({ user: { id: 'cashier-1', passwordExpired } }),
}));

vi.mock('./ChangePasswordModal', () => ({
  ChangePasswordModal: ({ required }: { required?: boolean }) => (
    <div data-testid="change-password-modal">{required ? 'required' : 'optional'}</div>
  ),
}));

import { PasswordExpiredGate } from './PasswordExpiredGate';

describe('PasswordExpiredGate', () => {
  beforeEach(() => {
    passwordExpired = false;
  });

  it('renders nothing while the password is current', () => {
    const { container } = render(<PasswordExpiredGate />);
    expect(container).toBeEmptyDOMElement();
  });

  it('forces the change-password modal once the password expired', async () => {
    passwordExpired = true;
    render(<PasswordExpiredGate />);
    expect(await screen.findByTestId('change-password-modal')).toHaveTextContent('required');
  });
});
