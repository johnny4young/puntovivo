/**
 * Sales Zod Schemas
 *
 * Input/output validation schemas for sales tRPC procedures
 *
 * @module trpc/schemas/sales
 */

import { z } from 'zod';
import { checkoutApprovalActionEnum } from '@puntovivo/shared/checkout-approval';
import { emailField, paginationInput } from './common.js';

// ============================================================================
// Enums
// ============================================================================

export const paymentMethodEnum = z.enum([
  'cash',
  'card',
  'transfer',
  'credit',
  'loyalty',
  'store_credit',
  'other',
]);
// split-tender method enum mirrors paymentMethodEnum so a single
// sale can mix instant tenders (cash / card / transfer / other) with a
// credit portion that lands as an IOU on `customer_ledger_entries`. The
// "all-or-nothing" credit restriction shipped in  was the only thing
// blocking apartado / layaway; the resolver now sums credit tenders and
// fires the limit invariant + ledger hook for that portion only.
export const splitPaymentMethodEnum = paymentMethodEnum;
export const paymentStatusEnum = z.enum([
  'pending',
  'paid',
  'partial',
  'partially_refunded',
  'refunded',
]);
const completablePaymentStatusEnum = z.enum(['pending', 'paid', 'partial']);
export const saleStatusEnum = z.enum(['draft', 'completed', 'cancelled', 'voided']);

// ============================================================================
// Input Schemas
// ============================================================================

export const saleItemInput = z
  .object({
    productId: z.string().min(1, 'Product ID is required'),
    unitId: z.string().min(1, 'Unit ID is required'),
    quantity: z.number().positive('Quantity must be greater than zero'),
    unitPrice: z.number().min(0, 'Unit price must be non-negative'),
    discount: z.number().min(0).max(100).default(0),
    // Compatibility summary for up to four normalized components. A real
    // single-rate override is still policy-checked against the tenant catalog;
    // values above 100 are accepted only when they equal the stored aggregate.
    taxRate: z.number().min(0).max(400).optional(),
    taxComponents: z
      .array(z.object({ vatRateId: z.string().min(1) }).strict())
      .min(1)
      .max(4)
      .superRefine((components, ctx) => {
        const ids = components.map(component => component.vatRateId);
        if (new Set(ids).size !== ids.length) {
          ctx.addIssue({ code: 'custom', message: 'Tax components must be unique' });
        }
      })
      .optional(),
    // per-line modifier ("sin cebolla", "extra queso").
    // 280-char cap mirrors restaurantTables.notes. Empty / whitespace
    // strings collapse to null at the resolver to keep the column
    // semantically two-state: present (real note) or absent.
    notes: z.string().trim().max(280).nullable().optional(),
    serialIds: z.array(z.string().min(1)).max(100).optional(),
    /** Required on a quotation-backed cart so every frozen line is matched once. */
    sourceQuotationItemId: z.string().min(1).optional(),
  })
  .strict();

export const listSalesInput = paginationInput.extend({
  customerId: z.string().optional(),
  status: saleStatusEnum.optional(),
  paymentStatus: paymentStatusEnum.optional(),
  fromDate: z.string().optional(),
  toDate: z.string().optional(),
});

export const getSaleInput = z.object({
  id: z.string().min(1, 'ID is required'),
});

export const findSaleByReceiptInput = z.object({
  code: z.string().trim().min(1).max(512),
});

/**
 * One tender applied to a sale. Split-payment sales supply an array of these;
 * single-tender sales use the legacy `paymentMethod` + `amountReceived`
 * fields, which the server normalizes into a single payment row. Credit sales
 * stay on the legacy path until adds on-account balances and abonos.
 */
