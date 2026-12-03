/**
 * Type contract for the sale payment modal.
 *
 * extracted verbatim from the former single-file
 * `SalePaymentModal.tsx` (1048 LOC) during the megafile decomposition. The
 * shell re-exports `SaleTipMethod` / `SalePaymentTenderValue` /
 * `SalePaymentValues` so the sibling importers (SalesModals, SalesPage,
 * checkoutPayment) resolve the same names at the same path.
 *
 * @module features/sales/salePaymentModal.types
 */
import type { Customer, PaymentMethod } from '@/types';
import type {
  CheckoutApprovalAction,
  CheckoutApprovalItem,
} from '@puntovivo/shared/checkout-approval';
import type { SaleCartItem } from './saleCart';

/**
 * Fresh checkout quote input. Approval hashing deliberately consumes only
 * the financial CheckoutApprovalItem fields, while the authoritative quote
 * also needs the exact tax choices and serial identities that completion
 * will validate.
 */
export type SalePaymentQuoteItem = CheckoutApprovalItem &
  Partial<
    Pick<
      SaleCartItem,
      | 'taxRate'
      | 'taxComponents'
      | 'serialIds'
      | 'priceEdited'
      | 'sourceQuotationItemId'
      | 'tierPrices'
      | 'catalogUnitPrice'
      | 'catalogUnitPrice2'
      | 'catalogUnitPrice3'
      | 'isBaseUnit'
      | 'unitEquivalence'
      | 'pharmacyClassification'
    >
  >;

// split-tender method now mirrors PaymentMethod so a sale
// can mix instant tenders with a credit portion ("apartado"). The
// modal still gates the credit option behind canLendCredit + an
// attached customer; the server enforces the same gate at the router
// and rejects credit tenders without a customerId via Zod refine.
export type SplitTenderMethod = PaymentMethod;

// propina tip method. `null` (the default) means the
// operator did not capture a tip; the server interprets that the same
// as `tipAmount: 0`.
export type SaleTipMethod = 'percentage' | 'fixed';

export interface SalePaymentTenderValue {
  method: SplitTenderMethod;
  amount: number;
  reference: string;
  /** Whole points whose server-priced value equals amount. Loyalty only. */
  loyaltyPoints?: number | undefined;
  /** Configured site transfer destination ID for transfer tenders. */
  transferDestinationId?: string | undefined;
  /** Static QR presentation shown for this transfer. Transfer tenders only. */
  presentationId?: string | undefined;
}

/** Identity of the store QR presentation the register is showing. */
export interface SaleTransferPresentation {
  destinationId: string;
  amount: number;
  id: string;
}

export interface SaleElectronicInvoiceBuyer {
  name: string;
  identificationTypeCode: string;
  identificationNumber: string;
  email?: string | undefined;
}

/** Form state behind the "customer asked for an electronic invoice" selector. */
export interface ElectronicInvoiceFormValues {
  invoiceRequested?: boolean | undefined;
  invoiceBuyer?: Required<SaleElectronicInvoiceBuyer> | undefined;
}

export interface SalePaymentValues extends ElectronicInvoiceFormValues {
  customerId: string;
  paymentMethod: PaymentMethod;
  amountReceived: number;
  notes: string;
  /**
   * Optional multi-tender breakdown. When non-empty, the server ignores
   * `paymentMethod` + `amountReceived` for persistence and uses this list.
   */
  tenders: SalePaymentTenderValue[];
  /**
   * tip / propina captured at checkout. `tipAmount` rolls
   * into the persisted total server-side, so split-tender Σ and
   * single-tender `amountReceived` are compared against `total + tip`.
   * `tipMethod` is informational (`percentage` if the operator clicked
   * a preset, `fixed` if they typed a custom amount, `null` when the
   * tip is zero).
   */
  tipAmount: number;
  tipMethod: SaleTipMethod | null;
  /**
   * /  — credit-limit override. Admins opt in
   * directly; cashiers and managers can only submit true with a matching,
   * payload-bound admin approval that the server consumes atomically.
   */
  creditOverride: boolean;
  /** Cash paid now on a credit sale; the rest goes on the customer's account. */
  creditDownPayment?: number | undefined;
  /** Last digits or reference of a single transfer; it travels as that tender's reference. */
  transferReference?: string | undefined;
  /** Selected site transfer destination ID for a single transfer tender. */
  transferDestinationId?: string | undefined;
  /**
   * restaurant service charge / propina sugerida. Auto
   * applied from the tenant's `serviceChargeRate` (a per-tenant
   * percentage). `serviceChargeAmount` rolls into the persisted total
   * after tip so split-tender Σ + single-tender `amountReceived`
   * compare against `total + tip + service`. `serviceChargeRate` is
   * the percentage active at submit time (null when disabled).
   */
  serviceChargeAmount: number;
  serviceChargeRate: number | null;
  /** One approved, payload-bound request per sensitive checkout action. */
  approvalRequests?:
    | Array<{
        action: CheckoutApprovalAction;
        requestId: string;
      }>
    | undefined;
  /** Exact authoritative promotion quote accepted by this checkout. */
  promotionFingerprint?: string | undefined;
  /** UI-only authoritative base total paired with promotionFingerprint. */
  promotionTotal?: number | undefined;
  /** Exact approved prescription records the sale may consume atomically. */
  pharmacyEvidenceIds?: string[] | undefined;
  /** Submitted only when the buyer asked for an electronic invoice. */
  electronicInvoice?: { buyer: SaleElectronicInvoiceBuyer } | undefined;
}

