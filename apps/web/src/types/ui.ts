// UI + enum layer of the former monolithic `types/index.ts`.
//
// Everything here is a shared primitive string-literal union, a generic
// response wrapper, or another primitive helper shape. None of these
// reference a domain entity, so this module sits at
// the bottom of the type dependency graph and `domain.ts` imports the
// unions it needs from here. Re-exported through `types/index.ts` (a
// shim kept for one release); prefer importing from `@/types/ui`
// directly in new code.

export type { UserRole } from '@puntovivo/shared/roles';

export type PaymentMethod =
  'cash' | 'card' | 'transfer' | 'credit' | 'loyalty' | 'store_credit' | 'other';
export type PaymentStatus = 'pending' | 'paid' | 'partial' | 'partially_refunded' | 'refunded';
/**
 * Return axis, separate from collection state. Null until the ticket is
 * returned. Read this instead of PaymentStatus to ask whether a sale came
 * back: a partially returned sale that is still owed stays `pending`.
 */
export type ReturnState = 'partially_refunded' | 'refunded' | null;
export type SaleStatus = 'draft' | 'completed' | 'cancelled' | 'voided';
export type CashSessionStatus = 'open' | 'closed';
export type CashMovementType =
  'sale' | 'refund' | 'paid_in' | 'paid_out' | 'skim' | 'replenishment';

export type TransferHistoryStatus = 'completed' | 'in_transit' | 'void';

// ============================================================================
// QUOTATIONS
// ============================================================================

export type QuotationStatus = 'draft' | 'sent' | 'accepted' | 'rejected' | 'expired' | 'converted';

/** Statuses an operator can transition to via the UI today. */
export type QuotationTransitionStatus = Extract<
  QuotationStatus,
  'sent' | 'accepted' | 'rejected' | 'expired'
>;

// ============================================================================
// AUDIT LOGS
// ============================================================================

