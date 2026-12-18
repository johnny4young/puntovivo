import { lazy, Suspense } from 'react';
import { useTranslation } from 'react-i18next';

import { PageLoadingState } from '@/components/feedback/LoadingState';
import { QueryErrorState } from '@/components/feedback/QueryErrorState';
import { DeepLinkFocusTarget } from '@/components/experience/DeepLinkFocusTarget';
import { useIsModuleActive } from '@/features/modules';
import { translateServerError } from '@/lib/translateServerError';
import type { Company } from '@/types';
import { CompanyAISettingsCard } from './CompanyAISettingsCard';
import { CompanyAutoUpdateCard } from './CompanyAutoUpdateCard';
import { CompanyClFiscalCard } from './CompanyClFiscalCard';
import { CompanyCoNumberingCard } from './CompanyCoNumberingCard';
import { CompanyLocaleSettingsCard } from './CompanyLocaleSettingsCard';
import { CompanyModulesCard } from './CompanyModulesCard';
import { CompanyRegisterZonesCard } from './CompanyRegisterZonesCard';
import { CompanyMxFiscalCard } from './CompanyMxFiscalCard';
import { CompanyPaymentsCard } from './CompanyPaymentsCard';
import { CompanyPricingSettingsCard } from './CompanyPricingSettingsCard';
import { CompanyProfileSettings, type CompanyFormValues } from './CompanyProfileSettings';
import { CompanyPrintSettingsCard } from './CompanyPrintSettingsCard';
import { CompanyRestaurantSettingsCard } from './CompanyRestaurantSettingsCard';
import {
  COMPANY_TAB_TRANSLATION_KEYS,
  type CompanyFocusTarget,
  type CompanyTabKey,
} from './companySetupModel';
import { CompanySyncCard } from './CompanySyncCard';
import { CompanyTelemetryCard } from './CompanyTelemetryCard';
import { CompanyDataRetentionCard } from './CompanyDataRetentionCard';
import { CompanyThemeSettingsCard } from './CompanyThemeSettingsCard';
import { CompanyTransferDestinationsCard } from './CompanyTransferDestinationsCard';
import { CompanyTraySettingsCard } from './CompanyTraySettingsCard';

// backup and recovery modals are needed only on the data tab.
// Keep that security-heavy surface out of the initial Company route chunk.
// Discount and loyalty policy editors are needed only on the general tab.
const CompanyDiscountSettingsCard = lazy(() =>
  import('./CompanyDiscountSettingsCard').then(module => ({
    default: module.CompanyDiscountSettingsCard,
  }))
);
const CompanyLoyaltySettingsCard = lazy(() =>
  import('./CompanyLoyaltySettingsCard').then(module => ({
    default: module.CompanyLoyaltySettingsCard,
  }))
);
const CompanyBackupCard = lazy(() =>
  import('./CompanyBackupCard').then(module => ({ default: module.CompanyBackupCard }))
);
const CompanyCoFiscalCard = lazy(() =>
  import('./CompanyCoFiscalCard').then(module => ({ default: module.CompanyCoFiscalCard }))
);
const CompanyCoUvtCard = lazy(() =>
  import('./CompanyCoUvtCard').then(module => ({ default: module.CompanyCoUvtCard }))
);

// checkout policy controls are needed only on the Controls tab.
// Keep the editor and critical-mutation rail out of the initial Company chunk.
const CompanyLossPreventionCard = lazy(() =>
  import('./CompanyLossPreventionCard').then(module => ({
    default: module.CompanyLossPreventionCard,
  }))
);
const CompanyPasswordPolicyCard = lazy(() =>
  import('./CompanyPasswordPolicyCard').then(module => ({
    default: module.CompanyPasswordPolicyCard,
  }))
);
const CompanyAccountRecoveryCard = lazy(() =>
  import('./CompanyAccountRecoveryCard').then(module => ({
    default: module.CompanyAccountRecoveryCard,
  }))
);

