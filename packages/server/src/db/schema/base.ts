/**
 * Drizzle schema — base domain.
 *
 * relocated verbatim from the former monolithic `db/schema.ts`
 * (5430 LOC) during the megafile decomposition. The flat `db/schema.ts`
 * is now a thin barrel that re-exports every domain module, so all 263
 * importers + drizzle-kit are unchanged and the schema shape is identical.
 *
 * @module db/schema/base
 */
import { check, type AnySQLiteColumn } from 'drizzle-orm/sqlite-core';
import { sql } from 'drizzle-orm';
import { UNIT_DIMENSIONS } from '@puntovivo/shared/units';
import type { UnitDimension } from '@puntovivo/shared/units';
import { USER_ROLES } from '@puntovivo/shared/roles';

// ============================================================================
// MONEY INVARIANTS
// ============================================================================
//
// Every monetary column in the schema is stored as `real()` (SQLite IEEE-754
// double). The application layer rounds to two decimals at the Zod boundary
// ( hardened that with `.strict()`), but the storage layer itself had
// no defence against an unrounded write — a bug in a future feature, a raw
// SQL CLI session, or a botched import could persist values like
// `100.005000000001` or a negative `total = -50`. The audit
// names this as a data-integrity gap
// that blocks  (multi-currency operations) and  (NFe Brazil).
//
// closes the gap with table-level CHECK constraints. The
// decision is documented in `docs/architecture/0009-money-storage-and-validation.md`
// (real + CHECK invariants chosen over integer minor units; the latter
// remains a future option if rounding bugs surface at the IEEE-754 layer).
//
// Two helpers cover the two categories of monetary columns:
//
// - `moneyPositiveChecks(name, col)` — emits BOTH a non-negative
// (`>= 0`) CHECK AND a two-decimal precision (`round(col, 2) = col`)
// CHECK. Apply to columns that can NEVER hold a negative value
// (totals, subtotals, taxes, costs, tips, service charges, opening
// floats, credit limits, refund amounts).
//
// - `moneyTwoDecimalCheck(name, col)` — emits ONLY the precision
// CHECK. Apply to signed columns (discounts, cash-movement
// amounts, sale-payment reverses, cash-session over/short
// variance) where negative values are semantically meaningful but
// decimal drift beyond two digits is not.
//
// The 2-decimal rule is hard-coded for now.  stores
// `currency_code` on transactional rows, and a future iteration can
// refine the CHECK to honour the per-currency decimal count from
// `currency_catalog` (JPY = 0, BHD = 3). For the current LATAM-only
// deployment window every active currency uses 2 decimals, so the
// simple form is correct.
//
// The precision invariant relies on the application layer rounding
// every monetary value to two decimals at the write boundary using
// `roundMoney()` from `lib/money.ts`.  Step-a shipped the
// `_nonneg` invariant alone;  Step-b extended the
// schema to both invariants once the application sweep landed (see
// `lib/money.ts` for the canonical helper and the call-site policy:
// every `db.insert/update` to a monetary column passes through
// `roundMoney()` first).
//
// Naming: every constraint is prefixed `chk_<table>_<column>_<kind>`
// so the SQLite error message ("CHECK constraint failed:
// chk_sales_total_nonneg" or "chk_sale_items_discount_2dec") is
// self-describing in operator dashboards and log lines.
export const moneyPositiveChecks = (constraintPrefix: string, col: AnySQLiteColumn) => [
  check(`chk_${constraintPrefix}_nonneg`, sql`${col} >= 0`),
  check(`chk_${constraintPrefix}_2dec`, sql`round(${col}, 2) = ${col}`),
];

/**
 * Signed-column precision invariant. Emits only `chk_<prefix>_2dec`
 * (`round(col, 2) = col`). Use for monetary columns that legitimately
 * hold negative values: discounts represented as deltas
 * (`sales.discountAmount`, `sale_items.discount`), cash-movement
 * amounts (paid_out / refund / skim), reverse sale payments, and
 * cash-session over/short variance.
 */
export const moneyTwoDecimalCheck = (constraintPrefix: string, col: AnySQLiteColumn) =>
  check(`chk_${constraintPrefix}_2dec`, sql`round(${col}, 2) = ${col}`);

