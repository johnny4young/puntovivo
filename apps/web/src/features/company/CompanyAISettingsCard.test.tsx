/**
 * slice 2 — CompanyAISettingsCard tests.
 *
 * Focus: the Test transcription affordance. The save / Test
 * connection paths shipped earlier — this suite locks
 * the new pieces:
 * (a) Button renders when admin + AI on + provider configured +
 * capable.
 * (b) Button is disabled with the unavailable hint when the active
 * provider lacks `transcriptionAvailable`.
 * (c) Start → Stop fires `trpc.ai.transcribeAudio.mutate` with the
 * base64 + MIME payload.
 * (d) Mutation success renders the transcript panel inline.
 */
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import i18n from '@/i18n';

const toastSuccess = vi.fn();
const toastError = vi.fn();
const transcribeMutate = vi.fn();
const transcribeMutationState: {
  isPending: boolean;
  onSuccessRef: ((data: unknown) => void) | null;
} = { isPending: false, onSuccessRef: null };

vi.mock('./ProductSearchIndexAction', () => ({ ProductSearchIndexAction: () => null }));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: toastSuccess,
    error: toastError,
    info: vi.fn(),
    warning: vi.fn(),
  }),
}));

// Recorder mock — exposes a hand-controlled start / stop so the test
// drives the click sequence without touching the real MediaRecorder.
const recorderState: {
  recording: boolean;
  supported: boolean;
  error: { kind: string; message: string } | null;
  startMock: ReturnType<typeof vi.fn>;
  stopMock: ReturnType<typeof vi.fn>;
  resetMock: ReturnType<typeof vi.fn>;
} = {
  recording: false,
  supported: true,
  error: null,
  startMock: vi.fn(async () => {
    recorderState.recording = true;
  }),
  stopMock: vi.fn(async () => new Blob(['fake-audio'], { type: 'audio/webm' })),
  resetMock: vi.fn(),
};

vi.mock('@/features/voice/useVoiceRecorder', async () => {
  // Keep the constants live so the card's SERVER_MIME_LIST narrow
  // still resolves the same array.
  const actual = await vi.importActual<typeof import('@/features/voice/useVoiceRecorder')>(
    '@/features/voice/useVoiceRecorder'
  );
  return {
    ...actual,
    useVoiceRecorder: () => ({
      recording: recorderState.recording,
      supported: recorderState.supported,
      error: recorderState.error,
      recordedMimeType: 'audio/webm',
      start: recorderState.startMock,
      stop: recorderState.stopMock,
      reset: recorderState.resetMock,
    }),
  };
});

vi.mock('@/features/voice/blobToBase64', () => ({
  blobToBase64: async () => ({
    base64: 'ZmFrZS1hdWRpbw==',
    mimeType: 'audio/webm',
  }),
}));

type QuotaProjection = {
  feature: 'copilot' | 'invoiceOcr';
  used: number;
  limit: number;
  resetsAt: string;
};

type SettingsPayload = {
  enabled: boolean;
  monthlyBudgetUsd: number;
  providerId: 'anthropic' | 'openai' | 'ollama';
  modelId: string | null;
  defaultModelId: string;
  effectiveModelId: string;
  modelMigratedFrom?: string | null;
  providerConfigured: boolean;
  currentMonthSpendUsd: number;
  currentMonthUnknownCostCalls: number;
  availableProviders: Array<{
    id: string;
    defaultModelId: string;
    supportedModelIds?: readonly string[];
    retiringModels?: Readonly<Record<string, string>>;
    isImplemented: boolean;
  }>;
  transcriptionAvailable: boolean;
  // per-site monthly quota projection.
  quotas: {
    copilot: QuotaProjection;
    invoiceOcr: QuotaProjection;
  };
};