/** A single payment method, or the split-tender mode. */
export type InitialTender = 'cash' | 'card' | 'transfer' | 'credit' | 'split';

export interface SalePaymentModalProps {
  isOpen: boolean;
  total: number;
  customers: Customer[];
  isSaving: boolean;
  error: string | null;
  /**
   * tenant-configured service charge percentage (0–30). The
   * modal hides the entire service section when this is 0; when > 0 it
   * auto-applies `total × rate / 100` as a read-only line and folds it
   * into the grand total. Defaults to 0 so non-restaurant tenants pay
   * zero contract cost.
   */
  serviceChargeRate?: number | undefined;
  /** Optional tenant cash-only coin rounding step (e.g. 50 in COP). */
  cashRoundingStep?: number | null | undefined;
  /**
   * /  — caller's role drives credit-method gating.
   * Cashiers, managers, and admins can select credit with a customer;
   * cashiers request manager approval and non-admin cupo overrides request
   * admin approval. Viewers and unknown roles cannot select credit.
   */
  userRole?: 'admin' | 'manager' | 'cashier' | 'viewer' | undefined;
  /** immutable financial inputs used to bind one-time grants. */
  approvalSaleId?: string | null | undefined;
  approvalCustomerId?: string | null | undefined;
  /** Freeze the picker to approvalCustomerId for resumed/quotation checkout. */
  customerLocked?: boolean | undefined;
  /** Display label when the frozen customer is outside the active catalog query. */
  lockedCustomerName?: string | null | undefined;
  approvalItems?: SalePaymentQuoteItem[] | undefined;
  /** Impoconsumo included in `total`, shown under it. */
  consumptionTaxAmount?: number | undefined;
  approvalDiscountAmount?: number | undefined;
  /** Accepted quotations keep frozen prices and never request live promotions. */
  promotionPricingEnabled?: boolean | undefined;
  currencyCode?: string | undefined;
  /**
   * observable counter that triggers the fast-cash flow
   * while opening the modal or while it is already open. The parent
   * increments this on every F2 press; `0` means normal F1 open.
   * The modal re-applies the exact amount + Confirm focus on each
   * change, and captures the mount-time baseline so it never
   * double-fires on the initial render.
   */
  fastCashTrigger?: number | undefined;
  /** Cash handed over with the fast-cash signal; null means the exact total. */
  fastCashAmount?: number | null | undefined;
  /** Tender chosen on the ticket before opening; the modal starts on it. */
  initialMethod?: InitialTender | undefined;
  /**
   * explicit cashier-flow focus target. The payment drawer
   * restores focus here after cancel, Escape, backdrop close, or a
   * successful checkout instead of relying on whichever opener happened
   * to be active.
   */
  restoreFocusTo?: (() => HTMLElement | null) | undefined;
  /** Current explicit tier of the active cart. */
  activePriceTier?: 1 | 2 | 3 | undefined;
  /** Accepted quotations cannot add discretionary charges to frozen totals. */
  allowTip?: boolean | undefined;
  /** Explicitly reprice the active cart after the cashier accepts the suggestion. */
  onCustomerPriceTierChange?: ((tier: 1 | 2 | 3) => void) | undefined;
  onClose: () => void;
  onSubmit: (values: SalePaymentValues) => Promise<void>;
}