export const salePaymentInput = z
  .object({
    method: splitPaymentMethodEnum,
    amount: z
      .number()
      .finite('Amount must be a finite number')
      .positive('Amount must be greater than zero'),
    reference: z.string().trim().max(120).optional(),
    /** Required for loyalty and forbidden for every other tender. */
    loyaltyPoints: z.number().int().positive().optional(),
    /** Optional site transfer destination (Nequi, Daviplata, Bre-B, bank) for transfer tenders. */
    transferDestinationId: z.string().trim().min(1).max(128).optional(),
    /**
     * Static QR presentation the register showed for this transfer. Only the
     * id travels: the amount and destination are re-read server-side, so a
     * client cannot latch a tender onto someone else's presentation.
     */
    presentationId: z.string().trim().min(1).max(64).optional(),
  })
  .strict()
  .superRefine((value, ctx) => {
    if (value.presentationId !== undefined && value.method !== 'transfer') {
      ctx.addIssue({
        code: 'custom',
        path: ['presentationId'],
        message: 'Only transfer tenders carry a QR presentation',
      });
    }
    if ((value.method === 'loyalty') !== (value.loyaltyPoints !== undefined)) {
      ctx.addIssue({
        code: 'custom',
        path: ['loyaltyPoints'],
        message: 'Loyalty tenders require a positive whole-points amount',
      });
    }
    if (value.method !== 'transfer' && value.transferDestinationId !== undefined) {
      ctx.addIssue({
        code: 'custom',
        path: ['transferDestinationId'],
        message: 'Transfer destination is only allowed on transfer tenders',
      });
    }
  });

export const checkoutApprovalReferenceInput = z
  .object({
    action: z.enum(checkoutApprovalActionEnum),
    requestId: z.string().trim().min(1),
  })
  .strict();

const checkoutApprovalReferencesInput = z
  .array(checkoutApprovalReferenceInput)
  .max(checkoutApprovalActionEnum.length)
  .superRefine((references, ctx) => {
    const actions = new Set<string>();
    for (const [index, reference] of references.entries()) {
      if (actions.has(reference.action)) {
        ctx.addIssue({
          code: 'custom',
          path: [index, 'action'],
          message: 'Approval actions must be unique',
        });
      }
      actions.add(reference.action);
    }
  });

const promotionFingerprintInput = z.string().regex(/^[a-f0-9]{64}$/);
export const MAX_PHARMACY_EVIDENCE_IDS_PER_SALE = 200;
const pharmacyEvidenceIdsInput = z
  .array(z.string().min(1))
  // A completed sale accepts up to 200 lines. Prescription evidence can be
  // distinct per regulated product (or split across partial authorizations),
  // so the transport boundary must not reject a cart the pharmacy preflight
  // has already accepted.
  .max(MAX_PHARMACY_EVIDENCE_IDS_PER_SALE)
  .superRefine((ids, ctx) => {
    if (new Set(ids).size !== ids.length) {
      ctx.addIssue({ code: 'custom', message: 'Prescription evidence ids must be unique' });
    }
  });

/**
 * The buyer asked for a factura electrónica de venta instead of the POS
 * equivalent document. Only the data Res. DIAN 227/2025 art. 1.5.1.12.3 allows.
 */
export const electronicInvoiceRequestInput = z
  .object({
    buyer: z
      .object({
        name: z.string().trim().min(1).max(200),
        identificationTypeCode: z
          .string()
          .trim()
          .regex(/^\d{2}$/),
        identificationNumber: z.string().trim().min(1).max(30),
        email: emailField().optional(),
      })
      .strict(),
  })
  .strict();

/**
 * restaurant tip / propina method enum. `tipAmount` defaults
 * to 0 so retail tenants that ignore the input pay no contract cost.
 * The cross-field `.refine()` below rejects the "method picked, amount
 * zeroed by stale form" bug.
 */
export const tipMethodEnum = z.enum(['percentage', 'fixed']);