// Mirror of `auditLogActionEnum` in packages/server/src/db/schema.ts. The
// canonical source of truth is the server enum; this duplication exists only
// because the audit-logs page declares <option> arrays and React needs the
// literal union at compile time. Update both when adding a new audited
// action so the picker shows the new entry.
export type AuditLogAction =
  | 'installation.owner_created'
  | 'data_migration.finished'
  | 'employment_contract.changed'
  | 'payroll_profile.changed'
  | 'payroll_period.changed'
  | 'payroll_policy.annual_override.updated'
  | 'payroll_run.changed'
  | 'payroll_provider_job.changed'
  | 'time_off.changed'
  | 'availability.changed'
  | 'schedule_plan.changed'
  | 'shift_swap.changed'
  | 'attendance_reconciliation.changed'
  | 'external_order.connector'
  | 'external_order.update'
  | 'reservation.create'
  | 'reservation.update'
  | 'delivery.create'
  | 'delivery.transition'
  | 'transfer.create'
  | 'transfer.receive'
  | 'transfer.void'
  | 'quotation.delete'
  | 'quotation.convert'
  | 'sale.void'
  | 'sale.return'
  | 'cash_session.close'
  // shift-lifecycle parity (open + manual movement audits).
  | 'cash_session.open'
  | 'cash_session.movement'
  | 'cash_session.handoff'
  | 'cash_session.handoff_receive'
  | 'cash_session.handoff_superseded'
  | 'cash_session.explain_difference'
  | 'cash_session.cashier_closing_note'
  | 'inventory.adjust_stock'
  | 'inventory.revalue'
  | 'inventory_lot.adjust_unit_cost'
  | 'inventory.count.create'
  | 'inventory.count.save'
  | 'inventory.count.submit'
  | 'inventory.count.approve'
  | 'inventory.count.reject'
  | 'purchase.receive'
  | 'purchase.return'
  | 'purchase.document_updated'
  | 'purchase.document_attached'
  | 'order.create'
  | 'order.submit'
  | 'order.void'
  | 'provider_payable.invoice.create'
  | 'provider_payable.opening.create'
  | 'provider_payable.payment.create'
  | 'provider_payable.credit.create'
  // second wave — admin-surface events.
  | 'purchase.void'
  | 'user.create'
  | 'user.update'
  | 'user.pin.update'
  | 'auth.staff_switch'
  | 'auth.recovery_code.generated'
  | 'auth.recovery_code.confirmed'
  | 'auth.recovered_with_code'
  | 'auth.emergency_recovery_issued'
  | 'auth.emergency_recovery_acknowledged'
  | 'auth.owner_recovered_locally'
  | 'auth.owner_recovered_via_os_auth'
  | 'account_recovery.policy_update'
  | 'employee_shift.clock_in'
  | 'employee_shift.clock_out'
  | 'employee_shift.correct'
  // explicit employee break boundaries.
  | 'employee_shift_break.start'
  | 'employee_shift_break.end'
  // manager-authored schedule lifecycle.
  | 'scheduled_shift.create'
  | 'scheduled_shift.update'
  | 'scheduled_shift.cancel'
  | 'manager_approval.request'
  | 'manager_approval.approve'
  | 'manager_approval.reject'
  | 'manager_approval.cancel'
  | 'manager_approval.consume'
  | 'loss_prevention.settings.updated'
  | 'loss_prevention.triggered'
  | 'loss_prevention.alert.acknowledged'
  | 'cash_drawer.open'
  | 'sale.price_override'
  // park-and-resume (older discards were stored as a sale.park flag).
  | 'sale.park'
  | 'sale.discard'
  | 'sale.resume'
  | 'sale.carry_over'
  // receipt reprint.
  | 'sale.reprint'
  // draft completion (state change on an existing draft).
  | 'sale.complete'
  // local anomaly detector audit persistence.
  | 'ai.anomaly.detected'
  // module activation kernel toggle audit row.
  | 'module.toggle'
  // A-30 — vertical preset applied (sets several surface modules at once).
  | 'module.preset_applied'
  | 'register_zone.toggle'
  // hub-client terminal revocation.
  | 'device.revoke'
  // fresh device claims its pairing code (handover trail).
  | 'device.pairing.claimed'
  // Operations Center payment admin gestures.
  | 'payment.retry'
  | 'payment.mark_settled'
  | 'payment.proposal_approved'
  | 'payment.proposal_rejected'
  // transfer confirmation lifecycle (static QR included): every transition
  // lands in the immutable chain, so the activity feed can name it.
  | 'sale_payment.transfer_customer_reported'
  | 'sale_payment.transfer_manual_confirmed'
  | 'sale_payment.transfer_rejected'
  | 'sale_payment.transfer_needs_reconciliation'
  | 'sale_payment.transfer_reconciliation_resolved'
  | 'sale_payment.transfer_cancelled'
  | 'payment.provider_response'
  // static QR presentation lifecycle: shown, linked to a sale, closed by an
  // operator. A presentation is never a charge and never counts as money by
  // itself.
  | 'payment.presentation_started'
  | 'payment.presentation_linked'
  | 'payment.presentation_closed_admin'
  // restaurant table catalog admin gestures.
  | 'restaurant_table.create'
  | 'restaurant_table.update'
  | 'restaurant_table.archive'
  // restaurant table FK move on a suspended draft.
  | 'sale.changeTable'
  // split-bill: subset of items moved out of a suspended
  // draft into a brand-new suspended draft. resourceId references the
  // new draft; metadata.sourceSaleNumber names the donor.
  | 'sale.splitDraft'
  // / AI Núcleo 2026-05-15 — generic AI-feature audit rows.
  | 'ai.invoice_ocr.extract'
  | 'ai.invoice_ocr.confirm'
  | 'ai.copilot.query'
  | 'ai.copilot.response_mode.updated'
  | 'ai.budget_hold.reconciled'
  | 'ai.anomaly.silenced'
  | 'ai.semantic_search.regenerate_embeddings'
  // kitchen display Listo + recall actions.
  | 'kds.order.ready'
  | 'kds.order.recalled'
  | 'kds.order.preparing'
  | 'kds.order.resent'
  | 'kds.order.relocated'
  | 'kds.order.voided'
  | 'kds.station.saved'
  | 'restaurant_modifier.save'
  | 'restaurant_modifier.bom_updated'
  | 'restaurant_modifier_group.save'
  | 'restaurant_service.bill_requested'
  | 'restaurant.checks.regrouped'
  | 'restaurant_service.bill_request_cleared'
  | 'restaurant_check.round_added'
  | 'restaurant_check.precheck_printed'
  | 'restaurant_check.split_equal'
  | 'restaurant_check.split_shared_line'
  | 'kds.routing.saved'
  | 'kds.routing.removed'
  // closure — credit-policy mutations.
  | 'customer.credit_limit.update'
  | 'customer.credit_term.update'
  | 'customer.name.update'
  | 'customer.price_tier.update'
  // audited customer personal-data disclosure.
  | 'customer.personal_data.export'
  | 'customer.personal_data.delete'
  | 'customer.personal_data.anonymize'
  // tenant retention policy changes and manual sweeps.
  | 'data_retention.policy.updated'
  | 'data_retention.sweep.run'
  | 'sale.credit_override'
  // audit-grade export contract. Emitted by
  // `reports.fiscal.getXml` every time an admin / manager downloads
  // a signed XML body. Metadata carries `{ cufe, documentNumber }`.
  | 'fiscal.xml.downloaded'
  | 'fiscal.intent.rearmed'
  // production observability rail. Emitted every time an
  // admin flips `tenants.settings.telemetryOptIn` via
  // `companies.updateTelemetryOptIn`. before/after carry the boolean
  // state so forensics can replay the consent timeline.
  | 'telemetry.opt_in.updated'
  // an admin flipped the tenant pricing mode (tax-inclusive vs
  // tax-exclusive catalog prices); before/after carry the boolean.
  | 'pricing.tax_mode.updated'
  // expiry-radar discount suggestions (accept + dismiss).
  | 'inventory.lot.discount_suggested'
  | 'inventory.lot.discount_suggestion_dismissed'
  | 'inventory.lot.discount_promotion_activated'
  | 'inventory.transformation.recipe.create'
  | 'inventory.transformation.recipe.update'
  | 'inventory.transformation.execute'
  | 'inventory.transformation.void'
  | 'promotion.create'
  | 'promotion.update'
  | 'promotion.status_changed'
  | 'pharmacy.authorization.create'
  | 'pharmacy.authorization.revoke'
  | 'pharmacy.product.profile.update'
  | 'pharmacy.evidence.record'
  | 'pharmacy.evidence.approve'
  | 'pharmacy.evidence.revoke'
  | 'pharmacy.evidence.dispense'
  | 'pharmacy.recall.create'
  | 'pharmacy.recall.close'
  | 'pharmacy.lot.transition'
  | 'pharmacy.lot.destroy'
  | 'pharmacy.lot.fractionate'
  | 'pharmacy.environmental_log.record'
  | 'pharmacy.invima.import'
  | 'pharmacy.fne_authorization.create'
  | 'pharmacy.fne_authorization.revoke'
  | 'pharmacy.fne.dispense'
  | 'pharmacy.customer_allergy.create'
  | 'pharmacy.customer_allergy.delete'
  // admin restore-readiness evidence.
  | 'backup.restore_drill'
  // admin revealed the install's backup encryption key (metadata
  // carries only the outcome, never key material).
  | 'backup.encryption_key_reveal'
  | 'security.db_key_rotation'
  // through  — launch import summaries.
  | 'data_import.products'
  | 'data_import.customers'
  | 'data_import.providers'
  | 'data_import.customer_balances'
  | 'data_import.opening_cash'
  | 'data_import.fiscal_profile'
  // immutable comprehensive day-close attestation.
  | 'day_close.sign_off'
  | 'webhook_subscription.create'
  | 'webhook_subscription.disable'
  | 'webhook_subscription.revoke'
  | 'webhook_delivery.retry'
  | 'operational_alert.acknowledged'
  | 'operational_alert.delivery.retry'
  | 'fiscal_numbering.create'
  | 'fiscal_numbering.activate'
  | 'fiscal_numbering.retire'
  | 'fiscal_numbering.delete'
  | 'fiscal_numbering.relieve'
  | 'fiscal.dse.requested'
  | 'fiscal.dse.intent_cancelled'
  | 'fiscal.dse.status_refresh_requested'
  | 'purchase.xml.parsed'
  | 'transfer_destination.create'
  | 'transfer_destination.update'
  | 'transfer_destination.delete'
  | 'transfer_destination.reorder'
  | 'sequential.create'
  | 'sequential.adjust'
  | 'sequential.delete'
  | 'product.create'
  | 'product.update'
  | 'category.create'
  | 'category.update'
  | 'category.delete'
  | 'unit.create'
  | 'unit.update'
  | 'unit.delete'
  | 'vat_rate.create'
  | 'vat_rate.update'
  | 'vat_rate.delete'
  | 'customer.ledger.adjust'
  | 'fiscal.settings.update'
  | 'cash_close.settings.update'
  | 'password_policy.update'
  | 'product.delete'
  | 'product.variant_matrix.create'
  | 'inventory.serial.receive'
  | 'sync.conflict.resolve';

