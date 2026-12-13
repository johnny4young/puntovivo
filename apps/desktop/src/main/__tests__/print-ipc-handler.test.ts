import { SystemPrinterError } from '../system-printer-selection.ts';
import { beforeEach, describe, it } from 'node:test';
import { strict as assert } from 'node:assert';
import { EventEmitter } from 'node:events';
import {
  handlePrintReceiptRequest,
  isPrintCancellationReason,
  printJobTimeoutMs,
  RECEIPT_PRINT_TIMEOUT_MS,
  ReceiptPrintCancelledError,
  runPrintJob,
  settleWithin,
  type PrintReceiptHandlerDeps,
} from '../ipc/print-handler.ts';
import { __resetForTests, SESSION_NOT_REGISTERED } from '../session/desktopSession.ts';
import { registerRole } from './helpers/desktop-session.ts';

function makeDeps(overrides: Partial<PrintReceiptHandlerDeps> = {}): PrintReceiptHandlerDeps & {
  printed: Array<{ html: string; silent: boolean }>;
} {
  const printed: Array<{ html: string; silent: boolean }> = [];
  return {
    printed,
    loadSettings: async () => ({ silent: true, printBackground: false }),
    printReceipt: async (html, settings) => {
      printed.push({ html, silent: settings.silent });
    },
    logError: () => {},
    // Identity stub: assertions read the key itself, pinning WHICH copy
    // the handler picked without coupling the test to locale JSON.
    t: key => key,
    ...overrides,
  };
}

