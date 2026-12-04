import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, screen, waitFor } from '@testing-library/react';
import i18n from '@/i18n';
import { restoreClipboard, stubClipboard } from '@/test/clipboard';
import { render } from '@/test/utils';
import type { QuotationDetail } from '@/types';
import { QuotationDetailsModal } from './QuotationDetailsModal';

const { detailUseQuery, balanceUseQuery, toastSuccess, toastError } = vi.hoisted(() => ({
  detailUseQuery: vi.fn(),
  balanceUseQuery: vi.fn(),
  toastSuccess: vi.fn(),
  toastError: vi.fn(),
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    quotations: { getById: { useQuery: detailUseQuery } },
    customerLedger: { getBalance: { useQuery: balanceUseQuery } },
  },
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: toastSuccess,
    error: toastError,
    info: vi.fn(),
    warning: vi.fn(),
  }),
}));

function quotation(overrides: Partial<QuotationDetail> = {}): QuotationDetail {
  return {
    id: 'quotation-1',
    quotationNumber: 'COT-000042',
    status: 'sent',
    customerId: 'customer-1',
    customerName: 'Tienda Rosa',
    priceTier: 2,
    customerTaxId: '900123456',
    customerEmail: 'rosa@example.com',
    customerPhone: null,
    customerCreditLimit: 2_000,
    siteId: 'site-1',
    siteName: 'Sede Centro',
    subtotal: 100,
    taxAmount: 19,
    discountAmount: 0,
    total: 119,
    validUntil: null,
    notes: null,
    createdAt: '2026-08-29T12:00:00.000Z',
    createdBy: 'user-1',
    createdByName: 'Admin',
    statusChangedAt: null,
    statusChangedBy: null,
    statusChangedByName: null,
    updatedAt: '2026-08-29T12:00:00.000Z',
    convertedSaleId: null,
    convertedSaleNumber: null,
    convertedAt: null,
    items: [
      {
        id: 'line-1',
        productId: 'product-1',
        productName: 'Café',
        productSku: 'CAF-1',
        unitId: 'unit-1',
        unitEquivalence: 1,
        unitName: 'Unit',
        unitAbbreviation: 'EA',
        quantity: 1,
        unitPrice: 100,
        discount: 0,
        taxRate: 19,
        taxKind: 'iva',
        taxAmount: 19,
        taxComponents: [],
        total: 119,
        availableStock: 12,
        tracksStock: true,
        tracksSerials: false,
        sellByFraction: false,
        fractionStep: null,
        fractionMinimum: null,
      },
    ],
    ...overrides,
  };
}

