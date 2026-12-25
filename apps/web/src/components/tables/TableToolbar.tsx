import { useTranslation } from 'react-i18next';
import {
  Download,
  Printer,
  Columns,
  Search,
  ChevronDown,
  FileSpreadsheet,
  FileText,
  File,
  X,
  Loader2,
} from 'lucide-react';
import { cn } from '@/lib/utils';
import { ExportFormat } from '@/hooks/useTableExport';
import {
  Badge,
  Button,
  Menu,
  MenuCheckboxItem,
  MenuItem,
  MenuLabel,
  MenuSeparator,
} from '@/components/ui';
export interface TableToolbarColumn {
  key: string;
  header: string;
}
export interface TableToolbarProps {
  /** Columns available for visibility toggle */
  columns: TableToolbarColumn[];
  /** Set of visible column keys */
  visibleColumns: Set<string>;
  /** Callback to toggle column visibility */
  onToggleColumn: (columnKey: string) => void;
  /** Callback to show all columns */
  onShowAllColumns: () => void;
  /** Global search value */
  searchValue?: string;
  /** Callback for search value change */
  onSearchChange?: (value: string) => void;
  /** Search placeholder text */
  searchPlaceholder?: string;
  /** Number of selected rows */
  selectedCount?: number;
  /** Total number of rows */
  totalCount?: number;
  /** Whether export is in progress */
  isExporting?: boolean;
  /** Current export format being processed */
  exportFormat?: ExportFormat | null;
  /** Callback for CSV export */
  onExportCSV?: () => void;
  /** Callback for Excel export */
  onExportExcel?: () => void;
  /** Callback for PDF export */
  onExportPDF?: () => void;
  /** Callback for print */
  onPrint?: () => void;
  /** Additional class names */
  className?: string;
  /** Show search input */
  showSearch?: boolean;
  /** Show export buttons */
  showExport?: boolean;
  /** Show column visibility toggle */
  showColumnToggle?: boolean;
  /** Show print button */
  showPrint?: boolean;
}
export function TableToolbar({
  columns,
  visibleColumns,
  onToggleColumn,
  onShowAllColumns,
  searchValue = '',
  onSearchChange,
  // resolved at the use site so it can be translated.
  searchPlaceholder,
  selectedCount = 0,
  totalCount,
  isExporting = false,
  onExportCSV,
  onExportExcel,
  onExportPDF,
  onPrint,
  className,
  showSearch = true,
  showExport = true,
  showColumnToggle = true,
  showPrint = true,
}: TableToolbarProps) {
  const { t } = useTranslation('common');
  const hasExportOptions = onExportCSV || onExportExcel || onExportPDF;
  return (
    <div className={cn('flex flex-wrap items-center justify-between gap-4', className)}>
      {/* Left section: Search and selection info */}
      <div className="flex items-center gap-4">
        {showSearch && onSearchChange && (
          <div className="relative">
            <Search className="absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-secondary-400" />
            <input
              type="text"
              value={searchValue}
              onChange={e => onSearchChange(e.target.value)}
              placeholder={searchPlaceholder ?? t('table.searchPlaceholder')}
              className="input pl-10 pr-8 w-64"
            />
            {searchValue && (
              <Button
                variant="ghost"
                size="iconCompact"
                onClick={() => onSearchChange('')}
                className="absolute right-2 top-1/2 -translate-y-1/2 rounded-full text-secondary-400 hover:text-secondary-600"
                aria-label={t('toolbar.clearSearch')}
              >
                <X className="h-4 w-4" />
              </Button>
            )}
          </div>
        )}

        {selectedCount > 0 && (
          <div className="flex items-center gap-2 text-sm">
            <Badge variant="primary">
              {selectedCount} {t('toolbar.selected')}
            </Badge>
            {totalCount !== undefined && (
              <span className="text-secondary-500">
                {t('toolbar.ofTotal', {
                  total: totalCount,
                })}
              </span>
            )}
          </div>
        )}
      </div>

      {/* Right section: Actions */}
      <div className="flex items-center gap-2">
        {showColumnToggle && (
          <Menu
            className="max-h-72"
            trigger={
              <Button
                variant="outline"
                size="compact"
                className="group gap-2"
                aria-label={t('toolbar.toggleColumns')}
              >
                <Columns className="h-4 w-4" />
                <span className="hidden sm:inline">{t('toolbar.columns')}</span>
                <ChevronDown className="h-4 w-4 transition-transform group-data-[state=open]:rotate-180" />
              </Button>
            }
          >
            <MenuLabel>{t('toolbar.toggleColumns')}</MenuLabel>
            {columns.map(column => (
              <MenuCheckboxItem
                key={column.key}
                checked={visibleColumns.has(column.key)}
                onCheckedChange={() => onToggleColumn(column.key)}
              >
                {column.header}
              </MenuCheckboxItem>
            ))}
            <MenuSeparator />
            <MenuItem onSelect={onShowAllColumns}>{t('toolbar.showAllColumns')}</MenuItem>
          </Menu>
        )}

        {showExport && hasExportOptions && (
          <Menu
            trigger={
              <Button
                variant="outline"
                size="compact"
                disabled={isExporting}
                className={cn('group gap-2', isExporting && 'cursor-wait opacity-70')}
                aria-label={t('toolbar.export')}
              >
                {isExporting ? (
                  <Loader2 className="h-4 w-4 animate-spin" />
                ) : (
                  <Download className="h-4 w-4" />
                )}
                <span className="hidden sm:inline">
                  {isExporting ? t('toolbar.exporting') : t('toolbar.export')}
                </span>
                <ChevronDown className="h-4 w-4 transition-transform group-data-[state=open]:rotate-180" />
              </Button>
            }
          >
            {onExportCSV && (
              <MenuItem
                onSelect={onExportCSV}
                icon={<File />}
                description={t('toolbar.exportCSVDesc')}
              >
                {t('toolbar.exportCSV')}
              </MenuItem>
            )}
            {onExportExcel && (
              <MenuItem
                onSelect={onExportExcel}
                icon={<FileSpreadsheet />}
                description={t('toolbar.exportExcelDesc')}
              >
                {t('toolbar.exportExcel')}
              </MenuItem>
            )}
            {onExportPDF && (
              <MenuItem
                onSelect={onExportPDF}
                icon={<FileText />}
                description={t('toolbar.exportPDFDesc')}
              >
                {t('toolbar.exportPDF')}
              </MenuItem>
            )}
          </Menu>
        )}

        {/* Print button */}
        {showPrint && onPrint && (
          <Button
            variant="outline"
            size="compact"
            onClick={onPrint}
            className="gap-2"
            aria-label={t('toolbar.print')}
          >
            <Printer className="h-4 w-4" />
            <span className="hidden sm:inline">{t('toolbar.print')}</span>
          </Button>
        )}
      </div>
    </div>
  );
}
