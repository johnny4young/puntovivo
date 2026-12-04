import { useEffect, useRef, useState, type ChangeEvent } from 'react';
import { useForm, useWatch } from 'react-hook-form';
import { useTranslation } from 'react-i18next';
import { ArrowLeft, FileUp, Fingerprint, KeyRound } from 'lucide-react';
import { vanillaClient } from '@/lib/trpc';
import { ensureApiBootstrap } from '@/lib/apiBootstrap';
import { translateServerError } from '@/lib/translateServerError';
import { localOwnerRecovery } from './nativeAuthTransport';
import {
  DEFAULT_PASSWORD_POLICY,
  extractServerPasswordPolicy,
  formatPasswordPolicyRequirements,
  getPasswordRequirementMessage,
  normalizePasswordPolicy,
  translatePasswordRequirement,
  type PasswordPolicy,
} from './passwordPolicy';

type RecoveryMode = 'checking' | 'local' | 'os_auth' | 'code';

interface RecoveryFormValues {
  email: string;
  recoveryCode: string;
  newPassword: string;
  confirmPassword: string;
}

interface PasswordRecoveryPanelProps {
  initialEmail: string;
  onBack: () => void;
  onRecovered: (email: string) => void;
}

function codeError(errorCode: string, passwordPolicy?: PasswordPolicy): Error {
  return Object.assign(new Error(errorCode), {
    data: {
      errorCode,
      ...(passwordPolicy ? { details: { policy: passwordPolicy } } : {}),
    },
  });
}