// ============================================================================
// ENUMS (as string literals for SQLite)
// ============================================================================

// which tax a rate levies. 'iva' is VAT; 'inc' the Colombian
// impuesto al consumo (restaurants charge INC instead of IVA). Lives in
// this leaf so catalogs, products, and sale lines can all share it
// without an import cycle.
export const taxKindEnum = ['iva', 'inc'] as const;
export type TaxKind = (typeof taxKindEnum)[number];

export const syncStatusEnum = ['pending', 'synced', 'conflict', 'error'] as const;
export const paymentMethodEnum = [
  'cash',
  'card',
  'transfer',
  'credit',
  'loyalty',
  'store_credit',
  'other',
] as const;
/**
 * COLLECTION state only: how much of the ticket has been tendered. Return
 * state lives on its own axis in `saleReturnStateEnum` — the two used to share
 * this column, which meant a partially returned unpaid sale lost the fact that
 * it was still owed and dropped out of the pending-payments KPI.
 *
 * `partially_refunded` and `refunded` remain in the union only so historical
 * rows written before the split still typecheck while they are migrated; no
 * code path writes them here any more.
 */
export const paymentStatusEnum = [
  'pending',
  'paid',
  'partial',
  'partially_refunded',
  'refunded',
] as const;

/**
 * Confirmation lifecycle of a transfer tender. Historical rows
 * stay NULL and keep their current presentation; every transfer tender
 * created after the migration is born explicitly as 'pending'. Only the
 * confirmations count as received money; 'customer_reported', 'pending' and
 * 'needs_reconciliation' never do.
 */
export const transferConfirmationStatusEnum = [
  'pending',
  'customer_reported',
  'manual_confirmed',
  'provider_confirmed',
  'rejected',
  'needs_reconciliation',
  'cancelled',
] as const;
export type TransferConfirmationStatus = (typeof transferConfirmationStatusEnum)[number];

/**
 * How an effective confirmation was obtained. Only ever set together with a
 * confirmed status; pending, rejected and reconciliation rows stay NULL.
 * There is deliberately no 'provider_fallback': a status query is just
 * 'provider_api'.
 */
export const transferConfirmationSourceEnum = [
  'operator',
  'provider_api',
  'provider_webhook',
] as const;
export type TransferConfirmationSource = (typeof transferConfirmationSourceEnum)[number];

/** Derived return state, orthogonal to collection state. NULL = never returned. */
export const saleReturnStateEnum = ['partially_refunded', 'refunded'] as const;
export const idempotencyKeyStatusEnum = ['processing', 'succeeded', 'failed'] as const;
export const saleStatusEnum = ['draft', 'completed', 'cancelled', 'voided'] as const;
export const purchaseStatusEnum = [
  'draft',
  'completed',
  'partial_returned',
  'returned',
  'voided',
] as const;
export const orderStatusEnum = [
  'draft',
  'submitted',
  'partial_received',
  'received',
  'voided',
] as const;
export const movementTypeEnum = [
  'purchase',
  'sale',
  'adjustment',
  'transfer',
  'return',
  'transformation',
] as const;
export const inventoryCountStatusEnum = [
  'counting',
  'submitted',
  'approved',
  'rejected',
  'cancelled',
] as const;
export type InventoryCountStatus = (typeof inventoryCountStatusEnum)[number];
export const inventoryCountLineStatusEnum = [
  'pending',
  'approved',
  'recount_required',
  'cancelled',
] as const;
export type InventoryCountLineStatus = (typeof inventoryCountLineStatusEnum)[number];
export const cashSessionStatusEnum = ['open', 'closed'] as const;
export const cashMovementTypeEnum = [
  'sale',
  'refund',
  'paid_in',
  'paid_out',
  'skim',
  'replenishment',
] as const;
export type CashMovementType = (typeof cashMovementTypeEnum)[number];
export const userRoleEnum = USER_ROLES;
export const deviceAuthorityRoleEnum = ['authority_node', 'hub_client', 'web_client'] as const;
export type DeviceAuthorityRole = (typeof deviceAuthorityRoleEnum)[number];

export const devicePairingCodeStatusEnum = ['pending', 'claimed', 'expired', 'revoked'] as const;
export type DevicePairingCodeStatus = (typeof devicePairingCodeStatusEnum)[number];