export type AuditLogResourceType =
  | 'employment_contract'
  | 'payroll_profile'
  | 'payroll_period'
  | 'payroll_run'
  | 'payroll_provider_job'
  | 'time_off'
  | 'availability'
  | 'schedule_plan'
  | 'shift_swap'
  | 'attendance_reconciliation'
  | 'transfer_order'
  | 'quotation'
  | 'sale'
  | 'sale_return'
  | 'cash_session'
  | 'cash_session_handoff'
  // manual cash movements emit audit rows keyed to the
  // cash_movements row id.
  | 'cash_movement'
  | 'product'
  | 'inventory_count_session'
  | 'purchase'
  | 'order'
  | 'provider_payable'
  | 'user'
  | 'employee_shift'
  | 'employee_shift_break'
  | 'scheduled_shift'
  | 'manager_approval'
  | 'loss_prevention_rule'
  | 'loss_prevention_alert'
  | 'site'
  | 'cashier'
  // module activation kernel resource type.
  | 'tenant_module'
  | 'tenant_register_zone'
  // hub-client terminal registry lifecycle.
  | 'device'
  // payment_outbox rows targeted by admin retry / mark_settled.
  | 'payment_outbox'
  | 'payment_reconciliation_proposal'
  | 'webhook_subscription'
  | 'webhook_outbox'
  | 'operational_alert'
  | 'operational_alert_delivery'
  // restaurant_tables catalog rows.
  | 'restaurant_table'
  // / AI Núcleo 2026-05-15 — generic AI-feature resource rows.
  | 'ai_feature'
  // kitchen display rows.
  | 'kds_order'
  | 'restaurant_modifier'
  | 'restaurant_modifier_group'
  | 'restaurant_service'
  | 'restaurant_check'
  | 'external_order'
  | 'external_order_connector'
  | 'restaurant_reservation'
  | 'delivery_order'
  | 'kds_configuration'
  // closure — customer rows targeted by credit-limit audits.
  | 'customer'
  // fiscal documents targeted by the `getXml` download
  // procedure. `resourceId` is the internal `fiscal_documents.id`,
  // not the cufe.
  | 'fiscal_document'
  | 'fiscal_emission_intent'
  // tenant-level settings rows targeted by the
  // `telemetry.opt_in.updated` action. `resourceId` is the tenantId.
  | 'tenant'
  // price_suggestions rows targeted by the expiry-radar audits.
  | 'price_suggestion'
  | 'promotion'
  | 'pharmacy_authorization'
  | 'pharmacy_product_profile'
  | 'pharmacy_prescription_evidence'
  | 'pharmacy_recall'
  | 'pharmacy_lot_fractionation'
  | 'pharmacy_environmental_log'
  | 'pharmacy_invima_catalog'
  | 'pharmacy_fne_authorization'
  | 'pharmacy_fne_ledger'
  | 'pharmacy_customer_allergy'
  | 'inventory_lot'
  | 'inventory_transformation_recipe'
  | 'inventory_transformation'
  // scheduler-owned encrypted snapshot.
  | 'backup_snapshot'
  // the install-wide backup encryption key (admin reveal evidence).
  | 'backup_key'
  // one auditable launch import run.
  | 'data_import'
  // signed comprehensive day-close evidence.
  | 'day_close_signoff'
  // a DIAN numbering range of one site.
  | 'fiscal_numbering_range'
  | 'transfer_destination'
  | 'sequential'
  | 'category'
  | 'unit'
  | 'vat_rate';

export type PurchaseStatus = 'draft' | 'completed' | 'partial_returned' | 'returned' | 'voided';

export type OrderStatus = 'draft' | 'submitted' | 'partial_received' | 'received' | 'voided';

export type MovementType =
  'purchase' | 'sale' | 'adjustment' | 'transfer' | 'return' | 'transformation';

export type InitialInventoryMode = 'initial' | 'physical';

export type SyncStatus = 'pending' | 'synced' | 'conflict' | 'error';

// API Response Types

export interface PaginatedResponse<T> {
  items: T[];
  page: number;
  perPage: number;
  totalItems: number;
  totalPages: number;
}

export interface ApiError {
  code: string;
  message: string;
  details?: Record<string, unknown>;
}
