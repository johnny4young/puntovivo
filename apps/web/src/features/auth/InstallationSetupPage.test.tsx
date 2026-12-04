import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, screen, waitFor } from '@testing-library/react';
import { restoreClipboard, stubClipboard } from '@/test/clipboard';
import { render } from '@/test/utils';
import i18n from '@/i18n';

const mocks = vi.hoisted(() => ({
  login: vi.fn(),
  claim: vi.fn(),
  confirmCodes: vi.fn(),
  invalidateRecoveryStatus: vi.fn(),
  native: vi.fn(),
}));
vi.mock('./AuthProvider', () => ({ useAuth: () => ({ login: mocks.login }) }));
vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      auth: { recoveryCodeStatus: { invalidate: mocks.invalidateRecoveryStatus } },
    }),
  },
  vanillaClient: {
    auth: {
      completeSetup: { mutate: mocks.claim },
      confirmRecoveryCodes: { mutate: mocks.confirmCodes },
    },
  },
}));
import { InstallationSetupPage } from './InstallationSetupPage';
const countries = [{ code: 'CO', nameEn: 'Colombia', nameEs: 'Colombia', currencyCode: 'COP' }];
const password = 'OwnerPassword42!';
const savedApi = window.api;

beforeEach(async () => {
  await i18n.changeLanguage('en');
  window.localStorage.removeItem('puntovivo-language-preference');
  Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', {
    configurable: true,
    value: vi.fn(),
  });
  mocks.login.mockReset().mockResolvedValue(undefined);
  mocks.claim.mockReset().mockResolvedValue({ created: true });
  mocks.confirmCodes.mockReset().mockResolvedValue({ confirmed: true, remainingCount: 5 });
  mocks.invalidateRecoveryStatus.mockReset().mockResolvedValue(undefined);
  mocks.native.mockReset().mockResolvedValue({ ok: true });
  Object.defineProperty(window, 'api', { configurable: true, value: undefined });
});
afterEach(() => {
  Object.defineProperty(window, 'api', { configurable: true, value: savedApi });
  restoreClipboard();
});
function fill(id: string, value: string) {
  fireEvent.change(document.getElementById(`setup-${id}`)!, { target: { value } });
}
async function business() {
  fill('businessName', 'My Store');
  fill('siteName', 'Main Store');
  fill('countryCode', 'CO');
  fireEvent.click(screen.getByRole('button', { name: 'Continue' }));
  await screen.findByLabelText('Your name');
}
function owner() {
  fill('ownerName', 'Owner');
  fill('email', 'owner@example.com');
  fill('password', password);
  fill('confirmPassword', password);
}

