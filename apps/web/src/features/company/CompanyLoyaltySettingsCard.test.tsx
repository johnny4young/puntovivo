/**
 * Unit tests for CompanyLoyaltySettingsCard: unit inversion, live return-rate
 * preview, unconfigured valuePerPoint fail-closed state, high-return and
 * legacy-value confirmation modals, stale-tab server fallback, and legacy 100%
 * warning banner.
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import i18n from '@/i18n';
import { render } from '@/test/utils';
import { CompanyLoyaltySettingsCard } from './CompanyLoyaltySettingsCard';

const updateMock = vi.fn();
const invalidateMock = vi.fn();
const toastMock = { success: vi.fn(), error: vi.fn(), info: vi.fn(), warning: vi.fn() };
let capturedMutationOptions:
  | {
      onSuccess?: () => void;
      onError?: (error: unknown, variables: Record<string, unknown>) => void;
      onSettled?: () => void;
    }
  | undefined;

let mockSettings:
  | {
      enabled: boolean;
      pointsPerUnit: number;
      redemptionEnabled: boolean;
      valuePerPoint: number | null;
    }
  | undefined;

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({ loyalty: { settings: { invalidate: invalidateMock } } }),
    loyalty: {
      settings: {
        useQuery: () => ({ data: mockSettings, isLoading: false, error: null }),
      },
      updateSettings: {
        useMutation: (options?: typeof capturedMutationOptions) => {
          capturedMutationOptions = options;
          return { mutate: updateMock, isPending: false };
        },
      },
    },
  },
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => toastMock,
}));

describe('CompanyLoyaltySettingsCard', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('es');
    vi.clearAllMocks();
    capturedMutationOptions = undefined;
    mockSettings = {
      enabled: false,
      pointsPerUnit: 0.001,
      redemptionEnabled: false,
      valuePerPoint: null,
    };
  });

  it('muestra etiquetas diferenciadas y deja el valor de redención vacío y sin error en un negocio nuevo', () => {
    render(<CompanyLoyaltySettingsCard />);

    expect(screen.getByText('Compra necesaria para ganar un punto')).toBeInTheDocument();
    expect(screen.getByText('Valor de un punto al cobrar')).toBeInTheDocument();
    expect(screen.getByTestId('loyalty-rate-input')).toHaveValue(1000);

    const redemptionInput = screen.getByTestId('loyalty-redemption-value-input');
    expect(redemptionInput).toHaveValue(null);
    expect(redemptionInput).toHaveAttribute('aria-invalid', 'false');

    expect(screen.getByTestId('loyalty-redemption-toggle')).toBeDisabled();
    expect(screen.getByTestId('loyalty-redemption-requires-value')).toBeInTheDocument();
    expect(screen.getByTestId('loyalty-return-preview')).toHaveTextContent(
      'Configure un valor de redención para ver el porcentaje de retorno.'
    );
  });

  it('sincroniza el campo a vacío cuando valuePerPoint vuelve de un número a null', () => {
    mockSettings = {
      enabled: true,
      pointsPerUnit: 0.001,
      redemptionEnabled: false,
      valuePerPoint: 50,
    };
    const { rerender } = render(<CompanyLoyaltySettingsCard />);
    expect(screen.getByTestId('loyalty-redemption-value-input')).toHaveValue(50);

    mockSettings = {
      enabled: true,
      pointsPerUnit: 0.001,
      redemptionEnabled: false,
      valuePerPoint: null,
    };
    rerender(<CompanyLoyaltySettingsCard />);
    expect(screen.getByTestId('loyalty-redemption-value-input')).toHaveValue(null);
  });

  it('convierte la compra por punto a pointsPerUnit al guardar y actualiza las vistas previas', async () => {
    const user = userEvent.setup();
    render(<CompanyLoyaltySettingsCard />);

    expect(screen.getByTestId('loyalty-rate-preview')).toHaveTextContent('50 puntos');

    const input = screen.getByTestId('loyalty-rate-input');
    await user.clear(input);
    await user.type(input, '500');
    expect(screen.getByTestId('loyalty-rate-preview')).toHaveTextContent('100 puntos');
    await user.click(screen.getByTestId('loyalty-save-rate'));

    await waitFor(() => expect(updateMock).toHaveBeenCalledWith({ pointsPerUnit: 1 / 500 }));
  });

  it('muestra guía de compra inválida en el porcentaje de retorno cuando la tasa es inválida', async () => {
    const user = userEvent.setup();
    render(<CompanyLoyaltySettingsCard />);

    const input = screen.getByTestId('loyalty-rate-input');
    await user.clear(input);
    await user.type(input, '0');

    expect(input).toHaveAttribute('aria-invalid', 'true');
    expect(screen.getByTestId('loyalty-save-rate')).toBeDisabled();
    expect(screen.getByTestId('loyalty-return-preview')).toHaveTextContent(
      'Ingrese una compra válida para calcular el porcentaje de retorno.'
    );
    expect(updateMock).not.toHaveBeenCalled();
  });

  it('actualiza el porcentaje de retorno en vivo incluyendo tasas pequeñas menores al 0,01 %', async () => {
    const user = userEvent.setup();
    render(<CompanyLoyaltySettingsCard />);

    const redemptionInput = screen.getByTestId('loyalty-redemption-value-input');
    await user.type(redemptionInput, '10');
    expect(screen.getByTestId('loyalty-return-preview')).toHaveTextContent(
      'Devuelve el 1 % de cada compra.'
    );

    // 1000000 por punto y 0.01 al cobrar → 0.0001 % (nunca mostrar 0 %)
    const rateInput = screen.getByTestId('loyalty-rate-input');
    await user.clear(rateInput);
    await user.type(rateInput, '1000000');
    await user.clear(redemptionInput);
    await user.type(redemptionInput, '0.01');
    expect(screen.getByTestId('loyalty-return-preview')).toHaveTextContent(/<\s*0[.,]01\s*%/);
  });

  it('guarda tasas <= 10 % y prepara un valor > 10 % con redención apagada sin abrir modal', async () => {
    const user = userEvent.setup();
    render(<CompanyLoyaltySettingsCard />);

    const redemptionInput = screen.getByTestId('loyalty-redemption-value-input');
    await user.type(redemptionInput, '10');
    await user.click(screen.getByTestId('loyalty-save-redemption-value'));
    await waitFor(() => expect(updateMock).toHaveBeenCalledWith({ valuePerPoint: 10 }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();

    // Con redención apagada, guardar un valor > 10 % no abre modal todavía (se confirma al activar)
    updateMock.mockClear();
    await user.clear(redemptionInput);
    await user.type(redemptionInput, '200');
    await user.click(screen.getByTestId('loyalty-save-redemption-value'));
    await waitFor(() => expect(updateMock).toHaveBeenCalledWith({ valuePerPoint: 200 }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('pide confirmación al activar o editar un retorno > 10 % y nombra el valor guardado cuando ambos borradores cambiaron', async () => {
    const user = userEvent.setup();
    mockSettings = {
      enabled: true,
      pointsPerUnit: 0.001,
      redemptionEnabled: true,
      valuePerPoint: 10,
    };
    render(<CompanyLoyaltySettingsCard />);

    // Cambiar ambos borradores (rate=5000 sin guardar, value=200) y guardar solo el valor de redención:
    // contra la compra guardada ($1.000) es 20 % (> 10 %), aunque en vivo con 5000 sea 4 %.
    const rateInput = screen.getByTestId('loyalty-rate-input');
    await user.clear(rateInput);
    await user.type(rateInput, '5000');

    const redemptionInput = screen.getByTestId('loyalty-redemption-value-input');
    await user.clear(redemptionInput);
    await user.type(redemptionInput, '200');
    await user.click(screen.getByTestId('loyalty-save-redemption-value'));

    expect(updateMock).not.toHaveBeenCalled();
    const dialog = screen.getByRole('dialog', { name: /Confirmar retorno superior al 10 %/i });
    expect(dialog).toHaveTextContent(/20\s*%/);
    expect(dialog).toHaveTextContent(/compra por punto guardada/i);

    // Cancelar no muta
    await user.click(within(dialog).getByRole('button', { name: /Cancelar/i }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(updateMock).not.toHaveBeenCalled();

    // Confirmar envía confirmHighReturn vinculado al par efectivo confirmado
    await user.click(screen.getByTestId('loyalty-save-redemption-value'));
    const reopened = screen.getByRole('dialog', { name: /Confirmar retorno superior al 10 %/i });
    await user.click(within(reopened).getByRole('button', { name: /Guardar de todas formas/i }));

    await waitFor(() =>
      expect(updateMock).toHaveBeenCalledWith({
        valuePerPoint: 200,
        confirmHighReturn: { pointsPerUnit: 0.001, valuePerPoint: 200 },
      })
    );
  });

  it('pide confirmación neutral al activar canje con valor 1000 en retorno <= 10 % y envía confirmLegacyValue', async () => {
    const user = userEvent.setup();
    mockSettings = {
      enabled: true,
      pointsPerUnit: 0.0001, // 10000 por punto → 10 % con valor 1000
      redemptionEnabled: false,
      valuePerPoint: 1000,
    };
    render(<CompanyLoyaltySettingsCard />);

    await user.click(screen.getByTestId('loyalty-redemption-toggle'));
    expect(updateMock).not.toHaveBeenCalled();

    const dialog = screen.getByRole('dialog', { name: /Confirmar valor de redención/i });
    expect(dialog).toHaveTextContent(/10\s*%/);
    await user.click(within(dialog).getByRole('button', { name: /Activar canje/i }));

    await waitFor(() =>
      expect(updateMock).toHaveBeenCalledWith({
        redemptionEnabled: true,
        confirmLegacyValue: true,
      })
    );
  });

  it('abre el modal desde detalles del servidor ante error LOYALTY_HIGH_RETURN_CONFIRMATION_REQUIRED en pestaña desactualizada sin toast de error', async () => {
    const user = userEvent.setup();
    mockSettings = {
      enabled: true,
      pointsPerUnit: 0.001,
      redemptionEnabled: true,
      valuePerPoint: 10,
    };
    render(<CompanyLoyaltySettingsCard />);

    act(() => {
      capturedMutationOptions?.onError?.(
        {
          data: {
            errorCode: 'LOYALTY_HIGH_RETURN_CONFIRMATION_REQUIRED',
            errorDetails: {
              returnPercent: 25,
              thresholdPercent: 10,
              pointsPerUnit: 0.0025,
              valuePerPoint: 100,
            },
          },
        },
        { valuePerPoint: 100 }
      );
    });

    expect(toastMock.error).not.toHaveBeenCalled();
    expect(invalidateMock).toHaveBeenCalled();

    const dialog = screen.getByRole('dialog', { name: /Confirmar retorno superior al 10 %/i });
    expect(dialog).toHaveTextContent(/25\s*%/);
    await user.click(within(dialog).getByRole('button', { name: /Guardar de todas formas/i }));

    await waitFor(() =>
      expect(updateMock).toHaveBeenCalledWith({
        valuePerPoint: 100,
        confirmHighReturn: { pointsPerUnit: 0.0025, valuePerPoint: 100 },
      })
    );
  });

  it('muestra alerta en negocios activos con la configuración heredada del 100 % y la oculta al cambiar o desactivar', () => {
    mockSettings = {
      enabled: true,
      pointsPerUnit: 0.001,
      redemptionEnabled: true,
      valuePerPoint: 1000,
    };
    const { rerender } = render(<CompanyLoyaltySettingsCard />);
    expect(screen.getByTestId('loyalty-legacy-default-warning')).toBeInTheDocument();

    mockSettings = {
      enabled: true,
      pointsPerUnit: 0.001,
      redemptionEnabled: true,
      valuePerPoint: 10,
    };
    rerender(<CompanyLoyaltySettingsCard />);
    expect(screen.queryByTestId('loyalty-legacy-default-warning')).not.toBeInTheDocument();

    mockSettings = {
      enabled: true,
      pointsPerUnit: 0.001,
      redemptionEnabled: false,
      valuePerPoint: 1000,
    };
    rerender(<CompanyLoyaltySettingsCard />);
    expect(screen.queryByTestId('loyalty-legacy-default-warning')).not.toBeInTheDocument();
  });

  it('usa roundMoney en el estado modificado, la vista previa de 10 puntos y el modal para valores subcéntimo', async () => {
    const user = userEvent.setup();
    mockSettings = {
      enabled: true,
      pointsPerUnit: 1 / 1.05,
      redemptionEnabled: true,
      valuePerPoint: 10,
    };
    render(<CompanyLoyaltySettingsCard />);

    const redemptionInput = screen.getByTestId('loyalty-redemption-value-input');
    const saveButton = screen.getByTestId('loyalty-save-redemption-value');

    // 10.004 redondea monetariamente a 10 (igual al valor guardado): no debe habilitar Guardar
    await user.clear(redemptionInput);
    await user.type(redemptionInput, '10.004');
    expect(saveButton).toBeDisabled();

    // 0.105 redondea a 0.11 → 10 puntos cubren 1.10 (no 1.05) y el modal muestra 0.11 (no 0.105)
    await user.clear(redemptionInput);
    await user.type(redemptionInput, '0.105');
    expect(saveButton).toBeEnabled();
    expect(screen.getByText(/10 puntos cubren .*1[.,]10/)).toBeInTheDocument();

    await user.click(saveButton);
    const dialog = screen.getByRole('dialog', { name: /Confirmar retorno superior al 10 %/i });
    expect(dialog).toHaveTextContent(/0[.,]11/);
    expect(dialog).not.toHaveTextContent(/0[.,]105/);
    await user.click(within(dialog).getByRole('button', { name: /Guardar de todas formas/i }));

    await waitFor(() =>
      expect(updateMock).toHaveBeenCalledWith({
        valuePerPoint: 0.11,
        confirmHighReturn: { pointsPerUnit: 1 / 1.05, valuePerPoint: 0.11 },
      })
    );
  });

  it('acepta tasas válidas del servidor con pointsPerUnit > 1 y mantiene la vista previa y alerta de retorno alto', () => {
    mockSettings = {
      enabled: true,
      pointsPerUnit: 2, // 0.50 por punto ganado
      redemptionEnabled: true,
      valuePerPoint: 0.1, // 20 % de retorno
    };
    render(<CompanyLoyaltySettingsCard />);

    const rateInput = screen.getByTestId('loyalty-rate-input');
    expect(rateInput).toHaveValue(0.5);
    expect(rateInput).toHaveAttribute('aria-invalid', 'false');

    const preview = screen.getByTestId('loyalty-return-preview');
    expect(preview).toHaveTextContent('Devuelve el 20 % de cada compra.');
    expect(preview.className).toContain('bg-warning-50');
  });

  it('preserva precisión subcéntimo en compra por punto para pointsPerUnit > 1 en vista previa y estado modificado', async () => {
    const user = userEvent.setup();
    mockSettings = {
      enabled: true,
      pointsPerUnit: 80, // 1 / 80 = 0.0125 por punto ganado
      redemptionEnabled: true,
      valuePerPoint: 0.01, // 80 % de retorno
    };
    render(<CompanyLoyaltySettingsCard />);

    const rateInput = screen.getByTestId('loyalty-rate-input');
    expect(rateInput).toHaveValue(0.0125);
    expect(screen.getByTestId('loyalty-rate-preview')).toHaveTextContent('4000000 puntos');
    expect(screen.getByTestId('loyalty-return-preview')).toHaveTextContent(
      'Devuelve el 80 % de cada compra.'
    );

    // Cambiar de 0.0125 a 0.01 (pointsPerUnit = 100) debe habilitar Guardar
    await user.clear(rateInput);
    await user.type(rateInput, '0.01');
    expect(screen.getByTestId('loyalty-save-rate')).toBeEnabled();
  });

  it('muestra mensaje de rango válido cuando la compra por punto o el valor de redención superan el máximo', async () => {
    const user = userEvent.setup();
    render(<CompanyLoyaltySettingsCard />);

    const rateInput = screen.getByTestId('loyalty-rate-input');
    await user.clear(rateInput);
    await user.type(rateInput, '2000000000');
    expect(rateInput).toHaveAttribute('aria-invalid', 'true');
    expect(screen.getByTestId('loyalty-rate-preview')).toHaveTextContent(
      /0\.01.*1[.,]000[.,]000[.,]000/
    );

    const redemptionInput = screen.getByTestId('loyalty-redemption-value-input');
    await user.type(redemptionInput, '2000000000');
    expect(redemptionInput).toHaveAttribute('aria-invalid', 'true');
    expect(screen.getAllByText(/0\.01.*1[.,]000[.,]000[.,]000/).length).toBeGreaterThanOrEqual(2);
  });
});
