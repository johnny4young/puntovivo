import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  buildBusinessHeaderHtml,
  printHtmlDocument,
  resolveSummaryFractionDigits,
} from './receiptDocumentPrint';

describe('receiptDocumentPrint', () => {
  afterEach(() => {
    vi.restoreAllMocks();
    delete window.electron;
  });
  describe('buildBusinessHeaderHtml', () => {
    it('renderiza los datos del negocio escapados en HTML sin emitir Puntovivo', () => {
      const formatTaxId = vi.fn((value: string) => `Identificación tributaria ${value}`);
      const html = buildBusinessHeaderHtml(
        {
          companyName: 'Ferretería <Andina> & Co',
          companyTaxId: '901.234.567-8',
          companyAddress: 'Cra 15 # "93-47"',
          companyPhone: '+57 601 555 0199',
          companyEmail: "ventas@'andina'.co",
        },
        { fallbackBrand: 'Sede Norte', formatTaxId }
      );

      expect(formatTaxId).toHaveBeenCalledWith('901.234.567-8');
      expect(html).toContain('<div class="brand">Ferretería &lt;Andina&gt; &amp; Co</div>');
      expect(html).toContain(
        '<div class="muted company-detail">Identificación tributaria 901.234.567-8</div>'
      );
      expect(html).toContain('<div class="muted company-detail">Cra 15 # &quot;93-47&quot;</div>');
      expect(html).toContain('<div class="muted company-detail">+57 601 555 0199</div>');
      expect(html).toContain('<div class="muted company-detail">ventas@&#39;andina&#39;.co</div>');
      expect(html).not.toContain('Puntovivo');
      expect(html).not.toContain('Sede Norte');
    });

    it('omite campos vacíos o solo con espacios y no llama a formatTaxId cuando el NIT está en blanco', () => {
      const formatTaxId = vi.fn((value: string) => `Identificación tributaria ${value}`);
      const html = buildBusinessHeaderHtml(
        {
          companyName: '  Ferretería Andina  ',
          companyTaxId: '   ',
          companyAddress: '   ',
          companyPhone: null,
          companyEmail: '',
        },
        { fallbackBrand: 'Sede Norte', formatTaxId }
      );

      expect(formatTaxId).not.toHaveBeenCalled();
      expect(html).toContain('<div class="brand">Ferretería Andina</div>');
      expect(html).not.toContain('company-detail');
      expect(html).not.toContain('Identificación tributaria');
      expect(html).not.toContain('null');
    });

    it('usa la sede como marca de respaldo cuando companyName está vacío y omite brand si ambos faltan', () => {
      const withSiteFallback = buildBusinessHeaderHtml(
        { companyName: '   ' },
        { fallbackBrand: '  Sede Centro  ', formatTaxId: value => value }
      );
      expect(withSiteFallback).toContain('<div class="brand">Sede Centro</div>');
      expect(withSiteFallback).not.toContain('Puntovivo');

      const withoutAnyBrand = buildBusinessHeaderHtml(
        { companyName: null },
        { fallbackBrand: '  ', formatTaxId: value => value }
      );
      expect(withoutAnyBrand).not.toContain('class="brand"');
      expect(withoutAnyBrand).not.toContain('Puntovivo');
    });
  });

  describe('resolveSummaryFractionDigits', () => {
    it('devuelve undefined cuando todos los importes son enteros y 2 cuando alguno tiene centavos', () => {
      expect(resolveSummaryFractionDigits([90_000, 17_100, 107_100])).toBeUndefined();
      expect(resolveSummaryFractionDigits([0, 0, 0])).toBeUndefined();
      expect(resolveSummaryFractionDigits([100.00000000000001, 200])).toBeUndefined();
      expect(resolveSummaryFractionDigits([8_460.5, 1_607.5, 10_068])).toBe(2);
      expect(resolveSummaryFractionDigits([75_630.25, 14_369.75, 90_000])).toBe(2);
    });
  });

  describe('printHtmlDocument', () => {
    it('abre la ventana emergente de forma síncrona antes de resolver buildHtml asíncrono y la cierra si falla', async () => {
      const replace = vi.fn();
      const close = vi.fn();
      const popup = {
        opener: window,
        location: { replace },
        close,
      } as unknown as Window;
      const openSpy = vi.spyOn(window, 'open').mockReturnValue(popup);
      vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:async-doc');
      vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

      let resolveHtml!: (html: string) => void;
      const pendingHtml = new Promise<string>(resolve => {
        resolveHtml = resolve;
      });

      const printPromise = printHtmlDocument({
        buildHtml: () => pendingHtml,
        createError: (code, message) => Object.assign(new Error(message), { code }),
        desktopBridgeFailedMessage: 'desktop failed',
        unknownErrorMessage: 'unknown failed',
      });

      expect(openSpy).toHaveBeenCalledTimes(1);
      expect(replace).not.toHaveBeenCalled();

      resolveHtml('<html><head></head><body>ok</body></html>');
      await printPromise;

      expect(openSpy).toHaveBeenCalledTimes(1);
      expect(popup.opener).toBeNull();
      expect(replace).toHaveBeenCalledWith('blob:async-doc');
      expect(close).not.toHaveBeenCalled();

      openSpy.mockClear();
      close.mockClear();
      await expect(
        printHtmlDocument({
          buildHtml: () => Promise.reject(new Error('namespace failed')),
          createError: (code, message) => Object.assign(new Error(message), { code }),
          desktopBridgeFailedMessage: 'desktop failed',
          unknownErrorMessage: 'unknown failed',
        })
      ).rejects.toMatchObject({ code: 'unknown', message: 'unknown failed' });

      expect(openSpy).toHaveBeenCalledTimes(1);
      expect(close).toHaveBeenCalledTimes(1);
    });

    it('respeta el cierre manual de la ventana reservada y la cierra si falla la creación del blob', async () => {
      const replace = vi.fn();
      const close = vi.fn();
      const createUrlSpy = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:unused');
      vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

      let resolveFirst!: (html: string) => void;
      const closedPopup = {
        closed: false,
        opener: window,
        location: { replace },
        close,
      } as unknown as Window & { closed: boolean };
      vi.spyOn(window, 'open').mockReturnValue(closedPopup);

      const cancelledPromise = printHtmlDocument({
        buildHtml: () =>
          new Promise<string>(resolve => {
            resolveFirst = resolve;
          }),
        createError: (code, message) => Object.assign(new Error(message), { code }),
        desktopBridgeFailedMessage: 'desktop failed',
        unknownErrorMessage: 'unknown failed',
        cancelledDialogIsSuccess: true,
      });

      closedPopup.closed = true;
      resolveFirst('<html><head></head><body>ok</body></html>');
      await expect(cancelledPromise).resolves.toBeUndefined();
      expect(createUrlSpy).not.toHaveBeenCalled();
      expect(replace).not.toHaveBeenCalled();

      let resolveSecond!: (html: string) => void;
      const closedPopupStrict = {
        closed: false,
        opener: window,
        location: { replace },
        close,
      } as unknown as Window & { closed: boolean };
      vi.spyOn(window, 'open').mockReturnValue(closedPopupStrict);

      const strictPromise = printHtmlDocument({
        buildHtml: () =>
          new Promise<string>(resolve => {
            resolveSecond = resolve;
          }),
        createError: (code, message) => Object.assign(new Error(message), { code }),
        desktopBridgeFailedMessage: 'desktop failed',
        unknownErrorMessage: 'unknown failed',
        cancelledDialogIsSuccess: false,
      });
      closedPopupStrict.closed = true;
      resolveSecond('<html><head></head><body>ok</body></html>');
      await expect(strictPromise).rejects.toMatchObject({
        code: 'unknown',
        message: 'unknown failed',
      });

      const livePopup = {
        closed: false,
        opener: window,
        location: { replace },
        close: vi.fn(),
      } as unknown as Window;
      vi.spyOn(window, 'open').mockReturnValue(livePopup);
      createUrlSpy.mockImplementation(() => {
        throw new Error('blob boom');
      });

      await expect(
        printHtmlDocument({
          buildHtml: async () => '<html><head></head><body>ok</body></html>',
          createError: (code, message) => Object.assign(new Error(message), { code }),
          desktopBridgeFailedMessage: 'desktop failed',
          unknownErrorMessage: 'unknown failed',
        })
      ).rejects.toMatchObject({ code: 'unknown', message: 'unknown failed' });
      expect(livePopup.close).toHaveBeenCalledTimes(1);
    });
  });
});
