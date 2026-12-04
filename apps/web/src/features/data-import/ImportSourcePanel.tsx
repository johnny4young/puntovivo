import { ClipboardPaste, LoaderCircle, RotateCcw, Upload } from 'lucide-react';
import { useEffect, useRef, useState, type ClipboardEvent, type RefObject } from 'react';
import { useTranslation } from 'react-i18next';
import {
  CLIPBOARD_IMPORT_MIME,
  MAX_IMPORT_FILE_BYTES,
  MAX_IMPORT_ROWS,
  type ParsedImportFile,
} from './fileParser';
import { Button, buttonVariants } from '@/components/ui';
import { cn } from '@/lib/utils';

interface ImportSourcePanelProps {
  file: ParsedImportFile | null;
  fileError: string | null;
  inputRef: RefObject<HTMLInputElement | null>;
  isBusy: boolean;
  isParsing: boolean;
  onFile: (file: File) => void;
  onReset: () => void;
  maxRows?: number;
}

export function ImportSourcePanel({
  file,
  fileError,
  inputRef,
  isBusy,
  isParsing,
  onFile,
  onReset,
  maxRows = MAX_IMPORT_ROWS,
}: ImportSourcePanelProps) {
  const { t, i18n } = useTranslation('dataImport');
  const [isPasteOpen, setIsPasteOpen] = useState(false);
  const [pasteText, setPasteText] = useState('');
  const [prevFile, setPrevFile] = useState(file);
  const pasteToggleRef = useRef<HTMLButtonElement>(null);
  const focusAfterPasteRef = useRef<{ from: ParsedImportFile | null } | null>(null);

  if (file !== prevFile) {
    setPrevFile(file);
    if (file) {
      setIsPasteOpen(false);
      setPasteText('');
    }
  }

  useEffect(() => {
    const pending = focusAfterPasteRef.current;
    if (!pending) return;
    if (fileError) focusAfterPasteRef.current = null;
    if (!file || file === pending.from) return;
    focusAfterPasteRef.current = null;
    const next = document.querySelector<HTMLElement>('[data-import-primary-action]:not(:disabled)');
    (next ?? pasteToggleRef.current)?.focus();
  }, [file, fileError]);

  const submitPastedCells = (rawText: string) => {
    if (isBusy || rawText.trim().length === 0) return;
    focusAfterPasteRef.current = { from: file };
    if (inputRef.current) inputRef.current.value = '';
    const rawName = t('paste.sourceName');
    const sourceName = rawName.toLocaleLowerCase().endsWith('.tsv') ? rawName : `${rawName}.tsv`;
    const sourceFile = new File([rawText], sourceName, {
      type: CLIPBOARD_IMPORT_MIME,
    });
    onFile(sourceFile);
  };

  const handleClipboardPaste = (event: ClipboardEvent<HTMLTextAreaElement>) => {
    const target = event.currentTarget;
    const selectionReplacesAll =
      target.selectionStart === 0 && target.selectionEnd === target.value.length;
    if (isBusy || (target.value.trim().length > 0 && !selectionReplacesAll)) return;
    const text = event.clipboardData.getData('text/plain');
    if (text.trim().length === 0) return;
    event.preventDefault();
    if (new Blob([text]).size <= MAX_IMPORT_FILE_BYTES) {
      setPasteText(text);
    }
    submitPastedCells(text);
  };

  const handleResetClick = () => {
    setIsPasteOpen(false);
    setPasteText('');
    onReset();
  };

  return (
    <section className="card space-y-5 p-6" aria-labelledby="data-import-upload-title">
      <div>
        <p className="text-xs font-semibold uppercase tracking-[0.16em] text-primary-700">
          {t('steps.upload.kicker')}
        </p>
        <h2 id="data-import-upload-title" className="mt-1 text-lg font-semibold text-secondary-900">
          {t('steps.upload.title')}
        </h2>
        <p className="mt-1 text-sm text-secondary-600">
          {t('steps.upload.description', { max: maxRows.toLocaleString(i18n.language) })}
        </p>
      </div>

      <div className="flex flex-col gap-3 sm:flex-row sm:flex-wrap sm:items-center">
        <label
          className={cn(
            buttonVariants({ variant: 'primary' }),
            'w-fit',
            isBusy ? 'cursor-not-allowed opacity-60' : 'cursor-pointer'
          )}
          htmlFor="data-import-file"
          aria-disabled={isBusy}
        >
          {isParsing ? (
            <LoaderCircle className="h-4 w-4 animate-spin" aria-hidden="true" />
          ) : (
            <Upload className="h-4 w-4" aria-hidden="true" />
          )}
          {t('actions.chooseFile')}
        </label>
        <input
          ref={inputRef}
          id="data-import-file"
          type="file"
          accept=".csv,.tsv,.xlsx,text/csv,text/tab-separated-values,application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
          className="sr-only"
          disabled={isBusy}
          onChange={event => {
            const selected = event.target.files?.[0];
            if (selected) {
              setIsPasteOpen(false);
              setPasteText('');
              onFile(selected);
            }
          }}
        />
        <Button
          ref={pasteToggleRef}
          type="button"
          variant="outline"
          className="w-fit"
          disabled={isBusy}
          aria-expanded={isPasteOpen}
          aria-controls="data-import-paste-panel"
          data-testid="data-import-paste-toggle"
          onClick={() => setIsPasteOpen(open => !open)}
        >
          <ClipboardPaste className="h-4 w-4" aria-hidden="true" />
          {isPasteOpen ? t('actions.hidePaste') : t('actions.pasteCells')}
        </Button>
        {file ? (
          <div className="min-w-0 text-sm text-secondary-700" aria-live="polite">
            <p className="truncate font-semibold">{file.sourceName}</p>
            <p className="text-xs text-secondary-500">
              {t('fileSummary', {
                rows: file.rows.length,
                columns: file.headers.length,
              })}
            </p>
          </div>
        ) : null}
        {file ? (
          <Button
            type="button"
            className="sm:ml-auto"
            disabled={isBusy}
            onClick={handleResetClick}
            variant="ghost"
          >
            <RotateCcw className="h-4 w-4" aria-hidden="true" />
            {t('actions.reset')}
          </Button>
        ) : null}
      </div>

      {isPasteOpen ? (
        <div
          id="data-import-paste-panel"
          className="space-y-3 rounded-xl border border-line bg-secondary-50/70 p-4"
          data-testid="data-import-paste-panel"
        >
          <label
            htmlFor="data-import-paste-input"
            className="block text-sm font-semibold text-secondary-900"
          >
            {t('paste.label')}
          </label>
          <textarea
            id="data-import-paste-input"
            rows={5}
            value={pasteText}
            disabled={isBusy}
            onChange={event => setPasteText(event.target.value)}
            onPaste={handleClipboardPaste}
            placeholder={t('paste.placeholder')}
            className="w-full rounded-lg border border-line-strong bg-surface px-3 py-2 font-mono text-xs text-secondary-900 placeholder:text-secondary-400 focus:border-primary-500 focus:outline-none focus:ring-2 focus:ring-primary-200 disabled:cursor-not-allowed disabled:opacity-60"
          />
          <div className="flex justify-end">
            <Button
              type="button"
              variant="primary"
              size="compact"
              disabled={isBusy || pasteText.trim().length === 0}
              onClick={() => submitPastedCells(pasteText)}
            >
              {t('actions.usePastedCells')}
            </Button>
          </div>
        </div>
      ) : null}

      {fileError ? (
        <p role="alert" className="rounded-lg bg-danger-50 px-3 py-2 text-sm text-danger-700">
          {fileError}
        </p>
      ) : null}
    </section>
  );
}
