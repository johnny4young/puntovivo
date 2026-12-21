/**
 * +  — Tests del FiscalDocumentXmlModal.
 *
 * Post- el modal recibe `documentId` y resuelve el XML body
 * lazy via `reports.fiscal.getXml`, en vez de aceptar el `xml` como
 * prop. La descarga ahora pasa por el helper `downloadFile`
 * centralizado en `services/export/exportService.ts`, y el server
 * decide el filename y MIME type canónicos.
 */
import { render, screen } from '@/test/utils';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import i18next from '@/i18n';
import { restoreClipboard, stubClipboard } from '@/test/clipboard';
import { FiscalDocumentXmlModal } from '../FiscalDocumentXmlModal';

const toastSuccess = vi.fn();
const toastError = vi.fn();

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: toastSuccess,
    error: toastError,
    info: vi.fn(),
    warning: vi.fn(),
  }),
}));

interface GetXmlEnvelope {
  data: string;
  filename: string;
  mimeType: string;
}

// Ref-based pattern (same as KdsBoard.test.tsx) so each test case can
// swap the mocked tRPC query state without re-mocking the module.
// explicit `| undefined` on optional fields.
const xmlQueryRef: { current: { data?: GetXmlEnvelope | undefined; isLoading: boolean } } = {
  current: { data: undefined, isLoading: false },
};

vi.mock('@/lib/trpc', () => ({
  trpc: {
    reports: {
      fiscal: {
        getXml: {
          useQuery: () => xmlQueryRef.current,
        },
      },
    },
  },
}));

const sampleXml = `<?xml version="1.0" encoding="UTF-8"?>
<cfdi:Comprobante xmlns:cfdi="http://www.sat.gob.mx/cfd/4" Version="4.0">
  <cfdi:Emisor Rfc="AAA010101AAA" />
</cfdi:Comprobante>`;

const sampleEnvelope: GetXmlEnvelope = {
  data: sampleXml,
  filename: 'cfdi-mx-F0000000042.xml',
  mimeType: 'application/xml;charset=utf-8',
};

