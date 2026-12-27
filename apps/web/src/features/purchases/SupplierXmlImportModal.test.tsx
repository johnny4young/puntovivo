import { act, fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { SupplierXmlImportModal } from './SupplierXmlImportModal';

const { mockParseMutate, mockParseState } = vi.hoisted(() => ({
  mockParseMutate: vi.fn(),
  mockParseState: {
    onSuccess: null as ((data: unknown) => void) | null,
    onError: null as ((err: unknown) => void) | null,
  },
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    purchases: {
      parseSupplierXml: {
        useMutation: (opts?: {
          onSuccess?: (d: unknown) => void;
          onError?: (e: unknown) => void;
        }) => {
          mockParseState.onSuccess = opts?.onSuccess ?? null;
          mockParseState.onError = opts?.onError ?? null;
          return {
            mutate: (input: unknown) => mockParseMutate(input),
            isPending: false,
          };
        },
      },
    },
  },
}));

describe('SupplierXmlImportModal', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('muestra vista previa con costo neto, advertencias y permite aplicar el borrador al carrito', () => {
    const onApply = vi.fn();
    const onClose = vi.fn();
    const parsedPayload = {
      documentType: 'Invoice' as const,
      invoiceNumber: 'FE-1040',
      issueDate: '2026-04-01',
      currency: 'COP',
      cufe: 'a1'.repeat(48),
      supplier: { name: 'Distribuidora Andina SAS', taxId: '900123456', taxIdTypeCode: '31' },
      customer: { name: 'Mi Comercio', taxId: '900373115' },
      subtotal: 100000,
      taxAmount: 19000,
      total: 119000,
      matchedProvider: { id: 'prov-1', name: 'Distribuidora Andina SAS' },
      customerNitMismatch: true,
      currencyMismatch: false,
      isDuplicateCufe: false,
      duplicatePurchaseId: null,
      duplicatePurchaseNumber: null,
      lines: [
        {
          lineNumber: '1',
          sku: 'CAFE-1',
          description: 'Café molido 500g',
          quantity: 10,
          netUnitPrice: 10000,
          lineExtensionAmount: 100000,
          taxAmount: 19000,
          taxRate: 19,
          matchedProduct: { id: 'prod-1', name: 'Café molido 500g', sku: 'CAFE-1' },
          matchedUnit: { id: 'unit-1', name: 'Unidad', abbreviation: 'und' },
        },
        {
          lineNumber: '2',
          sku: 'NO-MATCH',
          description: 'Producto sin coincidencia',
          quantity: 1,
          netUnitPrice: 5000,
          lineExtensionAmount: 5000,
          taxAmount: 0,
          taxRate: 0,
          matchedProduct: null,
          matchedUnit: null,
        },
      ],
    };

    mockParseMutate.mockImplementation(() => {
      mockParseState.onSuccess?.(parsedPayload);
    });

    render(<SupplierXmlImportModal isOpen onClose={onClose} onApply={onApply} />);

    fireEvent.change(screen.getByTestId('supplier-xml-textarea'), {
      target: { value: '<Invoice><cbc:ID>FE-1040</cbc:ID></Invoice>' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Parse XML|Analizar XML/i }));

    expect(screen.getByTestId('supplier-xml-preview')).toBeInTheDocument();
    expect(screen.getByText('FE-1040')).toBeInTheDocument();
    expect(screen.getByText('a1'.repeat(48))).toBeInTheDocument();

    fireEvent.click(
      screen.getByRole('button', { name: /Load into purchase draft|Cargar al borrador/i })
    );
    expect(onApply).toHaveBeenCalledWith({
      rawXml: '<Invoice><cbc:ID>FE-1040</cbc:ID></Invoice>',
      parsed: parsedPayload,
    });
    expect(onClose).toHaveBeenCalled();
  });

  it('bloquea aplicar cuando el CUFE del proveedor ya está registrado en una compra activa', () => {
    mockParseMutate.mockImplementation(() => {
      mockParseState.onSuccess?.({
        documentType: 'Invoice',
        invoiceNumber: 'FE-DUP',
        issueDate: '2026-04-01',
        currency: 'COP',
        cufe: 'b2'.repeat(48),
        supplier: { name: 'Proveedor SAS', taxId: '900123456', taxIdTypeCode: '31' },
        customer: { name: 'Mi Comercio', taxId: '900373115' },
        subtotal: 50000,
        taxAmount: 9500,
        total: 59500,
        matchedProvider: null,
        customerNitMismatch: false,
        currencyMismatch: false,
        isDuplicateCufe: true,
        duplicatePurchaseId: 'pur-99',
        duplicatePurchaseNumber: 'PUR-0099',
        lines: [],
      });
    });

    render(<SupplierXmlImportModal isOpen onClose={vi.fn()} onApply={vi.fn()} />);

    fireEvent.change(screen.getByTestId('supplier-xml-textarea'), {
      target: { value: '<Invoice />' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Parse XML|Analizar XML/i }));

    expect(
      screen.getByRole('button', { name: /Load into purchase draft|Cargar al borrador/i })
    ).toBeDisabled();
  });

  it('rechaza archivos mayores a 2 MiB antes de leerlos y reinicia el input para permitir re-selección', () => {
    const readAsTextSpy = vi.spyOn(FileReader.prototype, 'readAsText');
    render(<SupplierXmlImportModal isOpen onClose={vi.fn()} onApply={vi.fn()} />);

    const fileInput = screen.getByTestId('supplier-xml-file-input') as HTMLInputElement;
    const oversizedFile = new File(['x'], 'oversized.xml', { type: 'application/xml' });
    Object.defineProperty(oversizedFile, 'size', { value: 2 * 1024 * 1024 + 1 });

    fireEvent.change(fileInput, { target: { files: [oversizedFile] } });

    expect(readAsTextSpy).not.toHaveBeenCalled();
    expect(mockParseMutate).not.toHaveBeenCalled();
    expect(screen.getByRole('alert')).toBeInTheDocument();
    expect(fileInput.value).toBe('');
    readAsTextSpy.mockRestore();
  });

  it('ignora respuestas obsoletas de análisis si el usuario edita el XML antes de que responda', () => {
    // No invocar onSuccess inmediatamente: simular petición en vuelo
    mockParseMutate.mockImplementation(() => {});

    render(<SupplierXmlImportModal isOpen onClose={vi.fn()} onApply={vi.fn()} />);

    fireEvent.change(screen.getByTestId('supplier-xml-textarea'), {
      target: { value: '<Invoice><cbc:ID>FE-OLD</cbc:ID></Invoice>' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Parse XML|Analizar XML/i }));
    expect(mockParseMutate).toHaveBeenCalledOnce();

    // El usuario edita el texto antes de que llegue la respuesta del servidor
    fireEvent.change(screen.getByTestId('supplier-xml-textarea'), {
      target: { value: '<Invoice><cbc:ID>FE-NEW</cbc:ID></Invoice>' },
    });

    // Llega la respuesta obsoleta de FE-OLD
    act(() => {
      mockParseState.onSuccess?.({
        invoiceNumber: 'FE-OLD',
        issueDate: '2026-04-01',
        currency: 'COP',
        cufe: 'a1'.repeat(48),
        supplier: {
          name: 'Proveedor Viejo',
          taxId: '900123456',
          taxIdTypeCode: '31',
          dv: null,
          email: null,
        },
        acquirer: { name: 'Mi Comercio', nit: '900373115' },
        subtotal: 10000,
        taxAmount: 0,
        total: 10000,
        matchedProvider: null,
        customerNitMismatch: false,
        currencyMismatch: false,
        isDuplicateCufe: false,
        duplicatePurchaseNumber: null,
        lines: [],
      });
    });

    expect(screen.queryByTestId('supplier-xml-preview')).not.toBeInTheDocument();
  });

  it('permite volver a seleccionar el mismo archivo porque limpia el valor del input', () => {
    const readAsTextSpy = vi.spyOn(FileReader.prototype, 'readAsText').mockImplementation(function (
      this: FileReader
    ) {
      Object.defineProperty(this, 'result', {
        value: '<Invoice><cbc:ID>FE-SAME</cbc:ID></Invoice>',
        configurable: true,
      });
      this.onload?.({} as ProgressEvent<FileReader>);
    });

    render(<SupplierXmlImportModal isOpen onClose={vi.fn()} onApply={vi.fn()} />);
    const fileInput = screen.getByTestId('supplier-xml-file-input') as HTMLInputElement;
    const sameFile = new File(['<Invoice><cbc:ID>FE-SAME</cbc:ID></Invoice>'], 'invoice.xml', {
      type: 'application/xml',
    });

    fireEvent.change(fileInput, { target: { files: [sameFile] } });
    expect(fileInput.value).toBe('');
    fireEvent.change(fileInput, { target: { files: [sameFile] } });
    expect(mockParseMutate).toHaveBeenCalledTimes(2);
    readAsTextSpy.mockRestore();
  });
});
