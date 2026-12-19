import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link } from 'react-router';
import {
  AlertCircle,
  ArrowUpRight,
  Copy,
  HandCoins,
  MessageCircle,
  UserCheck,
  Wallet,
} from 'lucide-react';
import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';
import { Badge, Button, KpiTile } from '@/components/ui';
import { Modal, ModalButton } from '@/components/form-controls/Modal';
import { useToast } from '@/components/feedback/ToastProvider';
import {
  CustomerLedgerAbonoModal,
  type CustomerLedgerAbonoValues,
} from '@/features/customers/CustomerLedgerAbonoModal';
import { translateServerError } from '@/lib/translateServerError';
import { CUSTOMER_PAYMENT_INVALIDATIONS, invalidateCommittedGroups } from '@/lib/invalidateGroups';
import { trpc } from '@/lib/trpc';
import { useCriticalMutation } from '@/lib/useCriticalMutation';
import { useResolvedLocale } from '@/features/locale/LocaleProvider';

export type ReceivablesSummary =
  inferRouterOutputs<AppRouter>['operations']['today']['receivablesSummary'];
type OverdueCustomer = ReceivablesSummary['topOverdueCustomers'][number];

export interface OverdueReceivablesCardProps {
  summary: ReceivablesSummary;
  formatCurrency: (value: number) => string;
  compact?: boolean;
}

function sanitizeWhatsAppPhone(phone: string | null, countryCode: string): string | null {
  if (!phone) return null;
  const digits = phone.replace(/\D/g, '');
  if (digits.length < 7) return null;
  // A 10-digit number starting with 3 is a Colombian mobile only for a Colombian store.
  return countryCode === 'CO' && digits.length === 10 && digits.startsWith('3')
    ? `57${digits}`
    : digits;
}

