import { beforeEach, describe, expect, it, vi } from 'vitest';
import userEvent from '@testing-library/user-event';
import i18next from '@/i18n';
import { render, screen, waitFor } from '@/test/utils';
import { ProductBulkBar } from './ProductBulkBar';

const h = vi.hoisted(() => ({
  update: vi.fn(),
  remove: vi.fn(),
  invalidate: vi.fn(),
  invalidateById: vi.fn(),
  invalidateSemanticSearch: vi.fn(),
  invalidateReadiness: vi.fn(),
  success: vi.fn(),
  warning: vi.fn(),
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({ success: h.success, warning: h.warning }),
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      products: {
        list: { invalidate: h.invalidate },
        getById: { invalidate: h.invalidateById },
        semanticSearch: { invalidate: h.invalidateSemanticSearch },
      },
      setupReadiness: {
        get: { invalidate: h.invalidateReadiness },
      },
    }),
    products: {
      update: { useMutation: () => ({ mutateAsync: h.update }) },
      delete: { useMutation: () => ({ mutateAsync: h.remove }) },
    },
  },
}));

const selected = [
  { id: 'p-1', version: 3 },
  { id: 'p-2', version: 7 },
];
const categories = [{ id: 'c-1', name: 'Groceries' }];

describe('ProductBulkBar', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    h.update.mockResolvedValue({});
    h.remove.mockResolvedValue({});
  });

  it('moves every selected product with the version it was read at', async () => {
    const onDone = vi.fn();
    render(
      <ProductBulkBar selected={selected} categories={categories} canArchive onDone={onDone} />
    );

    await userEvent.selectOptions(screen.getByTestId('products-bulk-category'), 'c-1');

    await waitFor(() => expect(onDone).toHaveBeenCalledOnce());
    expect(h.update).toHaveBeenCalledWith({ id: 'p-1', version: 3, categoryId: 'c-1' });
    expect(h.update).toHaveBeenCalledWith({ id: 'p-2', version: 7, categoryId: 'c-1' });
    expect(h.success).toHaveBeenCalledOnce();
  });

  it('says how many could not change when a row is stale', async () => {
    h.update.mockRejectedValueOnce(new Error('STALE_VERSION'));
    render(
      <ProductBulkBar selected={selected} categories={categories} canArchive onDone={vi.fn()} />
    );

    await userEvent.selectOptions(screen.getByTestId('products-bulk-category'), 'c-1');

    await waitFor(() => expect(h.warning).toHaveBeenCalledOnce());
    expect(h.warning.mock.calls[0]?.[0].title).toMatch(/1 updated, 1 could not change/);
  });

  it('asks before archiving and keeps the action from those who cannot delete', async () => {
    const { unmount } = render(
      <ProductBulkBar selected={selected} categories={categories} canArchive onDone={vi.fn()} />
    );
    await userEvent.click(screen.getByTestId('products-bulk-archive'));
    expect(h.remove).not.toHaveBeenCalled();
    unmount();

    render(
      <ProductBulkBar
        selected={selected}
        categories={categories}
        canArchive={false}
        onDone={vi.fn()}
      />
    );
    expect(screen.queryByTestId('products-bulk-archive')).not.toBeInTheDocument();
  });

  it('valida paso y mínimo en el modal masivo de venta fraccionada y omite productos ya fraccionados al habilitar', async () => {
    const onDone = vi.fn();
    render(
      <ProductBulkBar
        selected={[
          { id: 'p-1', version: 3, sellByFraction: false },
          { id: 'p-2', version: 7, sellByFraction: true },
        ]}
        categories={categories}
        canArchive
        onDone={onDone}
      />
    );

    await userEvent.click(screen.getByTestId('products-bulk-fraction'));
    const stepInput = screen.getByTestId('products-bulk-fraction-step');
    const minInput = screen.getByTestId('products-bulk-fraction-minimum');
    const confirmBtn = screen.getByTestId('products-bulk-fraction-confirm');

    // Misaligned minimum (0.3 with step 0.25) disables confirm
    await userEvent.clear(stepInput);
    await userEvent.type(stepInput, '0.25');
    await userEvent.clear(minInput);
    await userEvent.type(minInput, '0.3');
    expect(confirmBtn).toBeDisabled();

    // Valid values enable confirm and update only eligible (non-fractional) row
    await userEvent.clear(stepInput);
    await userEvent.type(stepInput, '0.001');
    await userEvent.clear(minInput);
    await userEvent.type(minInput, '0.001');
    expect(confirmBtn).toBeEnabled();

    await userEvent.click(confirmBtn);
    await waitFor(() => expect(onDone).toHaveBeenCalledOnce());
    expect(h.update).toHaveBeenCalledTimes(1);
    expect(h.update).toHaveBeenCalledWith({
      id: 'p-1',
      version: 3,
      sellByFraction: true,
      fractionStep: 0.001,
      fractionMinimum: 0.001,
    });
    expect(h.success).toHaveBeenCalledOnce();
    expect(h.success.mock.calls[0]?.[0].title).toMatch(/1 skipped/);
  });

  it('deshabilita confirmar al habilitar si todos ya son fraccionados y permite volver a unidades enteras', async () => {
    const onDone = vi.fn();
    render(
      <ProductBulkBar
        selected={[{ id: 'p-2', version: 7, sellByFraction: true }]}
        categories={categories}
        canArchive
        onDone={onDone}
      />
    );

    await userEvent.click(screen.getByTestId('products-bulk-fraction'));
    expect(screen.getByTestId('products-bulk-fraction-confirm')).toBeDisabled();

    await userEvent.click(screen.getByTestId('products-bulk-fraction-mode-disable'));
    expect(screen.getByTestId('products-bulk-fraction-confirm')).toBeEnabled();

    await userEvent.click(screen.getByTestId('products-bulk-fraction-confirm'));
    await waitFor(() => expect(onDone).toHaveBeenCalledOnce());
    expect(h.update).toHaveBeenCalledWith({
      id: 'p-2',
      version: 7,
      sellByFraction: false,
      fractionStep: null,
      fractionMinimum: null,
    });
  });

  it('reporta fallos parciales en la acción masiva de venta fraccionada', async () => {
    h.update.mockRejectedValueOnce(new Error('SERIAL_CONFLICT'));
    render(
      <ProductBulkBar
        selected={[
          { id: 'p-1', version: 3, sellByFraction: false },
          { id: 'p-2', version: 7, sellByFraction: false },
        ]}
        categories={categories}
        canArchive
        onDone={vi.fn()}
      />
    );

    await userEvent.click(screen.getByTestId('products-bulk-fraction'));
    await userEvent.click(screen.getByTestId('products-bulk-fraction-confirm'));

    await waitFor(() => expect(h.warning).toHaveBeenCalledOnce());
    expect(h.warning.mock.calls[0]?.[0].title).toMatch(/1 updated, 1 could not change/);
  });

  it('invalida products.list, products.getById y setupReadiness.get tras una actualización masiva', async () => {
    const onDone = vi.fn();
    render(
      <ProductBulkBar
        selected={[{ id: 'p-1', version: 3, sellByFraction: false }]}
        categories={categories}
        canArchive
        onDone={onDone}
      />
    );

    await userEvent.click(screen.getByTestId('products-bulk-fraction'));
    await userEvent.click(screen.getByTestId('products-bulk-fraction-confirm'));

    await waitFor(() => expect(onDone).toHaveBeenCalledOnce());
    expect(h.invalidate).toHaveBeenCalledOnce();
    expect(h.invalidateById).toHaveBeenCalledOnce();
    expect(h.invalidateSemanticSearch).toHaveBeenCalledOnce();
    expect(h.invalidateReadiness).toHaveBeenCalledOnce();
  });

  it('formatea en español sin error de concordancia plural cuando se omite 1 producto ya fraccionado', () => {
    const oneUpdatedOneSkipped = i18next.t('products:bulk.doneWithSkipped', {
      lng: 'es',
      count: 1,
      skipped: 1,
    });
    const twoUpdatedOneSkipped = i18next.t('products:bulk.doneWithSkipped', {
      lng: 'es',
      count: 2,
      skipped: 1,
    });
    expect(oneUpdatedOneSkipped).not.toMatch(/\b1 omitidos\b/);
    expect(twoUpdatedOneSkipped).not.toMatch(/\b1 omitidos\b/);
    expect(oneUpdatedOneSkipped).toMatch(/sin cambios.*1/);
    expect(twoUpdatedOneSkipped).toMatch(/sin cambios.*1/);
  });
});
