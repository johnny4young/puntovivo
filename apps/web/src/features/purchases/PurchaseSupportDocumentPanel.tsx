import { useState } from 'react';
import { FileCode2, RefreshCw, Send } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useToast } from '@/components/feedback/ToastProvider';
import { Modal, ModalButton } from '@/components/form-controls/Modal';
import { FiscalStatusBadge } from '@/components/fiscal/FiscalStatusBadge';
import { Badge, Button } from '@/components/ui';
import { invalidateGroups } from '@/lib/invalidateGroups';
import { onErrorToast } from '@/lib/mutationHelpers';
import { trpc } from '@/lib/trpc';
import { useCriticalMutation } from '@/lib/useCriticalMutation';
import type { Purchase } from '@/types';

interface PurchaseSupportDocumentPanelProps {
  purchase: Purchase;
}

export function PurchaseSupportDocumentPanel({ purchase }: PurchaseSupportDocumentPanelProps) {
  const { t } = useTranslation(['purchaseFiscal', 'common', 'errors']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const [xmlViewer, setXmlViewer] = useState<{
    title: string;
    xml: string;
    filename: string;
  } | null>(null);
  const [loadingXml, setLoadingXml] = useState(false);

  const statusQuery = trpc.purchases.querySupportDocumentStatus.useQuery(
    { purchaseId: purchase.id },
    { staleTime: 10_000 }
  );

  const emitMutation = useCriticalMutation('purchases.emitSupportDocument', {
    onSuccess: async () => {
      await invalidateGroups(utils, [
        u => u.purchases.list,
        u => u.purchases.getById,
        u => u.purchases.querySupportDocumentStatus,
        u => u.reports.fiscal.list,
        u => u.reports.fiscal.listIntents,
      ]);
      toast.success({ title: t('purchaseFiscal:panel.toast.emitSuccess') });
    },
    onError: onErrorToast(toast, t, { titleKey: 'purchaseFiscal:panel.toast.emitError' }),
  });

  const refreshMutation = trpc.purchases.refreshSupportDocumentStatus.useMutation({
    onSuccess: async () => {
      await invalidateGroups(utils, [
        u => u.purchases.list,
        u => u.purchases.getById,
        u => u.purchases.querySupportDocumentStatus,
      ]);
      toast.success({ title: t('purchaseFiscal:panel.toast.refreshSuccess') });
    },
    onError: onErrorToast(toast, t, { titleKey: 'purchaseFiscal:panel.toast.refreshError' }),
  });

  const data = statusQuery.data;
  const dseDoc = data?.dseDocument ?? null;
  const activeIntents = data?.activeIntents ?? [];
  const adjustmentNotes = data?.adjustmentNotes ?? [];
  const hasSupplierXml = data?.hasSupplierXml ?? purchase.fiscalSummary?.hasSupplierXml ?? false;
  const supplierCufe = data?.supplierCufe ?? purchase.fiscalSummary?.supplierCufe ?? null;
  const isElectronicInvoicer = purchase.fiscalSummary?.providerIsElectronicInvoicer === true;
  const canEmitDse =
    purchase.status === 'completed' &&
    !dseDoc &&
    activeIntents.length === 0 &&
    !isElectronicInvoicer &&
    !hasSupplierXml &&
    !supplierCufe;
  const hasPendingAdjustmentNote = adjustmentNotes.some(note => note.status !== 'accepted');
  const canRefresh = Boolean((dseDoc && dseDoc.status !== 'accepted') || hasPendingAdjustmentNote);

  const handleViewDseXml = async (documentId: string, documentNumber: string) => {
    setLoadingXml(true);
    try {
      const envelope = await utils.reports.fiscal.getXml.fetch({ documentId });
      setXmlViewer({
        title: `${t('purchaseFiscal:panel.xmlModalTitle')} — ${documentNumber}`,
        xml: envelope.data,
        filename: envelope.filename,
      });
    } catch {
      toast.error({ title: t('purchaseFiscal:panel.toast.xmlError') });
    } finally {
      setLoadingXml(false);
    }
  };

  const handleViewSupplierXml = async () => {
    setLoadingXml(true);
    try {
      const res = await utils.purchases.getSupplierXml.fetch({ purchaseId: purchase.id });
      setXmlViewer({
        title: `${t('purchaseFiscal:panel.xmlModalTitle')} — ${purchase.purchaseNumber}`,
        xml: res.xml,
        filename: `supplier-${purchase.purchaseNumber}.xml`,
      });
    } catch {
      toast.error({ title: t('purchaseFiscal:panel.toast.xmlError') });
    } finally {
      setLoadingXml(false);
    }
  };

  const handleDownloadXml = () => {
    if (!xmlViewer) return;
    const blob = new Blob([xmlViewer.xml], { type: 'application/xml;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const link = document.createElement('a');
    link.href = url;
    link.download = xmlViewer.filename;
    link.click();
    URL.revokeObjectURL(url);
  };

  return (
    <section
      className="space-y-3 rounded-xl border border-line bg-surface p-4"
      data-testid="purchase-support-document-panel"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="text-sm font-semibold text-secondary-900">
          {t('purchaseFiscal:panel.title')}
        </h3>
        <div className="flex flex-wrap items-center gap-2">
          {canEmitDse && (
            <Button
              type="button"
              size="compact"
              onClick={() => emitMutation.mutate({ purchaseId: purchase.id })}
              disabled={emitMutation.isPending}
              data-testid="emit-dse-button"
            >
              <Send className="h-3.5 w-3.5" aria-hidden="true" />
              {emitMutation.isPending
                ? t('purchaseFiscal:panel.emitting')
                : t('purchaseFiscal:panel.emitButton')}
            </Button>
          )}
          {canRefresh && (
            <Button
              type="button"
              variant="outline"
              size="compact"
              onClick={() => refreshMutation.mutate({ purchaseId: purchase.id })}
              disabled={refreshMutation.isPending}
              data-testid="refresh-dse-status-button"
            >
              <RefreshCw
                className={`h-3.5 w-3.5 ${refreshMutation.isPending ? 'animate-spin' : ''}`}
                aria-hidden="true"
              />
              {refreshMutation.isPending
                ? t('purchaseFiscal:panel.refreshing')
                : t('purchaseFiscal:panel.refreshButton')}
            </Button>
          )}
          {dseDoc?.hasXml && (
            <Button
              type="button"
              variant="outline"
              size="compact"
              disabled={loadingXml}
              onClick={() => void handleViewDseXml(dseDoc.id, dseDoc.documentNumber)}
              data-testid="view-dse-xml-button"
            >
              <FileCode2 className="h-3.5 w-3.5" aria-hidden="true" />
              {t('purchaseFiscal:panel.viewDseXml')}
            </Button>
          )}
          {hasSupplierXml && (
            <Button
              type="button"
              variant="outline"
              size="compact"
              disabled={loadingXml}
              onClick={() => void handleViewSupplierXml()}
              data-testid="view-supplier-xml-button"
            >
              <FileCode2 className="h-3.5 w-3.5" aria-hidden="true" />
              {t('purchaseFiscal:panel.viewSupplierXml')}
            </Button>
          )}
        </div>
      </div>

      {dseDoc && (
        <div className="grid gap-3 rounded-lg border border-line/70 bg-surface-2 p-3 text-sm sm:grid-cols-3">
          <div>
            <p className="text-xs text-secondary-500">{t('purchaseFiscal:panel.dseNumber')}</p>
            <p className="mt-0.5 font-mono font-medium text-secondary-900">
              {dseDoc.documentNumber}
            </p>
          </div>
          <div>
            <p className="text-xs text-secondary-500">{t('purchaseFiscal:panel.status')}</p>
            <div className="mt-0.5">
              <FiscalStatusBadge status={dseDoc.status} />
            </div>
          </div>
          <div className="sm:col-span-3">
            <p className="text-xs text-secondary-500">{t('purchaseFiscal:panel.cuds')}</p>
            <p className="mt-0.5 break-all font-mono text-xs text-secondary-700">{dseDoc.cufe}</p>
          </div>
        </div>
      )}

      {supplierCufe && (
        <div className="rounded-lg border border-line/70 bg-surface-2 p-3 text-sm">
          <p className="text-xs text-secondary-500">{t('purchaseFiscal:panel.cufe')}</p>
          <p className="mt-0.5 break-all font-mono text-xs text-secondary-700">{supplierCufe}</p>
        </div>
      )}

      {activeIntents.length > 0 && (
        <div className="flex flex-wrap items-center gap-2 text-xs text-warning-700">
          <Badge variant="warning">{t('purchaseFiscal:panel.pendingIntent')}</Badge>
          {activeIntents.map(intent => (
            <span key={intent.id} className="font-mono">
              {intent.kind}: {intent.status}
              {intent.reason ? ` (${intent.reason})` : ''}
            </span>
          ))}
        </div>
      )}

      {!dseDoc && !hasSupplierXml && isElectronicInvoicer && (
        <p className="text-xs text-secondary-600">
          {t('purchaseFiscal:panel.electronicInvoicerHint')}
        </p>
      )}

      {adjustmentNotes.length > 0 && (
        <div className="space-y-2 pt-1">
          <p className="text-xs font-semibold uppercase tracking-wide text-secondary-500">
            {t('purchaseFiscal:panel.nadsTitle')}
          </p>
          <div className="space-y-1.5">
            {adjustmentNotes.map(note => (
              <div
                key={note.id}
                className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-line/70 bg-surface-2 px-3 py-2 text-xs"
              >
                <div className="flex items-center gap-2">
                  <span className="font-mono font-medium text-secondary-900">
                    {note.documentNumber}
                  </span>
                  <FiscalStatusBadge status={note.status} />
                </div>
                {note.hasXml && (
                  <Button
                    type="button"
                    variant="ghost"
                    size="compact"
                    disabled={loadingXml}
                    onClick={() => void handleViewDseXml(note.id, note.documentNumber)}
                  >
                    <FileCode2 className="h-3.5 w-3.5" aria-hidden="true" />
                    {t('purchaseFiscal:panel.viewDseXml')}
                  </Button>
                )}
              </div>
            ))}
          </div>
        </div>
      )}

      <Modal
        isOpen={xmlViewer !== null}
        onClose={() => setXmlViewer(null)}
        title={xmlViewer?.title ?? t('purchaseFiscal:panel.xmlModalTitle')}
        size="xl"
        footer={
          <>
            <ModalButton onClick={() => setXmlViewer(null)}>
              {t('purchaseFiscal:panel.closeXml')}
            </ModalButton>
            <ModalButton variant="primary" onClick={handleDownloadXml}>
              {t('purchaseFiscal:panel.downloadXml')}
            </ModalButton>
          </>
        }
      >
        <pre
          className="max-h-[60vh] overflow-auto rounded-lg border border-line bg-surface-2 p-3 font-mono text-xs text-secondary-800"
          data-testid="purchase-xml-viewer-content"
        >
          {xmlViewer?.xml}
        </pre>
      </Modal>
    </section>
  );
}

export default PurchaseSupportDocumentPanel;