// The guided landing is the default admin view, but its visual projection and
// icon set do not need to inflate the Company route shell. Load it immediately
// behind a stable setup fallback while keeping Advanced settings navigable.
const CompanyReadinessCard = lazy(() =>
  import('./CompanyReadinessCard').then(module => ({
    default: module.CompanyReadinessCard,
  }))
);
const VerticalReadinessCard = lazy(() =>
  import('./VerticalReadinessCard').then(module => ({
    default: module.VerticalReadinessCard,
  }))
);

/** Pulse placeholder for a lazy settings card; announced by the card title. */
function CardSkeleton({
  heightClass,
  label,
  tone = 'flat',
}: {
  heightClass: string;
  label: string;
  tone?: 'flat' | 'raised';
}): React.ReactElement {
  return (
    <div
      className={`${heightClass} animate-pulse rounded-2xl border border-line ${
        tone === 'raised' ? 'bg-surface-2' : 'bg-surface'
      }`}
      role="status"
      aria-label={label}
    />
  );
}

interface CompanySettingsPanelsProps {
  activeTab: CompanyTabKey;
  focusTarget: CompanyFocusTarget | null;
  company: Company | null;
  isSaving: boolean;
  saveError: string | null;
  tenantCountryCode: string | null;
  isLocaleLoading: boolean;
  localeError: unknown;
  onLocaleRetry: () => void;
  onSubmit: (values: CompanyFormValues) => Promise<void>;
}