describe('QuotationDetailsModal customer account', () => {
  afterEach(() => restoreClipboard());

  beforeEach(async () => {
    vi.clearAllMocks();
    await i18n.changeLanguage('en');
    detailUseQuery.mockReturnValue({
      data: quotation(),
      isLoading: false,
      error: null,
    });
    balanceUseQuery.mockReturnValue({
      data: { balance: 725 },
      isLoading: false,
      error: null,
    });
  });

  it('shows the stored credit limit and the live receivable balance', () => {
    render(<QuotationDetailsModal isOpen quotationId="quotation-1" onClose={vi.fn()} />);

    expect(balanceUseQuery).toHaveBeenCalledWith({ customerId: 'customer-1' }, { enabled: true });
    expect(screen.getByText('Active')).toBeInTheDocument();
    expect(screen.getByText(/2,000/)).toBeInTheDocument();
    expect(screen.getByText(/725/)).toBeInTheDocument();
    expect(screen.queryByText(/coming soon/i)).not.toBeInTheDocument();
  });

  it('does not request an account balance for a walk-in quotation', () => {
    detailUseQuery.mockReturnValue({
      data: quotation({
        customerId: null,
        customerName: null,
        customerCreditLimit: null,
      }),
      isLoading: false,
      error: null,
    });

    render(<QuotationDetailsModal isOpen quotationId="quotation-1" onClose={vi.fn()} />);

    expect(balanceUseQuery).toHaveBeenCalledWith({ customerId: '' }, { enabled: false });
    expect(screen.queryByText('Active')).not.toBeInTheDocument();
  });

  it('shows the immutable linked sale after conversion', () => {
    detailUseQuery.mockReturnValue({
      data: quotation({
        status: 'converted',
        convertedSaleId: 'sale-42',
        convertedSaleNumber: 'VTA-000042',
        convertedAt: '2026-08-30T15:00:00.000Z',
      }),
      isLoading: false,
      error: null,
    });

    render(<QuotationDetailsModal isOpen quotationId="quotation-1" onClose={vi.fn()} />);

    expect(screen.getByTestId('quotation-converted-sale')).toHaveTextContent(
      'Converted to sale VTA-000042'
    );
  });

  it('copies customer-safe quotation text and exposes a manual WhatsApp handoff link without internal notes', async () => {
    const { writeText } = stubClipboard({ asyncApi: 'resolve', legacyCopy: false });
    detailUseQuery.mockReturnValue({
      data: quotation({
        validUntil: '2099-09-15',
        notes: 'INTERNAL ONLY: special supplier rebate',
      }),
      isLoading: false,
      error: null,
    });

    render(<QuotationDetailsModal isOpen quotationId="quotation-1" onClose={vi.fn()} />);

    const whatsappLink = screen.getByTestId('quotation-share-whatsapp');
    expect(whatsappLink).toHaveAttribute('target', '_blank');
    expect(whatsappLink).toHaveAttribute('rel', 'noopener noreferrer');
    const href = whatsappLink.getAttribute('href') ?? '';
    expect(href.startsWith('https://wa.me/?text=')).toBe(true);
    const decoded = decodeURIComponent(href.slice('https://wa.me/?text='.length));
    expect(decoded).toContain('Quotation COT-000042 · Sede Centro');
    expect(decoded).toContain('Customer: Tienda Rosa');
    expect(decoded).toContain('Café');
    expect(decoded).toContain('Valid until:');
    expect(decoded).not.toContain('This quotation has expired.');
    expect(decoded).not.toContain('INTERNAL ONLY');
    expect(decoded).not.toContain('725');
    expect(decoded).not.toContain('2,000');

    fireEvent.click(screen.getByTestId('quotation-copy-text'));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(decoded));
    expect(toastSuccess).toHaveBeenCalledWith({ title: 'Quotation text copied' });

    stubClipboard({ asyncApi: 'reject', legacyCopy: false });
    fireEvent.click(screen.getByTestId('quotation-copy-text'));
    await waitFor(() =>
      expect(toastError).toHaveBeenCalledWith({ title: 'Unable to copy the quotation' })
    );
  });

  it('copies the quotation text through the legacy fallback without a secure context', async () => {
    const { legacyCopied } = stubClipboard({ asyncApi: 'missing', legacyCopy: true });
    render(<QuotationDetailsModal isOpen quotationId="quotation-1" onClose={vi.fn()} />);
    const href = screen.getByTestId('quotation-share-whatsapp').getAttribute('href') ?? '';
    const shareText = decodeURIComponent(href.slice('https://wa.me/?text='.length));

    fireEvent.click(screen.getByTestId('quotation-copy-text'));

    await waitFor(() =>
      expect(toastSuccess).toHaveBeenCalledWith({ title: 'Quotation text copied' })
    );
    expect(legacyCopied).toEqual([shareText]);
    expect(toastError).not.toHaveBeenCalled();
  });

  it.each(['rejected', 'converted'] as const)(
    'disables copy and WhatsApp sharing for %s quotations',
    status => {
      detailUseQuery.mockReturnValue({
        data: quotation({ status }),
        isLoading: false,
        error: null,
      });

      render(<QuotationDetailsModal isOpen quotationId="quotation-1" onClose={vi.fn()} />);

      expect(screen.getByTestId('quotation-copy-text')).toBeDisabled();
      const whatsapp = screen.getByTestId('quotation-share-whatsapp');
      expect(whatsapp).toBeDisabled();
      expect(whatsapp).not.toHaveAttribute('href');
    }
  );

  it.each([
    ['expired status', { status: 'expired' as const, validUntil: '2099-09-15' }],
    ['past validity', { status: 'sent' as const, validUntil: '2020-01-15' }],
  ])('keeps sharing enabled and states the expiry for %s', (_label, overrides) => {
    detailUseQuery.mockReturnValue({
      data: quotation(overrides),
      isLoading: false,
      error: null,
    });

    render(<QuotationDetailsModal isOpen quotationId="quotation-1" onClose={vi.fn()} />);

    expect(screen.getByTestId('quotation-copy-text')).toBeEnabled();
    const href = screen.getByTestId('quotation-share-whatsapp').getAttribute('href') ?? '';
    const decoded = decodeURIComponent(href.slice('https://wa.me/?text='.length));
    expect(decoded).toContain('This quotation has expired.');
  });

  it('shows a neutral placeholder instead of an open-ended validity when validUntil is unreadable', () => {
    detailUseQuery.mockReturnValue({
      data: quotation({ validUntil: '2026-02-30' }),
      isLoading: false,
      error: null,
    });

    render(<QuotationDetailsModal isOpen quotationId="quotation-1" onClose={vi.fn()} />);

    expect(screen.getByText('Validity date unavailable')).toBeInTheDocument();
    const href = screen.getByTestId('quotation-share-whatsapp').getAttribute('href') ?? '';
    const decoded = decodeURIComponent(href.slice('https://wa.me/?text='.length));
    expect(decoded).toContain('Valid until: Validity date unavailable');
    expect(decoded).not.toContain('No expiration date set');
    expect(decoded).not.toContain('This quotation has expired.');
  });
});