export function PasswordRecoveryPanel({
  initialEmail,
  onBack,
  onRecovered,
}: PasswordRecoveryPanelProps) {
  const { t, i18n } = useTranslation(['auth', 'recovery', 'common', 'errors']);
  const [mode, setMode] = useState<RecoveryMode>(() =>
    localOwnerRecovery() ? 'checking' : 'code'
  );
  const [osAuthAvailable, setOsAuthAvailable] = useState(false);
  const [activePolicy, setActivePolicy] = useState<PasswordPolicy>(DEFAULT_PASSWORD_POLICY);
  const [error, setError] = useState<unknown>(null);
  const [fileError, setFileError] = useState<string | null>(null);
  const [fileCodes, setFileCodes] = useState<string[]>([]);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const form = useForm<RecoveryFormValues>({
    defaultValues: { email: initialEmail, recoveryCode: '', newPassword: '', confirmPassword: '' },
  });
  const { errors, isSubmitting } = form.formState;
  const selectedCode = useWatch({ control: form.control, name: 'recoveryCode' });

  useEffect(() => {
    const bridge = localOwnerRecovery();
    if (!bridge) return;
    let cancelled = false;
    bridge.status().then(
      status => {
        if (cancelled) return;
        const canUseOsAuth =
          status.mode === 'os_auth' && typeof bridge.recoverWithOsAuth === 'function';
        setOsAuthAvailable(canUseOsAuth);
        if (canUseOsAuth) {
          setMode('os_auth');
        } else {
          setMode(status.available && status.mode !== 'os_auth' ? 'local' : 'code');
        }
        if (status.available && status.passwordPolicy) {
          setActivePolicy(normalizePasswordPolicy(status.passwordPolicy));
        }
      },
      () => !cancelled && setMode('code')
    );
    return () => {
      cancelled = true;
    };
  }, []);

  const handleLoadCodeFile = async (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (!file) return;
    setFileError(null);
    try {
      const { extractRecoveryCodesFromText, RECOVERY_CODE_FILE_MAX_BYTES } =
        await import('@puntovivo/shared/account-recovery');
      if (file.size > RECOVERY_CODE_FILE_MAX_BYTES) {
        setFileCodes([]);
        setFileError(t('recovery:file.tooLarge'));
        return;
      }
      const content = await file.text();
      const extracted = extractRecoveryCodesFromText(content);
      if (extracted.length === 0) {
        setFileCodes([]);
        setFileError(t('recovery:file.noCodes'));
        return;
      }
      setFileCodes(extracted);
      form.setValue('recoveryCode', extracted[0]!, { shouldValidate: true, shouldDirty: true });
    } catch {
      setFileCodes([]);
      setFileError(t('recovery:file.readError'));
    }
  };

  const onSubmit = form.handleSubmit(async values => {
    setError(null);
    try {
      if (mode === 'local') {
        const result = await localOwnerRecovery()!.recover({
          email: values.email,
          newPassword: values.newPassword,
        });
        if (!result.ok) throw codeError(result.errorCode, result.passwordPolicy);
      } else if (mode === 'os_auth') {
        const recoverWithOsAuth = localOwnerRecovery()?.recoverWithOsAuth;
        if (!recoverWithOsAuth) throw codeError('AUTH_OS_AUTH_UNAVAILABLE');
        const result = await recoverWithOsAuth({
          email: values.email,
          newPassword: values.newPassword,
        });
        if (!result.ok) throw codeError(result.errorCode, result.passwordPolicy);
      } else {
        await ensureApiBootstrap();
        await vanillaClient.auth.recoverWithCode.mutate({
          email: values.email,
          recoveryCode: values.recoveryCode,
          newPassword: values.newPassword,
        });
      }
      onRecovered(values.email.trim());
    } catch (caught) {
      const serverPolicy = extractServerPasswordPolicy(caught);
      if (serverPolicy) {
        setActivePolicy(serverPolicy);
      }
      setError(caught);
    }
  });

  if (mode === 'checking') {
    return (
      <p role="status" className="mt-8 text-sm text-fg2">
        {t('passwordRecovery.checking')}
      </p>
    );
  }

  const description =
    mode === 'local'
      ? t('passwordRecovery.localDescription')
      : mode === 'os_auth'
        ? t('recovery:osAuth.panelDescription')
        : t('passwordRecovery.codeDescription');

  return (
    <form className="mt-6 space-y-5" onSubmit={onSubmit} noValidate>
      <p className="text-sm leading-6 text-fg2">{description}</p>

      {error !== null && (
        <div
          role="alert"
          className="rounded-[11px] border border-danger-500/20 bg-danger-50 px-4 py-3 text-sm text-danger-700"
        >
          {translateServerError(error, t, t('passwordRecovery.error'))}
        </div>
      )}

      <div className="space-y-2">
        <label htmlFor="recovery-email" className="label">
          {t('login.emailLabel')}
        </label>
        <input
          id="recovery-email"
          type="email"
          autoComplete="email"
          className="input"
          {...form.register('email', { required: t('login.emailRequired') })}
        />
        {errors.email && <p className="text-sm text-danger-600">{errors.email.message}</p>}
      </div>

      {mode === 'code' && (
        <div className="space-y-2">
          <div className="flex items-center justify-between gap-2">
            <label htmlFor="recovery-code" className="label">
              {t('passwordRecovery.codeLabel')}
            </label>
            <button
              type="button"
              className="inline-flex items-center gap-1.5 text-xs font-medium text-primary-700 hover:underline"
              onClick={() => fileInputRef.current?.click()}
            >
              <FileUp className="h-3.5 w-3.5" />
              {t('recovery:file.loadFile')}
            </button>
            <input
              ref={fileInputRef}
              type="file"
              accept=".txt,text/plain"
              className="sr-only"
              data-testid="recovery-code-file-input"
              aria-label={t('recovery:file.loadFile')}
              onChange={event => void handleLoadCodeFile(event)}
            />
          </div>
          <input
            id="recovery-code"
            autoComplete="one-time-code"
            autoCapitalize="characters"
            spellCheck={false}
            className="input font-mono tracking-wider"
            placeholder={t('passwordRecovery.codePlaceholder')}
            {...form.register('recoveryCode', { required: t('passwordRecovery.codeRequired') })}
          />
          {fileError && (
            <p role="alert" className="text-xs text-danger-600">
              {fileError}
            </p>
          )}
          {fileCodes.length > 0 && (
            <div className="space-y-1.5 rounded-lg border border-line bg-surface2 p-2.5">
              <p className="text-xs text-fg2">
                {t('recovery:file.loaded', { count: fileCodes.length })}
              </p>
              {fileCodes.length > 1 && (
                <div className="flex flex-wrap gap-1.5">
                  {fileCodes.map((code, index) => {
                    const active = selectedCode.trim().toUpperCase() === code;
                    return (
                      <button
                        key={code}
                        type="button"
                        data-testid={`recovery-file-code-${index}`}
                        onClick={() =>
                          form.setValue('recoveryCode', code, {
                            shouldValidate: true,
                            shouldDirty: true,
                          })
                        }
                        className={`rounded-md border px-2 py-1 text-xs font-medium transition ${
                          active
                            ? 'border-primary-600 bg-primary-50 text-primary-700'
                            : 'border-line bg-surface text-fg2 hover:bg-surface2'
                        }`}
                      >
                        #{index + 1}
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          )}
          {errors.recoveryCode && (
            <p className="text-sm text-danger-600">{errors.recoveryCode.message}</p>
          )}
        </div>
      )}

      <div className="space-y-2">
        <label htmlFor="recovery-new-password" className="label">
          {t('changePassword.newPassword')}
        </label>
        <input
          id="recovery-new-password"
          type="password"
          autoComplete="new-password"
          className="input"
          {...form.register('newPassword', {
            required: t('changePassword.newRequired'),
            validate: value =>
              getPasswordRequirementMessage(
                value,
                (key, params) => translatePasswordRequirement(t, key, params),
                activePolicy
              ) ?? true,
          })}
        />
        <p className="text-xs text-fg2">
          {formatPasswordPolicyRequirements(activePolicy, t, i18n.language)}
        </p>
        {errors.newPassword && (
          <p className="text-sm text-danger-600">{errors.newPassword.message}</p>
        )}
      </div>

      <div className="space-y-2">
        <label htmlFor="recovery-confirm-password" className="label">
          {t('changePassword.confirmPassword')}
        </label>
        <input
          id="recovery-confirm-password"
          type="password"
          autoComplete="new-password"
          className="input"
          {...form.register('confirmPassword', {
            required: t('changePassword.confirmRequired'),
            validate: value =>
              value === form.getValues('newPassword') || t('changePassword.passwordMismatch'),
          })}
        />
        {errors.confirmPassword && (
          <p className="text-sm text-danger-600">{errors.confirmPassword.message}</p>
        )}
      </div>

      <button
        type="submit"
        disabled={isSubmitting}
        className="btn-primary h-12 w-full justify-center"
        data-testid={mode === 'os_auth' ? 'recovery-os-auth-submit' : 'recovery-submit'}
      >
        {mode === 'os_auth' ? (
          <Fingerprint className="h-4 w-4" aria-hidden="true" />
        ) : (
          <KeyRound className="h-4 w-4" aria-hidden="true" />
        )}
        {isSubmitting
          ? t('passwordRecovery.submitting')
          : mode === 'os_auth'
            ? t('recovery:osAuth.panelSubmit')
            : t('passwordRecovery.submit')}
      </button>

      {osAuthAvailable && mode === 'os_auth' && (
        <button
          type="button"
          className="btn-secondary w-full justify-center"
          disabled={isSubmitting}
          data-testid="recovery-switch-to-code"
          onClick={() => {
            setError(null);
            setMode('code');
          }}
        >
          {t('recovery:osAuth.useCodeInstead')}
        </button>
      )}

      {osAuthAvailable && mode === 'code' && (
        <button
          type="button"
          className="btn-secondary w-full justify-center"
          disabled={isSubmitting}
          data-testid="recovery-switch-to-os-auth"
          onClick={() => {
            setError(null);
            setMode('os_auth');
          }}
        >
          <Fingerprint className="h-4 w-4" aria-hidden="true" />
          {t('recovery:osAuth.useOsAuthInstead')}
        </button>
      )}

      {mode === 'code' && <p className="text-sm text-fg2">{t('passwordRecovery.noCode')}</p>}

      <button
        type="button"
        onClick={onBack}
        className="btn-ghost w-full justify-center"
        disabled={isSubmitting}
      >
        <ArrowLeft className="h-4 w-4" />
        {t('passwordRecovery.back')}
      </button>
    </form>
  );
}