const defaultSettings: SettingsPayload = {
  enabled: true,
  monthlyBudgetUsd: 100,
  providerId: 'openai',
  modelId: null,
  defaultModelId: 'gpt-6-luna',
  effectiveModelId: 'gpt-6-luna',
  providerConfigured: true,
  currentMonthSpendUsd: 0,
  currentMonthUnknownCostCalls: 0,
  availableProviders: [
    {
      id: 'anthropic',
      defaultModelId: 'claude-haiku-5-5',
      supportedModelIds: ['claude-haiku-5-5', 'claude-sonnet-5-5', 'claude-opus-4-5'],
      retiringModels: { 'claude-opus-4-5': '2027-01-22' },
      isImplemented: true,
    },
    {
      id: 'openai',
      defaultModelId: 'gpt-6-luna',
      supportedModelIds: ['gpt-6-luna', 'gpt-4.1', 'gpt-4o'],
      isImplemented: true,
    },
    { id: 'ollama', defaultModelId: 'llama3.2', isImplemented: true },
  ],
  transcriptionAvailable: true,
  quotas: {
    copilot: {
      feature: 'copilot',
      used: 0,
      limit: 800,
      resetsAt: '2026-06-01T00:00:00.000Z',
    },
    invoiceOcr: {
      feature: 'invoiceOcr',
      used: 0,
      limit: 200,
      resetsAt: '2026-06-01T00:00:00.000Z',
    },
  },
};

let mockSettingsState: SettingsPayload = { ...defaultSettings };
const reconcileMutate = vi.fn();
const updateMutate = vi.fn();

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      ai: {
        settings: { get: { invalidate: vi.fn(async () => undefined) } },
      },
    }),
    ai: {
      settings: {
        get: {
          useQuery: () => ({ data: mockSettingsState, isLoading: false, error: null }),
        },
        update: {
          useMutation: () => ({ mutate: updateMutate, isPending: false }),
        },
      },
      completeTest: {
        useMutation: () => ({ mutate: vi.fn(), isPending: false }),
      },
      reconcileBudgetHold: {
        useMutation: (options: { onSuccess?: (data: unknown) => void }) => ({
          mutate: (input: unknown) => {
            reconcileMutate(input);
            options.onSuccess?.({ reconciledCalls: 2, releasedReservation: true, costUsd: 0.5 });
          },
          isPending: false,
        }),
      },
      transcribeAudio: {
        useMutation: (options: {
          onSuccess?: (data: unknown) => void;
          onError?: (err: unknown) => void;
        }) => {
          transcribeMutationState.onSuccessRef = options.onSuccess ?? null;
          return {
            mutate: (input: unknown) => {
              transcribeMutate(input);
            },
            isPending: transcribeMutationState.isPending,
          };
        },
      },
    },
  },
}));

import { CompanyAISettingsCard } from './CompanyAISettingsCard';

