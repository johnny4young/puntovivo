import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';

import { render } from '@/test/utils';
import { ProductImportMappingPanel } from './ProductImportMappingPanel';
import { autoMapProductHeaders } from './productImportMapping';
import {
  buildProductImportProfileMapping,
  detectProductImportProfile,
  toSavedFormatSelection,
  type SavedProductImportFormat,
} from './productImportProfiles';

function renderPanel(headers: string[]) {
  const detected = detectProductImportProfile(headers);
  return render(
    <ProductImportMappingPanel
      headers={headers}
      mapping={buildProductImportProfileMapping(headers, detected)}
      decimalFormat="auto"
      profileId={detected}
      detectedProfileId={detected}
      disabled={false}
      onMappingChange={vi.fn()}
      onDecimalFormatChange={vi.fn()}
      onProfileChange={vi.fn()}
    />
  );
}

const MONICA = ['Código', 'Nombre del producto', 'Costo', 'Precio 1', 'Precio 2', 'Precio 3'];

describe('ProductImportMappingPanel', () => {
  it('summarizes a recognized file and keeps the field selectors folded', async () => {
    renderPanel(MONICA);
    expect(screen.getByText('6 columns recognized')).toBeInTheDocument();
    expect(screen.getByText('Precio 2 → Price 2')).toBeInTheDocument();
    expect(screen.queryByTestId('data-import-mapping-warnings')).toBeNull();
    const fields = document.getElementById('data-import-mapping-fields');
    expect(fields).not.toBeVisible();

    await userEvent.click(screen.getByRole('button', { name: 'Review mapping' }));
    expect(fields).toBeVisible();
    expect(screen.getByRole('button', { name: 'Hide mapping' })).toHaveAttribute(
      'aria-expanded',
      'true'
    );
  });

  it('warns about columns that will not be imported and unknown formats', () => {
    renderPanel(['Nombre', 'SKU', 'Precio', 'Ubicación', 'Precio 4']);
    const warnings = screen.getByTestId('data-import-mapping-warnings');
    expect(warnings).toHaveTextContent('We did not recognize the file format');
    expect(warnings).toHaveTextContent(
      'These columns in your file will not be imported: Ubicación, Precio 4.'
    );
  });

  it('opens the selectors when a required column is missing', () => {
    expect(autoMapProductHeaders(['Producto', 'Valor']).sku).toBe('');
    renderPanel(['Producto', 'Valor']);
    expect(screen.getByTestId('data-import-mapping-warnings')).toHaveTextContent(
      'Map the product name and the SKU to continue.'
    );
    expect(document.getElementById('data-import-mapping-fields')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Review mapping' })).toBeNull();
  });

  it('muestra grupo de formatos guardados, aviso de ambigüedad con campos expandidos y botones guardar/actualizar', () => {
    const saved: SavedProductImportFormat = {
      id: 'fmt-1',
      name: 'Tienda centro',
      signature: ['Artículo', 'Ref interna', 'Precio público'],
      mapping: { name: 'Artículo', sku: 'Ref interna', price: 'Precio público' },
      decimalFormat: 'comma',
      version: 0,
      createdAt: '2026-08-01T00:00:00.000Z',
      updatedAt: '2026-08-01T00:00:00.000Z',
    };
    const headers = ['Artículo', 'Ref interna', 'Precio público'];
    const selection = toSavedFormatSelection(saved.id);

    const { rerender } = render(
      <ProductImportMappingPanel
        headers={headers}
        mapping={buildProductImportProfileMapping(headers, selection, [saved])}
        decimalFormat="comma"
        profileId={selection}
        detectedProfileId={selection}
        detectionStatus="matched"
        savedFormats={[saved]}
        hasUnsavedChanges={true}
        disabled={false}
        onMappingChange={vi.fn()}
        onDecimalFormatChange={vi.fn()}
        onProfileChange={vi.fn()}
        onSaveAsFormat={vi.fn()}
        onUpdateFormat={vi.fn()}
      />
    );

    expect(screen.getByRole('option', { name: 'Tienda centro' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Save as format' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Update format' })).toBeInTheDocument();

    rerender(
      <ProductImportMappingPanel
        headers={headers}
        mapping={buildProductImportProfileMapping(headers, 'generic', [saved])}
        decimalFormat="auto"
        profileId="generic"
        detectedProfileId="generic"
        detectionStatus="ambiguous"
        ambiguousMatches={['Tienda centro', 'Otro formato']}
        savedFormats={[saved]}
        hasUnsavedChanges={false}
        disabled={false}
        onMappingChange={vi.fn()}
        onDecimalFormatChange={vi.fn()}
        onProfileChange={vi.fn()}
        onSaveAsFormat={vi.fn()}
      />
    );

    expect(screen.getByTestId('data-import-mapping-warnings')).toHaveTextContent(
      'Tienda centro, Otro formato'
    );
    expect(document.getElementById('data-import-mapping-fields')).toBeVisible();

    rerender(
      <ProductImportMappingPanel
        headers={headers}
        mapping={buildProductImportProfileMapping(headers, 'generic', [])}
        decimalFormat="auto"
        profileId="generic"
        detectedProfileId="generic"
        detectionStatus="none"
        formatsLoadError={true}
        savedFormats={[]}
        hasUnsavedChanges={false}
        disabled={false}
        onMappingChange={vi.fn()}
        onDecimalFormatChange={vi.fn()}
        onProfileChange={vi.fn()}
      />
    );

    expect(screen.getByTestId('data-import-mapping-warnings')).toHaveTextContent(
      'Saved formats could not be loaded'
    );
    expect(document.getElementById('data-import-mapping-fields')).toBeVisible();
  });
});