export function OverdueReceivablesCard({
  summary,
  formatCurrency,
  compact = false,
}: OverdueReceivablesCardProps): React.ReactElement | null {
  const { t } = useTranslation(['dashboard', 'errors']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const { countryCode } = useResolvedLocale();

  const [paymentTarget, setPaymentTarget] = useState<OverdueCustomer | null>(null);
  const [whatsAppTarget, setWhatsAppTarget] = useState<OverdueCustomer | null>(null);
  const [whatsAppText, setWhatsAppText] = useState('');
  const [paymentError, setPaymentError] = useState<string | null>(null);

  const addPayment = useCriticalMutation('customerLedger.addPayment', {
    onSuccess: async () => {
      // The abono is committed: a failed refresh must not read as a failed payment.
      await invalidateCommittedGroups(utils, CUSTOMER_PAYMENT_INVALIDATIONS);
      if (paymentTarget) {
        toast.success({
          title: t('dashboard:receivables.paymentRecorded', { name: paymentTarget.customerName }),
        });
      }
      setPaymentTarget(null);
      setPaymentError(null);
    },
    onError: error => {
      setPaymentError(translateServerError(error, t, t('dashboard:receivables.paymentError')));
    },
  });

  if (summary.totalReceivable <= 0) return null;

  const topDebtor = summary.topOverdueCustomers[0] ?? null;
  const rows = compact ? summary.topOverdueCustomers.slice(0, 3) : summary.topOverdueCustomers;

  const openWhatsAppDialog = (customer: OverdueCustomer) => {
    setWhatsAppTarget(customer);
    setWhatsAppText(
      t('dashboard:receivables.whatsappDialog.defaultMessage', {
        name: customer.customerName,
        amount: formatCurrency(customer.overdueAmount),
        days: t('dashboard:receivables.daysOverdue', { count: customer.oldestOverdueDays }),
      })
    );
  };

  const handlePaymentSubmit = async (values: CustomerLedgerAbonoValues) => {
    if (!paymentTarget) return;
    setPaymentError(null);
    await addPayment.mutateAsync({
      customerId: paymentTarget.customerId,
      amount: values.amount,
      ...(values.note ? { note: values.note } : {}),
      ...(values.paymentMethod ? { paymentMethod: values.paymentMethod } : {}),
    });
  };

  const handleCopyReminder = async () => {
    try {
      await navigator.clipboard.writeText(whatsAppText);
      toast.success({ title: t('dashboard:receivables.whatsappDialog.copied') });
    } catch {
      // Clipboard may be unavailable in restricted contexts; keep dialog open.
    }
  };

  const whatsAppDigits = whatsAppTarget
    ? sanitizeWhatsAppPhone(whatsAppTarget.phone, countryCode)
    : null;
  const whatsAppHref = whatsAppDigits
    ? `https://wa.me/${whatsAppDigits}?text=${encodeURIComponent(whatsAppText)}`
    : null;

  return (
    <>
      <section
        className={
          compact
            ? 'space-y-3 rounded-[20px] border border-line bg-surface p-4'
            : 'card space-y-5 p-6'
        }
        data-testid={compact ? 'companion-receivables' : 'today-receivables'}
      >
        <header className="flex flex-wrap items-center justify-between gap-2">
          <h2 className={compact ? 'text-base font-semibold text-fg1' : 'pv-title text-lg'}>
            {t('dashboard:receivables.title')}
          </h2>
          {!compact && (
            <Link
              to="/customers"
              className="inline-flex items-center gap-1 rounded-lg border border-secondary-200 px-2.5 py-1.5 text-xs font-medium text-secondary-700 hover:bg-secondary-50"
              data-testid="receivables-view-all"
            >
              {t('dashboard:receivables.viewAll')}
              <ArrowUpRight className="h-3.5 w-3.5" aria-hidden="true" />
            </Link>
          )}
        </header>

        {compact ? (
          <div className="grid grid-cols-2 gap-3" data-testid="companion-receivables-kpis">
            <div className="rounded-xl border border-line bg-surface-2/60 p-3">
              <p className="text-[11px] font-semibold tracking-wider text-fg3 uppercase">
                {t('dashboard:receivables.totalReceivable')}
              </p>
              <p className="font-numeric mt-1 text-lg font-semibold text-fg1">
                {formatCurrency(summary.totalReceivable)}
              </p>
              <p className="text-xs text-fg3">
                {t('dashboard:receivables.activeCustomers', {
                  count: summary.activeCustomerCount,
                })}
              </p>
            </div>
            <div className="rounded-xl border border-line bg-surface-2/60 p-3">
              <p className="text-[11px] font-semibold tracking-wider text-fg3 uppercase">
                {t('dashboard:receivables.overdue')}
              </p>
              <p
                className={`font-numeric mt-1 text-lg font-semibold ${
                  summary.overdueAmount > 0 ? 'text-danger-700' : 'text-success-700'
                }`}
              >
                {formatCurrency(summary.overdueAmount)}
              </p>
              <p className="text-xs text-fg3">
                {summary.overdueCustomerCount > 0
                  ? t('dashboard:receivables.overdueAccounts', {
                      count: summary.overdueCustomerCount,
                    })
                  : t('dashboard:receivables.allCurrent')}
              </p>
            </div>
          </div>
        ) : (
          <div className="pv-kpis grid grid-cols-1 md:grid-cols-3" data-testid="receivables-kpis">
            <KpiTile
              icon={Wallet}
              label={t('dashboard:receivables.totalReceivable')}
              value={formatCurrency(summary.totalReceivable)}
              context={t('dashboard:receivables.activeCustomers', {
                count: summary.activeCustomerCount,
              })}
              tone="primary"
              mono
            />
            <KpiTile
              icon={AlertCircle}
              label={t('dashboard:receivables.overdue')}
              value={formatCurrency(summary.overdueAmount)}
              context={
                summary.overdueCustomerCount > 0
                  ? t('dashboard:receivables.overdueAccounts', {
                      count: summary.overdueCustomerCount,
                    })
                  : t('dashboard:receivables.allCurrent')
              }
              tone={summary.overdueAmount > 0 ? 'danger' : 'success'}
              mono
            />
            <KpiTile
              icon={UserCheck}
              label={t('dashboard:receivables.largestOverdue')}
              value={topDebtor ? topDebtor.customerName : t('dashboard:receivables.noneOverdue')}
              context={
                topDebtor
                  ? `${formatCurrency(topDebtor.overdueAmount)} · ${t(
                      'dashboard:receivables.daysOverdue',
                      { count: topDebtor.oldestOverdueDays }
                    )}`
                  : undefined
              }
              tone={topDebtor ? 'warning' : 'ink'}
            />
          </div>
        )}

        {rows.length > 0 && (
          <div className="space-y-2">
            <h3
              className={
                compact ? 'text-xs font-semibold tracking-wider text-fg3 uppercase' : 'pv-kicker'
              }
            >
              {t('dashboard:receivables.priorityTitle')}
            </h3>

            {compact ? (
              <ul className="divide-y divide-line" data-testid="companion-receivables-list">
                {rows.map(customer => (
                  <li
                    key={customer.customerId}
                    className="flex items-center justify-between gap-2 py-2.5"
                  >
                    <div className="min-w-0">
                      <p className="truncate text-sm font-medium text-fg1">
                        {customer.customerName}
                      </p>
                      <p className="text-xs text-fg3">
                        <span className="font-numeric font-medium text-danger-700">
                          {formatCurrency(customer.overdueAmount)}
                        </span>
                        {' · '}
                        {t('dashboard:receivables.daysOverdue', {
                          count: customer.oldestOverdueDays,
                        })}
                      </p>
                    </div>
                    <div className="flex shrink-0 items-center gap-1.5">
                      <Button
                        type="button"
                        size="compact"
                        variant="outline"
                        onClick={() => {
                          setPaymentError(null);
                          setPaymentTarget(customer);
                        }}
                        data-testid={`receivables-pay-${customer.customerId}`}
                      >
                        {t('dashboard:receivables.actions.recordPayment')}
                      </Button>
                      <Button
                        type="button"
                        size="iconCompact"
                        variant="ghost"
                        aria-label={t('dashboard:receivables.actions.whatsapp')}
                        onClick={() => openWhatsAppDialog(customer)}
                        data-testid={`receivables-whatsapp-${customer.customerId}`}
                      >
                        <MessageCircle className="h-4 w-4" aria-hidden="true" />
                      </Button>
                    </div>
                  </li>
                ))}
              </ul>
            ) : (
              <div className="overflow-x-auto">
                <table className="pv-table" data-testid="receivables-priority-table">
                  <thead>
                    <tr>
                      <th>{t('dashboard:receivables.columns.customer')}</th>
                      <th className="num">{t('dashboard:receivables.columns.overdue')}</th>
                      <th>{t('dashboard:receivables.columns.aging')}</th>
                      <th className="num">{t('dashboard:receivables.columns.actions')}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {rows.map(customer => (
                      <tr key={customer.customerId}>
                        <td className="font-medium">{customer.customerName}</td>
                        <td className="num">{formatCurrency(customer.overdueAmount)}</td>
                        <td>
                          <Badge variant={customer.oldestOverdueDays >= 15 ? 'danger' : 'warning'}>
                            {t('dashboard:receivables.daysOverdue', {
                              count: customer.oldestOverdueDays,
                            })}
                          </Badge>
                        </td>
                        <td>
                          <div className="flex flex-wrap items-center justify-end gap-1.5">
                            <Button
                              type="button"
                              size="compact"
                              variant="outline"
                              onClick={() => {
                                setPaymentError(null);
                                setPaymentTarget(customer);
                              }}
                              data-testid={`receivables-pay-${customer.customerId}`}
                            >
                              <HandCoins className="h-3.5 w-3.5" aria-hidden="true" />
                              {t('dashboard:receivables.actions.recordPayment')}
                            </Button>
                            <Button
                              type="button"
                              size="compact"
                              variant="ghost"
                              onClick={() => openWhatsAppDialog(customer)}
                              data-testid={`receivables-whatsapp-${customer.customerId}`}
                            >
                              <MessageCircle className="h-3.5 w-3.5" aria-hidden="true" />
                              {t('dashboard:receivables.actions.whatsapp')}
                            </Button>
                          </div>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </div>
        )}
      </section>

      {paymentTarget !== null && (
        <CustomerLedgerAbonoModal
          mode="payment"
          isOpen
          isSaving={addPayment.isPending}
          error={paymentError}
          balance={paymentTarget.totalBalance}
          customerName={paymentTarget.customerName}
          onClose={() => {
            if (!addPayment.isPending) {
              setPaymentTarget(null);
              setPaymentError(null);
            }
          }}
          onSubmit={handlePaymentSubmit}
        />
      )}

      <Modal
        isOpen={whatsAppTarget !== null}
        onClose={() => setWhatsAppTarget(null)}
        size="md"
        title={t('dashboard:receivables.whatsappDialog.title')}
        footer={
          <>
            <ModalButton onClick={() => setWhatsAppTarget(null)}>
              {t('dashboard:receivables.whatsappDialog.cancel')}
            </ModalButton>
            <ModalButton onClick={() => void handleCopyReminder()}>
              <Copy className="mr-1.5 inline h-3.5 w-3.5" aria-hidden="true" />
              {t('dashboard:receivables.whatsappDialog.copy')}
            </ModalButton>
            {whatsAppHref ? (
              <a
                href={whatsAppHref}
                target="_blank"
                rel="noopener noreferrer"
                className="btn btn-primary inline-flex items-center justify-center gap-1.5"
                data-testid="receivables-whatsapp-open"
              >
                <MessageCircle className="h-4 w-4" aria-hidden="true" />
                {t('dashboard:receivables.whatsappDialog.openWhatsApp')}
              </a>
            ) : (
              <ModalButton variant="primary" disabled>
                {t('dashboard:receivables.whatsappDialog.openWhatsApp')}
              </ModalButton>
            )}
          </>
        }
      >
        <div className="space-y-3" data-testid="receivables-whatsapp-modal">
          {whatsAppTarget && !whatsAppDigits && (
            <p className="text-xs text-warning-800">{t('dashboard:receivables.actions.noPhone')}</p>
          )}
          <label className="block space-y-1.5">
            <span className="label">{t('dashboard:receivables.whatsappDialog.messageLabel')}</span>
            <textarea
              rows={4}
              value={whatsAppText}
              onChange={event => setWhatsAppText(event.target.value)}
              className="input w-full"
              data-testid="receivables-whatsapp-text"
            />
          </label>
        </div>
      </Modal>
    </>
  );
}