describe('first-use ownership UI', () => {
  it('switches before ownership, translates existing errors and clears corrected fields', async () => {
    render(<InstallationSetupPage countries={countries} onSignIn={vi.fn()} />);
    fireEvent.click(screen.getByRole('button', { name: 'Continue' }));
    await screen.findAllByText('Complete this field.');
    fireEvent.click(screen.getByRole('button', { name: 'Language' }));
    fireEvent.click(screen.getByRole('option', { name: 'Español' }));
    await screen.findByRole('heading', { name: 'Empiece con su negocio.' });
    await waitFor(() => expect(screen.queryByText('Complete this field.')).not.toBeInTheDocument());
    expect(window.localStorage.getItem('puntovivo-language-preference')).toBe('es');
    fill('businessName', 'Negocio sintético');
    await waitFor(() =>
      expect(screen.getByLabelText('Nombre del negocio')).not.toHaveAttribute(
        'aria-invalid',
        'true'
      )
    );
    expect(mocks.claim).not.toHaveBeenCalled();
  });

  it.each([
    ['en', 'Start with your business.', 'Business name'],
    ['es', 'Empiece con su negocio.', 'Nombre del negocio'],
  ] as const)(
    'renders clear %s first control and no false readiness claim',
    async (language, title, firstControl) => {
      await i18n.changeLanguage(language);
      render(<InstallationSetupPage countries={countries} onSignIn={vi.fn()} />);
      expect(screen.getByRole('heading', { name: title })).toBeVisible();
      await waitFor(() => expect(screen.getByLabelText(firstControl)).toHaveFocus());
      expect(document.body).not.toHaveTextContent(/setup\.[a-zA-Z]|presets\.[a-zA-Z]|undefined/);
    }
  );

  it('requires explicit business/country and preserves values when going back', async () => {
    render(<InstallationSetupPage countries={countries} onSignIn={vi.fn()} />);
    fireEvent.click(screen.getByRole('button', { name: 'Continue' }));
    await waitFor(() => expect(screen.getAllByText('Complete this field.')).toHaveLength(3));
    expect(screen.getByLabelText('Business name')).toHaveFocus();
    await business();
    await waitFor(() => expect(screen.getByLabelText('Your name')).toHaveFocus());
    fireEvent.click(screen.getByRole('button', { name: 'Back' }));
    expect(screen.getByLabelText('Business name')).toHaveValue('My Store');
    expect(screen.getByLabelText('Country and currency')).toHaveValue('CO');
    expect(mocks.claim).not.toHaveBeenCalled();
  });

  it('requires strong matching passwords and a code before a web claim', async () => {
    render(<InstallationSetupPage countries={countries} onSignIn={vi.fn()} />);
    await business();
    owner();
    fill('password', 'weak');
    fill('confirmPassword', 'different');
    fireEvent.click(screen.getByRole('button', { name: 'Create my workspace' }));
    expect(await screen.findByText('The passwords do not match.')).toBeVisible();
    expect(
      screen.getByText('Enter the 64-character installation code from the server.')
    ).toBeVisible();
    expect(mocks.claim).not.toHaveBeenCalled();
  });

  it('claims once, clears secrets, and offers login recovery without recreating ownership', async () => {
    mocks.login.mockRejectedValue(new Error('network transport lost'));
    const signIn = vi.fn();
    render(<InstallationSetupPage countries={countries} onSignIn={signIn} />);
    await business();
    owner();
    fill('token', 'b'.repeat(64));
    fireEvent.click(screen.getByRole('button', { name: 'Create my workspace' }));
    expect(
      await screen.findByRole('heading', { name: 'Your workspace was created' })
    ).toBeVisible();
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Go to sign in' })).toBeEnabled()
    );
    expect(mocks.claim).toHaveBeenCalledOnce();
    expect(mocks.claim).toHaveBeenCalledWith({
      businessName: 'My Store',
      siteName: 'Main Store',
      countryCode: 'CO',
      presetId: 'retail',
      ownerName: 'Owner',
      email: 'owner@example.com',
      password,
      token: 'b'.repeat(64),
    });
    expect(mocks.login).toHaveBeenCalledWith({ email: 'owner@example.com', password });
    expect(document.querySelector('input[type=password]')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Go to sign in' }));
    expect(signIn).toHaveBeenCalledOnce();
  });

  it('uses the native fixed claim without exposing an installation-code input', async () => {
    Object.defineProperty(window, 'api', {
      configurable: true,
      value: { session: { completeSetup: mocks.native } },
    });
    render(<InstallationSetupPage countries={countries} onSignIn={vi.fn()} />);
    await business();
    owner();
    expect(screen.queryByLabelText('Installation code')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Create my workspace' }));
    await waitFor(() => expect(mocks.native).toHaveBeenCalledOnce());
    expect(mocks.native.mock.calls[0]![0]).not.toHaveProperty('token');
    expect(mocks.native.mock.calls[0]![0]).not.toHaveProperty('confirmPassword');
    expect(mocks.claim).not.toHaveBeenCalled();
  });

  it('keeps rejection readable and does not log in or expose internal details', async () => {
    mocks.claim.mockRejectedValue({
      data: { errorCode: 'SETUP_TOKEN_INVALID' },
      message: 'SECRET SQLITE /Users/owner',
    });
    render(<InstallationSetupPage countries={countries} onSignIn={vi.fn()} />);
    await business();
    owner();
    fill('token', 'b'.repeat(64));
    fireEvent.click(screen.getByRole('button', { name: 'Create my workspace' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'The installation code is invalid or expired.'
    );
    expect(document.body).not.toHaveTextContent(/SECRET|SQLITE|\/Users/);
    expect(mocks.login).not.toHaveBeenCalled();
  });

  it('directs a competing completed claim to the existing owner, not a retry', async () => {
    mocks.claim.mockRejectedValue({ data: { errorCode: 'SETUP_ALREADY_COMPLETED' } });
    render(<InstallationSetupPage countries={countries} onSignIn={vi.fn()} />);
    await business();
    owner();
    fill('token', 'b'.repeat(64));
    fireEvent.click(screen.getByRole('button', { name: 'Create my workspace' }));
    expect(
      await screen.findByRole('heading', { name: 'This installation already has an owner' })
    ).toBeVisible();
    expect(mocks.login).not.toHaveBeenCalled();
  });

  it('shows initial recovery codes after claim and confirms them when chosen', async () => {
    const initialCodes = [
      'AB12C-DE34F-GH56J-KM78N',
      'PQ90R-ST12V-WX34Y-Z5678',
      '23456-789AB-CDEFG-HJKMN',
      'PQRST-VWXYZ-01234-56789',
      '98765-43210-ZYXWV-TSRQP',
    ];
    mocks.claim.mockResolvedValue({ created: true, recoveryCodes: initialCodes });
    render(<InstallationSetupPage countries={countries} onSignIn={vi.fn()} />);
    await business();
    owner();
    fill('token', 'b'.repeat(64));
    fireEvent.click(screen.getByRole('button', { name: 'Create my workspace' }));

    const list = await screen.findByTestId('setup-recovery-codes');
    expect(list).toHaveTextContent(initialCodes[0]!);
    expect(mocks.login).not.toHaveBeenCalled();

    fireEvent.click(screen.getByTestId('setup-recovery-confirm'));
    await waitFor(() =>
      expect(mocks.login).toHaveBeenCalledWith({ email: 'owner@example.com', password })
    );
    await waitFor(() => expect(mocks.confirmCodes).toHaveBeenCalledOnce());
    await waitFor(() => expect(mocks.invalidateRecoveryStatus).toHaveBeenCalledOnce());
  });

  it('copies the initial recovery codes through the legacy fallback without a secure context', async () => {
    const initialCodes = ['AB12C-DE34F-GH56J-KM78N', 'PQ90R-ST12V-WX34Y-Z5678'];
    const { legacyCopied } = stubClipboard({ asyncApi: 'missing', legacyCopy: true });
    mocks.claim.mockResolvedValue({ created: true, recoveryCodes: initialCodes });
    render(<InstallationSetupPage countries={countries} onSignIn={vi.fn()} />);
    await business();
    owner();
    fill('token', 'b'.repeat(64));
    fireEvent.click(screen.getByRole('button', { name: 'Create my workspace' }));
    await screen.findByTestId('setup-recovery-codes');

    fireEvent.click(screen.getByRole('button', { name: 'Copy all' }));

    expect(await screen.findByRole('button', { name: 'Copied' })).toBeInTheDocument();
    expect(legacyCopied).toEqual([initialCodes.join('\n')]);
  });

  it('allows skipping recovery-code confirmation on first-run trial without calling confirmRecoveryCodes', async () => {
    mocks.claim.mockResolvedValue({
      created: true,
      recoveryCodes: ['AB12C-DE34F-GH56J-KM78N'],
    });
    render(<InstallationSetupPage countries={countries} onSignIn={vi.fn()} />);
    await business();
    owner();
    fill('token', 'b'.repeat(64));
    fireEvent.click(screen.getByRole('button', { name: 'Create my workspace' }));

    await screen.findByTestId('setup-recovery-codes');
    fireEvent.click(screen.getByTestId('setup-recovery-skip'));
    await waitFor(() => expect(mocks.login).toHaveBeenCalledOnce());
    expect(mocks.confirmCodes).not.toHaveBeenCalled();
  });

  it('keeps the recovery codes on screen when sign-in fails and lets the user retry', async () => {
    mocks.claim.mockResolvedValue({ created: true, recoveryCodes: ['AB12C-DE34F-GH56J-KM78N'] });
    mocks.login.mockRejectedValueOnce(new Error('network transport lost'));
    render(<InstallationSetupPage countries={countries} onSignIn={vi.fn()} />);
    await business();
    owner();
    fill('token', 'b'.repeat(64));
    fireEvent.click(screen.getByRole('button', { name: 'Create my workspace' }));

    await screen.findByTestId('setup-recovery-codes');
    fireEvent.click(screen.getByTestId('setup-recovery-confirm'));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Your codes are still on this screen'
    );
    expect(screen.getByTestId('setup-recovery-codes')).toHaveTextContent('AB12C-DE34F-GH56J-KM78N');
    expect(mocks.confirmCodes).not.toHaveBeenCalled();

    fireEvent.click(screen.getByTestId('setup-recovery-confirm'));
    await waitFor(() => expect(mocks.login).toHaveBeenCalledTimes(2));
    expect(mocks.login).toHaveBeenLastCalledWith({ email: 'owner@example.com', password });
    await waitFor(() => expect(mocks.confirmCodes).toHaveBeenCalledOnce());
  });
});
