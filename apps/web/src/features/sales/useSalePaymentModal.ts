/**
 * State + behavior hook for the sale payment modal.
 *
 * extracted verbatim from the former single-file
 * `SalePaymentModal.tsx` during the megafile decomposition. Owns the
 * react-hook-form instance, the tender field array, all derived flags
 * (grand total, change, credit projection, split validity) and every
 * handler (fast-cash, tip sync, split enable/disable, submit sanitization).
 * The shell calls this and threads the returned bundle into the
 * presentational sections (RHF passed by `form`, not FormProvider). React
 * Compiler is OFF, so every memo/effect dependency array here is
 * behavior-load-bearing and moved exactly as it was.
 *
 * @module features/sales/useSalePaymentModal
 */
import { useEffect, useMemo, useRef, useState } from 'react';
import { useFieldArray, useForm, useWatch } from 'react-hook-form';
import { useTranslation } from 'react-i18next';

import { useToast } from '@/components/feedback/ToastProvider';
import { useRegisterZone } from '@/features/modules/useRegisterZone';
import { isCashOnlyTender, resolvePayableTotal, roundMoney, roundPayable } from '@/lib/money';
import { sumBy } from '@/lib/numbers';
import { trpc } from '@/lib/trpc';
import { extractServerErrorCode, translateServerError } from '@/lib/translateServerError';
import { formatCurrency } from '@/lib/utils';
import { useQuickCreateStore } from './useQuickCreateStore';
import { useCartWorkspaceStore } from './useCartWorkspaceStore';
import type { Customer } from '@/types';
import type {
  InitialTender,
  SalePaymentQuoteItem,
  SalePaymentValues,
  SaleTransferPresentation,
} from './salePaymentModal.types';
import {
  TENDER_SUM_EPSILON,
  TRANSFER_REFERENCE_MIN_LENGTH,
  getDefaultValues,
  initialTenderValues,
} from './salePaymentModal.constants';
import { buildCheckoutApprovalContext, requiredCheckoutApprovalActions } from './checkoutApprovals';
import { useCheckoutApprovals } from './useCheckoutApprovals';
import { isCartPriceOverride } from './saleApprovalPricing';
import {
  pharmacyCheckoutInput,
  retainEligibleEvidenceIds,
  selectedEvidenceCoversRequirements,
} from './pharmacyCheckout';
import { asElectronicInvoiceForm, buildElectronicInvoiceRequest } from './electronicInvoiceRequest';
import { useElectronicInvoiceAvailability } from './useElectronicInvoiceAvailability';
import { percentOf } from './cashTender';

/**
 * Inputs the modal shell forwards into the hook. Mirrors the subset of
 * `SalePaymentModalProps` the behavior layer needs (`error` / `onClose` stay
 * shell-only); `serviceChargeRate` / `fastCashTrigger` keep their prop
 * defaults (0) so non-restaurant / non-fast-cash flows behave unchanged.
 */
export interface UseSalePaymentModalParams {
  isOpen: boolean;
  total: number;
  customers: Customer[];
  isSaving: boolean;
  serviceChargeRate?: number | undefined;
  cashRoundingStep?: number | null | undefined;
  userRole?: 'admin' | 'manager' | 'cashier' | 'viewer' | undefined;
  approvalSaleId?: string | null | undefined;
  approvalCustomerId?: string | null | undefined;
  customerLocked?: boolean | undefined;
  approvalItems?: SalePaymentQuoteItem[] | undefined;
  approvalDiscountAmount?: number | undefined;
  promotionPricingEnabled?: boolean | undefined;
  activePriceTier?: 1 | 2 | 3 | undefined;
  currencyCode?: string | undefined;
  fastCashTrigger?: number | undefined;
  fastCashAmount?: number | null | undefined;
  initialMethod?: InitialTender | undefined;
  onSubmit: (values: SalePaymentValues) => Promise<void>;
}

