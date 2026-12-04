import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, screen, waitFor } from '@testing-library/react';
import i18n from '@/i18n';
import { restoreClipboard, stubClipboard } from '@/test/clipboard';
import { render } from '@/test/utils';

const SAMPLE_CODES = [
  'AB12C-DE34F-GH56J-KM78N',
  'PQ90R-ST12V-WX34Y-Z5678',
  '23456-789AB-CDEFG-HJKMN',
  'PQRST-VWXYZ-01234-56789',
  '98765-43210-ZYXWV-TSRQP',
];

const mocks = vi.hoisted(() => ({
  status: {
    data: {
      configured: false,
      confirmed: false,
      remainingCount: 0,
      batchSize: 5,
      createdAt: null as string | null,
      confirmedAt: null as string | null,
      activeAdminCount: 1,
      activeUserCount: 1,
    },
  },
  mutateAsync: vi.fn(),
  confirmAsync: vi.fn(),
  confirmError: false,
  invalidate: vi.fn(),
  error: null as unknown,
}));

vi.mock('./AuthProvider', () => ({
  useAuth: () => ({ user: { email: 'owner@example.com' } }),
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({ auth: { recoveryCodeStatus: { invalidate: mocks.invalidate } } }),
    auth: {
      recoveryCodeStatus: { useQuery: () => mocks.status },
      generateRecoveryCode: {
        useMutation: () => ({
          mutateAsync: mocks.mutateAsync,
          isPending: false,
          error: mocks.error,
        }),
      },
      confirmRecoveryCodes: {
        useMutation: () => ({
          mutateAsync: mocks.confirmAsync,
          isPending: false,
          isError: mocks.confirmError,
        }),
      },
    },
  },
}));

import { RecoveryCodeModal } from './RecoveryCodeModal';

beforeEach(async () => {
  await i18n.changeLanguage('es');
  mocks.status = {
    data: {
      configured: false,
      confirmed: false,
      remainingCount: 0,
      batchSize: 5,
      createdAt: null,
      confirmedAt: null,
      activeAdminCount: 1,
      activeUserCount: 1,
    },
  };
  mocks.error = null;
  mocks.confirmError = false;
  mocks.confirmAsync.mockReset().mockResolvedValue({ confirmed: true, remainingCount: 5 });
  mocks.mutateAsync.mockReset().mockResolvedValue({ code: SAMPLE_CODES[0], codes: SAMPLE_CODES });
});

afterEach(() => restoreClipboard());

async function generateCodes(): Promise<void> {
  render(<RecoveryCodeModal onClose={vi.fn()} />);
  fireEvent.change(screen.getByLabelText('Contraseña actual'), {
    target: { value: 'OldOwnerPassword42!' },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Generar códigos' }));
  expect(await screen.findByTestId('recovery-code-value')).toHaveTextContent(SAMPLE_CODES[0]!);
}

describe('RecoveryCodeModal', () => {
  it('asks for the current password and shows the 5-code batch once', async () => {
    const { writeText } = stubClipboard({ asyncApi: 'resolve', legacyCopy: false });
    const onGenerated = vi.fn();
    render(<RecoveryCodeModal onClose={vi.fn()} onGenerated={onGenerated} />);

    fireEvent.change(screen.getByLabelText('Contraseña actual'), {
      target: { value: 'OldOwnerPassword42!' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Generar códigos' }));

    const list = await screen.findByTestId('recovery-code-value');
    for (const code of SAMPLE_CODES) {
      expect(list).toHaveTextContent(code);
    }
    expect(onGenerated).toHaveBeenCalledOnce();
    expect(mocks.mutateAsync).toHaveBeenCalledWith({ currentPassword: 'OldOwnerPassword42!' });
    fireEvent.click(screen.getByRole('button', { name: 'Copiar todos' }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(SAMPLE_CODES.join('\n')));
    expect(await screen.findByRole('button', { name: 'Copiado' })).toBeInTheDocument();
  });

  it('copies the batch through the legacy fallback without a secure context', async () => {
    const { legacyCopied } = stubClipboard({ asyncApi: 'missing', legacyCopy: true });
    await generateCodes();

    fireEvent.click(screen.getByRole('button', { name: 'Copiar todos' }));
    expect(await screen.findByRole('button', { name: 'Copiado' })).toBeInTheDocument();
    expect(legacyCopied).toEqual([SAMPLE_CODES.join('\n')]);
  });

  it('keeps the Copy label when no clipboard path works', async () => {
    const { execCommand } = stubClipboard({ asyncApi: 'reject', legacyCopy: false });
    await generateCodes();

    fireEvent.click(screen.getByRole('button', { name: 'Copiar todos' }));
    await waitFor(() => expect(execCommand).toHaveBeenCalledWith('copy'));
    expect(screen.getByRole('button', { name: 'Copiar todos' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Copiado' })).not.toBeInTheDocument();
  });

  it('shows remaining count and warns that regenerating replaces existing codes', () => {
    mocks.status = {
      data: {
        configured: true,
        confirmed: true,
        remainingCount: 3,
        batchSize: 5,
        createdAt: '2026-11-01T12:00:00.000Z',
        confirmedAt: '2026-11-01T12:00:00.000Z',
        activeAdminCount: 1,
        activeUserCount: 2,
      },
    };
    render(<RecoveryCodeModal onClose={vi.fn()} />);
    expect(screen.getByText(/3 de 5 códigos activos/)).toBeInTheDocument();
    expect(screen.getByText(/invalida los anteriores/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Cancelar' })).toBeInTheDocument();
  });

  it('requires the current password before generating', async () => {
    render(<RecoveryCodeModal onClose={vi.fn()} />);
    fireEvent.click(screen.getByRole('button', { name: 'Generar códigos' }));
    expect(await screen.findByText('La contraseña actual es obligatoria')).toBeInTheDocument();
    expect(mocks.mutateAsync).not.toHaveBeenCalled();
  });

  it('confirms the batch only after the explicit acknowledgement and then closes', async () => {
    const onClose = vi.fn();
    render(<RecoveryCodeModal onClose={onClose} />);
    fireEvent.change(screen.getByLabelText('Contraseña actual'), {
      target: { value: 'OldOwnerPassword42!' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Generar códigos' }));
    await screen.findByTestId('recovery-code-value');
    expect(mocks.confirmAsync).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole('button', { name: 'Ya guardé mis códigos' }));
    await waitFor(() => expect(mocks.confirmAsync).toHaveBeenCalledOnce());
    await waitFor(() => expect(onClose).toHaveBeenCalledOnce());
  });

  it('keeps the codes on screen when confirming fails so the owner can retry', async () => {
    const onClose = vi.fn();
    mocks.confirmAsync.mockRejectedValue(new Error('offline'));
    mocks.confirmError = true;
    render(<RecoveryCodeModal onClose={onClose} />);
    fireEvent.change(screen.getByLabelText('Contraseña actual'), {
      target: { value: 'OldOwnerPassword42!' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Generar códigos' }));
    await screen.findByTestId('recovery-code-value');

    fireEvent.click(screen.getByRole('button', { name: 'Ya guardé mis códigos' }));
    await waitFor(() => expect(mocks.confirmAsync).toHaveBeenCalledOnce());
    expect(onClose).not.toHaveBeenCalled();
    expect(screen.getByTestId('recovery-code-value')).toBeInTheDocument();
    expect(screen.getByRole('alert')).toHaveTextContent('No pudimos confirmar sus códigos');
  });
});