/** Admin-only company setup panel rendering. */
export function CompanySettingsPanels({
  activeTab,
  focusTarget,
  company,
  isSaving,
  saveError,
  tenantCountryCode,
  isLocaleLoading,
  localeError,
  onLocaleRetry,
  onSubmit,
}: CompanySettingsPanelsProps): React.ReactElement {
  const { t } = useTranslation(['settings', 'fiscal', 'recovery']);
  // Deep links carry `?tab=restaurant` regardless of the tenant's
  // modules; the navigation hides the entry, this keeps the panel itself
  // from rendering (and from calling a now-guarded router).
  const isDineInActive = useIsModuleActive('dine-in');

  return (
    <section
      role="region"
      aria-label={t(COMPANY_TAB_TRANSLATION_KEYS[activeTab])}
      data-testid={`company-tabpanel-${activeTab}`}
    >
      {activeTab === 'readiness' && (
        <div className="space-y-6">
          <Suspense
            fallback={
              <PageLoadingState
                title={t('company.setupNavigation.guideTitle')}
                description={t('company.setupNavigation.guideDescription')}
              />
            }
          >
            <CompanyReadinessCard />
            <VerticalReadinessCard />
          </Suspense>
        </div>
      )}

      {activeTab === 'general' && (
        <div className="space-y-6">
          <CompanyProfileSettings
            key={company?.id ?? 'new-company'}
            company={company}
            canEdit
            isSaving={isSaving}
            error={saveError}
            includeCashClose
            onSubmit={onSubmit}
          />
          <CompanyPricingSettingsCard />
          <Suspense
            fallback={<CardSkeleton heightClass="h-48" label={t('company.discount.title')} />}
          >
            <CompanyDiscountSettingsCard />
          </Suspense>
          <Suspense
            fallback={<CardSkeleton heightClass="h-48" label={t('company.loyalty.title')} />}
          >
            <CompanyLoyaltySettingsCard />
          </Suspense>
        </div>
      )}

      {activeTab === 'locale' && (
        <div className="space-y-6">
          <CompanyLocaleSettingsCard />
        </div>
      )}

      {activeTab === 'controls' && (
        <div className="space-y-6">
          <Suspense
            fallback={
              <CardSkeleton heightClass="h-64" label={t('company.passwordPolicy.loading')} />
            }
          >
            <CompanyPasswordPolicyCard />
          </Suspense>
          <Suspense
            fallback={<CardSkeleton heightClass="h-48" label={t('recovery:card.loading')} />}
          >
            <CompanyAccountRecoveryCard />
          </Suspense>
          <Suspense
            fallback={
              <CardSkeleton
                heightClass="h-72"
                tone="raised"
                label={t('company.lossPrevention.loading')}
              />
            }
          >
            <CompanyLossPreventionCard />
          </Suspense>
        </div>
      )}

      {activeTab === 'data' && (
        <div className="space-y-6">
          <CompanySyncCard />
          <CompanyDataRetentionCard />
          <Suspense
            fallback={
              <CardSkeleton heightClass="h-56" tone="raised" label={t('company.backup.title')} />
            }
          >
            <CompanyBackupCard focusRestore={focusTarget === 'backup-restore'} />
          </Suspense>
          <DeepLinkFocusTarget
            active={focusTarget === 'telemetry'}
            id="telemetry"
            label={t('company.telemetry.title')}
            testId="company-telemetry-target"
          >
            <CompanyTelemetryCard />
          </DeepLinkFocusTarget>
        </div>
      )}

      {activeTab === 'device' && (
        <div className="grid gap-6 xl:grid-cols-2">
          <CompanyThemeSettingsCard />
          <CompanyTraySettingsCard />
          <CompanyPrintSettingsCard />
          <DeepLinkFocusTarget
            active={focusTarget === 'app-updates'}
            id="app-updates"
            label={t('company.updater.title')}
            testId="company-app-updates-target"
          >
            <CompanyAutoUpdateCard />
          </DeepLinkFocusTarget>
        </div>
      )}

      {activeTab === 'ai' && (
        <div className="space-y-6">
          <CompanyAISettingsCard />
        </div>
      )}

      {activeTab === 'modules' && (
        <div className="space-y-6">
          <CompanyModulesCard />
          <CompanyRegisterZonesCard />
        </div>
      )}

      {activeTab === 'payments' && (
        <div className="space-y-6">
          <CompanyTransferDestinationsCard />
          <CompanyPaymentsCard />
        </div>
      )}

      {activeTab === 'restaurant' && isDineInActive && (
        <div className="space-y-6">
          <CompanyRestaurantSettingsCard />
        </div>
      )}

      {activeTab === 'fiscal' && (
        <div className="space-y-6">
          {isLocaleLoading && (
            <PageLoadingState
              title={t('fiscal:settings.tabTitle')}
              description={t('fiscal:settings.tabDescription')}
            />
          )}
          {localeError !== null && localeError !== undefined && (
            <QueryErrorState
              title={t('fiscal:settings.tabTitle')}
              message={translateServerError(localeError, t, t('errors:server.unknown'))}
              onRetry={onLocaleRetry}
            />
          )}
          {!isLocaleLoading && (localeError === null || localeError === undefined) && (
            <>
              {/*
                 +  — dispatch por país. Cada card se monta
                solamente para su país; no existe fallback con forma Colombia.
              */}
              {tenantCountryCode === 'MX' && <CompanyMxFiscalCard />}
              {tenantCountryCode === 'CL' && <CompanyClFiscalCard />}
              {tenantCountryCode === 'CO' && (
                <Suspense
                  fallback={
                    <CardSkeleton
                      heightClass="h-56"
                      tone="raised"
                      label={t('fiscal:settings.co.title')}
                    />
                  }
                >
                  <CompanyCoFiscalCard />
                </Suspense>
              )}
              {tenantCountryCode === 'CO' && <CompanyCoNumberingCard />}
              {tenantCountryCode === 'CO' && (
                <Suspense
                  fallback={
                    <CardSkeleton
                      heightClass="h-40"
                      tone="raised"
                      label={t('fiscal:uvt.title')}
                    />
                  }
                >
                  <CompanyCoUvtCard />
                </Suspense>
              )}
              {tenantCountryCode !== null && !['MX', 'CL', 'CO'].includes(tenantCountryCode) && (
                <div className="card space-y-2 p-6">
                  {/* explicit unsupported-country state. */}
                  <h2 className="text-lg font-semibold text-secondary-950">
                    {t('fiscal:settings.unsupported.title')}
                  </h2>
                  <p className="text-sm text-secondary-600">
                    {t('fiscal:settings.unsupported.description', {
                      country: tenantCountryCode,
                    })}
                  </p>
                </div>
              )}
            </>
          )}
        </div>
      )}
    </section>
  );
}