describe('print-receipt IPC handler', () => {
  beforeEach(() => {
    __resetForTests();
  });

  it('rejects the hardware actuator before a session is registered', async () => {
    const deps = makeDeps();

    const result = await handlePrintReceiptRequest('<p>ticket</p>', deps);

    assert.deepEqual(result, {
      success: false,
      error: 'print.sessionRequired',
      errorCode: SESSION_NOT_REGISTERED,
    });
    assert.equal(deps.printed.length, 0);
  });

  it('prints the sanitised document once a session is registered', async () => {
    await registerRole('cashier');
    const deps = makeDeps();

    const result = await handlePrintReceiptRequest('<p>ticket</p><script>alert(1)</script>', deps);

    assert.deepEqual(result, { success: true });
    assert.equal(deps.printed.length, 1);
    assert.match(deps.printed[0]!.html, /<p>ticket<\/p>/);
    // The sanitizer's CSP meta legitimately contains the substring
    // script-src, so pin the absence of executable constructs instead.
    assert.doesNotMatch(deps.printed[0]!.html, /<script|alert\(/i);
    assert.equal(deps.printed[0]!.silent, true);
  });

  it('refuses a blank document without touching the print pipeline', async () => {
    await registerRole('cashier');
    const deps = makeDeps();

    const result = await handlePrintReceiptRequest('   ', deps);

    assert.deepEqual(result, { success: false, error: 'print.documentRequired' });
    assert.equal(deps.printed.length, 0);
  });

  it('maps print pipeline failures to a result instead of throwing across IPC', async () => {
    await registerRole('cashier');
    const errors: unknown[] = [];
    const deps = makeDeps({
      printReceipt: async () => {
        throw new Error('spooler unavailable');
      },
      logError: error => errors.push(error),
    });

    const result = await handlePrintReceiptRequest('<p>ticket</p>', deps);

    assert.deepEqual(result, { success: false, error: 'spooler unavailable' });
    assert.equal(errors.length, 1);
  });

  it('identifies missing system printers with actionable translated copy', async () => {
    await registerRole('cashier');
    const deps = makeDeps({
      printReceipt: async () => {
        throw new Error('No printers available on the network');
      },
    });
    assert.deepEqual(await handlePrintReceiptRequest('<p>ticket</p>', deps), {
      success: false,
      errorCode: 'PRINT_NO_PRINTERS',
      error: 'print.noPrinters',
    });
  });

  it('recognizes native cancellation wording without matching other failures', () => {
    assert.equal(isPrintCancellationReason('Print job canceled'), true);
    assert.equal(isPrintCancellationReason('Print job cancelled'), true);
    assert.equal(isPrintCancellationReason('Print job failed'), false);
    assert.equal(isPrintCancellationReason(undefined), false);
  });

  it('bounds only silent jobs, so an open print dialog can wait on the operator', () => {
    assert.equal(printJobTimeoutMs({ silent: true }), RECEIPT_PRINT_TIMEOUT_MS);
    assert.equal(printJobTimeoutMs({ silent: false }), null);
    assert.equal(printJobTimeoutMs({}), null);
  });

  it('fails a silent job whose spooler never answers and leaves a dialog job pending', async () => {
    const timeoutError = () => new SystemPrinterError('PRINT_TIMEOUT', 'print.systemTimeout');
    const never = new Promise<void>(() => {});

    await assert.rejects(settleWithin(never, 5, timeoutError), { code: 'PRINT_TIMEOUT' });

    let resolveDialog!: () => void;
    const dialog = new Promise<void>(resolve => (resolveDialog = resolve));
    let settled = false;
    const waiting = settleWithin(dialog, null, timeoutError).then(() => (settled = true));
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(settled, false);
    resolveDialog();
    await waiting;

    // A job that answers in time keeps its own outcome, success or failure.
    assert.equal(await settleWithin(Promise.resolve('done'), 1_000, timeoutError), 'done');
    await assert.rejects(
      settleWithin(Promise.reject(new ReceiptPrintCancelledError()), 1_000, timeoutError),
      ReceiptPrintCancelledError
    );
  });

  it('rejects a dialog print job if its hidden window closes or its renderer crashes', async () => {
    for (const trigger of ['closed', 'render-process-gone'] as const) {
      const win = new EventEmitter();
      const contents = new EventEmitter();
      let destroyed = false;
      const target = {
        isDestroyed: () => destroyed,
        once: (event: 'closed', fn: () => void) => win.once(event, fn),
        off: (event: 'closed', fn: () => void) => win.off(event, fn),
        webContents: {
          once: (event: 'render-process-gone', fn: () => void) => contents.once(event, fn),
          off: (event: 'render-process-gone', fn: () => void) => contents.off(event, fn),
          print: () => {},
        },
      };
      const job = settleWithin(
        runPrintJob(target, { silent: false }),
        printJobTimeoutMs({ silent: false }),
        () => new SystemPrinterError('PRINT_TIMEOUT', 'print.systemTimeout')
      );
      if (trigger === 'closed') {
        destroyed = true;
        win.emit('closed');
      } else {
        contents.emit('render-process-gone');
      }
      await assert.rejects(job, { code: 'PRINT_JOB_FAILED' });
      assert.equal(win.listenerCount('closed'), 0);
      assert.equal(contents.listenerCount('render-process-gone'), 0);
    }
  });

  it('reports cancellation without logging a spooler failure', async () => {
    await registerRole('cashier');
    const errors: unknown[] = [];
    const deps = makeDeps({
      printReceipt: async () => {
        throw new ReceiptPrintCancelledError();
      },
      logError: error => errors.push(error),
    });
    assert.deepEqual(await handlePrintReceiptRequest('<p>ticket</p>', deps), {
      success: false,
      errorCode: 'PRINT_CANCELLED',
    });
    assert.equal(errors.length, 0);
  });
  it('does not print the previous operator receipt when identity changes while settings load', async () => {
    await registerRole('cashier');
    const deps = makeDeps({
      loadSettings: async () => {
        await registerRole('manager');
        return { silent: true, printBackground: false };
      },
    });
    {
      const result = await handlePrintReceiptRequest('<p>private receipt</p>', deps);
      assert.equal(result.success, false);
      assert.equal(result.errorCode, 'SESSION_NOT_REGISTERED');
    }
    assert.equal(deps.printed.length, 0);
  });
  it('preserves missing-printer and disconnection codes across IPC without a second print', async () => {
    await registerRole('cashier');
    for (const [code, key] of [
      ['PRINT_NO_PRINTERS', 'print.noSystemPrinters'],
      ['PRINT_PRINTER_UNAVAILABLE', 'print.printerUnavailable'],
    ] as const) {
      const deps = makeDeps({
        printReceipt: async () => {
          throw new SystemPrinterError(code, key);
        },
      });
      assert.deepEqual(await handlePrintReceiptRequest('<p>ticket</p>', deps), {
        success: false,
        errorCode: code,
        error: key,
      });
    }
  });
  it('rejects an A-to-B-to-A registration while the receipt settings are loading', async () => {
    await registerRole('cashier');
    const deps = makeDeps({
      loadSettings: async () => {
        await registerRole('manager');
        await registerRole('cashier');
        return { silent: true, printBackground: false };
      },
    });
    assert.equal(
      (await handlePrintReceiptRequest('<p>old receipt</p>', deps)).errorCode,
      'SESSION_NOT_REGISTERED'
    );
    assert.equal(deps.printed.length, 0);
  });
});