export const createSaleInput = z
  .object({
    customerId: z.string().optional(),
    /** Explicit operator-selected catalog tier. Omit for legacy customer-tier behavior. */
    priceTier: z.union([z.literal(1), z.literal(2), z.literal(3)]).optional(),
    /** Accepted quotation converted atomically by this completed sale. */
    sourceQuotationId: z.string().min(1).optional(),
    /** Return linked atomically to this independent replacement sale. */
    sourceReturnId: z.string().min(1).optional(),
    // Keep the authoritative mutation aligned with promotion/pharmacy
    // preflight. Besides avoiding a UI-success/server-surprise boundary, the
    // finite cap bounds transaction, tax, lot and outbox work per command.
    items: z.array(saleItemInput).min(1, 'At least one item is required').max(200),
    paymentMethod: paymentMethodEnum.default('cash'),
    // Refund statuses are derived exclusively from normalized return rows.
    // Accepting them on creation would produce stock/cash effects with no
    // corresponding return evidence and make every downstream report lie.
    paymentStatus: completablePaymentStatusEnum.default('pending'),
    status: saleStatusEnum.default('completed'),
    notes: z.string().optional(),
    amountReceived: z.number().min(0).optional(),
    discountAmount: z.number().min(0).default(0),
    tipAmount: z.number().min(0).default(0),
    tipMethod: tipMethodEnum.optional(),
    /**
     * restaurant service charge / propina sugerida. Driven
     * by `tenants.settings.restaurant.serviceChargeRate`; the server
     * re-validates `serviceChargeAmount ≈ subtotal × rate / 100` to
     * reject stale-form drift. `serviceChargeRate` (0–30%) is echoed
     * onto the row so reporting can reconstruct what was active.
     */
    serviceChargeAmount: z.number().min(0).default(0),
    serviceChargeRate: z.number().min(0).max(30).optional(),
    /**
     * optional multi-tender list. When present, the
     * server validates Σ(amount) ≈ total and persists a row per tender. The
     * legacy `paymentMethod` + `amountReceived` pair is ignored for
     * persistence in this mode but still echoed onto `sales.paymentMethod`
     * using the dominant tender so legacy consumers keep rendering.
     */
    payments: z.array(salePaymentInput).max(20).optional(),
    /**
     * optional restaurant table the draft is being opened on.
     * Server validates the row belongs to the active tenant and is active
     * before persisting the FK. Non-restaurant callers omit it.
     */
    tableId: z.string().min(1).optional(),
    /**
     * /  — credit-limit override. Admins carry direct
     * authority; non-admin checkout completions must include the exact
     * credit_override request that the sale transaction consumes.
     */
    creditOverride: z.boolean().optional(),
    /** one action-specific, one-time approval per cashier gate. */
    approvalRequests: checkoutApprovalReferencesInput.optional(),
    /** local cart start; server bounds it against completion time. */
    checkoutStartedAt: z.string().datetime({ offset: true }).optional(),
    /** Exact server quote accepted by a promotions-aware client. */
    promotionFingerprint: promotionFingerprintInput.optional(),
    /** Approved prescription evidence consumed only by a completed sale. */
    pharmacyEvidenceIds: pharmacyEvidenceIdsInput.optional(),
    electronicInvoice: electronicInvoiceRequestInput.optional(),
  })
  .strict()
  .refine(value => !value.tipMethod || (value.tipAmount ?? 0) > 0, {
    message: 'tipMethod requires a positive tipAmount',
    path: ['tipAmount'],
  })
  .refine(value => value.serviceChargeRate === undefined || (value.serviceChargeAmount ?? 0) > 0, {
    message: 'serviceChargeRate requires a positive serviceChargeAmount',
    path: ['serviceChargeAmount'],
  })
  .refine(value => value.electronicInvoice === undefined || value.status === 'completed', {
    message: 'An electronic invoice can only be requested by a completed sale',
    path: ['electronicInvoice'],
  })
  .refine(value => value.sourceQuotationId === undefined || value.status === 'completed', {
    message: 'Quotation conversion requires a completed sale',
    path: ['status'],
  })
  .refine(value => value.sourceReturnId === undefined || value.status === 'completed', {
    message: 'Exchange linking requires a completed sale',
    path: ['status'],
  })
  .refine(value => value.promotionFingerprint === undefined || value.status === 'completed', {
    message: 'Promotion quotes can only be consumed by completed sales',
    path: ['promotionFingerprint'],
  })
  .refine(value => !value.pharmacyEvidenceIds?.length || value.status === 'completed', {
    message: 'Prescription evidence can only be consumed by a completed sale',
    path: ['pharmacyEvidenceIds'],
  })
  .refine(
    value => value.promotionFingerprint === undefined || value.sourceQuotationId === undefined,
    {
      message: 'Accepted quotations cannot be dynamically repriced',
      path: ['promotionFingerprint'],
    }
  )
  .refine(
    value =>
      value.sourceQuotationId === undefined ||
      value.items.every(item => item.sourceQuotationItemId !== undefined),
    {
      message: 'Quotation conversion requires an identity for every line',
      path: ['items'],
    }
  )
  .refine(
    value =>
      !value.payments?.some(
        payment => payment.method === 'loyalty' || payment.method === 'store_credit'
      ) ||
      (value.customerId !== undefined && value.customerId.length > 0),
    {
      message: 'Loyalty and store-credit tenders require a customer',
      path: ['customerId'],
    }
  )
  .refine(
    value =>
      !['loyalty', 'store_credit'].includes(value.paymentMethod) ||
      (value.payments !== undefined && value.payments.length > 0),
    {
      message: 'Customer-value tenders must be itemized in payments',
      path: ['payments'],
    }
  )
  .refine(
    value =>
      value.paymentMethod !== 'credit' ||
      (value.customerId !== undefined && value.customerId.length > 0),
    {
      message: 'Credit sales require a customer to be attached',
      path: ['customerId'],
    }
  )
  // split tender may include a credit portion; require customer.
  .refine(
    value =>
      !value.payments?.some(p => p.method === 'credit') ||
      (value.customerId !== undefined && value.customerId.length > 0),
    {
      message: 'Credit sales require a customer to be attached',
      path: ['customerId'],
    }
  );

