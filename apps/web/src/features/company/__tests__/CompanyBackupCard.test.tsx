import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactElement } from 'react';
import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest';
import { render } from '@testing-library/react';
import { ToastProvider } from '@/components/feedback/ToastProvider';
import { restoreClipboard, stubClipboard } from '@/test/clipboard';
import { CompanyBackupCard } from '../CompanyBackupCard';

const originalScrollIntoView = Object.getOwnPropertyDescriptor(
  HTMLElement.prototype,
  'scrollIntoView'
);

function renderWithToast(ui: ReactElement) {
  return render(<ToastProvider>{ui}</ToastProvider>);
}

describe('CompanyBackupCard', () => {
  const originalElectron = window.electron;

  beforeEach(() => {
    vi.restoreAllMocks();
    delete window.electron;
  });

  afterEach(() => {
    if (originalScrollIntoView) {
      Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', originalScrollIntoView);
    } else {
      Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView');
    }

    if (originalElectron) {
      window.electron = originalElectron;
    } else {
      delete window.electron;
    }
  });

  it('shows desktop-only messaging when Electron APIs are unavailable', () => {
    renderWithToast(<CompanyBackupCard />);

    expect(screen.getByText(/available in the Electron desktop app/i)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /create backup/i })).toBeDisabled();
    expect(screen.getByRole('button', { name: /restore backup/i })).toBeDisabled();
  });

  it('focuses the exact restore controls for a recovery handoff', () => {
    Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', {
      configurable: true,
      value: vi.fn(),
    });

    renderWithToast(<CompanyBackupCard focusRestore />);

    const target = screen.getByTestId('company-backup-restore-target');
    expect(target).toHaveFocus();
    expect(target).toHaveAccessibleName('Restore Backup');
    expect(within(target).getByRole('button', { name: /restore backup/i })).toBeDisabled();
  });

  it('creates a backup and shows the selected path', async () => {
    const user = userEvent.setup();

    window.electron = {
      getAppVersion: vi.fn(),
      getServerUrl: vi.fn(),
      getAutoUpdateStatus: vi.fn(),
      checkForAppUpdates: vi.fn(),
      restartToApplyAppUpdate: vi.fn(),
      getTraySettings: vi.fn(),
      updateTraySettings: vi.fn(),
      getThemePreference: vi.fn(),
      updateThemePreference: vi.fn(),
      getReceiptPrintSettings: vi.fn(),
      updateReceiptPrintSettings: vi.fn(),
      printReceipt: vi.fn(),
      restoreDatabaseBackup: vi.fn(),
      createDatabaseBackup: vi.fn().mockResolvedValue({
        success: true,
        cancelled: false,
        path: '/tmp/puntovivo-backup.db',
      }),
    };

    renderWithToast(<CompanyBackupCard />);

    // The button opens the optional-passphrase gate; creating without
    // a phrase passes undefined through.
    await user.click(screen.getByRole('button', { name: /create backup/i }));
    expect(window.electron.createDatabaseBackup).not.toHaveBeenCalled();
    await user.click(screen.getByTestId('backup-create-confirm'));

    expect(window.electron.createDatabaseBackup).toHaveBeenCalledTimes(1);
    expect(window.electron.createDatabaseBackup).toHaveBeenCalledWith(undefined);
    expect(screen.getByText(/backup saved to \/tmp\/puntovivo-backup\.db/i)).toBeInTheDocument();
  });

  it('lists automatic pre-migration backups and confirms before restoring one', async () => {
    const user = userEvent.setup();
    const listPreMigrationBackups = vi.fn().mockResolvedValue({
      success: true,
      backups: [
        {
          filename: 'puntovivo-pre-migration-m1-v1.22.0-2026-06-01T12-00-00-000Z-a1b2c3d4.db',
          sizeBytes: 2_097_152,
          createdAt: '2026-06-01T12:00:00.000Z',
          appVersion: '1.22.0',
          restorable: true,
        },
      ],
    });
    const restorePreMigrationBackup = vi.fn().mockResolvedValue({
      success: true,
      cancelled: false,
      path: '/tmp/pre-migration/puntovivo-pre-migration-m1-v1.22.0-2026-06-01T12-00-00-000Z-a1b2c3d4.db',
    });

    window.electron = {
      getAppVersion: vi.fn(),
      getServerUrl: vi.fn(),
      getAutoUpdateStatus: vi.fn(),
      checkForAppUpdates: vi.fn(),
      restartToApplyAppUpdate: vi.fn(),
      getTraySettings: vi.fn(),
      updateTraySettings: vi.fn(),
      getThemePreference: vi.fn(),
      updateThemePreference: vi.fn(),
      getReceiptPrintSettings: vi.fn(),
      updateReceiptPrintSettings: vi.fn(),
      printReceipt: vi.fn(),
      restoreDatabaseBackup: vi.fn(),
      createDatabaseBackup: vi.fn(),
      listPreMigrationBackups,
      restorePreMigrationBackup,
    };

    renderWithToast(<CompanyBackupCard />);

    const section = await screen.findByTestId('pre-migration-backups-section');
    expect(
      within(section).getByText(
        'puntovivo-pre-migration-m1-v1.22.0-2026-06-01T12-00-00-000Z-a1b2c3d4.db'
      )
    ).toBeInTheDocument();
    // The version is the one whose upgrade the copy precedes, not the one that wrote its data.
    expect(within(section).getByText('Before v1.22.0')).toBeInTheDocument();

    await user.click(
      screen.getByTestId(
        'restore-premigration-puntovivo-pre-migration-m1-v1.22.0-2026-06-01T12-00-00-000Z-a1b2c3d4.db'
      )
    );
    expect(restorePreMigrationBackup).not.toHaveBeenCalled();

    const confirmButtons = screen.getAllByRole('button', { name: /restore backup/i });
    await user.click(confirmButtons[confirmButtons.length - 1]!);

    expect(restorePreMigrationBackup).toHaveBeenCalledWith(
      'puntovivo-pre-migration-m1-v1.22.0-2026-06-01T12-00-00-000Z-a1b2c3d4.db'
    );
  });

  describe('pre-migration listing', () => {
    const copy = (filename: string, restorable = true) => ({
      filename,
      sizeBytes: 2048,
      createdAt: '2026-06-01T12:00:00.000Z',
      appVersion: '1.22.0',
      restorable,
    });
    const listed = (...backups: ReturnType<typeof copy>[]) => ({ success: true, backups });

    function stubElectron(overrides: Partial<NonNullable<typeof window.electron>>) {
      window.electron = {
        getAppVersion: vi.fn(),
        getServerUrl: vi.fn(),
        getAutoUpdateStatus: vi.fn(),
        checkForAppUpdates: vi.fn(),
        restartToApplyAppUpdate: vi.fn(),
        getTraySettings: vi.fn(),
        updateTraySettings: vi.fn(),
        getThemePreference: vi.fn(),
        updateThemePreference: vi.fn(),
        getReceiptPrintSettings: vi.fn(),
        updateReceiptPrintSettings: vi.fn(),
        printReceipt: vi.fn(),
        restoreDatabaseBackup: vi.fn(),
        createDatabaseBackup: vi.fn(),
        ...overrides,
      };
    }

    it.each([
      [
        'creating a backup',
        async (user: ReturnType<typeof userEvent.setup>) => {
          await user.click(screen.getByRole('button', { name: /create backup/i }));
          await user.click(screen.getByTestId('backup-create-confirm'));
        },
      ],
      [
        'restoring a listed copy',
        async (user: ReturnType<typeof userEvent.setup>) => {
          await user.click(screen.getByTestId('restore-premigration-first.db'));
          await user.click(screen.getAllByRole('button', { name: /restore backup/i }).at(-1)!);
        },
      ],
      [
        'rotating the key',
        async (user: ReturnType<typeof userEvent.setup>) => {
          await user.click(screen.getByTestId('backup-rotate-key'));
          await user.click(screen.getByRole('button', { name: 'Rotate key' }));
        },
      ],
      [
        'returning to the window',
        async () => {
          await act(async () => {
            fireEvent.focus(window);
          });
        },
      ],
    ])('shows the files on disk after %s', async (_name, perform) => {
      const user = userEvent.setup();
      const listPreMigrationBackups = vi.fn().mockResolvedValue(listed(copy('first.db')));
      const done = { success: true, cancelled: false };
      stubElectron({
        listPreMigrationBackups,
        createDatabaseBackup: vi.fn().mockResolvedValue(done),
        restorePreMigrationBackup: vi.fn().mockResolvedValue(done),
        rotateDbEncryptionKey: vi.fn().mockResolvedValue({ success: true }),
      });
      renderWithToast(<CompanyBackupCard />);
      expect(await screen.findByText('first.db')).toBeInTheDocument();

      listPreMigrationBackups.mockResolvedValue(listed(copy('second.db')));
      await perform(user);

      expect(await screen.findByText('second.db')).toBeInTheDocument();
      expect(screen.queryByText('first.db')).not.toBeInTheDocument();
    });

    it('ignores a slow earlier read that answers after a newer one', async () => {
      let answerFirst: (value: ReturnType<typeof listed>) => void = () => {};
      const listPreMigrationBackups = vi
        .fn()
        .mockReturnValueOnce(new Promise(resolve => (answerFirst = resolve)))
        .mockResolvedValue(listed(copy('current.db')));
      stubElectron({ listPreMigrationBackups });
      renderWithToast(<CompanyBackupCard />);
      fireEvent.focus(window);
      expect(await screen.findByText('current.db')).toBeInTheDocument();

      await act(async () => answerFirst(listed(copy('stale.db'))));

      await waitFor(() => expect(screen.getByText('current.db')).toBeInTheDocument());
      expect(screen.queryByText('stale.db')).not.toBeInTheDocument();
    });

    it('marks a copy that does not open and offers no restore for it', async () => {
      stubElectron({
        listPreMigrationBackups: vi
          .fn()
          .mockResolvedValue(listed(copy('good.db'), copy('retired-key.db', false))),
      });
      renderWithToast(<CompanyBackupCard />);

      expect(await screen.findByTestId('restore-premigration-good.db')).toBeEnabled();
      expect(screen.queryByTestId('restore-premigration-retired-key.db')).not.toBeInTheDocument();
      const row = screen.getByText('retired-key.db').closest('li')!;
      expect(within(row).getByText('Cannot be opened with the current key')).toBeInTheDocument();
    });
  });

  it('passes a valid passphrase through and rejects a short one inline', async () => {
    const user = userEvent.setup();
    const createDatabaseBackup = vi.fn().mockResolvedValue({
      success: true,
      cancelled: false,
      path: '/tmp/puntovivo-backup.db',
    });
    window.electron = {
      getAppVersion: vi.fn(),
      getServerUrl: vi.fn(),
      getAutoUpdateStatus: vi.fn(),
      checkForAppUpdates: vi.fn(),
      restartToApplyAppUpdate: vi.fn(),
      getTraySettings: vi.fn(),
      updateTraySettings: vi.fn(),
      getThemePreference: vi.fn(),
      updateThemePreference: vi.fn(),
      getReceiptPrintSettings: vi.fn(),
      updateReceiptPrintSettings: vi.fn(),
      printReceipt: vi.fn(),
      restoreDatabaseBackup: vi.fn(),
      createDatabaseBackup,
    };

    renderWithToast(<CompanyBackupCard />);
    await user.click(screen.getByRole('button', { name: /create backup/i }));

    const input = screen.getByTestId('backup-create-passphrase');
    await user.type(input, 'short');
    await user.click(screen.getByTestId('backup-create-confirm'));
    expect(createDatabaseBackup).not.toHaveBeenCalled();
    expect(screen.getByText(/at least 10 characters/i)).toBeInTheDocument();

    await user.clear(input);
    await user.type(input, 'correct horse battery');
    expect(screen.getByTestId('backup-passphrase-feedback')).toHaveTextContent(
      /not a strength score/i
    );
    await user.click(screen.getByTestId('backup-create-confirm'));
    expect(createDatabaseBackup).toHaveBeenCalledWith('correct horse battery');
  });

  it('generates a cryptographic passphrase with neutral recovery guidance', async () => {
    const user = userEvent.setup();
    window.electron = {
      getAppVersion: vi.fn(),
      getServerUrl: vi.fn(),
      getAutoUpdateStatus: vi.fn(),
      checkForAppUpdates: vi.fn(),
      restartToApplyAppUpdate: vi.fn(),
      getTraySettings: vi.fn(),
      updateTraySettings: vi.fn(),
      getThemePreference: vi.fn(),
      updateThemePreference: vi.fn(),
      getReceiptPrintSettings: vi.fn(),
      updateReceiptPrintSettings: vi.fn(),
      printReceipt: vi.fn(),
      restoreDatabaseBackup: vi.fn(),
      createDatabaseBackup: vi.fn(),
    };

    renderWithToast(<CompanyBackupCard />);
    await user.click(screen.getByRole('button', { name: /create backup/i }));
    await user.click(screen.getByTestId('backup-generate-passphrase'));

    const input = screen.getByTestId('backup-create-passphrase');
    expect(input).toHaveAttribute('type', 'text');
    expect((input as HTMLInputElement).value).toMatch(
      /^[A-Za-z0-9_-]{8}(?:\.[A-Za-z0-9_-]{8}){3}$/
    );
    expect(screen.getByTestId('backup-passphrase-feedback')).toHaveTextContent(
      /generated locally with cryptographic randomness/i
    );
  });

  it('requests cancellation while a manual backup is still active', async () => {
    const user = userEvent.setup();
    let resolveCreate!: (value: { success: boolean; cancelled: boolean }) => void;
    const createDatabaseBackup = vi.fn(
      () =>
        new Promise<{ success: boolean; cancelled: boolean }>(resolve => {
          resolveCreate = resolve;
        })
    );
    const cancelDatabaseBackup = vi.fn().mockResolvedValue({ success: true });
    window.electron = {
      getAppVersion: vi.fn(),
      getServerUrl: vi.fn(),
      getAutoUpdateStatus: vi.fn(),
      checkForAppUpdates: vi.fn(),
      restartToApplyAppUpdate: vi.fn(),
      getTraySettings: vi.fn(),
      updateTraySettings: vi.fn(),
      getThemePreference: vi.fn(),
      updateThemePreference: vi.fn(),
      getReceiptPrintSettings: vi.fn(),
      updateReceiptPrintSettings: vi.fn(),
      printReceipt: vi.fn(),
      restoreDatabaseBackup: vi.fn(),
      createDatabaseBackup,
      cancelDatabaseBackup,
    };

    renderWithToast(<CompanyBackupCard />);
    await user.click(screen.getByRole('button', { name: /create backup/i }));
    await user.click(screen.getByTestId('backup-create-confirm'));
    await user.click(await screen.findByTestId('backup-create-cancel-active'));

    expect(cancelDatabaseBackup).toHaveBeenCalledOnce();
    expect(screen.getByRole('status')).toHaveTextContent(/cancellation requested/i);
    resolveCreate({ success: false, cancelled: true });
    expect(await screen.findByText(/backup creation was cancelled/i)).toBeInTheDocument();
  });

  it('asks for confirmation before restoring a backup', async () => {
    const user = userEvent.setup();
    const restoreDatabaseBackup = vi.fn().mockResolvedValue({
      success: true,
      cancelled: false,
      path: '/tmp/puntovivo-backup.db',
    });

    window.electron = {
      getAppVersion: vi.fn(),
      getServerUrl: vi.fn(),
      getAutoUpdateStatus: vi.fn(),
      checkForAppUpdates: vi.fn(),
      restartToApplyAppUpdate: vi.fn(),
      getTraySettings: vi.fn(),
      updateTraySettings: vi.fn(),
      getThemePreference: vi.fn(),
      updateThemePreference: vi.fn(),
      getReceiptPrintSettings: vi.fn(),
      updateReceiptPrintSettings: vi.fn(),
      printReceipt: vi.fn(),
      createDatabaseBackup: vi.fn(),
      restoreDatabaseBackup,
    };

    renderWithToast(<CompanyBackupCard />);

    await user.click(screen.getByRole('button', { name: /restore backup/i }));
    expect(screen.getByText(/restore database backup/i)).toBeInTheDocument();
    expect(restoreDatabaseBackup).not.toHaveBeenCalled();
    const dialog = screen.getByRole('dialog');

    await user.click(within(dialog).getByRole('button', { name: /^restore backup$/i }));
    expect(restoreDatabaseBackup).toHaveBeenCalledTimes(1);
  });

  it('rotates the encryption key behind an explicit confirmation', async () => {
    const user = userEvent.setup();
    const rotateDbEncryptionKey = vi.fn().mockResolvedValue({ success: true });

    window.electron = {
      getAppVersion: vi.fn(),
      getServerUrl: vi.fn(),
      getAutoUpdateStatus: vi.fn(),
      checkForAppUpdates: vi.fn(),
      restartToApplyAppUpdate: vi.fn(),
      getTraySettings: vi.fn(),
      updateTraySettings: vi.fn(),
      getThemePreference: vi.fn(),
      updateThemePreference: vi.fn(),
      getReceiptPrintSettings: vi.fn(),
      updateReceiptPrintSettings: vi.fn(),
      printReceipt: vi.fn(),
      createDatabaseBackup: vi.fn(),
      restoreDatabaseBackup: vi.fn(),
      rotateDbEncryptionKey,
    };

    renderWithToast(<CompanyBackupCard />);

    await user.click(screen.getByTestId('backup-rotate-key'));
    // Confirmation gate first: nothing rotates until the modal CTA.
    expect(rotateDbEncryptionKey).not.toHaveBeenCalled();
    const dialog = screen.getByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: /^rotate key$/i }));

    expect(rotateDbEncryptionKey).toHaveBeenCalledTimes(1);
    expect(await screen.findByText(/encryption key rotated/i)).toBeInTheDocument();
  });

  it('surfaces the unsupported-install code from a failed rotation', async () => {
    const user = userEvent.setup();
    const rotateDbEncryptionKey = vi
      .fn()
      .mockResolvedValue({ success: false, error: 'unsupported' });

    window.electron = {
      getAppVersion: vi.fn(),
      getServerUrl: vi.fn(),
      getAutoUpdateStatus: vi.fn(),
      checkForAppUpdates: vi.fn(),
      restartToApplyAppUpdate: vi.fn(),
      getTraySettings: vi.fn(),
      updateTraySettings: vi.fn(),
      getThemePreference: vi.fn(),
      updateThemePreference: vi.fn(),
      getReceiptPrintSettings: vi.fn(),
      updateReceiptPrintSettings: vi.fn(),
      printReceipt: vi.fn(),
      createDatabaseBackup: vi.fn(),
      restoreDatabaseBackup: vi.fn(),
      rotateDbEncryptionKey,
    };

    renderWithToast(<CompanyBackupCard />);

    await user.click(screen.getByTestId('backup-rotate-key'));
    const dialog = screen.getByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: /^rotate key$/i }));

    expect(await screen.findByText(/externally supplied key/i)).toBeInTheDocument();
  });

  describe('backup protection attestation', () => {
    function installElectronStub(
      getBackupProtectionStatus: NonNullable<
        NonNullable<typeof window.electron>['getBackupProtectionStatus']
      >
    ) {
      window.electron = {
        getAppVersion: vi.fn(),
        getServerUrl: vi.fn(),
        getAutoUpdateStatus: vi.fn(),
        checkForAppUpdates: vi.fn(),
        restartToApplyAppUpdate: vi.fn(),
        getTraySettings: vi.fn(),
        updateTraySettings: vi.fn(),
        getThemePreference: vi.fn(),
        updateThemePreference: vi.fn(),
        getReceiptPrintSettings: vi.fn(),
        updateReceiptPrintSettings: vi.fn(),
        printReceipt: vi.fn(),
        createDatabaseBackup: vi.fn(),
        restoreDatabaseBackup: vi.fn(),
        getBackupProtectionStatus,
      };
    }

    it('loads and renders protected SQLCipher and OS-keychain metadata', async () => {
      const getBackupProtectionStatus = vi.fn().mockResolvedValue({
        success: true,
        status: {
          protected: true,
          databaseEncrypted: true,
          backupEncryption: 'sqlcipher',
          keyStorage: 'os_keychain',
          provider: 'macos_keychain',
          recoveryKeyAvailable: true,
        },
      });
      installElectronStub(getBackupProtectionStatus);

      renderWithToast(<CompanyBackupCard />);

      const protection = await screen.findByTestId('backup-protection-panel');
      const ready = await within(protection).findByTestId('backup-protection-ready');
      expect(within(ready).getByText(/^protected$/i)).toBeInTheDocument();
      expect(within(ready).getByText(/sqlcipher encrypted/i)).toBeInTheDocument();
      expect(within(ready).getByText(/macos keychain/i)).toBeInTheDocument();
      expect(within(ready).getByText(/admin recovery available/i)).toBeInTheDocument();
      expect(within(ready).getByText(/never reads or exposes the backup key/i)).toBeInTheDocument();
      expect(getBackupProtectionStatus).toHaveBeenCalledTimes(1);
    });

    it('labels an environment-provided development key without claiming OS protection', async () => {
      installElectronStub(
        vi.fn().mockResolvedValue({
          success: true,
          status: {
            protected: false,
            databaseEncrypted: true,
            backupEncryption: 'sqlcipher',
            keyStorage: 'environment',
            provider: 'environment',
            recoveryKeyAvailable: true,
          },
        })
      );

      renderWithToast(<CompanyBackupCard />);

      expect(await screen.findByText(/development key source/i)).toBeInTheDocument();
      expect(screen.getByText(/development environment variable/i)).toBeInTheDocument();
      expect(screen.queryByText(/^protected$/i)).not.toBeInTheDocument();
    });

    it('shows a generic verification error instead of a main-process detail', async () => {
      installElectronStub(
        vi.fn().mockResolvedValue({
          success: false,
          error: 'sensitive provider diagnostic',
        })
      );

      renderWithToast(<CompanyBackupCard />);

      expect(await screen.findByRole('alert')).toHaveTextContent(
        /backup protection could not be verified/i
      );
      expect(screen.queryByText(/sensitive provider diagnostic/i)).not.toBeInTheDocument();
    });

    it('marks an unprepared database as degraded instead of showing a success icon', async () => {
      installElectronStub(
        vi.fn().mockResolvedValue({
          success: true,
          status: {
            protected: false,
            databaseEncrypted: false,
            backupEncryption: 'sqlcipher',
            keyStorage: 'unavailable',
            provider: 'unknown',
            recoveryKeyAvailable: false,
          },
        })
      );

      renderWithToast(<CompanyBackupCard />);

      const ready = await screen.findByTestId('backup-protection-ready');
      expect(ready).toHaveTextContent(/action required/i);
      expect(ready).toHaveTextContent(/not prepared/i);
      expect(ready.querySelector('svg.text-danger-600')).not.toBeNull();
      expect(ready.querySelector('svg.text-success-600')).toBeNull();
    });
  });

  // cross-device key prompt + admin key reveal.
  describe('cross-device restore key flow', () => {
    const FOREIGN_KEY = 'c'.repeat(64);

    function buildElectronStub(overrides: Partial<NonNullable<typeof window.electron>> = {}) {
      window.electron = {
        getAppVersion: vi.fn(),
        getServerUrl: vi.fn(),
        getAutoUpdateStatus: vi.fn(),
        checkForAppUpdates: vi.fn(),
        restartToApplyAppUpdate: vi.fn(),
        getTraySettings: vi.fn(),
        updateTraySettings: vi.fn(),
        getThemePreference: vi.fn(),
        updateThemePreference: vi.fn(),
        getReceiptPrintSettings: vi.fn(),
        updateReceiptPrintSettings: vi.fn(),
        printReceipt: vi.fn(),
        createDatabaseBackup: vi.fn(),
        restoreDatabaseBackup: vi.fn(),
        provideRestoreKey: vi.fn(),
        cancelRestoreStaging: vi.fn().mockResolvedValue({ success: true }),
        getBackupEncryptionKey: vi.fn(),
        ...overrides,
      };
      return window.electron;
    }

    async function driveToKeyPrompt(user: ReturnType<typeof userEvent.setup>) {
      await user.click(screen.getByRole('button', { name: /restore backup/i }));
      const confirm = screen.getByRole('dialog');
      await user.click(within(confirm).getByRole('button', { name: /^restore backup$/i }));
      return screen.findByTestId('backup-restore-key-input');
    }

    it('opens the key prompt when the bundle needs a foreign key and completes the restore', async () => {
      const user = userEvent.setup();
      const provideRestoreKey = vi.fn().mockResolvedValue({
        success: true,
        cancelled: false,
        path: '/tmp/foreign.zip',
      });
      buildElectronStub({
        restoreDatabaseBackup: vi.fn().mockResolvedValue({
          success: false,
          cancelled: false,
          needsKey: true,
          token: 'tok-1',
        }),
        provideRestoreKey,
      });

      renderWithToast(<CompanyBackupCard />);
      const input = await driveToKeyPrompt(user);

      await user.type(input, FOREIGN_KEY);
      await user.click(screen.getByTestId('backup-restore-key-submit'));

      expect(provideRestoreKey).toHaveBeenCalledWith('tok-1', FOREIGN_KEY);
      expect(screen.queryByTestId('backup-restore-key-input')).not.toBeInTheDocument();
      expect(screen.getByText(/backup restored successfully/i)).toBeInTheDocument();
    });

    it('rejects a malformed key client-side without calling the IPC', async () => {
      const user = userEvent.setup();
      const provideRestoreKey = vi.fn();
      buildElectronStub({
        restoreDatabaseBackup: vi.fn().mockResolvedValue({
          success: false,
          cancelled: false,
          needsKey: true,
          token: 'tok-2',
        }),
        provideRestoreKey,
      });

      renderWithToast(<CompanyBackupCard />);
      const input = await driveToKeyPrompt(user);

      // Too short for a passphrase and not a hex key: rejected
      // client-side before any IPC.
      await user.type(input, 'short');
      await user.click(screen.getByTestId('backup-restore-key-submit'));

      expect(provideRestoreKey).not.toHaveBeenCalled();
      expect(screen.getByTestId('backup-restore-key-error')).toHaveTextContent(
        /64 hexadecimal characters/i
      );

      // A non-hex input long enough to be a passphrase IS forwarded —
      // the main process decides whether the bundle carries a wrap.
      provideRestoreKey.mockResolvedValue({ success: true, cancelled: false });
      await user.clear(input);
      await user.type(input, 'una frase de recuperacion');
      await user.click(screen.getByTestId('backup-restore-key-submit'));
      expect(provideRestoreKey).toHaveBeenCalledWith('tok-2', 'una frase de recuperacion');
    });

    it('keeps the prompt open with the mismatch message when the key is wrong', async () => {
      const user = userEvent.setup();
      buildElectronStub({
        restoreDatabaseBackup: vi.fn().mockResolvedValue({
          success: false,
          cancelled: false,
          needsKey: true,
          token: 'tok-3',
        }),
        provideRestoreKey: vi.fn().mockResolvedValue({
          success: false,
          cancelled: false,
          needsKey: true,
          token: 'tok-3',
          error: 'That key does not open this backup.',
        }),
      });

      renderWithToast(<CompanyBackupCard />);
      const input = await driveToKeyPrompt(user);

      await user.type(input, FOREIGN_KEY);
      await user.click(screen.getByTestId('backup-restore-key-submit'));

      expect(screen.getByTestId('backup-restore-key-input')).toBeInTheDocument();
      expect(screen.getByTestId('backup-restore-key-error')).toHaveTextContent(
        /does not open this backup/i
      );
    });

    it('clears the waiting status banner and discards the staging when the key prompt is cancelled', async () => {
      const user = userEvent.setup();
      const cancelRestoreStaging = vi.fn().mockResolvedValue({ success: true });
      buildElectronStub({
        restoreDatabaseBackup: vi.fn().mockResolvedValue({
          success: false,
          cancelled: false,
          needsKey: true,
          token: 'tok-4',
        }),
        cancelRestoreStaging,
      });

      renderWithToast(<CompanyBackupCard />);
      await driveToKeyPrompt(user);
      expect(screen.getByText(/needs the source device's key/i)).toBeInTheDocument();

      await user.click(screen.getByRole('button', { name: /^cancel$/i }));

      // Prompt gone AND the banner no longer claims an in-flight
      // restore waiting for its key.
      expect(screen.queryByTestId('backup-restore-key-input')).not.toBeInTheDocument();
      expect(screen.queryByText(/needs the source device's key/i)).not.toBeInTheDocument();
      expect(screen.getByText(/restore was cancelled/i)).toBeInTheDocument();
      // The staged copy on the main side is discarded immediately.
      expect(cancelRestoreStaging).toHaveBeenCalledWith('tok-4');
    });

    it('reveals the backup key only after the warning confirmation', async () => {
      const user = userEvent.setup();
      const getBackupEncryptionKey = vi.fn().mockResolvedValue({
        success: true,
        key: FOREIGN_KEY,
      });
      buildElectronStub({ getBackupEncryptionKey });

      renderWithToast(<CompanyBackupCard />);

      await user.click(screen.getByTestId('backup-reveal-key'));
      expect(getBackupEncryptionKey).not.toHaveBeenCalled();
      expect(screen.getByText(/anyone holding this key/i)).toBeInTheDocument();

      const dialog = screen.getByRole('dialog');
      await user.click(within(dialog).getByRole('button', { name: /reveal key/i }));

      expect(getBackupEncryptionKey).toHaveBeenCalledTimes(1);
      expect(screen.getByTestId('backup-revealed-key')).toHaveTextContent(FOREIGN_KEY);
    });

    it('copies the revealed key through the legacy fallback when the async write is denied', async () => {
      const user = userEvent.setup();
      const { legacyCopied } = stubClipboard({ asyncApi: 'reject', legacyCopy: true });
      buildElectronStub({
        getBackupEncryptionKey: vi.fn().mockResolvedValue({ success: true, key: FOREIGN_KEY }),
      });

      try {
        renderWithToast(<CompanyBackupCard />);
        await user.click(screen.getByTestId('backup-reveal-key'));
        await user.click(
          within(screen.getByRole('dialog')).getByRole('button', { name: /reveal key/i })
        );
        await screen.findByTestId('backup-revealed-key');

        await user.click(screen.getByRole('button', { name: 'Copy key' }));

        expect(await screen.findByText('Backup key copied to the clipboard')).toBeInTheDocument();
        expect(legacyCopied).toEqual([FOREIGN_KEY]);
      } finally {
        restoreClipboard();
      }
    });
  });
});