describe('CompanyAISettingsCard ( slice 2 — Test transcription)', () => {
  beforeEach(async () => {
    vi.clearAllMocks();
    mockSettingsState = { ...defaultSettings };
    recorderState.recording = false;
    recorderState.supported = true;
    recorderState.error = null;
    recorderState.startMock = vi.fn(async () => {
      recorderState.recording = true;
    });
    recorderState.stopMock = vi.fn(async () => new Blob(['fake-audio'], { type: 'audio/webm' }));
    recorderState.resetMock = vi.fn();
    transcribeMutationState.isPending = false;
    transcribeMutationState.onSuccessRef = null;
    await i18n.changeLanguage('en');
  });

  it('renders the Test transcription button when admin + AI enabled + provider configured + capable', () => {
    render(<CompanyAISettingsCard />);
    const button = screen.getByTestId('ai-transcribe-button');
    expect(button).toBeInTheDocument();
    expect(button).not.toBeDisabled();
    // No gating hint when everything aligns.
    expect(screen.queryByTestId('ai-transcribe-hint')).not.toBeInTheDocument();
  });

  it('disables the button + renders the unavailable hint when transcriptionAvailable is false', () => {
    mockSettingsState = { ...defaultSettings, transcriptionAvailable: false };
    render(<CompanyAISettingsCard />);
    const button = screen.getByTestId('ai-transcribe-button');
    expect(button).toBeDisabled();
    expect(button).toHaveAttribute(
      'title',
      "Your provider doesn't support transcription. Switch to OpenAI in this card."
    );
    expect(screen.getByTestId('ai-transcribe-hint')).toHaveTextContent(
      /Your provider doesn't support transcription/
    );
  });

  it('disables the button + explains when AI is off', () => {
    mockSettingsState = { ...defaultSettings, enabled: false };
    render(<CompanyAISettingsCard />);
    const button = screen.getByTestId('ai-transcribe-button');
    expect(button).toBeDisabled();
    expect(screen.getByTestId('ai-transcribe-hint')).toHaveTextContent(/Turn on AI features/);
  });

  it('start → stop fires ai.transcribeAudio.mutate with the expected base64 + MIME payload', async () => {
    const { rerender } = render(<CompanyAISettingsCard />);

    // First click: start recording.
    await act(async () => {
      fireEvent.click(screen.getByTestId('ai-transcribe-button'));
    });
    expect(recorderState.startMock).toHaveBeenCalledTimes(1);

    // Force the next render to reflect the recording state — the
    // recorder mock flipped its internal flag inside startMock. The
    // live region is always mounted; we check that its text content
    // now carries the "Recording…" hint rather than the empty idle
    // string.
    rerender(<CompanyAISettingsCard />);
    expect(screen.getByTestId('ai-transcribe-countdown')).toHaveTextContent(/Recording|Grabando/);

    // Second click: stop recording → blobToBase64 → mutate.
    await act(async () => {
      fireEvent.click(screen.getByTestId('ai-transcribe-button'));
    });
    await waitFor(() => {
      expect(transcribeMutate).toHaveBeenCalledTimes(1);
    });
    expect(transcribeMutate).toHaveBeenCalledWith({
      audioBase64: 'ZmFrZS1hdWRpbw==',
      mimeType: 'audio/webm',
    });
  });

  it('renders the transcript panel inline on mutation success', async () => {
    render(<CompanyAISettingsCard />);
    // Sanity: panel hidden before success.
    expect(screen.queryByTestId('ai-transcript-panel')).not.toBeInTheDocument();

    // Drive the mutation's onSuccess callback that the card wired in.
    expect(transcribeMutationState.onSuccessRef).toBeInstanceOf(Function);
    await act(async () => {
      transcribeMutationState.onSuccessRef?.({
        transcript: 'agrega dos cocas y un pan',
        language: 'es',
        audioDurationSeconds: 4.2,
        costUsd: 0.000_42,
        durationMs: 800,
        provider: 'openai',
        model: 'whisper-1',
        auditLogId: 'audit-1',
      });
    });
    expect(screen.getByTestId('ai-transcript-panel')).toBeInTheDocument();
    expect(screen.getByTestId('ai-transcript-text')).toHaveTextContent('agrega dos cocas y un pan');
    expect(screen.getByTestId('ai-transcript-language')).toHaveTextContent('es');
    expect(screen.getByTestId('ai-transcript-duration')).toHaveTextContent('4.2s');
  });

  // ============================================================
  // Cuotas section
  // ============================================================

  it(': renders the quotas section with idle bars (success tone)', () => {
    mockSettingsState = {
      ...defaultSettings,
      quotas: {
        copilot: {
          feature: 'copilot',
          used: 100,
          limit: 800,
          resetsAt: '2026-06-01T00:00:00.000Z',
        },
        invoiceOcr: {
          feature: 'invoiceOcr',
          used: 50,
          limit: 200,
          resetsAt: '2026-06-01T00:00:00.000Z',
        },
      },
    };
    render(<CompanyAISettingsCard />);
    const section = screen.getByTestId('ai-quota-section');
    expect(section).toBeInTheDocument();
    expect(screen.getByTestId('ai-quota-copilot')).toHaveTextContent('100 / 800');
    expect(screen.getByTestId('ai-quota-invoiceOcr')).toHaveTextContent('50 / 200');
    expect(screen.getByTestId('ai-quota-copilot-bar')).toHaveAttribute('data-tone', 'success');
  });

  it(': flips to warning tone at 80% and danger at 100%', () => {
    mockSettingsState = {
      ...defaultSettings,
      quotas: {
        copilot: {
          feature: 'copilot',
          used: 750, // 750 / 800 = 93.75% → warning (>=80%)
          limit: 800,
          resetsAt: '2026-06-01T00:00:00.000Z',
        },
        invoiceOcr: {
          feature: 'invoiceOcr',
          used: 200, // at limit → danger (>=100%)
          limit: 200,
          resetsAt: '2026-06-01T00:00:00.000Z',
        },
      },
    };
    render(<CompanyAISettingsCard />);
    expect(screen.getByTestId('ai-quota-copilot-bar')).toHaveAttribute('data-tone', 'warning');
    expect(screen.getByTestId('ai-quota-invoiceOcr-bar')).toHaveAttribute('data-tone', 'danger');
  });

  it(': hides the quotas section when the master AI toggle is off', () => {
    mockSettingsState = {
      ...defaultSettings,
      enabled: false,
    };
    render(<CompanyAISettingsCard />);
    expect(screen.queryByTestId('ai-quota-section')).not.toBeInTheDocument();
  });

  it('discloses remote calls whose provider cost could not be estimated', () => {
    mockSettingsState = {
      ...defaultSettings,
      currentMonthSpendUsd: 0.24,
      currentMonthUnknownCostCalls: 2,
    };
    render(<CompanyAISettingsCard />);
    expect(screen.getByTestId('ai-unknown-cost-warning')).toHaveTextContent(
      '2 calls this month have no provider cost estimate'
    );
    expect(screen.getByTestId('ai-spend-reading')).toHaveTextContent('$0.24');
  });

  it('lets the admin book the billed cost of unknown-cost calls to release the hold', async () => {
    mockSettingsState = { ...defaultSettings, currentMonthUnknownCostCalls: 2 };
    render(<CompanyAISettingsCard />);
    const form = screen.getByTestId('ai-budget-hold-reconcile');
    const submit = within(form).getByRole('button', { name: 'Record cost and release' });
    expect(submit).toBeDisabled();
    fireEvent.change(within(form).getByLabelText('Billed amount (USD)'), {
      target: { value: '0.5' },
    });
    expect(submit).toBeDisabled();
    fireEvent.change(within(form).getByLabelText('Note'), {
      target: { value: '  Provider invoice for March  ' },
    });
    fireEvent.click(submit);
    expect(reconcileMutate).toHaveBeenCalledWith({
      costUsd: 0.5,
      note: 'Provider invoice for March',
    });
  });

  it('hides the reconciliation form when every call has a known cost', () => {
    render(<CompanyAISettingsCard />);
    expect(screen.queryByTestId('ai-budget-hold-reconcile')).not.toBeInTheDocument();
  });

  it('labels a zero monthly budget as blocked instead of unlimited', async () => {
    mockSettingsState = {
      ...defaultSettings,
      monthlyBudgetUsd: 0,
      currentMonthSpendUsd: 0.24,
    };
    render(<CompanyAISettingsCard />);
    expect(screen.getByTestId('ai-spend-reading')).toHaveTextContent('Blocked · $0.24 this month');

    await act(async () => {
      await i18n.changeLanguage('es');
    });
    expect(screen.getByTestId('ai-spend-reading')).toHaveTextContent(
      'Bloqueado · 0,24 US$ este mes'
    );
  });

  it('renders the unknown-cost disclosure in neutral LATAM Spanish', async () => {
    await i18n.changeLanguage('es');
    mockSettingsState = {
      ...defaultSettings,
      currentMonthUnknownCostCalls: 1,
    };
    render(<CompanyAISettingsCard />);
    expect(screen.getByTestId('ai-unknown-cost-warning')).toHaveTextContent(
      '1 llamada de este mes no tiene una estimación de costo del proveedor'
    );
  });

  it('shows the retirement warning and the replaced-model notice', async () => {
    mockSettingsState = {
      ...defaultSettings,
      providerId: 'anthropic',
      modelId: null,
      defaultModelId: 'claude-haiku-5-5',
      effectiveModelId: 'claude-haiku-5-5',
      modelMigratedFrom: 'claude-does-not-exist',
    };
    render(<CompanyAISettingsCard />);
    const notice =
      'Model claude-does-not-exist is not available. The default model (claude-haiku-5-5) is in use. Save to dismiss this notice.';
    expect(screen.getByTestId('ai-model-migrated-notice')).toHaveTextContent(notice);

    // The notice names the saved provider's default, not an unsaved selection's.
    fireEvent.change(screen.getByTestId('ai-provider-select'), { target: { value: 'openai' } });
    expect(screen.getByTestId('ai-model-migrated-notice')).toHaveTextContent(notice);
    fireEvent.change(screen.getByTestId('ai-provider-select'), { target: { value: 'anthropic' } });

    fireEvent.change(screen.getByTestId('ai-model-input'), {
      target: { value: 'claude-opus-4-5' },
    });
    expect(screen.getByTestId('ai-model-retiring-warning')).toHaveTextContent('2027-01-22');

    // Prototype keys never falsely match retiringModels.
    fireEvent.change(screen.getByTestId('ai-model-input'), {
      target: { value: 'toString' },
    });
    expect(screen.queryByTestId('ai-model-retiring-warning')).not.toBeInTheDocument();
  });

  it('clears incompatible model override when switching providers before saving', () => {
    mockSettingsState = {
      ...defaultSettings,
      providerId: 'anthropic',
      modelId: 'claude-opus-4-7',
      defaultModelId: 'claude-haiku-5-5',
      effectiveModelId: 'claude-opus-4-7',
    };
    render(<CompanyAISettingsCard />);
    fireEvent.change(screen.getByTestId('ai-provider-select'), {
      target: { value: 'ollama' },
    });
    expect(screen.getByTestId('ai-model-input')).toHaveValue('');
    updateMutate.mockClear();
    fireEvent.click(screen.getByTestId('ai-save-button'));
    expect(updateMutate).toHaveBeenCalledWith(
      expect.objectContaining({ providerId: 'ollama', modelId: null })
    );
  });

  it('muestra aviso de modelo cloud de Ollama guardado o escrito en EN y ES, y lo oculta para modelos locales u otros proveedores', async () => {
    mockSettingsState = {
      ...defaultSettings,
      enabled: true,
      providerId: 'ollama',
      modelId: 'gpt-oss:120b-cloud',
      defaultModelId: 'llama3.2',
      effectiveModelId: 'gpt-oss:120b-cloud',
    };
    render(<CompanyAISettingsCard />);

    const warning = screen.getByTestId('ai-ollama-cloud-warning');
    expect(warning).toHaveAttribute('role', 'alert');
    expect(warning).toHaveTextContent(
      "Model gpt-oss:120b-cloud runs on Ollama's servers. Puntovivo refuses it in local mode and will not send data until you choose a local model."
    );

    // Apagar IA con el modelo cloud guardado permite enviar el payload de desactivación.
    updateMutate.mockClear();
    fireEvent.click(screen.getByTestId('ai-enabled-toggle'));
    fireEvent.click(screen.getByTestId('ai-save-button'));
    expect(updateMutate).toHaveBeenCalledWith(
      expect.objectContaining({
        enabled: false,
        providerId: 'ollama',
        modelId: 'gpt-oss:120b-cloud',
      })
    );

    // Verificar copia en español neutro latinoamericano con usted.
    await act(async () => {
      await i18n.changeLanguage('es');
    });
    expect(screen.getByTestId('ai-ollama-cloud-warning')).toHaveTextContent(
      'El modelo gpt-oss:120b-cloud se ejecuta en los servidores de Ollama. Puntovivo lo rechaza en modo local y no enviará datos hasta que elija un modelo local.'
    );

    // Escribir un modelo local oculta el aviso.
    fireEvent.change(screen.getByTestId('ai-model-input'), { target: { value: 'llama3.2' } });
    expect(screen.queryByTestId('ai-ollama-cloud-warning')).not.toBeInTheDocument();

    // Escribir otra etiqueta cloud (incluidos sufijos :local repetidos o parser differential) lo vuelve a mostrar.
    for (const cloudVariant of [
      'qwen3:cloud',
      'qwen3:cloud:local:local',
      'llama3.2:latest@-cloud',
    ]) {
      fireEvent.change(screen.getByTestId('ai-model-input'), { target: { value: cloudVariant } });
      expect(screen.getByTestId('ai-ollama-cloud-warning')).toHaveTextContent(cloudVariant);
    }

    // Cambiar a otro proveedor oculta el aviso de Ollama.
    fireEvent.change(screen.getByTestId('ai-provider-select'), { target: { value: 'openai' } });
    expect(screen.queryByTestId('ai-ollama-cloud-warning')).not.toBeInTheDocument();
  });
});