export const updateSaleInput = z
  .object({
    id: z.string().min(1, 'ID is required'),
    paymentMethod: paymentMethodEnum.optional(),
    // Only the return command may transition a sale into a refund status.
    paymentStatus: completablePaymentStatusEnum.optional(),
    notes: z.string().nullable().optional(),
  })
  .strict();

export const dianNcCorrectionConceptEnum = z.enum(['1', '2', '3', '4', '5', '6']);

export const voidSaleInput = z
  .object({
    id: z.string().min(1, 'ID is required'),
    reason: z.string().trim().max(500).optional(),
    // Full sale annulment always maps to DIAN concept code 2.
    correctionConceptCode: z.literal('2').optional(),
    approvalRequestId: z.string().min(1).optional(),
  })
  .strict();

const returnSaleLineInput = z
  .object({
    saleItemId: z.string().min(1),
    quantity: z.number().finite().positive(),
    lotAllocations: z
      .array(
        z
          .object({
            saleItemLotId: z.string().min(1),
            quantity: z.number().finite().positive(),
          })
          .strict()
      )
      .max(100)
      .optional(),
    serialIds: z.array(z.string().min(1)).max(100).optional(),
  })
  .strict();

const returnSelectionShape = {
  id: z.string().min(1, 'ID is required'),
  items: z.array(returnSaleLineInput).min(1).max(200).optional(),
  destination: z.enum(['original', 'store_credit']).optional(),
};

const returnExternalReferencesInput = z
  .array(
    z
      .object({
        salePaymentId: z.string().min(1).nullable(),
        reference: z.string().trim().min(1).max(120),
      })
      .strict()
  )
  .max(20)
  .optional();

function validateReturnSelection(
  value: {
    items?: z.infer<typeof returnSaleLineInput>[] | undefined;
    externalReferences?: Array<{ salePaymentId: string | null; reference: string }> | undefined;
  },
  ctx: z.RefinementCtx
) {
  const lineIds = value.items?.map(item => item.saleItemId) ?? [];
  if (new Set(lineIds).size !== lineIds.length) {
    ctx.addIssue({ code: 'custom', path: ['items'], message: 'Return lines must be unique' });
  }
  for (const [index, line] of (value.items ?? []).entries()) {
    const lotIds = line.lotAllocations?.map(allocation => allocation.saleItemLotId) ?? [];
    if (new Set(lotIds).size !== lotIds.length) {
      ctx.addIssue({
        code: 'custom',
        path: ['items', index, 'lotAllocations'],
        message: 'Return lots must be unique',
      });
    }
    if (line.serialIds && new Set(line.serialIds).size !== line.serialIds.length) {
      ctx.addIssue({
        code: 'custom',
        path: ['items', index, 'serialIds'],
        message: 'Return serials must be unique',
      });
    }
  }
  const paymentKeys =
    value.externalReferences?.map(reference => reference.salePaymentId ?? '__legacy__') ?? [];
  if (new Set(paymentKeys).size !== paymentKeys.length) {
    ctx.addIssue({
      code: 'custom',
      path: ['externalReferences'],
      message: 'External refund references must be unique',
    });
  }
}