export function useSalePaymentModal({
  isOpen,
  total,
  customers,
  isSaving,
  serviceChargeRate = 0,
  cashRoundingStep = null,
  userRole,
  approvalSaleId = null,
  approvalCustomerId = null,
  customerLocked = false,
  approvalItems = [],
  approvalDiscountAmount = 0,
  promotionPricingEnabled = true,
  activePriceTier = 1,
  currencyCode = 'COP',
  fastCashTrigger = 0,
  fastCashAmount = null,
  initialMethod = 'cash',
  onSubmit,
}: UseSalePaymentModalParams) {
  const { t } = useTranslation('sales');
  const toast = useToast();
  const [splitMode, setSplitMode] = useState(initialMethod === 'split');
  // credit method gating + projection. The store-credit zone hides it like the register keys.
  const sellsOnCredit = useRegisterZone('credit');
  const canLendCredit =
    sellsOnCredit && (userRole === 'admin' || userRole === 'manager' || userRole === 'cashier');
  const isAdmin = userRole === 'admin';
  // service charge is derived from `total × rate / 100`,
  // not a form field. The operator cannot edit it; the server
  // re-validates against the tenant rate at submit time.
  const initialServiceChargeAmount = useMemo(
    () => percentOf(total, serviceChargeRate),
    [total, serviceChargeRate]
  );
  const form = useForm<SalePaymentValues>({
    defaultValues: {
      ...getDefaultValues(total, initialServiceChargeAmount, serviceChargeRate),
      ...initialTenderValues(
        initialMethod,
        total + initialServiceChargeAmount,
        !!approvalCustomerId
      ),
      customerId: approvalCustomerId ?? '',
    },
  });
  const tenderFields = useFieldArray({
    control: form.control,
    name: 'tenders',
  });
  // F2 may arrive while the server-owned checkout policy is
  // still loading. A disabled button cannot receive focus, so remember the
  // cashier's intent and restore the fast-cash focus contract as soon as the
  // fail-closed gate becomes submit-ready.
  const pendingFastCashFocusRef = useRef(false);
  // Read at apply time, so a later signal carries its own tendered amount.
  const fastCashAmountRef = useRef(fastCashAmount);
  fastCashAmountRef.current = fastCashAmount;

  // auto-attach the customer that was just created via the
  // quick-create flow (customer picker or palette dispatch route).
  // The store holds a one-shot `pendingCustomerAttachId`; the gate
  // sets it after a successful `customers.create`, and this effect
  // consumes it on the open transition of the payment modal so the
  // cashier does not have to re-pick from the dropdown.
  //
  // Why the dependency includes `pendingCustomerAttachId`: if the
  // cashier opens the palette WHILE the payment modal is already open
  // (creates the customer mid-flow), the `isOpen` boolean does not
  // re-transition. Tracking the slot id directly catches that path
  // too. The store guarantees consume returns `null` after the first
  // call, so the effect is idempotent on subsequent re-renders.
  //
  // Keep the slot pending until the customer list contains the id. The
  // create mutation invalidates `customers.list`, but the modal can
  // render before the refetch lands; selecting a value with no matching
  // `<option>` makes the native select display Walk-in while form state
  // carries the new id.
  const pendingCustomerAttachId = useQuickCreateStore(state => state.pendingCustomerAttachId);
  const pendingCustomerAttachWorkspaceId = useQuickCreateStore(
    state => state.pendingCustomerAttachWorkspaceId
  );
  const activeWorkspaceId = useCartWorkspaceStore(state => state.activeId);
  const pendingCustomerReadyToAttach =
    pendingCustomerAttachId !== null &&
    customers.some(customer => customer.id === pendingCustomerAttachId);
  useEffect(() => {
    if (!isOpen || !pendingCustomerAttachId) {
      return;
    }
    const store = useQuickCreateStore.getState();
    if (store.pendingCustomerAttachId !== pendingCustomerAttachId) {
      return;
    }
    if (
      pendingCustomerAttachWorkspaceId !== null &&
      pendingCustomerAttachWorkspaceId !== activeWorkspaceId
    ) {
      const targetStillExists =
        useCartWorkspaceStore.getState().workspaces[pendingCustomerAttachWorkspaceId] !== undefined;
      if (!targetStillExists) {
        store.consumePendingCustomerAttach();
      }
      return;
    }
    // A quick-created customer cannot replace the customer snapshot of a
    // resumed draft or accepted quotation. Consume the one-shot request even
    // when the refetched customer is not loaded yet; otherwise it leaks into
    // the next unrelated sale and attaches there without operator intent.
    if (customerLocked || approvalSaleId !== null) {
      store.consumePendingCustomerAttach();
      return;
    }
    if (!pendingCustomerReadyToAttach) {
      return;
    }
    const id = store.consumePendingCustomerAttach();
    if (!id) {
      return;
    }
    form.setValue('customerId', id, { shouldDirty: false, shouldValidate: false });
    toast.success({ title: t('quickCreate.customer.autoAttachToast') });
  }, [
    approvalSaleId,
    activeWorkspaceId,
    customerLocked,
    isOpen,
    pendingCustomerAttachId,
    pendingCustomerAttachWorkspaceId,
    pendingCustomerReadyToAttach,
    form,
    t,
    toast,
  ]);

  const paymentMethod = useWatch({ control: form.control, name: 'paymentMethod' }) ?? 'cash';
  const amountReceived = useWatch({ control: form.control, name: 'amountReceived' });
  const watchedTenders = useWatch({ control: form.control, name: 'tenders' });
  const tipAmountWatch = useWatch({ control: form.control, name: 'tipAmount' });
  const tipMethodWatch = useWatch({ control: form.control, name: 'tipMethod' });
  const watchedCustomerId = useWatch({ control: form.control, name: 'customerId' }) ?? '';
  const creditDownPaymentWatch = useWatch({ control: form.control, name: 'creditDownPayment' });
  const transferReferenceWatch = useWatch({ control: form.control, name: 'transferReference' });
  const transferDestinationIdWatch = useWatch({
    control: form.control,
    name: 'transferDestinationId',
  });
  const watchedPharmacyEvidenceIdsRaw = useWatch({
    control: form.control,
    name: 'pharmacyEvidenceIds',
  });
  const watchedPharmacyEvidenceIds = useMemo(
    () => watchedPharmacyEvidenceIdsRaw ?? [],
    [watchedPharmacyEvidenceIdsRaw]
  );
  const tenders = useMemo(() => watchedTenders ?? [], [watchedTenders]);
  const electronicInvoice = useElectronicInvoiceAvailability(asElectronicInvoiceForm(form), isOpen);
  const amountReceivedValue = Number(amountReceived) || 0;
  const tipAmount = Math.max(0, Number(tipAmountWatch) || 0);
  const selectedCustomer = customers.find(c => c.id === watchedCustomerId) ?? null;

  const pharmacyZoneOn = useRegisterZone('pharmacy-lot');
  const checkoutRequirementsInput = useMemo(
    () => pharmacyCheckoutInput(approvalItems, watchedCustomerId || null),
    [approvalItems, watchedCustomerId]
  );
  // Completion enforces evidence for medicine lines even when the zone is off.
  const hasPharmacyLine = approvalItems.some(item => item.pharmacyClassification !== null);
  const pharmacyCheckoutEnabled =
    (pharmacyZoneOn || hasPharmacyLine) && isOpen && approvalItems.length > 0;
  const pharmacyCheckoutQuery = trpc.pharmacy.checkoutRequirements.useQuery(
    checkoutRequirementsInput,
    {
      enabled: pharmacyCheckoutEnabled,
      staleTime: 0,
      refetchOnWindowFocus: true,
    }
  );
  const pharmacyCheckoutLoading =
    pharmacyCheckoutEnabled &&
    (pharmacyCheckoutQuery.isLoading || pharmacyCheckoutQuery.isFetching);
  const pharmacyCheckoutUnavailable = pharmacyCheckoutEnabled && pharmacyCheckoutQuery.isError;
  const pharmacyRequirements = useMemo(
    () => pharmacyCheckoutQuery.data?.requirements ?? [],
    [pharmacyCheckoutQuery.data?.requirements]
  );
  const pharmacyEvidenceIds = useMemo(
    () => retainEligibleEvidenceIds(pharmacyRequirements, watchedPharmacyEvidenceIds),
    [pharmacyRequirements, watchedPharmacyEvidenceIds]
  );
  const pharmacyCheckoutReady =
    !pharmacyCheckoutEnabled ||
    (pharmacyCheckoutQuery.data !== undefined &&
      selectedEvidenceCoversRequirements(pharmacyRequirements, pharmacyEvidenceIds));

  const previousPharmacyCustomerRef = useRef(watchedCustomerId);
  useEffect(() => {
    if (previousPharmacyCustomerRef.current === watchedCustomerId) return;
    previousPharmacyCustomerRef.current = watchedCustomerId;
    form.setValue('pharmacyEvidenceIds', [], {
      shouldDirty: true,
      shouldValidate: false,
    });
  }, [form, watchedCustomerId]);

  useEffect(() => {
    if (
      watchedPharmacyEvidenceIds.length === pharmacyEvidenceIds.length &&
      watchedPharmacyEvidenceIds.every((id, index) => id === pharmacyEvidenceIds[index])
    ) {
      return;
    }
    form.setValue('pharmacyEvidenceIds', pharmacyEvidenceIds, {
      shouldDirty: true,
      shouldValidate: false,
    });
  }, [form, pharmacyEvidenceIds, watchedPharmacyEvidenceIds]);

  const togglePharmacyEvidence = (id: string, selected: boolean) => {
    const next = selected
      ? [...new Set([...(form.getValues('pharmacyEvidenceIds') ?? []), id])]
      : (form.getValues('pharmacyEvidenceIds') ?? []).filter(candidate => candidate !== id);
    form.setValue('pharmacyEvidenceIds', next, {
      shouldDirty: true,
      shouldValidate: false,
    });
  };

  // Promotions-aware clients never calculate promotion discounts locally. The
  // server validates and resolves the submitted cart pricing inputs, active
  // rules, target eligibility, tax, and FEFO, then binds that exact result to
  // a commit fingerprint.
  // Accepted quotations opt out because their prices are already frozen.
  const promotionQuoteInput = useMemo(
    () =>
      approvalSaleId
        ? ({
            mode: 'fromDraft' as const,
            saleId: approvalSaleId,
            customerId: watchedCustomerId || null,
          } as const)
        : ({
            mode: 'fresh' as const,
            customerId: watchedCustomerId || null,
            priceTier: activePriceTier,
            items: approvalItems.map(item => ({
              productId: item.productId,
              unitId: item.unitId,
              quantity: item.quantity,
              unitPrice: item.unitPrice,
              discount: item.discount,
              // Match the eventual sales.create payload. Omitting serialIds
              // made every serialized cart fail the mandatory quote even
              // after the cashier selected the exact identities.
              serialIds: item.serialIds ?? [],
              ...(item.taxRate !== undefined ? { taxRate: item.taxRate } : {}),
              ...(item.taxComponents && item.taxComponents.length > 0
                ? { taxComponents: item.taxComponents }
                : {}),
            })),
            // The POS cart currently has line-level manual discounts only;
            // approvalDiscountAmount is their aggregate, not a header input.
            discountAmount: 0,
          } as const),
    [activePriceTier, approvalItems, approvalSaleId, watchedCustomerId]
  );
  const promotionQuoteEnabled =
    isOpen && promotionPricingEnabled && (approvalSaleId !== null || approvalItems.length > 0);
  const promotionQuote = trpc.sales.quotePromotions.useQuery(promotionQuoteInput, {
    enabled: promotionQuoteEnabled,
    staleTime: 0,
    refetchOnWindowFocus: true,
  });
  const promotionQuoteLoading =
    promotionQuoteEnabled && (promotionQuote.isLoading || promotionQuote.isFetching);
  const promotionQuoteUnavailable = promotionQuoteEnabled && promotionQuote.isError;
  // Cart validation failures (stock, fractional quantities, steps) are fixed in the cart, not promotions.
  const promotionQuoteErrorCode = promotionQuoteUnavailable
    ? extractServerErrorCode(promotionQuote.error)
    : null;
  const promotionQuoteStockError =
    promotionQuoteUnavailable && promotionQuoteErrorCode?.startsWith('SALE_')
      ? translateServerError(promotionQuote.error, t, t('promotions:checkout.unavailable'))
      : null;
  const checkoutBaseTotal =
    promotionQuoteEnabled && promotionQuote.data ? promotionQuote.data.total : total;
  const serviceChargeAmount = useMemo(
    () => percentOf(checkoutBaseTotal, serviceChargeRate),
    [checkoutBaseTotal, serviceChargeRate]
  );
  const effectiveCashRoundingStep =
    cashRoundingStep &&
    isCashOnlyTender({
      paymentMethod,
      payments: splitMode
        ? tenders.map(tender => ({ method: tender.method, amount: Number(tender.amount) || 0 }))
        : undefined,
    })
      ? cashRoundingStep
      : null;
  // Same payable-unit rounding the server applies on completion (whole pesos for COP, coin step for cash-only).
  const { total: grandTotal, roundingAdjustment } = resolvePayableTotal(
    checkoutBaseTotal + serviceChargeAmount + tipAmount,
    currencyCode,
    effectiveCashRoundingStep
  );
  const isCash = paymentMethod === 'cash';
  const isCredit = paymentMethod === 'credit';
  // A single transfer is always the whole total; the voucher reference is what the cashier checks.
  const isTransfer = paymentMethod === 'transfer' && !splitMode;
  const transferReference = isTransfer ? (transferReferenceWatch ?? '').trim() : '';
  const transferReferenceValid = transferReference.length >= TRANSFER_REFERENCE_MIN_LENGTH;
  // Presentation id reported by the transfer section for the QR on screen.
  // Held here so the transfer tender can carry it without coupling the
  // presentational section to the sale payload.
  const [transferPresentation, setTransferPresentation] = useState<SaleTransferPresentation | null>(
    null
  );
  const transferPresentationId =
    isTransfer &&
    transferPresentation &&
    Math.abs(transferPresentation.amount - grandTotal) < TENDER_SUM_EPSILON
      ? transferPresentation.id
      : null;
  const receivedValue = isTransfer ? grandTotal : amountReceivedValue;
  // A single-tender credit sale may take part in cash now; it then travels as cash + credit tenders.
  const creditDownPayment =
    isCredit && !splitMode ? Math.max(0, roundMoney(Number(creditDownPaymentWatch) || 0)) : 0;
  const creditDownPaymentInvalid = creditDownPayment > 0 && creditDownPayment >= grandTotal;
  const creditDownPaymentTenders = useMemo(
    () =>
      creditDownPayment > 0 && !creditDownPaymentInvalid
        ? [
            { method: 'cash' as const, amount: roundMoney(creditDownPayment), reference: '' },
            {
              method: 'credit' as const,
              amount: roundMoney(grandTotal - creditDownPayment),
              reference: '',
            },
          ]
        : [],
    [creditDownPayment, creditDownPaymentInvalid, grandTotal]
  );
  const transferDestinationId = isTransfer ? (transferDestinationIdWatch ?? '').trim() : '';
  const singleTenders = useMemo(
    () =>
      isTransfer
        ? [
            {
              method: 'transfer' as const,
              amount: grandTotal,
              reference: transferReference,
              ...(transferDestinationId ? { transferDestinationId } : {}),
              // Only the transfer tender may carry the static QR it was paid against.
              ...(transferPresentationId ? { presentationId: transferPresentationId } : {}),
            },
          ]
        : creditDownPaymentTenders,
    [
      creditDownPaymentTenders,
      grandTotal,
      isTransfer,
      transferDestinationId,
      transferPresentationId,
      transferReference,
    ]
  );

  // F2 fast-cash apply. Shared by mount-time F2 open
  // and later in-modal F2 presses; always captures the freshest
  // grand total for tip/service-charge edits.
  const applyFastCash = () => {
    if (grandTotal <= 0) return;
    pendingFastCashFocusRef.current = true;
    setSplitMode(false);
    form.setValue('paymentMethod', 'cash', {
      shouldDirty: true,
      shouldTouch: true,
    });
    form.setValue('amountReceived', fastCashAmountRef.current ?? grandTotal, {
      shouldDirty: true,
    });
    form.setValue('tenders', []);
    toast.success({ title: t('fastCash.toast.applied') });
    queueMicrotask(() => {
      const confirmButton = document.getElementById(
        'sale-payment-confirm'
      ) as HTMLButtonElement | null;
      if (confirmButton && !confirmButton.disabled) {
        confirmButton.focus();
        pendingFastCashFocusRef.current = false;
      }
    });
  };

  // apply on F2-open and re-apply when the parent
  // increments the trigger while the modal is already open. The ref
  // indirection (same pattern as useRealtimeChannel) guarantees the
  // deferred call always reads the latest grandTotal — a direct
  // closure would freeze the render-time amount if the microtask were
  // ever deferred further (e.g. a future setTimeout refactor).
  const applyFastCashRef = useRef(applyFastCash);
  applyFastCashRef.current = applyFastCash;
  useEffect(() => {
    if (fastCashTrigger > 0) queueMicrotask(() => applyFastCashRef.current());
  }, [fastCashTrigger]);

  const change = isCash ? Math.max(0, amountReceivedValue - grandTotal) : 0;
  const outstanding = Math.max(0, grandTotal - receivedValue);
  const creditMethodAvailable = canLendCredit && watchedCustomerId.length > 0;
  // Opened on credit before a customer was picked: credit starts once one is,
  // unless the cashier chose a method or split in the meantime.
  const pendingCreditRef = useRef(initialMethod === 'credit' && !approvalCustomerId);
  const methodTouched = form.getFieldState('paymentMethod', form.formState).isTouched;
  useEffect(() => {
    if (!pendingCreditRef.current) return;
    if (methodTouched || splitMode || paymentMethod !== 'cash') {
      pendingCreditRef.current = false;
    } else if (creditMethodAvailable) {
      pendingCreditRef.current = false;
      form.setValue('paymentMethod', 'credit');
    }
  }, [creditMethodAvailable, form, methodTouched, paymentMethod, splitMode]);

  // read the active customer's current balance + creditLimit
  // when credit is the active method. The query short-circuits via
  // `enabled` so non-credit flows pay zero contract cost. balance is
  // the running SUM(amount) across the ledger (positive = customer
  // owes); creditLimit comes from the customers row (0 = sin cupo).
  const tenderSum = useMemo(() => sumBy(tenders, tender => Number(tender.amount) || 0), [tenders]);
  const hasLoyaltyTender = tenders.some(tender => tender.method === 'loyalty');
  const hasStoreCreditTender = tenders.some(tender => tender.method === 'store_credit');
  const hasCustomerValueTender = hasLoyaltyTender || hasStoreCreditTender;
  const customerValueQueryEnabled = isOpen && watchedCustomerId.length > 0;
  const customerValueQuery = trpc.loyalty.forCustomer.useQuery(
    { customerId: watchedCustomerId || '', limit: 1 },
    {
      enabled: customerValueQueryEnabled,
      staleTime: 0,
      refetchOnWindowFocus: true,
    }
  );
  const customerValueLoading =
    customerValueQueryEnabled && (customerValueQuery.isLoading || customerValueQuery.isFetching);
  const customerValueUnavailable = customerValueQueryEnabled && customerValueQuery.isError;
  const loyaltyPointsBalance = Math.max(0, customerValueQuery.data?.points ?? 0);
  const loyaltyRedemptionEnabled = customerValueQuery.data?.redemption?.enabled === true;
  const loyaltyValuePerPoint = customerValueQuery.data?.redemption?.valuePerPoint ?? 0;
  const storeCreditBalance = Math.max(0, customerValueQuery.data?.storeCredit?.balance ?? 0);
  const loyaltyPointsInSplit = useMemo(
    () =>
      sumBy(
        tenders.filter(tender => tender.method === 'loyalty'),
        tender => Number(tender.loyaltyPoints) || 0
      ),
    [tenders]
  );
  const storeCreditAmountInSplit = useMemo(
    () =>
      sumBy(
        tenders.filter(tender => tender.method === 'store_credit'),
        tender => Number(tender.amount) || 0
      ),
    [tenders]
  );
  const customerValueTenderError = useMemo(() => {
    if (!hasCustomerValueTender) return null;
    if (!watchedCustomerId) return 'customers:checkoutValue.customerRequired';
    if (customerValueLoading) return 'customers:checkoutValue.loading';
    if (customerValueUnavailable || !customerValueQuery.data) {
      return 'customers:checkoutValue.unavailable';
    }
    if (hasLoyaltyTender && !loyaltyRedemptionEnabled) {
      return 'customers:checkoutValue.loyaltyDisabled';
    }
    for (const tender of tenders) {
      if (tender.method !== 'loyalty') continue;
      const points = Number(tender.loyaltyPoints) || 0;
      const expectedAmount = roundMoney(points * loyaltyValuePerPoint);
      if (
        !Number.isInteger(points) ||
        points <= 0 ||
        loyaltyValuePerPoint <= 0 ||
        Math.abs(expectedAmount - (Number(tender.amount) || 0)) >= TENDER_SUM_EPSILON
      ) {
        return 'customers:checkoutValue.loyaltyInvalid';
      }
    }
    if (loyaltyPointsInSplit > loyaltyPointsBalance) {
      return 'customers:checkoutValue.loyaltyInsufficient';
    }
    if (storeCreditAmountInSplit - storeCreditBalance >= TENDER_SUM_EPSILON) {
      return 'customers:checkoutValue.storeCreditInsufficient';
    }
    return null;
  }, [
    customerValueLoading,
    customerValueQuery.data,
    customerValueUnavailable,
    hasCustomerValueTender,
    hasLoyaltyTender,
    loyaltyPointsBalance,
    loyaltyPointsInSplit,
    loyaltyRedemptionEnabled,
    loyaltyValuePerPoint,
    storeCreditAmountInSplit,
    storeCreditBalance,
    tenders,
    watchedCustomerId,
  ]);
  // sum credit tenders in split mode. The V10 customer card
  // surfaces the projected balance based on this portion only (not
  // grandTotal). Outside split mode the value is 0 and the legacy
  // single-tender credit branch still drives the projection.
  const creditAmountInSplit = useMemo(
    () =>
      splitMode
        ? sumBy(
            tenders.filter(tender => tender.method === 'credit'),
            tender => Number(tender.amount) || 0
          )
        : 0,
    [splitMode, tenders]
  );
  const tenderDelta = tenderSum - grandTotal;
  const tendersAreAllPositive = tenders.every(tender => (Number(tender.amount) || 0) > 0);

  // the balance query also fires when a split tender row is
  // credit so the V10 card has live data to project against.
  const creditQueryEnabled = creditMethodAvailable && (isCredit || creditAmountInSplit > 0);
  const creditBalanceQuery = trpc.customerLedger.getBalance.useQuery(
    { customerId: watchedCustomerId },
    { enabled: creditQueryEnabled, staleTime: 30_000 }
  );
  // a FAILED balance read used to be indistinguishable from a
  // balance of zero: `data` is undefined either way, so a customer $95.000
  // into a $100.000 cupo was drawn as having the whole cupo free. The
  // cashier confirmed against that picture and the server — which re-reads
  // the ledger itself — rejected the sale. Nothing was ever corrupted; the
  // cashier was simply shown a number that was not true and then blamed for
  // it. The projection is unknowable without this read, so the checkout
  // blocks instead of guessing.
  const balanceLoading = creditQueryEnabled && creditBalanceQuery.isLoading;
  const balanceUnavailable = creditQueryEnabled && creditBalanceQuery.isError;
  // Loading and failure are both unknown states. Until the first successful
  // read lands, neither the projected cupo nor the submit decision may use
  // the numeric fallback below as if it were a real zero balance.
  const balanceUnknown = balanceLoading || balanceUnavailable;
  const currentBalance = creditBalanceQuery.data?.balance ?? 0;
  const creditLimit = selectedCustomer?.creditLimit ?? 0;
  // the projection sizes to the credit portion only. Pure
  // legacy credit (single-tender) projects against grandTotal as
  // before; split-credit projects against the credit tender sum so
  // the cashier sees "$150 a crédito" rather than the full "$200".
  const creditProjectionAmount = isCredit
    ? Math.max(0, roundMoney(grandTotal - creditDownPayment))
    : creditAmountInSplit;
  const projectedBalance = roundMoney(currentBalance + creditProjectionAmount);
  const cupoExceeded =
    !balanceUnknown &&
    creditLimit > 0 &&
    creditProjectionAmount > 0 &&
    projectedBalance > creditLimit;
  // Cash that brings a single-tender credit sale back within the cupo, while some credit remains.
  const cupoExcess = cupoExceeded ? roundMoney(projectedBalance - creditLimit) : 0;
  const payableExcess =
    isCredit && !splitMode && cupoExcess < creditProjectionAmount ? cupoExcess : 0;
  // V10 card surfaces whenever the sale carries a credit
  // portion (legacy single-tender OR split with a credit row).
  const showCreditCard = isCredit || creditAmountInSplit > 0;
  const hasCreditTender = showCreditCard;
  const isAcceptedQuotation =
    approvalItems.length > 0 && approvalItems.every(item => !!item.sourceQuotationItemId);
  const hasPriceOverride =
    !isAcceptedQuotation && approvalItems.some(item => isCartPriceOverride(item, activePriceTier));
  const lossPreventionQueryEnabled =
    isOpen &&
    approvalItems.length > 0 &&
    (userRole === 'cashier' || userRole === 'manager' || userRole === 'admin');
  const lossPreventionQuery = trpc.lossPrevention.evaluateCheckout.useQuery(
    {
      items: approvalItems.map(({ productId, unitId, quantity, unitPrice, discount }) => ({
        productId,
        unitId,
        quantity,
        unitPrice,
        discount,
      })),
      discountAmount: approvalDiscountAmount,
      priceTier: activePriceTier,
      ...(approvalSaleId ? { saleId: approvalSaleId } : {}),
    },
    {
      enabled: lossPreventionQueryEnabled,
      // The blocked-hours decision follows tenant wall-clock time. Keep a
      // long-open checkout fresh across a window boundary without trusting
      // the renderer's clock as policy input.
      refetchInterval: lossPreventionQueryEnabled ? 30_000 : false,
      refetchOnWindowFocus: true,
      staleTime: 0,
    }
  );
  const baselineApprovalActions = requiredCheckoutApprovalActions({
    role: userRole,
    // the server-owned policy query decides discount authority.
    hasDiscount: false,
    hasPriceOverride,
    hasCreditTender,
    creditOverrideRequired: hasCreditTender && cupoExceeded,
  });
  const approvalActions = [
    ...new Set([
      ...baselineApprovalActions,
      ...(lossPreventionQuery.data?.requiredActions ?? []).filter(
        action => !(isAcceptedQuotation && action === 'sale_price_override')
      ),
    ]),
  ];
  const approvalContext = useMemo(
    () =>
      buildCheckoutApprovalContext({
        saleId: approvalSaleId,
        items: approvalItems,
        values: {
          customerId:
            customerLocked || approvalSaleId !== null
              ? (approvalCustomerId ?? '')
              : watchedCustomerId,
          paymentMethod,
          amountReceived: receivedValue,
          notes: '',
          tenders: splitMode ? tenders : singleTenders,
          tipAmount,
          tipMethod: tipAmount > 0 ? (tipMethodWatch ?? 'fixed') : null,
          creditOverride: false,
          serviceChargeAmount,
          serviceChargeRate: serviceChargeRate > 0 ? serviceChargeRate : null,
          approvalRequests: [],
        },
        grandTotal,
        discountAmount: approvalDiscountAmount,
        currencyCode,
      }),
    [
      approvalItems,
      approvalDiscountAmount,
      approvalCustomerId,
      approvalSaleId,
      customerLocked,
      receivedValue,
      currencyCode,
      grandTotal,
      paymentMethod,
      serviceChargeAmount,
      serviceChargeRate,
      singleTenders,
      splitMode,
      tenders,
      tipAmount,
      tipMethodWatch,
      watchedCustomerId,
    ]
  );
  const checkoutApprovals = useCheckoutApprovals({
    actions: approvalActions,
    context: approvalContext,
    summaryLabel: t('approval.checkoutSummary', {
      total: formatCurrency(grandTotal, currencyCode),
    }),
    amountByAction: {
      sale_discount: approvalDiscountAmount,
      sale_price_override: grandTotal,
      sale_after_hours: grandTotal,
      credit_sale: approvalContext.creditAmount,
      credit_override: approvalContext.creditAmount,
    },
    currencyCode,
  });

  // A cash part typed for an earlier credit attempt must not come back with the next one.
  useEffect(() => {
    if (paymentMethod !== 'credit' && (Number(form.getValues('creditDownPayment')) || 0) !== 0) {
      form.setValue('creditDownPayment', 0, { shouldDirty: true, shouldValidate: false });
    }
  }, [form, paymentMethod]);

  useEffect(() => {
    if (paymentMethod !== 'credit' || creditMethodAvailable) {
      return;
    }

    form.setValue('paymentMethod', 'cash', {
      shouldDirty: true,
      shouldValidate: true,
    });
    form.setValue('creditOverride', false, {
      shouldDirty: true,
      shouldValidate: false,
    });
  }, [creditMethodAvailable, form, paymentMethod]);

  function handleTipPreset(percentage: number): void {
    // Percentage base is the authoritative checkout total after promotions
    // before tip is layered on. This is the customer-facing "what I
    // owe" amount and matches the LATAM hospitality convention.
    const nextAmount = percentOf(checkoutBaseTotal, percentage);
    syncPaymentInputsForTip(nextAmount);
    form.setValue('tipAmount', nextAmount, { shouldDirty: true, shouldValidate: false });
    form.setValue('tipMethod', percentage === 0 ? null : 'percentage', { shouldDirty: true });
  }

  function syncPaymentInputsForTip(nextTipAmount: number): void {
    const previousGrandTotal = grandTotal;
    // service charge is fixed for the cart; only the tip
    // delta moves grandTotal across calls. Including it keeps the
    // auto-sync of amountReceived / first tender consistent.
    const nextGrandTotal = resolvePayableTotal(
      checkoutBaseTotal + serviceChargeAmount + nextTipAmount,
      currencyCode,
      effectiveCashRoundingStep
    ).total;

    if (splitMode) {
      const currentTenders = form.getValues('tenders');
      const firstTenderAmount = Number(currentTenders[0]?.amount) || 0;
      if (
        currentTenders.length === 1 &&
        Math.abs(firstTenderAmount - previousGrandTotal) < TENDER_SUM_EPSILON
      ) {
        form.setValue('tenders.0.amount', nextGrandTotal, {
          shouldDirty: true,
          shouldValidate: false,
        });
      }
      return;
    }

    if (paymentMethod === 'credit') {
      return;
    }

    const currentAmountReceived = Number(form.getValues('amountReceived')) || 0;
    if (Math.abs(currentAmountReceived - previousGrandTotal) < TENDER_SUM_EPSILON) {
      form.setValue('amountReceived', nextGrandTotal, {
        shouldDirty: true,
        shouldValidate: false,
      });
    }
  }

  // The quote may already be warm in React Query on the first render. Seed
  // this ref from the form's pre-quote default, not from the rendered quote,
  // so the synchronization effect still moves amountReceived from the stale
  // cart total to the cached authoritative total.
  const previousGrandTotalRef = useRef(roundMoney(total + initialServiceChargeAmount));
  useEffect(() => {
    const previousGrandTotal = previousGrandTotalRef.current;
    previousGrandTotalRef.current = grandTotal;
    if (Math.abs(previousGrandTotal - grandTotal) < TENDER_SUM_EPSILON) {
      return;
    }

    if (splitMode) {
      const currentTenders = form.getValues('tenders');
      const firstTenderAmount = Number(currentTenders[0]?.amount) || 0;
      if (
        currentTenders.length === 1 &&
        Math.abs(firstTenderAmount - previousGrandTotal) < TENDER_SUM_EPSILON
      ) {
        form.setValue('tenders.0.amount', grandTotal, {
          shouldDirty: true,
          shouldValidate: false,
        });
      }
      return;
    }

    if (paymentMethod !== 'credit') {
      const currentAmountReceived = Number(form.getValues('amountReceived')) || 0;
      if (Math.abs(currentAmountReceived - previousGrandTotal) < TENDER_SUM_EPSILON) {
        form.setValue('amountReceived', grandTotal, {
          shouldDirty: true,
          shouldValidate: false,
        });
      }
    }
  }, [form, grandTotal, paymentMethod, splitMode]);

  function handleEnableSplit(): void {
    if (splitMode) {
      return;
    }
    setSplitMode(true);
    // Credit becomes a split row; a leftover credit method would price approvals at the whole total.
    if (form.getValues('paymentMethod') === 'credit') {
      form.setValue('paymentMethod', 'cash', { shouldDirty: true });
    }
    // Seed a first tender row so the cashier only needs to add the remainder.
    tenderFields.append({ method: 'cash', amount: grandTotal, reference: '' });
  }

  function handleDisableSplit(): void {
    if (!splitMode) {
      return;
    }
    setSplitMode(false);
    tenderFields.replace([]);
  }

  const splitIsValid =
    splitMode &&
    (tenders.length >= 2 ||
      (tenders.length === 1 &&
        (tenders[0]?.method === 'loyalty' || tenders[0]?.method === 'store_credit'))) &&
    Math.abs(tenderDelta) < TENDER_SUM_EPSILON &&
    tendersAreAllPositive &&
    customerValueTenderError === null;

  // Mirrors the server: a whole-unit currency takes no cents in a tender or cash received.
  const offUnitTender = (
    splitMode
      ? tenders.map(tender => Number(tender.amount) || 0)
      : [...(isCash ? [amountReceivedValue] : []), creditDownPayment]
  ).some(amount => roundPayable(amount, currencyCode) !== roundMoney(amount));

  const canSubmit =
    !offUnitTender &&
    !isSaving &&
    !promotionQuoteLoading &&
    !promotionQuoteUnavailable &&
    (!promotionPricingEnabled || promotionQuote.data !== undefined) &&
    (!splitMode || splitIsValid) &&
    // never let a credit sale be confirmed against a projection we
    // could not compute. Cash-only checkouts are untouched (the query is
    // disabled, so balanceUnknown is false).
    !balanceUnknown &&
    checkoutApprovals.allApproved &&
    (!lossPreventionQueryEnabled ||
      (!lossPreventionQuery.isFetching && lossPreventionQuery.error === null)) &&
    !(hasCreditTender && creditBalanceQuery.isLoading) &&
    !creditDownPaymentInvalid &&
    (!isTransfer || transferReferenceValid) &&
    // Pharmacy policy is authoritative and fail-closed. Ordinary retail
    // carts return an empty requirement list and pass without UI cost.
    !pharmacyCheckoutLoading &&
    !pharmacyCheckoutUnavailable &&
    pharmacyCheckoutReady;

  const handleSubmit = form.handleSubmit(values => {
    // A held/repeated F1 (or Enter) fires requestSubmit() straight at the
    // form, bypassing the disabled footer button — without this guard a
    // single checkout can submit twice with two distinct idempotency
    // envelopes and double-charge the sale.
    // requestSubmit also bypasses the footer's disabled state
    // while policy evaluation or an exact approval is still outstanding.
    if (!canSubmit) {
      return;
    }
    const sanitizedTip = Math.max(0, Number(values.tipAmount) || 0);
    // /  — admins opt into an override directly;
    // non-admins may carry it only when this exact checkout has an approved
    // credit_override request. Stale form state cannot elevate a later cart.
    // also accept override when split mode carries a
    // credit tender ("apartado"). Non-credit sales (split or single)
    // never pass override through.
    const hasSplitCredit = splitMode && values.tenders.some(tender => tender.method === 'credit');
    const hasApprovedCreditOverride = checkoutApprovals.approvalRequests.some(
      approval => approval.action === 'credit_override'
    );
    const sanitizedOverride =
      (isAdmin || hasApprovedCreditOverride) &&
      (values.paymentMethod === 'credit' || hasSplitCredit)
        ? values.creditOverride || hasApprovedCreditOverride
        : false;
    const { invoiceRequested, invoiceBuyer, ...submittedValues } = values;
    delete submittedValues.creditDownPayment;
    delete submittedValues.transferReference;
    delete submittedValues.transferDestinationId;
    return onSubmit({
      ...submittedValues,
      electronicInvoice: buildElectronicInvoiceRequest(electronicInvoice.available, {
        invoiceRequested,
        invoiceBuyer,
      }),
      customerId: customerLocked ? (approvalCustomerId ?? '') : values.customerId,
      tenders: splitMode
        ? values.tenders.map(tender => ({
            ...tender,
            ...(tender.method === 'loyalty'
              ? { loyaltyPoints: Number(tender.loyaltyPoints) }
              : { loyaltyPoints: undefined }),
          }))
        : singleTenders,
      amountReceived: receivedValue,
      tipAmount: sanitizedTip,
      tipMethod: sanitizedTip > 0 ? (values.tipMethod ?? 'fixed') : null,
      // service charge is derived from the prop rate, not
      // operator-editable, so submit always carries the freshly
      // computed pair. `serviceChargeRate: null` signals "no charge
      // configured" to the server.
      serviceChargeAmount,
      serviceChargeRate: serviceChargeRate > 0 ? serviceChargeRate : null,
      creditOverride: sanitizedOverride,
      approvalRequests: checkoutApprovals.approvalRequests,
      pharmacyEvidenceIds,
      ...(promotionPricingEnabled && promotionQuote.data
        ? {
            promotionFingerprint: promotionQuote.data.fingerprint,
            promotionTotal: promotionQuote.data.total,
          }
        : {}),
    });
  });

  useEffect(() => {
    if (!isOpen) {
      pendingFastCashFocusRef.current = false;
      return;
    }
    if (!canSubmit || !pendingFastCashFocusRef.current) {
      return;
    }

    const confirmButton = document.getElementById(
      'sale-payment-confirm'
    ) as HTMLButtonElement | null;
    if (confirmButton && !confirmButton.disabled) {
      confirmButton.focus();
      pendingFastCashFocusRef.current = false;
    }
  }, [canSubmit, isOpen]);

  const checkoutApprovalState = {
    ...checkoutApprovals,
    isLoading: checkoutApprovals.isLoading || lossPreventionQuery.isFetching,
    error: checkoutApprovals.error ?? lossPreventionQuery.error,
    refetch: async () => {
      await Promise.all([
        checkoutApprovals.refetch(),
        ...(lossPreventionQueryEnabled ? [lossPreventionQuery.refetch()] : []),
      ]);
    },
  };

  const presetActive = (percentage: number): boolean => {
    // Zero-tip state — regardless of which method last touched the
    // form, the "No tip" preset reads as active so the cashier sees
    // an unambiguous baseline.
    if (tipAmount === 0) {
      return percentage === 0;
    }
    if (tipMethodWatch !== 'percentage') {
      return false;
    }
    return Math.abs(tipAmount - percentOf(checkoutBaseTotal, percentage)) < TENDER_SUM_EPSILON;
  };

  const appliedPromotions = useMemo(() => {
    const byId = new Map<
      string,
      { id: string; name: string; discountAmount: number; source: 'manual' | 'expiry' }
    >();
    for (const line of promotionQuote.data?.lines ?? []) {
      for (const promotion of line.promotions) {
        const current = byId.get(promotion.promotionId);
        byId.set(promotion.promotionId, {
          id: promotion.promotionId,
          name: promotion.name,
          discountAmount: roundMoney((current?.discountAmount ?? 0) + promotion.discountAmount),
          source: promotion.source,
        });
      }
    }
    return [...byId.values()];
  }, [promotionQuote.data]);

  return {
    form,
    tenderFields,
    splitMode,
    checkoutBaseTotal,
    serviceChargeAmount,
    tipAmount,
    grandTotal,
    roundingAdjustment,
    amountReceivedValue,
    change,
    outstanding,
    paymentMethod,
    isCash,
    isCredit,
    isTransfer,
    transferReferenceValid,
    isAdmin,
    creditMethodAvailable,
    selectedCustomer,
    customerAttached: watchedCustomerId.length > 0,
    electronicInvoice,
    promotionQuoteLoading,
    promotionQuoteUnavailable,
    promotionQuoteStockError,
    promotionDiscountAmount:
      promotionQuoteEnabled && promotionQuote.data
        ? promotionQuote.data.promotionDiscountAmount
        : 0,
    appliedPromotions,
    retryPromotionQuote: () => void promotionQuote.refetch(),
    customerValueLoading,
    customerValueUnavailable,
    customerValueTenderError,
    loyaltyPointsBalance,
    loyaltyRedemptionEnabled,
    loyaltyValuePerPoint,
    storeCreditBalance,
    retryCustomerValue: () => void customerValueQuery.refetch(),
    creditDownPayment,
    creditDownPaymentInvalid,
    creditProjectionAmount,
    payableExcess,
    payExcess: () =>
      form.setValue('creditDownPayment', roundMoney(creditDownPayment + payableExcess), {
        shouldDirty: true,
      }),
    currentBalance,
    creditLimit,
    projectedBalance,
    cupoExceeded,
    showCreditCard,
    balanceLoading,
    // the card renders the inline error + retry from these.
    balanceUnavailable,
    retryBalance: () => void creditBalanceQuery.refetch(),
    pharmacyCheckout: {
      enabled: pharmacyCheckoutEnabled,
      isLoading: pharmacyCheckoutLoading,
      isUnavailable: pharmacyCheckoutUnavailable,
      countryCode: pharmacyCheckoutQuery.data?.countryCode ?? null,
      businessDate: pharmacyCheckoutQuery.data?.businessDate ?? null,
      customerValid: pharmacyCheckoutQuery.data?.customerValid ?? null,
      canApproveEvidence: pharmacyCheckoutQuery.data?.canApproveEvidence ?? false,
      requirements: pharmacyRequirements,
      selectedEvidenceIds: pharmacyEvidenceIds,
      ready: pharmacyCheckoutReady,
      toggleEvidence: togglePharmacyEvidence,
      selectEvidence: (id: string) => togglePharmacyEvidence(id, true),
      refetch: async () => {
        await pharmacyCheckoutQuery.refetch();
      },
    },
    checkoutApprovals: checkoutApprovalState,
    tenderSum,
    tenderDelta,
    offUnitTender,
    splitIsValid,
    canSubmit,
    handleSubmit,
    handleTipPreset,
    syncPaymentInputsForTip,
    handleEnableSplit,
    handleDisableSplit,
    presetActive,
    setTransferPresentation,
  };
}
