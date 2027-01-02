import { lazy, Suspense, useState } from 'react';
import { useTranslation } from 'react-i18next';

import { trpc } from '@/lib/trpc';
import { cn } from '@/lib/utils';
import { CustomerBalanceImportWorkflow } from './CustomerBalanceImportWorkflow';
import { ImportModePanel } from './ImportModePanel';
import { PartyImportWorkflow } from './PartyImportWorkflow';
import { ProductImportWorkflow } from './ProductImportWorkflow';
import type { ImportEntity } from './partyImportMapping';
import type { LaunchImportDataMode } from './types';

const OpeningCashImportWorkflow = lazy(() =>
  import('./OpeningCashImportWorkflow').then(module => ({
    default: module.OpeningCashImportWorkflow,
  }))
);
const FiscalProfileImportWorkflow = lazy(() =>
  import('./FiscalProfileImportWorkflow').then(module => ({
    default: module.FiscalProfileImportWorkflow,
  }))
);
const SavedImportFormatsPanel = lazy(() =>
  import('./SavedImportFormatsPanel').then(module => ({ default: module.SavedImportFormatsPanel }))
);

const IMPORT_ENTITIES: ImportEntity[] = [
  'products',
  'customers',
  'providers',
  'customerBalances',
  'openingCash',
  'fiscalProfiles',
];

type DataImportTab = 'import' | 'formats';

export function DataImportPage() {
  const { t } = useTranslation(['dataImport', 'dataImportFormats']);
  const [activeTab, setActiveTab] = useState<DataImportTab>('import');
  const [entity, setEntity] = useState<ImportEntity>('products');
  const [dataMode, setDataMode] = useState<LaunchImportDataMode | null>(null);
  const [isWorkflowBusy, setIsWorkflowBusy] = useState(false);

  const savedFormatsQuery = trpc.launchMigration.listProductImportFormats.useQuery();
  const savedFormatsCount = savedFormatsQuery.data?.items.length ?? 0;

  return (
    <div className="space-y-6" data-testid="data-import-page">
      <header>
        <p className="text-xs font-semibold uppercase tracking-[0.16em] text-primary-700">
          {t('dataImport:kicker')}
        </p>
        <h1 data-shell-title className="mt-1 text-2xl font-bold text-secondary-900">
          {t('dataImport:title')}
        </h1>
        <p className="mt-2 max-w-3xl text-sm text-secondary-600">{t('dataImport:description')}</p>
      </header>

      <div
        role="tablist"
        aria-label={t('dataImportFormats:tabs.ariaLabel')}
        className="inline-flex rounded-xl border border-line bg-surface-2 p-1"
      >
        <button
          id="data-import-tab-import"
          type="button"
          role="tab"
          aria-selected={activeTab === 'import'}
          aria-controls="data-import-panel-import"
          data-testid="data-import-tab-import"
          disabled={isWorkflowBusy}
          onClick={() => {
            if (!isWorkflowBusy) setActiveTab('import');
          }}
          className={cn(
            'rounded-lg px-4 py-2 text-sm font-semibold transition-colors disabled:cursor-not-allowed disabled:opacity-60',
            activeTab === 'import'
              ? 'bg-surface text-secondary-900 shadow-sm ring-1 ring-line'
              : 'text-secondary-600 hover:text-secondary-900'
          )}
        >
          {t('dataImportFormats:tabs.import')}
        </button>
        <button
          id="data-import-tab-formats"
          type="button"
          role="tab"
          aria-selected={activeTab === 'formats'}
          aria-controls="data-import-panel-formats"
          data-testid="data-import-tab-formats"
          disabled={isWorkflowBusy}
          onClick={() => {
            if (!isWorkflowBusy) setActiveTab('formats');
          }}
          className={cn(
            'inline-flex items-center gap-2 rounded-lg px-4 py-2 text-sm font-semibold transition-colors disabled:cursor-not-allowed disabled:opacity-60',
            activeTab === 'formats'
              ? 'bg-surface text-secondary-900 shadow-sm ring-1 ring-line'
              : 'text-secondary-600 hover:text-secondary-900'
          )}
        >
          <span>{t('dataImportFormats:tabs.savedFormats')}</span>
          {savedFormatsCount > 0 ? (
            <span className="inline-flex min-w-5 items-center justify-center rounded-full bg-primary-100 px-1.5 py-0.5 text-xs font-semibold text-primary-800">
              {savedFormatsCount}
            </span>
          ) : null}
        </button>
      </div>

      <div
        id="data-import-panel-import"
        role="tabpanel"
        aria-labelledby="data-import-tab-import"
        hidden={activeTab !== 'import'}
        className="space-y-6"
      >
        <ImportModePanel
          disabled={isWorkflowBusy}
          onSelect={mode => {
            if (!isWorkflowBusy) setDataMode(mode);
          }}
          selected={dataMode}
        />

        <section className="card p-2" aria-labelledby="data-import-entity-title">
          <h2 id="data-import-entity-title" className="sr-only">
            {t('dataImport:entitySelector.label')}
          </h2>
          <div
            className="grid gap-2 sm:grid-cols-2 lg:grid-cols-3"
            role="group"
            aria-label={t('dataImport:entitySelector.label')}
          >
            {IMPORT_ENTITIES.map(item => (
              <button
                key={item}
                type="button"
                className={cn(
                  'rounded-lg px-4 py-3 text-left transition-colors disabled:cursor-not-allowed disabled:opacity-60',
                  entity === item
                    ? 'bg-primary-50 text-primary-900 ring-1 ring-primary-200'
                    : 'text-secondary-700 hover:bg-secondary-50'
                )}
                aria-pressed={entity === item}
                disabled={isWorkflowBusy || dataMode === null}
                onClick={() => {
                  if (!isWorkflowBusy) setEntity(item);
                }}
              >
                <span className="block text-sm font-semibold">
                  {t(`dataImport:entities.${item}.label`)}
                </span>
                <span className="mt-1 block text-xs text-secondary-500">
                  {t(`dataImport:entities.${item}.description`)}
                </span>
              </button>
            ))}
          </div>
        </section>

        {dataMode ? (
          entity === 'products' ? (
            <ProductImportWorkflow
              key={`${dataMode}:${entity}`}
              dataMode={dataMode}
              onBusyChange={setIsWorkflowBusy}
            />
          ) : entity === 'customerBalances' ? (
            <CustomerBalanceImportWorkflow
              key={`${dataMode}:${entity}`}
              dataMode={dataMode}
              onBusyChange={setIsWorkflowBusy}
            />
          ) : entity === 'openingCash' ? (
            <Suspense fallback={null}>
              <OpeningCashImportWorkflow
                key={`${dataMode}:${entity}`}
                dataMode={dataMode}
                onBusyChange={setIsWorkflowBusy}
              />
            </Suspense>
          ) : entity === 'fiscalProfiles' ? (
            <Suspense fallback={null}>
              <FiscalProfileImportWorkflow
                key={`${dataMode}:${entity}`}
                dataMode={dataMode}
                onBusyChange={setIsWorkflowBusy}
              />
            </Suspense>
          ) : (
            <PartyImportWorkflow
              key={`${dataMode}:${entity}`}
              dataMode={dataMode}
              entity={entity}
              onBusyChange={setIsWorkflowBusy}
            />
          )
        ) : null}
      </div>

      {activeTab === 'formats' ? (
        <div
          id="data-import-panel-formats"
          role="tabpanel"
          aria-labelledby="data-import-tab-formats"
        >
          <Suspense fallback={null}>
            <SavedImportFormatsPanel />
          </Suspense>
        </div>
      ) : null}
    </div>
  );
}