export const previewReturnInput = z
  .object(returnSelectionShape)
  .strict()
  .superRefine(validateReturnSelection);

export const returnSaleInput = z
  .object({
    ...returnSelectionShape,
    externalReferences: returnExternalReferencesInput,
    reason: z.string().trim().max(500).optional(),
    correctionConceptCode: dianNcCorrectionConceptEnum.optional(),
    approvalRequestId: z.string().min(1).optional(),
    // Settlement split the cashier saw in the preview; a drift rejects the return.
    expectedSettlement: z
      .object({
        customerLedgerReceivableAmount: z.number().finite().min(0),
        storeCreditIssueAmount: z.number().finite().min(0),
      })
      .strict()
      .optional(),
  })
  .strict()
  .superRefine(validateReturnSelection);

// ============================================================================
// park-and-resume inputs
// ============================================================================

/**
 * Input for `sales.suspend`. The caller already owns a draft sale on
 * screen; this mutation swaps it to `status='draft'` (if not already)
 * and stamps the suspension columns. `label` is an optional operator
 * hint ("Table 5", "Customer Juan") so cashiers can recognize drafts
 * in the resume panel without opening each one.
 */
export const suspendSaleInput = z
  .object({
    saleId: z.string().min(1, 'Sale ID is required'),
    label: z.string().trim().max(80).optional(),
    /**
     * optional restaurant table FK. When present, the server
     * validates against the tenant catalog and refreshes `suspendedLabel`
     * to the resolved table name so the panel display stays in sync.
     */
    tableId: z.string().min(1).optional(),
  })
  .strict();

/**
 * Input for `sales.changeTable`. Moves a suspended draft
 * between restaurant tables, or detaches it back to free-text mode by
 * passing `null`. The mutation gates on the existing owner-or-manager
 * rule mirrored from `sales.resume`.
 */
export const changeSaleTableInput = z
  .object({
    saleId: z.string().min(1, 'Sale ID is required'),
    /** `null` clears the FK (back to free-text label). */
    tableId: z.string().min(1).nullable(),
  })
  .strict();

/**
 * Input for `sales.splitDraft`. Moves the chosen sale items
 * out of `sourceSaleId` into a brand-new suspended draft so the
 * operator can bill multiple guests separately. v1 moves items at full
 * quantity; partial-quantity splits stay deferred for a later slice.
 *
 * - `saleItemIds` must be non-empty and every id must currently belong
 * to the source draft. Mismatches collapse to a single error code so
 * we do not leak cross-draft existence.
 * - `tableId` is the FK for the NEW draft. For a normalized restaurant
 * check, `null` means the current physical table because a live check cannot
 * be detached. A tableless legacy draft remains free-text. Non-null values are
 * validated against the active table catalog for the source draft's site.
 * - `label` provides an optional free-text fallback when `tableId` is
 * null. Ignored when `tableId` resolves to a real row (the resolved
 * table name takes precedence so the panel display stays in sync
 * with the FK, matching `suspend`/`changeTable`).
 */
export const splitDraftInput = z
  .object({
    sourceSaleId: z.string().min(1, 'Source sale ID is required'),
    saleItemIds: z
      .array(z.string().min(1))
      .min(1, 'At least one sale item must be selected')
      .max(200, 'A draft split cannot contain more than 200 sale items'),
    tableId: z.string().min(1).nullable(),
    label: z.string().trim().max(80).optional(),
  })
  .strict();