export const sequentialDocumentTypeEnum = ['sale', 'purchase', 'order', 'quotation'] as const;
export const quotationStatusEnum = [
  'draft',
  'sent',
  'accepted',
  'rejected',
  'expired',
  'converted',
] as const;
export type QuotationStatus = (typeof quotationStatusEnum)[number];
export const initialInventoryModeEnum = ['initial', 'physical'] as const;

/**
 * Lifecycle of an inventory lot (Auditoría 2026-07 — lots & costing).
 * `active` lots are FEFO-consumable; `depleted` reached zero on-hand;
 * `expired` passed its date and is held out of sale; `quarantined` is
 * blocked pending inspection/recall. Stored as text; nullable/default
 * 'active' on the column.
 */
export const lotStatusEnum = ['active', 'depleted', 'expired', 'quarantined', 'recalled'] as const;
export type LotStatus = (typeof lotStatusEnum)[number];

// one lifecycle state per individually tracked physical unit.
// `returned` remains sellable after inspection, while preserving the fact
// that the unit came back from a completed sale until it is sold again.
export const productSerialStatusEnum = [
  'in_stock',
  'in_transit',
  'reserved',
  'sold',
  'returned',
  'returned_to_supplier',
  'defective',
  // A physical-count shortage is not a sale, defect or supplier return.
  'missing',
] as const;
export type ProductSerialStatus = (typeof productSerialStatusEnum)[number];

/**
 * Physical dimension of a measurement unit (Auditoría 2026-07 — units
 * foundation). Groups otherwise free-form tenant units so the app can
 * validate dimensional coherence (a product's units should share a
 * dimension), drive global conversions, and map to a standard
 * unit-of-measure code for fiscal e-invoicing. `count` is the default
 * for piece/each; `other` is the escape hatch for units that do not fit a
 * physical dimension. Nullable on the column so legacy rows round-trip.
 */
export const unitDimensionEnum = UNIT_DIMENSIONS;
export type { UnitDimension };

/**
 * audit trail for sensitive operations.
 *
 * The list is intentionally open-ended: the full set of `action` / `resource_type`
 * values is enforced in the service layer (`services/audit-logs.ts`), not at
 * the DB enum level, so new auditable operations can be added without a
 * migration. The string is stored as plain text and new values simply round
 * trip.
 */
