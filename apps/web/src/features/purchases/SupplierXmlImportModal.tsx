import { useEffect, useRef, useState, type ChangeEvent } from 'react';
import { FileCode2, Upload, AlertTriangle } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';
import { Modal, ModalButton } from '@/components/form-controls/Modal';
import { Badge, Button } from '@/components/ui';
import { trpc } from '@/lib/trpc';
import { translateServerError } from '@/lib/translateServerError';
import { formatCurrency } from '@/lib/utils';

export const MAX_SUPPLIER_XML_BYTES = 2 * 1024 * 1024;

type ParsedXmlOutput = inferRouterOutputs<AppRouter>['purchases']['parseSupplierXml'];

export interface SupplierXmlImportResult {
  rawXml: string;
  parsed: ParsedXmlOutput;
}

interface SupplierXmlImportModalProps {
  isOpen: boolean;
  onClose: () => void;
  onApply: (result: SupplierXmlImportResult) => void;
}

export function SupplierXmlImportModal({ isOpen, onClose, onApply }: SupplierXmlImportModalProps) {
  const { t } = useTranslation(['purchaseFiscal', 'common', 'errors']);
  const [rawXml, setRawXml] = useState('');
  const [parsed, setParsed] = useState<ParsedXmlOutput | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const generationRef = useRef(0);
  const inFlightRef = useRef<{ generation: number; xml: string } | null>(null);

  const invalidateInFlight = () => {
    generationRef.current += 1;
    inFlightRef.current = null;
  };

  useEffect(() => {
    if (!isOpen) {
      invalidateInFlight();
    }
  }, [isOpen]);

  const parseMutation = trpc.purchases.parseSupplierXml.useMutation({
    onSuccess: (data, variables) => {
      const inFlight = inFlightRef.current;
      if (
        !inFlight ||
        inFlight.generation !== generationRef.current ||
        (variables?.xml !== undefined && variables.xml !== inFlight.xml)
      ) {
        return;
      }
      inFlightRef.current = null;
      setParsed(data);
      setErrorMsg(null);
    },
    onError: (error, variables) => {
      const inFlight = inFlightRef.current;
      if (
        !inFlight ||
        inFlight.generation !== generationRef.current ||
        (variables?.xml !== undefined && variables.xml !== inFlight.xml)
      ) {
        return;
      }
      inFlightRef.current = null;
      setParsed(null);
      setErrorMsg(translateServerError(error, t, t('purchaseFiscal:xmlImport.parseError')));
    },
  });

  const triggerParse = (xml: string) => {
    generationRef.current += 1;
    inFlightRef.current = { generation: generationRef.current, xml };
    parseMutation.mutate({ xml });
  };

  const handleFileChange = (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (!file) return;

    invalidateInFlight();
    setParsed(null);

    if (file.size > MAX_SUPPLIER_XML_BYTES) {
      setErrorMsg(t('purchaseFiscal:xmlImport.fileTooLarge'));
      return;
    }

    const readGeneration = generationRef.current;
    const reader = new FileReader();
    reader.onload = () => {
      if (generationRef.current !== readGeneration) return;
      const content = typeof reader.result === 'string' ? reader.result : '';
      setRawXml(content);
      setParsed(null);
      setErrorMsg(null);
      if (content.trim()) {
        triggerParse(content);
      }
    };
    reader.readAsText(file);
  };

  const handleParse = () => {
    if (!rawXml.trim()) return;
    setErrorMsg(null);
    triggerParse(rawXml);
  };

  const handleClose = () => {
    invalidateInFlight();
    setRawXml('');
    setParsed(null);
    setErrorMsg(null);
    onClose();
  };

  const unmatchedCount = parsed ? parsed.lines.filter(line => !line.matchedProduct).length : 0;

  return (
    <Modal
      isOpen={isOpen}
      onClose={handleClose}
      title={t('purchaseFiscal:xmlImport.modalTitle')}
      size="xl"
      footer={
        <>
          <ModalButton onClick={handleClose}>
            {t('purchaseFiscal:xmlImport.cancelButton')}
          </ModalButton>
          {parsed ? (
            <ModalButton
              variant="primary"
              disabled={parsed.isDuplicateCufe}
              onClick={() => {
                onApply({ rawXml, parsed });
                handleClose();
              }}
              data-testid="supplier-xml-apply-button"
            >
              {t('purchaseFiscal:xmlImport.applyButton')}
            </ModalButton>
          ) : (
            <ModalButton
              variant="primary"
              disabled={!rawXml.trim() || parseMutation.isPending}
              onClick={handleParse}
              data-testid="supplier-xml-parse-button"
            >
              {parseMutation.isPending
                ? t('purchaseFiscal:xmlImport.parsing')
                : t('purchaseFiscal:xmlImport.parseButton')}
            </ModalButton>
          )}
        </>
      }
    >
      <div className="space-y-4">
        <div className="flex flex-wrap items-center gap-3">
          <label className="btn-outline inline-flex cursor-pointer items-center gap-2 text-sm">
            <Upload className="h-4 w-4" aria-hidden="true" />
            <span>{t('purchaseFiscal:xmlImport.uploadLabel')}</span>
            <input
              type="file"
              accept=".xml,text/xml,application/xml"
              className="sr-only"
              onChange={handleFileChange}
              data-testid="supplier-xml-file-input"
            />
          </label>
          {parsed && (
            <Button type="button" variant="ghost" size="compact" onClick={() => setParsed(null)}>
              <FileCode2 className="h-4 w-4" aria-hidden="true" />
              {t('purchaseFiscal:xmlImport.parseButton')}
            </Button>
          )}
        </div>

        <div>
          <label htmlFor="supplier-xml-textarea" className="label">
            {t('purchaseFiscal:xmlImport.pasteLabel')}
          </label>
          <textarea
            id="supplier-xml-textarea"
            rows={5}
            className="input mt-1 font-mono text-xs"
            placeholder={t('purchaseFiscal:xmlImport.pastePlaceholder')}
            value={rawXml}
            onChange={event => {
              invalidateInFlight();
              setRawXml(event.target.value);
              setParsed(null);
            }}
            data-testid="supplier-xml-textarea"
          />
        </div>

        {errorMsg && (
          <div
            role="alert"
            className="rounded-xl border border-danger-200 bg-danger-50 px-4 py-3 text-sm text-danger-700"
          >
            {errorMsg}
          </div>
        )}

        {parsed && (
          <div className="space-y-4" data-testid="supplier-xml-preview">
            {(parsed.customerNitMismatch ||
              parsed.currencyMismatch ||
              parsed.isDuplicateCufe ||
              unmatchedCount > 0) && (
              <div className="space-y-1.5 rounded-xl border border-warning-200 bg-warning-50 p-3 text-xs text-warning-800">
                {parsed.isDuplicateCufe && (
                  <p className="flex items-center gap-1.5 font-semibold text-danger-700">
                    <AlertTriangle className="h-4 w-4 shrink-0" aria-hidden="true" />
                    {t('purchaseFiscal:xmlImport.warningDuplicate', {
                      number: parsed.duplicatePurchaseNumber ?? '',
                    })}
                  </p>
                )}
                {parsed.customerNitMismatch && (
                  <p className="flex items-center gap-1.5">
                    <AlertTriangle className="h-4 w-4 shrink-0" aria-hidden="true" />
                    {t('purchaseFiscal:xmlImport.warningNitMismatch')}
                  </p>
                )}
                {parsed.currencyMismatch && (
                  <p className="flex items-center gap-1.5">
                    <AlertTriangle className="h-4 w-4 shrink-0" aria-hidden="true" />
                    {t('purchaseFiscal:xmlImport.warningCurrency', { currency: parsed.currency })}
                  </p>
                )}
                {unmatchedCount > 0 && (
                  <p className="flex items-center gap-1.5">
                    <AlertTriangle className="h-4 w-4 shrink-0" aria-hidden="true" />
                    {t('purchaseFiscal:xmlImport.warningUnmatchedLines', { count: unmatchedCount })}
                  </p>
                )}
              </div>
            )}

            <div className="grid gap-3 rounded-xl border border-line bg-surface-2 p-4 text-sm sm:grid-cols-3">
              <div>
                <p className="text-xs text-secondary-500">
                  {t('purchaseFiscal:xmlImport.supplierLabel')}
                </p>
                <p className="mt-0.5 font-medium text-secondary-900">{parsed.supplier.name}</p>
                <p className="font-mono text-xs text-secondary-600">{parsed.supplier.taxId}</p>
              </div>
              <div>
                <p className="text-xs text-secondary-500">
                  {t('purchaseFiscal:xmlImport.matchedProvider')}
                </p>
                <p className="mt-0.5 font-medium text-secondary-900">
                  {parsed.matchedProvider
                    ? parsed.matchedProvider.name
                    : t('purchaseFiscal:xmlImport.unmatchedProvider')}
                </p>
              </div>
              <div>
                <p className="text-xs text-secondary-500">
                  {t('purchaseFiscal:xmlImport.invoiceNumber')}
                </p>
                <p className="mt-0.5 font-mono font-medium text-secondary-900">
                  {parsed.invoiceNumber}
                </p>
              </div>
              <div>
                <p className="text-xs text-secondary-500">
                  {t('purchaseFiscal:xmlImport.subtotalNet')}
                </p>
                <p className="mt-0.5 font-semibold text-secondary-900">
                  {formatCurrency(parsed.subtotal)}
                </p>
              </div>
              <div>
                <p className="text-xs text-secondary-500">
                  {t('purchaseFiscal:xmlImport.ivaTotal')}
                </p>
                <p className="mt-0.5 font-semibold text-secondary-900">
                  {formatCurrency(parsed.taxAmount)}
                </p>
              </div>
              <div>
                <p className="text-xs text-secondary-500">
                  {t('purchaseFiscal:xmlImport.grossTotal')}
                </p>
                <p className="mt-0.5 font-semibold text-primary-700">
                  {formatCurrency(parsed.total)}
                </p>
              </div>
              <div className="sm:col-span-3">
                <p className="text-xs text-secondary-500">
                  {t('purchaseFiscal:xmlImport.cufeLabel')}
                </p>
                <p className="mt-0.5 break-all font-mono text-xs text-secondary-700">
                  {parsed.cufe}
                </p>
              </div>
            </div>

            <div className="space-y-2">
              <h4 className="text-xs font-semibold uppercase tracking-wide text-secondary-500">
                {t('purchaseFiscal:xmlImport.linesTitle')}
              </h4>
              <div className="max-h-60 overflow-auto rounded-xl border border-line">
                <table className="min-w-full divide-y divide-line text-left text-xs">
                  <thead className="bg-surface-2 text-secondary-500">
                    <tr>
                      <th className="px-3 py-2">{t('purchaseFiscal:xmlImport.colDescription')}</th>
                      <th className="px-3 py-2 text-right">
                        {t('purchaseFiscal:xmlImport.colQty')}
                      </th>
                      <th className="px-3 py-2 text-right">
                        {t('purchaseFiscal:xmlImport.colNetUnit')}
                      </th>
                      <th className="px-3 py-2 text-right">
                        {t('purchaseFiscal:xmlImport.colIva')}
                      </th>
                      <th className="px-3 py-2">{t('purchaseFiscal:xmlImport.colMatch')}</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-line bg-surface">
                    {parsed.lines.map(line => (
                      <tr key={line.lineNumber}>
                        <td className="px-3 py-2">
                          <div className="font-medium text-secondary-900">{line.description}</div>
                          {line.sku && (
                            <div className="font-mono text-[11px] text-secondary-500">
                              {line.sku}
                            </div>
                          )}
                        </td>
                        <td className="px-3 py-2 text-right tabular-nums">{line.quantity}</td>
                        <td className="px-3 py-2 text-right tabular-nums font-medium">
                          {formatCurrency(line.netUnitPrice)}
                        </td>
                        <td className="px-3 py-2 text-right tabular-nums text-secondary-600">
                          {line.taxRate > 0
                            ? `${line.taxRate}% (${formatCurrency(line.taxAmount)})`
                            : '0%'}
                        </td>
                        <td className="px-3 py-2">
                          {line.matchedProduct ? (
                            <Badge variant="success">{line.matchedProduct.name}</Badge>
                          ) : (
                            <Badge variant="warning">
                              {t('purchaseFiscal:xmlImport.unmatched')}
                            </Badge>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          </div>
        )}
      </div>
    </Modal>
  );
}

export default SupplierXmlImportModal;
