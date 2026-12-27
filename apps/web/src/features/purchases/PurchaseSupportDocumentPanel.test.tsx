import { describe, expect, it, vi, beforeEach } from 'vitest';
import { screen } from '@testing-library/react';
import { render } from '@/test/utils';
import { PurchaseSupportDocumentPanel } from './PurchaseSupportDocumentPanel';
import type { Purchase } from '@/types';

const { mockStatusState } = vi.hoisted(() => ({
  mockStatusState: {
    dseStatus: 'accepted' as 'accepted' | 'sent' | 'pending' | 'rejected',
    nadsStatus: 'accepted' as 'accepted' | 'sent' | 'pending' | 'rejected',
    hasDse: true,
    supplierCufe: null as string | null,
  },
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      purchases: {
        list: { invalidate: vi.fn() },
        getById: { invalidate: vi.fn() },
        querySupportDocumentStatus: { invalidate: vi.fn() },
        getSupplierXml: { fetch: vi.fn() },
      },
      reports: {
        fiscal: {
          list: { invalidate: vi.fn() },
          listIntents: { invalidate: vi.fn() },
          getXml: { fetch: vi.fn() },
        },
      },
    }),
    purchases: {
      querySupportDocumentStatus: {
        useQuery: () => ({
          data: {
            purchaseId: 'pur-1',
            dseDocument: mockStatusState.hasDse
              ? {
                  id: 'doc-dse-1',
                  purchaseId: 'pur-1',
                  kind: 'DSE',
                  documentNumber: 'DSE16',
                  cufe: 'a'.repeat(96),
                  status: mockStatusState.dseStatus,
                  subtotal: 250000,
                  taxAmount: 0,
                  totalAmount: 250000,
                  currencyCode: 'COP',
                  emittedAt: '2026-11-26T20:00:00Z',
                  retries: 0,
                  hasXml: true,
                }
              : null,
            adjustmentNotes: mockStatusState.hasDse
              ? [
                  {
                    id: 'doc-nads-1',
                    purchaseId: 'pur-1',
                    source: 'purchase_return',
                    sourceId: 'ret-1',
                    kind: 'NADS',
                    documentNumber: 'NA1',
                    cufe: 'b'.repeat(96),
                    status: mockStatusState.nadsStatus,
                    originalCufe: 'a'.repeat(96),
                    subtotal: 50000,
                    taxAmount: 0,
                    totalAmount: 50000,
                    currencyCode: 'COP',
                    emittedAt: '2026-11-26T21:00:00Z',
                    retries: 0,
                    hasXml: true,
                  },
                ]
              : [],
            activeIntents: [],
            supplierCufe: mockStatusState.supplierCufe,
            hasSupplierXml: false,
          },
        }),
      },
      refreshSupportDocumentStatus: {
        useMutation: () => ({ mutate: vi.fn(), isPending: false }),
      },
    },
  },
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: () => ({ mutate: vi.fn(), isPending: false }),
}));

vi.mock('@/components/feedback/ToastContext', () => ({
  useToast: () => ({
    showToast: vi.fn(),
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
  }),
}));

const samplePurchase: Purchase = {
  id: 'pur-1',
  tenantId: 't1',
  purchaseNumber: 'COM-0001',
  providerId: 'prov-1',
  providerName: 'Finca El Roble',
  siteId: 'site-1',
  siteName: 'Principal',
  status: 'completed',
  subtotal: 250000,
  total: 250000,
  createdBy: 'u1',
  createdAt: '2026-11-26T19:00:00Z',
  updatedAt: '2026-11-26T19:00:00Z',
  fiscalSummary: {
    dseStatus: 'accepted',
    dseDocumentId: 'doc-dse-1',
    dseDocumentNumber: 'DSE16',
    dseCuds: 'a'.repeat(96),
    hasXml: true,
    supplierCufe: null,
    hasSupplierXml: false,
    adjustmentNoteCount: 1,
    hasPendingIntent: false,
    providerIsElectronicInvoicer: false,
  },
};

describe('PurchaseSupportDocumentPanel', () => {
  beforeEach(() => {
    mockStatusState.dseStatus = 'accepted';
    mockStatusState.nadsStatus = 'accepted';
    mockStatusState.hasDse = true;
    mockStatusState.supplierCufe = null;
  });

  it('muestra el número DSE, CUDS, botón Ver XML y las notas de ajuste NADS', () => {
    render(<PurchaseSupportDocumentPanel purchase={samplePurchase} />);
    expect(screen.getByTestId('purchase-support-document-panel')).toBeInTheDocument();
    expect(screen.getByText('DSE16')).toBeInTheDocument();
    expect(screen.getByText('a'.repeat(96))).toBeInTheDocument();
    expect(screen.getByTestId('view-dse-xml-button')).toBeInTheDocument();
    expect(screen.getByText('NA1')).toBeInTheDocument();
    expect(screen.queryByTestId('refresh-dse-status-button')).not.toBeInTheDocument();
  });

  it('muestra el botón de actualizar estado DIAN cuando el DSE está aceptado pero una NADS sigue en tránsito', () => {
    mockStatusState.dseStatus = 'accepted';
    mockStatusState.nadsStatus = 'sent';
    render(<PurchaseSupportDocumentPanel purchase={samplePurchase} />);
    expect(screen.getByTestId('refresh-dse-status-button')).toBeInTheDocument();
  });

  it('oculta Emitir DSE cuando la compra ya tiene supplierCufe aunque no tenga XML local almacenado', () => {
    mockStatusState.hasDse = false;
    mockStatusState.supplierCufe = 'c'.repeat(96);
    render(
      <PurchaseSupportDocumentPanel
        purchase={{
          ...samplePurchase,
          fiscalSummary: {
            ...samplePurchase.fiscalSummary!,
            dseStatus: null,
            dseDocumentId: null,
            dseDocumentNumber: null,
            dseCuds: null,
            hasXml: false,
            supplierCufe: 'c'.repeat(96),
            hasSupplierXml: false,
          },
        }}
      />
    );
    expect(screen.queryByTestId('emit-dse-button')).not.toBeInTheDocument();
  });
});