export const auditLogActionEnum = [
  'installation.owner_created',
  'data_migration.finished',
  'employment_contract.changed',
  'payroll_profile.changed',
  'payroll_period.changed',
  'payroll_policy.annual_override.updated',
  'payroll_run.changed',
  'payroll_provider_job.changed',
  'time_off.changed',
  'availability.changed',
  'schedule_plan.changed',
  'shift_swap.changed',
  'attendance_reconciliation.changed',
  'external_order.connector',
  'external_order.update',
  'reservation.create',
  'reservation.update',
  'delivery.create',
  'delivery.transition',
  // Stock transfer lifecycle evidence. Creation covers immediate and deferred
  // moves; receipt freezes the actual destination quantity and any shortage.
  'transfer.create',
  'transfer.receive',
  'transfer.void',
  'inventory.transformation.recipe.create',
  'inventory.transformation.recipe.update',
  'inventory.transformation.execute',
  'inventory.transformation.void',
  'quotation.delete',
  'quotation.convert',
  'provider_payable.invoice.create',
  'provider_payable.opening.create',
  'provider_payable.payment.create',
  'provider_payable.credit.create',
  // sensitive sale, cash, and inventory actions.
  // The DB column is free-form text (no enum constraint at the SQL layer)
  // so adding entries here NEVER requires a migration; only the TS-level
  // narrowing is widened.
  'sale.void',
  'sale.return',
  'cash_session.close',
  // shift-lifecycle parity. open had no audit row before; add
  // it alongside close so the audit trail brackets every shift symmetrically.
  // movement covers the manual paid_in / paid_out / skim / replenishment
  // mutations routed through `application/cash-sessions/recordCashMovement`.
  'cash_session.open',
  'cash_session.movement',
  // Mid-day register handoff: the outgoing count and the incoming receipt.
  'cash_session.handoff',
  'cash_session.handoff_receive',
  'cash_session.handoff_superseded',
  'cash_session.explain_difference',
  'cash_session.cashier_closing_note',
  'inventory.adjust_stock',
  'inventory.revalue',
  'inventory_lot.adjust_unit_cost',
  'inventory.count.create',
  'inventory.count.save',
  'inventory.count.submit',
  'inventory.count.approve',
  'inventory.count.reject',
  'inventory.count.cancel',
  // completed stock receipts. The immutable snapshot correlates the purchase
  // number, received base units, provider, and site with the actor who accepted
  // the goods; direct purchases and receipts from an order share this action.
  'purchase.receive',
  'purchase.return',
  // Which paper backs a receipt, and its scan. Evidence-only actions: they
  // move no stock and no money, but the audit trail must show when a
  // remisión/invoice identity was recorded or its image attached.
  'purchase.document_updated',
  'purchase.document_attached',
  // Purchase-order creation and void are money-adjacent procurement decisions.
  // They do not move stock, but their supplier, site, totals and status must
  // remain reconstructable beside the later receipt evidence.
  'order.create',
  'order.submit',
  'order.void',
  // second wave — purchase voids, admin user lifecycle, manual
  // price overrides at checkout. Same free-form-text rule applies: no
  // migration is needed to add audit actions here.
  'purchase.void',
  'user.create',
  'user.update',
  // PIN configuration and successful shared-terminal identity
  // switches. Neither row carries the PIN or its hash.
  'user.pin.update',
  'auth.staff_switch',
  // Forgotten-password recovery. Rows never carry the code, its hash or a password.
  'auth.recovery_code.generated',
  'auth.recovery_code.confirmed',
  'auth.emergency_recovery_issued',
  'auth.emergency_recovery_acknowledged',
  'auth.recovered_with_code',
  'auth.owner_recovered_locally',
  'auth.owner_recovered_via_os_auth',
  'account_recovery.policy_update',
  // self-service attendance baseline. The actor is always the
  // employee whose shift is targeted; schedule edits remain in .
  'employee_shift.clock_in',
  'employee_shift.clock_out',
  // manager-authored effective snapshot; the raw shift remains.
  'employee_shift.correct',
  // self-service rest boundaries remain independent evidence.
  'employee_shift_break.start',
  'employee_shift_break.end',
  // published schedule lifecycle. Cancel keeps the row as
  // durable labor evidence instead of deleting it.
  'scheduled_shift.create',
  'scheduled_shift.update',
  'scheduled_shift.cancel',
  // every approval transition carries requester + approver
  // identity without creating or exposing a manager browser session.
  'manager_approval.request',
  'manager_approval.approve',
  'manager_approval.reject',
  'manager_approval.cancel',
  'manager_approval.consume',
  // immutable policy configuration and real-time rule evidence.
  'loss_prevention.settings.updated',
  'loss_prevention.triggered',
  // shared manager review state for one in-app alert.
  'loss_prevention.alert.acknowledged',
  // every direct or approved physical drawer dispatch.
  'cash_drawer.open',
  // -123c — one summary row per committed launch product import.
  // Metadata carries counts and normalized source format, never filenames or raw rows.
  'data_import.products',
  // party imports retain only counts and normalized source format;
  // raw contact rows and operator-supplied filenames never enter immutable audit evidence.
  'data_import.customers',
  'data_import.providers',
  // positive receivable opening balances. Audit evidence keeps
  // counts/source format only; customer identifiers remain in the ledger.
  'data_import.customer_balances',
  // register opening templates are money-sensitive configuration.
  // Audit evidence carries counts/source format only, never amounts or register names.
  'data_import.opening_cash',
  // issuer identity/config import. Immutable evidence contains
  // only counts, country, and source format; never tax IDs or fiscal values.
  'data_import.fiscal_profile',
  'sale.price_override',
  // park-and-resume (multi-cart workspace). `sale.park` is emitted
  // when a cashier suspends a draft sale; `sale.resume` when the same or
  // another cashier (manager/admin override) reopens it. Gated at the
  // service level by the optional `audit_park_sale` tenant setting so
  // tenants that consider park churn noise can suppress the rows.
  'sale.park',
  'sale.resume',
  // A parked draft left for the next business day at the close.
  'sale.carry_over',
  // receipt reprint. One row per reprint invocation, metadata
  // carries the reason dropdown value + reprint ordinal count.
  'sale.reprint',
  // draft completion. Emitted by `sales.completeDraft` when
  // a draft sale transitions to `status='completed'`. Creates the audit
  // parity with void/return/park — any state-change on an existing sale
  // leaves a row in the log.
  'sale.complete',
  // local anomaly detector persistence. Emitted when the
  // dashboard detector surfaces a new non-snoozed alert.
  'ai.anomaly.detected',
  // module activation kernel. Admin toggles a tenant
  // module on/off via `modules.setActive`; metadata carries
  // `{moduleId, wasExplicit, defaultEnabled}` for activation history.
  'module.toggle',
  // A-30 — admin applies a vertical preset (retail/restaurant/…) that
  // sets several surface modules at once. Metadata carries the preset id
  // plus the before/after of every module the patch touched.
  'module.preset_applied',
  // Admin switches one register zone away from, or back to, the profile default.
  'register_zone.toggle',
  // Authority Node operability. Admin revokes a hub-client
  // terminal from the Operations Center Authority tab.
  'device.revoke',
  // every successful pairing claim (the moment a fresh
  // Electron install consumes its short-lived pairing code) leaves an
  // audit row scoped to the claiming user. `metadata` carries the
  // last 4 chars of the code + the resolved siteId + kind so an
  // operator can reconcile a device handover after-the-fact without
  // re-running the pairing flow. Emitted by
  // `services/devices/authority/pairing.ts:claimPairingCode`.
  'device.pairing.claimed',
  // Operations Center payment reconciliation admin gestures.
  // `payment.retry` resets a `payment_outbox` row back to `queued` so
  // the worker re-dispatches it. `payment.mark_settled` is a manual
  // override the operator uses when the provider already confirmed
  // settlement out-of-band. Both rows carry the row's prior status +
  // attempts in `before` so forensics can replay the lifecycle.
  'payment.retry',
  'payment.mark_settled',
  'payment.proposal_approved',
  'payment.proposal_rejected',
  // Transfer confirmation lifecycle. Every transition carries
  // the actor, the previous state and the evidence (verified amounts,
  // fingerprints, notes) in the immutable chain; the tender columns hold only
  // the current state for fast reads.
  'sale_payment.transfer_customer_reported',
  'sale_payment.transfer_manual_confirmed',
  'sale_payment.transfer_reconciliation_resolved',
  'sale_payment.transfer_rejected',
  'sale_payment.transfer_needs_reconciliation',
  'sale_payment.transfer_cancelled',
  // Authentic provider responses, persisted once per distinct verdict
  // (fingerprint = providerTxnId|status|amount|currency|reference).
  'payment.provider_response',
  // Static QR presentation lifecycle: durable pre-sale record kept in the
  // payment outbox under kind='presentation'.
  'payment.presentation_started',
  'payment.presentation_linked',
  'payment.presentation_closed_admin',
  // restaurant table catalog admin gestures. Every CRUD on
  // a `restaurant_tables` row emits an audit entry carrying the row's
  // prior + post-action snapshot so forensics can replay the catalog
  // history across pilots.
  'restaurant_table.create',
  'restaurant_table.update',
  'restaurant_table.archive',
  // `sales.changeTable` moves a suspended draft between
  // restaurant tables (or detaches it back to free text). Audit row
  // captures the prior + post tableId so forensics can reconstruct
  // table occupancy timelines.
  'sale.changeTable',
  // `sales.splitDraft` carves a subset of items out of a
  // suspended draft into a brand-new suspended draft so the operator
  // can bill guests separately. Audit row's `resourceId` is the NEW
  // draft id (the forensic primary); `metadata.sourceSaleNumber`
  // carries the back-pointer to the donor draft.
  'sale.splitDraft',
  'ai.invoice_ocr.extract',
  'ai.invoice_ocr.confirm',
  'ai.copilot.query',
  'ai.copilot.response_mode.updated',
  // Admin booked the provider-billed cost of unknown-cost AI calls and
  // released the tenant's monthly AI admission hold.
  'ai.budget_hold.reconciled',
  'ai.anomaly.silenced',
  'ai.semantic_search.regenerate_embeddings',
  // kitchen display lifecycle. `kds.order.ready` is the cook
  // marking a card Listo; `kds.order.recalled` is the recovery affordance
  // when the cook misclicks and needs to flip a ready row back to pending.
  // Both rows carry the row's prior + post snapshot so forensics can
  // reconstruct the kitchen timeline.
  'kds.order.ready',
  'kds.order.recalled',
  'kds.order.preparing',
  'kds.order.resent',
  'kds.order.relocated',
  'kds.order.voided',
  'kds.station.saved',
  'restaurant_modifier.save',
  'restaurant_modifier.bom_updated',
  'restaurant_modifier_group.save',
  'restaurant_service.bill_requested',
  'restaurant_service.bill_request_cleared',
  'restaurant_check.round_added',
  'restaurant_check.precheck_printed',
  'restaurant_check.split_equal',
  'restaurant_check.split_shared_line',
  // Lines moved between the open checks of one table service.
  'restaurant.checks.regrouped',
  'kds.routing.saved',
  'kds.routing.removed',
  // closure — credit-policy mutations. `customer.credit_limit.update`
  // captures every per-customer cupo adjustment from the customers admin;
  // `sale.credit_override` fires when an admin authorised a sale whose
  // projected balance exceeded the customer's credit_limit (overrideApplied
  // === true in the credit-limit projection). The  original wording
  // mentioned a `company_credit_settings` table that  never created
  // (the credit-sales feature put the cupo on the customer row instead);
  // these two actions cover the two real mutation surfaces.
  'customer.credit_limit.update',
  // The term dates every later credit charge, so it decides what reads as overdue.
  'customer.credit_term.update',
  // A rename keeps the former name here, so a later privacy disposal can find
  // it in promotion history and labels. The disposal then redacts this row.
  'customer.name.update',
  // a customer's price tier moved - this shifts the reference
  // the price-override detector judges sales against, so the flip
  // itself must be auditable.
  'customer.price_tier.update',
  // every disclosure of a customer's allowlisted personal-data
  // document is auditable. Metadata carries only schema version + aggregate
  // section counts; PII remains inside the one-time response document.
  'customer.personal_data.export',
  'customer.personal_data.delete',
  'customer.personal_data.anonymize',
  'sale.credit_override',
  // audit-grade export contract. `fiscal.xml.downloaded` is
  // emitted every time `reports.fiscal.getXml` returns a signed XML body
  // to the operator. The audit row carries the document id + cufe in
  // `metadata` so forensics can reconstruct who downloaded which XML
  // when. The download itself is admin / manager — gated, scoped by
  // tenant — emitted on the server side of the procedure right before
  // the response.
  'fiscal.xml.downloaded',
  // Explicit manual re-arm preserves the immutable fiscal intent payload.
  'fiscal.intent.rearmed',
  // production observability foundation rail. Emitted every
  // time an admin flips `tenants.settings.telemetryOptIn` via
  // `companies.updateTelemetryOptIn`. `before` / `after` carry the
  // boolean state so forensics can replay the consent timeline.
  // Free-form text in the SQL layer — no migration needed.
  'telemetry.opt_in.updated',
  // an admin flipped the tenant pricing mode
  // (tenants.settings.pricing.priceIncludesTax). It changes how every
  // sale and quotation total is computed, so the flip is money-grade
  // evidence; before/after carry the boolean.
  'pricing.tax_mode.updated',
  // retention-policy lifecycle. Policy changes carry only
  // bounded day counts; manual sweeps carry aggregate deleted counts.
  // Automatic daily sweeps use system_audit_logs because they have no actor.
  'data_retention.policy.updated',
  'data_retention.sweep.run',
  // expiry radar. `discount_suggested` fires when a manager
  // accepts the radar CTA for an expiring lot (metadata carries lotNumber,
  // productId, discountPct, lotExpiresAt); `discount_suggestion_dismissed`
  // when the suggestion is retired without a promo. Both key on the
  // price_suggestions row id. Free-form text at the SQL layer.
  'inventory.lot.discount_suggested',
  'inventory.lot.discount_suggestion_dismissed',
  'inventory.lot.discount_promotion_activated',
  'promotion.create',
  'promotion.update',
  'promotion.status_changed',
  // Pharmacy mutations freeze regulated intent and never expose sealed
  // credentials/evidence in audit snapshots.
  'pharmacy.authorization.create',
  'pharmacy.authorization.revoke',
  'pharmacy.product.profile.update',
  'pharmacy.evidence.record',
  'pharmacy.evidence.approve',
  'pharmacy.evidence.revoke',
  'pharmacy.evidence.dispense',
  'pharmacy.recall.create',
  'pharmacy.recall.close',
  'pharmacy.lot.transition',
  'pharmacy.lot.destroy',
  'pharmacy.lot.fractionate',
  'pharmacy.environmental_log.record',
  'pharmacy.invima.import',
  'pharmacy.fne_authorization.create',
  'pharmacy.fne_authorization.revoke',
  'pharmacy.fne.dispense',
  'pharmacy.customer_allergy.create',
  'pharmacy.customer_allergy.delete',
  // an admin ran a non-destructive readiness drill against the
  // latest scheduled snapshot. Metadata records pass/fail plus bounded
  // tenant-scoped count deltas; no filesystem path or encryption key.
  'backup.restore_drill',
  // an admin revealed (or tried to reveal) this install's backup
  // encryption key for cross-device restore. Metadata records only the
  // outcome — never key material. The desktop handler withholds the key
  // when this row cannot be written.
  'backup.encryption_key_reveal',
  'security.db_key_rotation',
  // one irreversible manager/admin attestation of the frozen
  // comprehensive day-close snapshot. Metadata carries the business date,
  // schema version, and SHA-256 hash; the report body lives in its dedicated
  // immutable table rather than duplicating financial detail into audit logs.
  'day_close.sign_off',
  'webhook_subscription.create',
  'webhook_subscription.disable',
  'webhook_subscription.revoke',
  'webhook_delivery.retry',
  'operational_alert.acknowledged',
  'operational_alert.delivery.retry',
  // DIAN numbering ranges. Snapshots never carry the technical key.
  'fiscal_numbering.create',
  'fiscal_numbering.activate',
  'fiscal_numbering.retire',
  'fiscal_numbering.delete',
  'fiscal_numbering.relieve',
  // Where a site receives transfers. Snapshots carry the account shown to customers.
  'transfer_destination.create',
  'transfer_destination.update',
  'transfer_destination.delete',
  'transfer_destination.reorder',
  // Catalog and document numbering changes.
  'sequential.create',
  'sequential.adjust',
  'sequential.delete',
  'product.create',
  'product.update',
  'category.create',
  'category.update',
  'category.delete',
  'unit.create',
  'unit.update',
  'unit.delete',
  'vat_rate.create',
  'vat_rate.update',
  'vat_rate.delete',
  'customer.ledger.adjust',
  'fiscal.settings.update',
  'cash_close.settings.update',
  'password_policy.update',
  'product.delete',
  'product.variant_matrix.create',
  'inventory.serial.receive',
  'sync.conflict.resolve',
] as const;
export type AuditLogAction = (typeof auditLogActionEnum)[number];

