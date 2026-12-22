/**
 * receipt-print IPC flow, extracted verbatim from the former
 * monolithic `main/index.ts`.
 *
 * Owns the ephemeral sandboxed print window and the bounded print
 * timeout. The session gate, HTML sanitisation at the IPC trust
 * boundary, and result mapping live in `./print-handler.ts` so node
 * tests can pin them without importing electron. Print settings
 * persistence lives in `./settings.js`.
 *
 * @module main/ipc/print
 */

import { app, BrowserWindow } from 'electron';
import { join } from 'node:path';
import * as desktopSession from '../session/desktopSession.js';
import { captureDesktopIpcSessionResult } from './session-authorization.js';
import { listSystemPrinters, selectSystemPrinter } from './system-printers.js';
import {
  createSystemPrinterPreferences,
  resolveSystemPrinter,
  SystemPrinterError,
} from '../system-printer-selection.js';
import { createModuleLogger } from '@puntovivo/server/desktop-main';
import { t } from '../i18n';
import {
  handlePrintReceiptRequest,
  printJobTimeoutMs,
  RECEIPT_PRINT_TIMEOUT_MS,
  runPrintJob,
  settleWithin,
} from './print-handler.js';
import { getReceiptPrintSettings, type ReceiptPrintSettings } from './settings.js';
import type { TrustedIpcRegistrar } from './trusted-ipc.ts';

// `print` is one of the frequent-error surfaces split out of
// `electron-main` so operators can filter the stream by module=print
// without additional tagging.
const printLog = createModuleLogger('print');

// A stuck driver or spooler may never answer, which would leak the print window.
// Every step has a ceiling; a system dialog gets a long one because it waits on the operator.
const printTimeoutError = () => new SystemPrinterError('PRINT_TIMEOUT', 'print.systemTimeout');

async function printInEphemeralWindow(
  html: string,
  resolveOptions: (printWindow: BrowserWindow) => Promise<Electron.WebContentsPrintOptions>
): Promise<void> {
  const assertSession = desktopSession.captureSessionGuard();
  const printWindow = new BrowserWindow({
    show: false,
    webPreferences: {
      sandbox: true,
      contextIsolation: true,
      nodeIntegration: false,
    },
  });

  try {
    const options = await resolveOptions(printWindow);
    assertSession();
    await settleWithin(
      printWindow.loadURL(`data:text/html;charset=utf-8,${encodeURIComponent(html)}`),
      RECEIPT_PRINT_TIMEOUT_MS,
      printTimeoutError
    );

    assertSession();
    await settleWithin(
      runPrintJob(printWindow, options),
      printJobTimeoutMs(options),
      printTimeoutError
    );
  } finally {
    if (!printWindow.isDestroyed()) {
      printWindow.close();
    }
  }
}

async function printReceipt(receiptHtml: string, settings: ReceiptPrintSettings): Promise<void> {
  const tenantId = desktopSession.requireTenantId();
  await printInEphemeralWindow(receiptHtml, async printWindow => {
    const selected = await printerPreferences().read(tenantId);
    const printers = await printWindow.webContents.getPrintersAsync();
    const selection = resolveSystemPrinter(printers, selected, settings.silent);
    return {
      ...selection,
      printBackground: settings.printBackground,
      usePrinterDefaultPageSize: true,
      margins: { marginType: 'printableArea' },
    };
  });
}

// Sheets (A4/Letter) go through the system dialog with their own @page size,
// never the receipt printer and its roll width.
async function printDocument(documentHtml: string): Promise<void> {
  desktopSession.requireTenantId();
  await printInEphemeralWindow(documentHtml, async () => ({
    silent: false,
    printBackground: true,
  }));
}

function printerPreferences() {
  return createSystemPrinterPreferences(join(app.getPath('userData'), 'printer-preferences'));
}

export function registerPrintIpc(deps: { ipc: TrustedIpcRegistrar }): void {
  const { handleTrusted } = deps.ipc;
  function depsFor(sender: Electron.WebContents) {
    return {
      session: desktopSession,
      captureSession: desktopSession.captureSessionGuard,
      list: async () =>
        (await sender.getPrintersAsync()).map(({ name, displayName }) => ({ name, displayName })),
      read: (tenantId: string) => printerPreferences().read(tenantId),
      write: (tenantId: string, name: string | null) => printerPreferences().write(tenantId, name),
    };
  }
  async function localized<T>(operation: () => Promise<T>) {
    try {
      return await operation();
    } catch (error) {
      if (error instanceof SystemPrinterError)
        throw new Error(t(error.translationKey), { cause: error });
      throw error;
    }
  }
  handleTrusted('list-system-printers', event =>
    captureDesktopIpcSessionResult(() => localized(() => listSystemPrinters(depsFor(event.sender))))
  );
  handleTrusted('select-system-printer', (event, name: unknown) =>
    captureDesktopIpcSessionResult(() =>
      localized(() => selectSystemPrinter(name, depsFor(event.sender)))
    )
  );
  const handlerDeps = {
    loadSettings: getReceiptPrintSettings,
    printReceipt,
    logError: (error: unknown) => printLog.error({ err: error }, 'receipt printing failed'),
    t,
  };
  handleTrusted('test-system-printer', () =>
    handlePrintReceiptRequest(
      `<html><head><style>@page{margin:0}body{font:12px monospace;max-width:48mm;overflow-wrap:anywhere}p{margin:8px 0}</style></head><body><h1>Puntovivo</h1><p>${t('print.testReceipt')}</p><p>58 mm / 80 mm</p><p>1234567890 1234567890</p></body></html>`,
      { ...handlerDeps, loadSettings: async () => ({ silent: false, printBackground: true }) }
    )
  );
  handleTrusted('print-receipt', (_event, receiptHtml: unknown) =>
    handlePrintReceiptRequest(receiptHtml, handlerDeps)
  );
  handleTrusted('print-document', (_event, documentHtml: unknown) =>
    handlePrintReceiptRequest(documentHtml, {
      ...handlerDeps,
      printReceipt: html => printDocument(html),
      logError: (error: unknown) => printLog.error({ err: error }, 'document printing failed'),
    })
  );
}