/** Input for `sales.resume`. Returns the full sale record + items + payments. */
export const resumeSaleInput = z.object({
  saleId: z.string().min(1, 'Sale ID is required'),
});

/**
 * Input for `sales.listDrafts`. Pagination is optional and defaults to
 * page 1 × 50 rows so the resume panel renders without flicker while
 * the network round-trip completes. Filter fields are optional; the
 * server already scopes by tenant and (for non-manager roles) by
 * cashier.
 */
export const listDraftsInput = z.object({
  page: z.number().int().min(1).default(1),
  perPage: z.number().int().min(1).max(200).default(50),
  /** When provided, both cash-session and physical-table ownership must match
   * this site. Site-less legacy drafts remain visible for recovery. */
  siteId: z.string().optional(),
  /** Free-text match against suspension/check labels and sale number. */
  search: z.string().trim().max(120).optional(),
});

/**
 * Input for `sales.discardDraft`. Marks a draft as `status='cancelled'`
 * AND reverses the stock debited at draft create-time — the pre-
 * comment claimed drafts never decremented inventory, but `sales.create`
 * debits on any status.  fix restores the symmetry with
 * `sales.void`.
 */
export const discardDraftInput = z
  .object({
    saleId: z.string().min(1, 'Sale ID is required'),
    reason: z.string().trim().max(500).optional(),
    approvalRequestId: z.string().trim().min(1).max(128).optional(),
  })
  .strict();

export const previewDiscardInput = z
  .object({ saleId: z.string().min(1, 'Sale ID is required') })
  .strict();

export const carryDraftOverInput = z
  .object({ saleId: z.string().min(1, 'Sale ID is required') })
  .strict();

/**
 * Input for `sales.completeDraft`. Transitions an existing
 * draft to `status='completed'`, inserts payments + cash movement, and
 * leaves items untouched. The draft must NOT be suspended — if
 * `suspended_at` is non-null the caller must first `sales.resume` to
 * clear it. Items are locked at complete-time: if the operator wants
 * different items they discard the draft and start fresh.
 */
export const completeDraftInput = z
  .object({
    saleId: z.string().min(1, 'Sale ID is required'),
    /** Must match the tier frozen when the draft was created. */
    priceTier: z.union([z.literal(1), z.literal(2), z.literal(3)]).optional(),
    /**
     * the customer attached at payment time.
     *
     * originally locked the draft's customer at create-time, but
     * the payment drawer is the app's ONLY customer-attach surface: a
     * suspended change is created with no customer, so the lock silently
     * dropped whatever the cashier picked and recorded every resumed sale
     * as a walk-in — taking credit sales and loyalty accrual with it.
     *
     * Omit to keep the draft's stored customer (the pre- shape);
     * pass an id to attach or re-assign; pass null to clear it. The server
     * validates the id against the tenant and re-runs the credit-cupo
     * preflight against whoever is resolved, so re-assignment cannot dodge
     * a credit limit.
     */
    customerId: z.string().min(1).nullish(),
    paymentMethod: paymentMethodEnum.default('cash'),
    paymentStatus: completablePaymentStatusEnum.default('pending'),
    notes: z.string().optional(),
    amountReceived: z.number().min(0).optional(),
    tipAmount: z.number().min(0).default(0),
    tipMethod: tipMethodEnum.optional(),
    /**
     * see `createSaleInput.serviceChargeAmount`. The server
     * re-validates the amount against the live tenant rate at commit
     * time so a long-suspended draft cannot bypass a rate change.
     */
    serviceChargeAmount: z.number().min(0).default(0),
    serviceChargeRate: z.number().min(0).max(30).optional(),
    /**
     * Optional multi-tender list. When present, Σ(amount) must equal the
     * draft's existing total plus any tip + service charge (the caller
     * can read the frozen subtotal/tax/discount from `sales.getById`).
     * The server re-validates to avoid trusting stale client-side
     * computations.
     */
    payments: z.array(salePaymentInput).max(20).optional(),
    /**
     * /  — mirrors createSaleInput.creditOverride for
     * frozen drafts. Non-admin callers need a payload-bound admin grant.
     */
    creditOverride: z.boolean().optional(),
    /** references are re-bound to the exact frozen draft snapshot. */
    approvalRequests: checkoutApprovalReferencesInput.optional(),
    /** reset when a suspended draft is resumed into the local cart. */
    checkoutStartedAt: z.string().datetime({ offset: true }).optional(),
    /** Exact server quote accepted for atomic completion-time repricing. */
    promotionFingerprint: promotionFingerprintInput.optional(),
    pharmacyEvidenceIds: pharmacyEvidenceIdsInput.optional(),
    electronicInvoice: electronicInvoiceRequestInput.optional(),
  })
  .strict()
  .refine(value => !value.tipMethod || (value.tipAmount ?? 0) > 0, {
    message: 'tipMethod requires a positive tipAmount',
    path: ['tipAmount'],
  })
  .refine(value => value.serviceChargeRate === undefined || (value.serviceChargeAmount ?? 0) > 0, {
    message: 'serviceChargeRate requires a positive serviceChargeAmount',
    path: ['serviceChargeAmount'],
  });