export const auditLogResourceTypeEnum = [
  'employment_contract',
  'payroll_profile',
  'payroll_period',
  'payroll_run',
  'payroll_provider_job',
  'time_off',
  'availability',
  'schedule_plan',
  'shift_swap',
  'attendance_reconciliation',
  'external_order',
  'external_order_connector',
  'restaurant_reservation',
  'delivery_order',
  'transfer_order',
  'inventory_transformation_recipe',
  'inventory_transformation',
  'quotation',
  'provider_payable',
  'sale',
  'sale_return',
  'cash_session',
  // manual cash movements emit cash_session.movement audit rows
  // keyed to the inserted cash_movements row id.
  'cash_movement',
  'cash_session_handoff',
  'product',
  'inventory_count_session',
  // second wave resources.
  'purchase',
  'order',
  'user',
  // durable self-service clock-in/out row.
  'employee_shift',
  // one durable rest interval inside an attendance shift.
  'employee_shift_break',
  // manager-authored expected work interval.
  'scheduled_shift',
  // one short-lived authorization request/grant.
  'manager_approval',
  // one configured rule or one checkout rule trigger.
  'loss_prevention_rule',
  // points from an acknowledgement to its trigger audit row.
  'loss_prevention_alert',
  // drawer approvals and dispatch evidence bind to a site.
  'site',
  // wrote anomaly rows keyed to the flagged cashier in early
  // dev databases. Keep the reader tolerant so those rows stay visible.
  'cashier',
  // module activation kernel. `module.toggle` audit rows
  // key on the module id (one row per module per tenant per toggle).
  'tenant_module',
  'tenant_register_zone',
  // hub-client terminal registry lifecycle.
  'device',
  // payment_outbox rows targeted by admin retry / mark_settled.
  'payment_outbox',
  'payment_reconciliation_proposal',
  'webhook_subscription',
  'webhook_outbox',
  'operational_alert',
  'operational_alert_delivery',
  // restaurant table catalog rows.
  'restaurant_table',
  'ai_feature',
  // kitchen display rows.
  'kds_order',
  'restaurant_modifier',
  'restaurant_modifier_group',
  'restaurant_service',
  'restaurant_check',
  'kds_configuration',
  // closure — customer rows targeted by credit-limit audits.
  // shipped the credit-sales feature without ever emitting
  // audit rows from the customers router, so this resource type is new.
  'customer',
  // fiscal documents targeted by the new `getXml` download
  // procedure. The audit row's `resourceId` is the `fiscal_documents.id`
  // (internal id, NOT cufe) so cross-tenant collapse stays consistent
  // with the rest of the resource catalog.
  'fiscal_document',
  'fiscal_emission_intent',
  // tenant-level settings rows targeted by
  // `telemetry.opt_in.updated`. `resourceId` is the tenantId itself
  // so cross-tenant collapse keeps the toggle history scoped.
  'tenant',
  // price_suggestions rows targeted by the expiry-radar CTA
  // audits (resourceId = the suggestion row id; the lot travels in
  // metadata so the row survives lot deletion).
  'price_suggestion',
  'promotion',
  'pharmacy_authorization',
  'pharmacy_product_profile',
  'pharmacy_prescription_evidence',
  'pharmacy_recall',
  'pharmacy_lot_fractionation',
  'pharmacy_environmental_log',
  'pharmacy_invima_catalog',
  'pharmacy_fne_authorization',
  'pharmacy_fne_ledger',
  'pharmacy_customer_allergy',
  'inventory_lot',
  // scheduler-owned encrypted snapshot targeted by a restore drill.
  'backup_snapshot',
  // the install-wide backup encryption key targeted by an admin
  // reveal. `resourceId` is the fixed literal `install` — one key per
  // device, never the key value.
  'backup_key',
  // an immutable import-run summary keyed by import id.
  'data_import',
  // immutable comprehensive day-close evidence row.
  'day_close_signoff',
  'fiscal_numbering_range',
  'transfer_destination',
  'sequential',
  'category',
  'unit',
  'vat_rate',
] as const;
export type AuditLogResourceType = (typeof auditLogResourceTypeEnum)[number];

/**
 * Iter 2 — Receipt templates (declarative editor + pure renderer).
 *
 * `kind` partitions templates by document type; `paper_width` is denormalized
 * out of the JSON layout so the list view can filter without parsing every
 * blob. The actual block tree lives in `layout_json` as a `ReceiptLayout`
 * shape validated by Zod at the router boundary — no free-form HTML is
 * accepted, only a closed set of atomic blocks (text, logo, items table,
 * totals, tenders, qr, separator, barcode128).
 */
export const receiptTemplateKindEnum = ['sale', 'quotation', 'fiscal_dee'] as const;
export type ReceiptTemplateKind = (typeof receiptTemplateKindEnum)[number];

export const receiptTemplatePaperWidthEnum = ['58mm', '80mm', 'letter', 'a4'] as const;
export type ReceiptTemplatePaperWidth = (typeof receiptTemplatePaperWidthEnum)[number];

export interface CashSessionDenomination {
  value: number;
  count: number;
}

// Drizzle prefers `.default(sqliteNow)` over `$defaultFn(nowIso)`: set createdAt explicitly on insert.
export const nowIso = () => new Date().toISOString();
export const sqliteNow = sql`(datetime('now'))`;