describe('FiscalDocumentXmlModal ( + )', () => {
  beforeEach(async () => {
    await i18next.changeLanguage('en');
    toastSuccess.mockReset();
    toastError.mockReset();
    xmlQueryRef.current = { data: undefined, isLoading: false };
  });

  it('renders XML body inside <pre> when the server returns an envelope', () => {
    xmlQueryRef.current = { data: sampleEnvelope, isLoading: false };
    render(
      <FiscalDocumentXmlModal
        isOpen
        onClose={vi.fn()}
        documentId="doc-1"
        cufe="00000000-0000-4000-8000-000000000000"
        documentNumber="F0000000042"
      />
    );
    const pre = screen.getByTestId('cfdi-xml-pre');
    expect(pre.textContent).toContain('cfdi:Comprobante');
    expect(pre.textContent).toContain('AAA010101AAA');
    expect(screen.getByRole('heading', { name: 'Fiscal XML' })).toBeInTheDocument();
    expect(
      screen.getByText(/only a certified provider response proves signing/i)
    ).toBeInTheDocument();
    expect(screen.getByText('F0000000042')).toBeInTheDocument();
  });

  it('shows empty state when the server reports no XML available', () => {
    xmlQueryRef.current = { data: undefined, isLoading: false };
    render(
      <FiscalDocumentXmlModal
        isOpen
        onClose={vi.fn()}
        documentId="doc-2"
        cufe="abc"
        documentNumber="F1"
      />
    );
    expect(screen.queryByTestId('cfdi-xml-pre')).not.toBeInTheDocument();
    expect(screen.getByText(/no XML evidence attached/i)).toBeInTheDocument();
  });

  it('shows loading state and disables Download while the query is in flight', () => {
    xmlQueryRef.current = { data: undefined, isLoading: true };
    render(
      <FiscalDocumentXmlModal
        isOpen
        onClose={vi.fn()}
        documentId="doc-3"
        cufe="abc"
        documentNumber="F1"
      />
    );
    expect(screen.getByTestId('cfdi-xml-loading')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /download/i })).toBeDisabled();
    expect(screen.getByRole('button', { name: /copy/i })).toBeDisabled();
  });

  it('disables Copy + Download when the envelope is absent', () => {
    xmlQueryRef.current = { data: undefined, isLoading: false };
    render(
      <FiscalDocumentXmlModal
        isOpen
        onClose={vi.fn()}
        documentId="doc-4"
        cufe="abc"
        documentNumber="F1"
      />
    );
    expect(screen.getByRole('button', { name: /copy/i })).toBeDisabled();
    expect(screen.getByRole('button', { name: /download/i })).toBeDisabled();
  });

  describe('Copy', () => {
    afterEach(() => restoreClipboard());

    function renderLoaded() {
      xmlQueryRef.current = { data: sampleEnvelope, isLoading: false };
      const user = userEvent.setup();
      render(
        <FiscalDocumentXmlModal
          isOpen
          onClose={vi.fn()}
          documentId="doc-5"
          cufe="abc"
          documentNumber="F1"
        />
      );
      return user;
    }

    it('copies the XML through the Clipboard API', async () => {
      const user = renderLoaded();
      const { writeText } = stubClipboard({ asyncApi: 'resolve', legacyCopy: false });
      await user.click(screen.getByRole('button', { name: /copy/i }));
      expect(writeText).toHaveBeenCalledWith(sampleXml);
      expect(toastSuccess).toHaveBeenCalledTimes(1);
      expect(toastError).not.toHaveBeenCalled();
    });

    it('copies through the legacy fallback when the page is not a secure context', async () => {
      const user = renderLoaded();
      const { legacyCopied } = stubClipboard({ asyncApi: 'missing', legacyCopy: true });
      await user.click(screen.getByRole('button', { name: /copy/i }));
      expect(legacyCopied).toEqual([sampleXml]);
      expect(toastSuccess).toHaveBeenCalledTimes(1);
      expect(toastError).not.toHaveBeenCalled();
    });

    it('drops the pending copied-state reset when the modal unmounts', async () => {
      xmlQueryRef.current = { data: sampleEnvelope, isLoading: false };
      const user = userEvent.setup();
      const view = render(
        <FiscalDocumentXmlModal
          isOpen
          onClose={vi.fn()}
          documentId="doc-5"
          cufe="abc"
          documentNumber="F1"
        />
      );
      stubClipboard({ asyncApi: 'resolve', legacyCopy: false });
      const setSpy = vi.spyOn(window, 'setTimeout');
      await user.click(screen.getByRole('button', { name: /copy/i }));
      const resetCall = setSpy.mock.calls.findIndex(([, delay]) => delay === 2000);
      expect(resetCall).toBeGreaterThanOrEqual(0);
      const pendingReset = setSpy.mock.results[resetCall]!.value as number;

      const clearSpy = vi.spyOn(window, 'clearTimeout');
      view.unmount();
      expect(clearSpy).toHaveBeenCalledWith(pendingReset);
      setSpy.mockRestore();
      clearSpy.mockRestore();
    });

    it('shows the error toast when no clipboard path works', async () => {
      const user = renderLoaded();
      stubClipboard({ asyncApi: 'reject', legacyCopy: false });
      await user.click(screen.getByRole('button', { name: /copy/i }));
      expect(toastError).toHaveBeenCalledTimes(1);
      expect(toastSuccess).not.toHaveBeenCalled();
    });
  });

  it('triggers a Blob download with the server-suggested filename when Download is clicked', async () => {
    xmlQueryRef.current = { data: sampleEnvelope, isLoading: false };
    const user = userEvent.setup();
    const createObjectURL = vi.fn().mockReturnValue('blob:fake');
    const revokeObjectURL = vi.fn();
    const originalCreate = (URL as unknown as { createObjectURL?: unknown }).createObjectURL;
    const originalRevoke = (URL as unknown as { revokeObjectURL?: unknown }).revokeObjectURL;
    Object.assign(URL, { createObjectURL, revokeObjectURL });

    // Spy on anchor.download so we can confirm the canonical filename
    // is what the renderer hands to the OS.
    const originalCreateElement = document.createElement.bind(document);
    const downloadValues: string[] = [];
    const createElementSpy = vi
      .spyOn(document, 'createElement')
      .mockImplementation((tag: string) => {
        const el = originalCreateElement(tag);
        if (tag === 'a') {
          Object.defineProperty(el, 'download', {
            configurable: true,
            set: (v: string) => {
              downloadValues.push(v);
            },
            get: () => downloadValues[downloadValues.length - 1] ?? '',
          });
        }
        return el;
      });

    render(
      <FiscalDocumentXmlModal
        isOpen
        onClose={vi.fn()}
        documentId="doc-6"
        cufe="abc"
        documentNumber="F0000000042"
      />
    );
    await user.click(screen.getByRole('button', { name: /download/i }));
    expect(createObjectURL).toHaveBeenCalled();
    expect(downloadValues).toContain('cfdi-mx-F0000000042.xml');

    createElementSpy.mockRestore();
    Object.assign(URL, {
      createObjectURL: originalCreate,
      revokeObjectURL: originalRevoke,
    });
  });

  it('renders nothing visible when isOpen is false', () => {
    xmlQueryRef.current = { data: sampleEnvelope, isLoading: false };
    render(
      <FiscalDocumentXmlModal
        isOpen={false}
        onClose={vi.fn()}
        documentId="doc-7"
        cufe="abc"
        documentNumber="F1"
      />
    );
    expect(screen.queryByTestId('cfdi-xml-pre')).not.toBeInTheDocument();
  });

  it('displays dynamic identifierLabel (CUDE / CUFE) instead of hardcoded label', () => {
    xmlQueryRef.current = { data: sampleEnvelope, isLoading: false };
    const { rerender } = render(
      <FiscalDocumentXmlModal
        isOpen
        onClose={vi.fn()}
        documentId="doc-8"
        cufe="cude-hash-value"
        identifierLabel="CUDE"
        documentNumber="POS1"
      />
    );
    expect(screen.getByText('CUDE')).toBeInTheDocument();

    rerender(
      <FiscalDocumentXmlModal
        isOpen
        onClose={vi.fn()}
        documentId="doc-9"
        cufe="cufe-hash-value"
        identifierLabel="CUFE"
        documentNumber="FE1"
      />
    );
    expect(screen.getByText('CUFE')).toBeInTheDocument();
  });
});
