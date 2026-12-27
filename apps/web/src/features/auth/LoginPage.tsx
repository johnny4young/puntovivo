import { lazy, Suspense, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { vanillaClient } from '@/lib/trpc';
import { ensureApiBootstrap } from '@/lib/apiBootstrap';
import { useForm } from 'react-hook-form';
import { useTranslation } from 'react-i18next';
import { CheckCircle2, Eye, EyeOff, LogIn, ScanLine, ShieldCheck, Warehouse } from 'lucide-react';
import { useAuth } from './AuthProvider';
import { LanguageSelector } from '@/components/form-controls/LanguageSelector';
import { useRevalidateOnLanguageChange } from '@/hooks/useRevalidateOnLanguageChange';
import { BrandMark } from '@/components/brand/BrandMark';
import { translateServerError } from '@/lib/translateServerError';
import type { LoginCredentials } from '@/types';
import { isDeviceIdentityChanged, isDeviceSiteRefused } from './authBootstrapFailure';

const PasswordRecoveryPanel = lazy(() =>
  import('./PasswordRecoveryPanel').then(module => ({ default: module.PasswordRecoveryPanel }))
);

const InstallationSetupPage = lazy(() =>
  import('./InstallationSetupPage').then(module => ({ default: module.InstallationSetupPage }))
);

export function LoginPage() {
  const [currentYear] = useState(() => new Date().getFullYear());
  const [showExistingSignIn, setShowExistingSignIn] = useState(false);
  const setup = useQuery({
    queryKey: ['installation-setup-status'],
    queryFn: async () => {
      // Concurrent pre-auth reads can replace a missing companion differently.
      // Share the initial safe response before starting another cookie-bearing read.
      await ensureApiBootstrap();
      return vanillaClient.auth.setupStatus.query();
    },
    retry: false,
    gcTime: 0,
    staleTime: 0,
    refetchOnWindowFocus: false,
  });
  const { login, isLoading, error } = useAuth();
  const { t } = useTranslation(['auth', 'errors']);
  const errorMessage = isDeviceIdentityChanged(error)
    ? t('login.previousOperatorActive')
    : error
      ? translateServerError(error, t, t('errors:server.unknown'))
      : null;
  const [showPassword, setShowPassword] = useState(false);
  const [recovering, setRecovering] = useState(false);
  const [passwordUpdated, setPasswordUpdated] = useState(false);
  const [needsPairingCode, setNeedsPairingCode] = useState(false);
  const {
    register,
    handleSubmit,
    trigger,
    getValues,
    setValue,
    formState: { errors },
  } = useForm<LoginCredentials>({ mode: 'onChange' });

  useRevalidateOnLanguageChange(errors, trigger);

  const onSubmit = async (data: LoginCredentials) => {
    setPasswordUpdated(false);
    try {
      const { pairingCode, ...credentials } = data;
      const code = pairingCode?.trim();
      await login(code ? { ...credentials, pairingCode: code } : credentials);
    } catch (loginError) {
      // AuthProvider reports the error; a refused terminal also needs its code.
      if (isDeviceSiteRefused(loginError)) setNeedsPairingCode(true);
    }
  };

  if (setup.data?.required && !showExistingSignIn) {
    return (
      <Suspense
        fallback={
          <p role="status" className="p-8 text-fg2">
            {t('setup.loading')}
          </p>
        }
      >
        <InstallationSetupPage
          countries={setup.data.countries}
          onSignIn={() => {
            setShowExistingSignIn(true);
            void setup.refetch();
          }}
        />
      </Suspense>
    );
  }

  return (
    <div className="relative min-h-screen overflow-hidden px-4 py-6 sm:px-6 lg:px-8">
      <div className="mx-auto grid min-h-[calc(100vh-3rem)] max-w-7xl gap-6 lg:grid-cols-[minmax(0,1.15fr)_minmax(24rem,30rem)]">
        <section className="hero-surface hidden min-h-[38rem] p-8 lg:flex lg:flex-col lg:justify-between xl:p-12">
          <div className="relative z-10 max-w-xl">
            <p className="page-kicker">{t('login.kicker')}</p>
            <h1 className="mt-4 max-w-lg font-display text-6xl leading-[0.92] text-balance text-secondary-950">
              {t('login.headline')}
            </h1>
            <p className="mt-6 max-w-md text-base leading-7 text-fg2">{t('login.description')}</p>
          </div>

          <div className="relative z-10 grid gap-4 xl:grid-cols-3">
            <div className="metric-tile">
              <ScanLine className="h-5 w-5 text-primary-600" />
              <p className="mt-6 text-xs font-semibold uppercase tracking-[0.24em] text-fg2">
                {t('login.checkoutTile.label')}
              </p>
              <p className="mt-2 text-lg font-semibold text-secondary-950">
                {t('login.checkoutTile.description')}
              </p>
            </div>
            <div className="metric-tile">
              <Warehouse className="h-5 w-5 text-warning-700" />
              <p className="mt-6 text-xs font-semibold uppercase tracking-[0.24em] text-fg2">
                {t('login.inventoryTile.label')}
              </p>
              <p className="mt-2 text-lg font-semibold text-secondary-950">
                {t('login.inventoryTile.description')}
              </p>
            </div>
            <div className="metric-tile">
              <ShieldCheck className="h-5 w-5 text-success-700" />
              <p className="mt-6 text-xs font-semibold uppercase tracking-[0.24em] text-fg2">
                {t('login.controlTile.label')}
              </p>
              <p className="mt-2 text-lg font-semibold text-secondary-950">
                {t('login.controlTile.description')}
              </p>
            </div>
          </div>
        </section>

        <section className="shell-panel flex min-h-[38rem] flex-col justify-between px-6 py-8 sm:px-8 lg:min-h-full lg:px-10">
          <div>
            <div className="mb-6 flex justify-end">
              <LanguageSelector />
            </div>
            <div className="flex items-center gap-3">
              <BrandMark
                className="h-12 w-12 shrink-0 drop-shadow-[0_18px_40px_color-mix(in_oklch,var(--primary)_30%,transparent)]"
                label="Puntovivo"
              />
              <div>
                <p className="page-kicker text-[0.62rem] tracking-[0.24em]">Puntovivo</p>
                <h2 className="font-display text-3xl text-secondary-950">
                  {t(recovering ? 'passwordRecovery.title' : 'login.signInHeadline')}
                </h2>
              </div>
            </div>

            {recovering ? (
              <Suspense
                fallback={
                  <p role="status" className="mt-8 text-sm text-fg2">
                    {t('passwordRecovery.checking')}
                  </p>
                }
              >
                <PasswordRecoveryPanel
                  initialEmail={getValues('email') ?? ''}
                  onBack={() => setRecovering(false)}
                  onRecovered={email => {
                    setValue('email', email);
                    setValue('password', '');
                    setPasswordUpdated(true);
                    setRecovering(false);
                  }}
                />
              </Suspense>
            ) : (
              <>
                <p className="mt-6 max-w-sm text-sm leading-6 text-fg2">
                  {t('login.signInDescription')}
                </p>

                <form className="mt-8 space-y-5" onSubmit={handleSubmit(onSubmit)}>
                  {passwordUpdated ? (
                    <div
                      role="status"
                      className="flex items-start gap-2 rounded-[11px] border border-success-500/20 bg-success-50 px-4 py-3 text-sm text-success-700"
                    >
                      <CheckCircle2 className="mt-0.5 h-4 w-4 shrink-0" />
                      {t('login.passwordUpdated')}
                    </div>
                  ) : (
                    errorMessage && (
                      <div
                        role="alert"
                        className="rounded-[11px] border border-danger-500/20 bg-danger-50 px-4 py-3 text-sm text-danger-700"
                      >
                        {errorMessage}
                      </div>
                    )
                  )}

                  <div className="space-y-2">
                    <label htmlFor="email" className="label">
                      {t('login.emailLabel')}
                    </label>
                    <input
                      id="email"
                      type="email"
                      autoComplete="email"
                      className="input"
                      placeholder={t('login.emailPlaceholder')}
                      {...register('email', {
                        required: t('login.emailRequired'),
                        pattern: {
                          value: /^[A-Z0-9._%+-]+@[A-Z0-9.-]+(\.[A-Z]{2,})?$/i,
                          message: t('login.emailInvalid'),
                        },
                      })}
                    />
                    {errors.email && (
                      <p role="alert" className="text-sm text-danger-600">
                        {errors.email.message}
                      </p>
                    )}
                  </div>

                  <div className="space-y-2">
                    <div className="flex items-center justify-between gap-3">
                      <label htmlFor="password" className="label">
                        {t('login.passwordLabel')}
                      </label>
                      <button
                        type="button"
                        className="text-sm font-medium text-primary-700 hover:underline"
                        onClick={() => {
                          setPasswordUpdated(false);
                          setRecovering(true);
                        }}
                      >
                        {t('login.forgotPassword')}
                      </button>
                    </div>
                    <div className="relative">
                      <input
                        id="password"
                        type={showPassword ? 'text' : 'password'}
                        autoComplete="current-password"
                        className="input pr-11"
                        placeholder="••••••••"
                        {...register('password', {
                          required: t('login.passwordRequired'),
                        })}
                      />
                      <button
                        type="button"
                        className="btn-ghost btn-icon absolute right-1.5 top-1/2 h-8 w-8 -translate-y-1/2"
                        onClick={() => setShowPassword(current => !current)}
                        aria-label={
                          showPassword ? t('login.hidePassword') : t('login.showPassword')
                        }
                      >
                        {showPassword ? (
                          <EyeOff className="h-4 w-4" />
                        ) : (
                          <Eye className="h-4 w-4" />
                        )}
                      </button>
                    </div>
                    {errors.password && (
                      <p role="alert" className="text-sm text-danger-600">
                        {errors.password.message}
                      </p>
                    )}
                  </div>

                  {needsPairingCode && (
                    <div className="space-y-2">
                      <label htmlFor="pairing-code" className="label">
                        {t('login.pairingCodeLabel')}
                      </label>
                      <input
                        id="pairing-code"
                        type="text"
                        autoComplete="one-time-code"
                        autoCapitalize="characters"
                        spellCheck={false}
                        maxLength={32}
                        className="input font-mono"
                        {...register('pairingCode')}
                      />
                    </div>
                  )}

                  <button
                    type="submit"
                    disabled={isLoading}
                    className="btn-primary h-12 w-full justify-center"
                  >
                    {isLoading ? (
                      <>
                        <span className="h-4 w-4 animate-spin rounded-full border-2 border-white/30 border-t-white" />
                        {t('login.signingIn')}
                      </>
                    ) : (
                      <>
                        <LogIn className="h-4 w-4" />
                        {t('login.enterWorkspace')}
                      </>
                    )}
                  </button>
                </form>
              </>
            )}
          </div>

          <div className="mt-8 flex items-center justify-between gap-4 border-t border-line/70 pt-5 text-xs text-fg2">
            <span>{t('login.footer')}</span>
            <span>Puntovivo © {currentYear}</span>
          </div>
        </section>
      </div>
    </div>
  );
}
