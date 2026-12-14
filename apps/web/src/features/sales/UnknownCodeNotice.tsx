import { PackagePlus, ScanBarcode, Search, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { ariaKeyshortcutsFor, shortcutDisplayFor } from '@/lib/shortcuts';

interface UnknownCodeNoticeProps {
  code: string;
  onSearch: () => void;
  /** Only for roles that can create products. */
  onCreate?: (() => void) | undefined;
  onDismiss: () => void;
}

/** A scan that matched nothing; it waits here until the next read instead of fading out. */
export function UnknownCodeNotice({ code, onSearch, onCreate, onDismiss }: UnknownCodeNoticeProps) {
  const { t } = useTranslation('sales');

  return (
    <section className="sales-scan-notice" data-testid="sales-unknown-code">
      <ScanBarcode className="h-6 w-6 shrink-0" aria-hidden="true" />
      <p className="min-w-0 flex-1" role="alert">
        <b className="block">{t('scanner.unknown.title')}</b>
        <span className="block truncate font-mono text-[13px]">{code}</span>
      </p>
      <div className="flex shrink-0 gap-1.5">
        <button
          type="button"
          className="btn-outline min-h-11 gap-1.5 px-3 text-sm"
          onClick={onSearch}
          aria-keyshortcuts={ariaKeyshortcutsFor('sales.productSearch')}
          data-testid="sales-unknown-code-search"
        >
          <Search className="h-4 w-4" aria-hidden="true" />
          {t('scanner.unknown.search')}
          <kbd className="pv-kbd max-md:hidden" aria-hidden="true">
            {shortcutDisplayFor('sales.productSearch')}
          </kbd>
        </button>
        {onCreate && (
          <button
            type="button"
            className="btn-outline min-h-11 gap-1.5 px-3 text-sm"
            onClick={onCreate}
            data-testid="sales-unknown-code-create"
          >
            <PackagePlus className="h-4 w-4" aria-hidden="true" />
            {t('scanner.unknown.create')}
          </button>
        )}
        <button
          type="button"
          className="btn-ghost min-h-11 min-w-11 px-2"
          onClick={onDismiss}
          aria-label={t('scanner.unknown.dismiss')}
          title={t('scanner.unknown.dismiss')}
          aria-keyshortcuts="Escape"
          data-testid="sales-unknown-code-dismiss"
        >
          <X className="h-4 w-4" aria-hidden="true" />
        </button>
      </div>
    </section>
  );
}
