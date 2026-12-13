/**
 * electron-free print-receipt request handler so the session
 * gate, sanitisation order, and result mapping stay pinned by node tests.
 * The BrowserWindow print pipeline and the i18n lookup are injected by
 * `./print.ts`.
 *
 * @module main/ipc/print-handler
 */

import {
  SystemPrinterError,
  type SystemPrinterTranslationKey,
} from '../system-printer-selection.ts';
import { sanitisePrintHtml } from '../print-html-sanitizer.ts';
import { sessionGateFailure } from './session-gate.ts';
import * as desktopSession from '../session/desktopSession.ts';
import type { ReceiptPrintSettings } from './settings.ts';

export type PrintErrorTranslationKey =
  | 'print.sessionRequired'
  | 'print.documentRequired'
  | 'print.noPrinters'
  | SystemPrinterTranslationKey;

export class ReceiptPrintCancelledError extends Error {
  constructor() {
    super('Print job canceled');
    this.name = 'ReceiptPrintCancelledError';
  }
}

// Electron reports dialog cancellation only through its failure message text.
export function isPrintCancellationReason(failureReason: string | undefined): boolean {
  return /\bcancel(?:l)?ed\b/i.test(failureReason ?? '');
}

export const RECEIPT_PRINT_TIMEOUT_MS = 60_000;

export const DIALOG_PRINT_TIMEOUT_MS = 10 * 60_000;

// An open system dialog waits on the operator, so it gets a long ceiling. It
// still needs one: on Windows a hidden print window keeps the app running.
export function printJobTimeoutMs(options: { silent?: boolean }): number {
  return options.silent === true ? RECEIPT_PRINT_TIMEOUT_MS : DIALOG_PRINT_TIMEOUT_MS;
}

/** Settles with `work`, or rejects with `onTimeout()` once `timeoutMs` passes. */
export async function settleWithin<T>(
  work: Promise<T>,
  timeoutMs: number,
  onTimeout: () => Error
): Promise<T> {
  let handle: NodeJS.Timeout | undefined;
  const timeout = new Promise<never>((_resolve, reject) => {
    handle = setTimeout(() => reject(onTimeout()), timeoutMs);
  });
  // The loser can still reject once its window closes under it.
  work.catch(() => {});
  try {
    return await Promise.race([work, timeout]);
  } finally {
    clearTimeout(handle);
  }
}

export interface PrintWindowLike<TOptions> {
  isDestroyed: () => boolean;
  once: (event: 'closed', listener: () => void) => unknown;
  off: (event: 'closed', listener: () => void) => unknown;
  webContents: {
    once: (event: 'render-process-gone', listener: () => void) => unknown;
    off: (event: 'render-process-gone', listener: () => void) => unknown;
    print: (options: TOptions, callback: (success: boolean, failureReason: string) => void) => void;
  };
}

/**
 * Runs `webContents.print` and rejects if the hidden window closes or its
 * renderer dies before Chromium invokes the print callback.
 */
export function runPrintJob<TOptions>(
  printWindow: PrintWindowLike<TOptions>,
  options: TOptions
): Promise<void> {
  const { webContents } = printWindow;
  return new Promise<void>((resolve, reject) => {
    let settled = false;
    const settle = (finish: () => void) => {
      if (settled) return;
      settled = true;
      printWindow.off('closed', onAborted);
      try {
        webContents.off('render-process-gone', onAborted);
      } catch {
        // WebContents may already be destroyed after window close.
      }
      finish();
    };
    const onAborted = () => {
      settle(() => reject(new SystemPrinterError('PRINT_JOB_FAILED', 'print.systemJobFailed')));
    };
    printWindow.once('closed', onAborted);
    webContents.once('render-process-gone', onAborted);
    webContents.print(options, (success, failureReason) => {
      if (!success) {
        if (isPrintCancellationReason(failureReason)) {
          settle(() => reject(new ReceiptPrintCancelledError()));
          return;
        }
        settle(() => reject(new SystemPrinterError('PRINT_JOB_FAILED', 'print.systemJobFailed')));
        return;
      }
      settle(resolve);
    });
  });
}

export interface PrintReceiptResult {
  success: boolean;
  error?: string;
  errorCode?: string;
}

export interface PrintReceiptHandlerDeps {
  loadSettings: () => Promise<ReceiptPrintSettings>;
  printReceipt: (html: string, settings: ReceiptPrintSettings) => Promise<void>;
  logError: (error: unknown) => void;
  /** Main-process i18n lookup — the strings cross to renderer toasts. */
  t: (key: PrintErrorTranslationKey) => string;
}

export async function handlePrintReceiptRequest(
  receiptHtml: unknown,
  deps: PrintReceiptHandlerDeps
): Promise<PrintReceiptResult> {
  // Same renderer-as-attacker posture as the peripherals bridge: the
  // printer is a hardware actuator, so it must not be reachable before a
  // verified login registers a session. The channel contract is "never
  // throw across IPC", so the rejection is returned as a failure result.
  const gate = sessionGateFailure(deps.t('print.sessionRequired'));
  if (gate) {
    return gate;
  }

  if (typeof receiptHtml !== 'string' || receiptHtml.trim().length === 0) {
    return {
      success: false,
      error: deps.t('print.documentRequired'),
    };
  }

  // strip every active HTML construct (scripts, iframes,
  // event-handler attributes, non-data: image srcs) at the IPC trust
  // boundary BEFORE the HTML is loaded into the ephemeral print window.
  // The print window already runs sandbox: true, but defense-in-depth
  // makes a corrupted template harmless even if it slipped past the
  // renderer. (No post-sanitize emptiness re-check: the sanitizer always
  // wraps non-empty input in an html scaffold, so it cannot return an
  // empty string here.)
  const sanitisedHtml = sanitisePrintHtml(receiptHtml);
  const assertSession = desktopSession.captureSessionGuard();

  try {
    const settings = await deps.loadSettings();
    assertSession();
    await deps.printReceipt(sanitisedHtml, settings);
    return { success: true };
  } catch (error) {
    if (error instanceof Error && error.message === 'SESSION_NOT_REGISTERED')
      return {
        success: false,
        errorCode: 'SESSION_NOT_REGISTERED',
        error: deps.t('print.sessionRequired'),
      };
    if (error instanceof ReceiptPrintCancelledError) {
      return { success: false, errorCode: 'PRINT_CANCELLED' };
    }
    if (error instanceof SystemPrinterError) {
      deps.logError(error);
      return { success: false, errorCode: error.code, error: deps.t(error.translationKey) };
    }
    const message = error instanceof Error ? error.message : 'Receipt printing failed';
    deps.logError(error);
    if (/\bno printers? (?:available|found|installed)\b/i.test(message)) {
      return { success: false, errorCode: 'PRINT_NO_PRINTERS', error: deps.t('print.noPrinters') };
    }
    return {
      success: false,
      error: message,
    };
  }
}