export const promotionQuoteInput = z.discriminatedUnion('mode', [
  z
    .object({
      mode: z.literal('fresh'),
      customerId: z.string().min(1).nullable().optional(),
      priceTier: z.union([z.literal(1), z.literal(2), z.literal(3)]).optional(),
      items: z.array(saleItemInput).min(1).max(200),
      discountAmount: z.number().finite().nonnegative().default(0),
    })
    .strict(),
  z
    .object({
      mode: z.literal('fromDraft'),
      saleId: z.string().min(1),
      customerId: z.string().min(1).nullable().optional(),
    })
    .strict(),
]);

// No Zod refine here for "credit tender requires
// customerId". The effective customer is the input's when it carries one
// and the draft row's otherwise ( lifted the create-time lock), so
// the pair can only be judged after that resolution — which Zod, seeing
// the input alone, cannot do. The service layer enforces the invariant in
// `runCompleteDraft` via the `hasCreditPortion` guard, which throws
// `CREDIT_SALE_CUSTOMER_REQUIRED` when a credit tender arrives and neither
// source yields a customer.

// ============================================================================
// receipt reprint input
// ============================================================================

/**
 * Input for `sales.getForReprint`. Returns the full sale record so the
 * receipt renderer can produce an identical print job, and increments
 * `reprintCount` + stamps `lastReprintedAt`/`lastReprintedBy`. One
 * `sale.reprint` audit row is emitted per call with the reason in
 * metadata.
 */
export const reprintReasonEnum = z.enum([
  'paper_out',
  'customer_request',
  'prior_print_error',
  'other',
]);
export const getForReprintInput = z
  .object({
    saleId: z.string().min(1, 'Sale ID is required'),
    reason: reprintReasonEnum.optional(),
    /** Free-text detail when `reason === 'other'`. */
    reasonDetail: z.string().trim().max(240).optional(),
  })
  .strict();

export type ReprintReason = z.infer<typeof reprintReasonEnum>;
export type GetForReprintInput = z.infer<typeof getForReprintInput>;

export type SaleItemInput = z.infer<typeof saleItemInput>;
export type SalePaymentInput = z.infer<typeof salePaymentInput>;
export type ListSalesInput = z.infer<typeof listSalesInput>;
export type CreateSaleInput = z.infer<typeof createSaleInput>;
export type UpdateSaleInput = z.infer<typeof updateSaleInput>;
export type VoidSaleInput = z.infer<typeof voidSaleInput>;
export type ReturnSaleInput = z.infer<typeof returnSaleInput>;
export type SuspendSaleInput = z.infer<typeof suspendSaleInput>;
export type ResumeSaleInput = z.infer<typeof resumeSaleInput>;
export type ListDraftsInput = z.infer<typeof listDraftsInput>;
export type DiscardDraftInput = z.infer<typeof discardDraftInput>;
export type CompleteDraftInput = z.infer<typeof completeDraftInput>;
export type PromotionQuoteInput = z.infer<typeof promotionQuoteInput>;
export type ChangeSaleTableInput = z.infer<typeof changeSaleTableInput>;
