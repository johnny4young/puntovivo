//! Atomic retail POS draft-completion and draft-discard engines mirroring:
//! - `packages/server/src/application/sales/discardDraft.ts` (`sales.discardDraft`)
//! - `packages/server/src/application/sales/runCompleteDraft.ts` (`sales.completeDraft`)
//!
//! Vertical/advanced flows (controlled/prepared kitchen drafts, restaurant checks,
//! KDS, fiscal emission, loyalty, promotions, credit/transfer/store-credit tenders,
//! tips/service-charge, lots, serials, bundles, modifier BOMs, pharmacy, external
//! orders, loss-prevention, price overrides, and manager approvals) return
//! `false` from their pre-check helpers BEFORE reserving the idempotency key so
//! Fastify handles them with 100% parity.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, normalize_js_json, write_audit_log_in_tx};
use crate::cash_sessions::{
    assert_cash_session_still_open, get_active_cash_session_id, insert_cash_movement_in_tx,
};
use crate::companies::has_any_fiscal_enabled;
use crate::dashboard::parse_supported_timezone;
use crate::idempotency::{IdempotencyLookup, TxIdempotencyGuard, complete_command_in_tx};
use crate::locale::resolve_tenant_locale;
use crate::modules::is_module_active_for_tenant;
use crate::money::{is_unit_price_override, resolve_payable_total, round_money, round_payable};
use crate::sales_create::{
    CreateSaleError, PersistedPaymentSummary, has_any_loss_prevention_rule_enabled,
    resolve_checkout_timing, resolve_header_snapshots, resolve_tenant_currency_code,
    resolve_tier_unit_price,
};
use crate::sales_drafts::{
    SalesDraftError, owns_active_draft_claim, owns_parked_draft, resolve_draft_site_evidence,
};
use crate::sales_read::{
    COMMAND_RESULT_REF_KEY, GetSaleRecordOutcome, SaleRecord, get_sale_record,
    sale_record_needs_fastify_fallback,
};
use crate::sales_void::{VoidSaleError, credit_inventory_balance_and_valuation_in_tx};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

const PAYMENT_SUM_EPSILON: f64 = 0.005;

fn round_quantity_12(val: f64) -> f64 {
    let factor = 1e12_f64;
    (val * factor).round() / factor
}

// ============================================================================
// Errors
// ============================================================================

#[derive(Debug, Error)]
pub enum DraftLifecycleError {
    #[error(transparent)]
    Draft(#[from] SalesDraftError),
    #[error("Product {product_id} was not found while discarding the sale")]
    ReversalProductMissing { product_id: String },
    #[error("A variant matrix parent cannot hold stock")]
    VariantParentNotSellable,
    #[error("Inventory valuation changed concurrently; retry the discard")]
    InventoryValueChanged,
    #[error("{message}")]
    DraftConflict {
        operation: &'static str,
        actual_status: String,
        message: &'static str,
    },
    #[error("Resume the draft with sales.resume before completing it")]
    CompleteDraftSuspended { sale_id: String },
    #[error("Resume and claim this draft before completing it")]
    CompleteOwnershipRequired { claimed: bool },
    #[error("An open cash session is required for this sale")]
    CashSessionRequired,
    #[error("Complete the draft at the site where its inventory was reserved")]
    DraftSiteMismatch {
        expected_site_id: String,
        actual_site_id: String,
    },
    #[error("Cannot complete a draft without line items")]
    SaleWithoutItems,
    #[error("A draft product no longer belongs to the current tenant")]
    ProductInvalid {
        product_id: String,
        product_name: String,
    },
    #[error("Customer does not exist or is inactive")]
    CustomerInvalid,
    #[error("The selected price tier no longer matches the persisted draft")]
    PriceTierMismatch {
        expected_price_tier: i64,
        received_price_tier: i64,
    },
    #[error("Payment amounts must use the currency payable unit")]
    TenderNotPayableUnit { currency_code: String },
    #[error("Sum of payments ({sum}) does not match sale total ({total})")]
    PaymentsSumMismatch { sum: f64, total: f64 },
    #[error("Amount received is below the sale total")]
    AmountReceivedBelowTotal,
    #[error("Site context is required")]
    SiteRequired,
    #[error("Fastify fallback required")]
    FallbackRequired,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for DraftLifecycleError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

// ============================================================================
// sales.discardDraft (retail fast path)
// ============================================================================

#[derive(Debug, Clone)]
pub struct DiscardDraftInput {
    pub sale_id: String,
    pub reason: Option<String>,
    pub approval_request_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DiscardDraftOutcome {
    pub id: String,
    pub sale_number: String,
    pub inventory_movement_ids: Vec<String>,
    pub audit_log_id: Option<String>,
    pub sync_outbox_id: String,
}

/// Checks BEFORE reserving the idempotency key whether `sales.discardDraft` can
/// run natively in Rust without KDS, restaurant checks, lots, serials, bundles,
/// modifier BOMs, external orders, or manager approvals.
pub fn is_discard_draft_fast_path_eligible(
    conn: &Connection,
    tenant_id: &str,
    input: &DiscardDraftInput,
) -> Result<bool, DbError> {
    if input.approval_request_id.is_some() {
        return Ok(false);
    }
    if is_module_active_for_tenant(conn, tenant_id, "kds")? {
        return Ok(false);
    }
    let has_kds_orders: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM kds_orders WHERE tenant_id = ?1)",
        params![tenant_id],
        |r| r.get(0),
    )?;
    if has_kds_orders {
        return Ok(false);
    }

    let checks: &[&str] = &[
        "SELECT 1 FROM restaurant_checks WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM external_orders WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM sale_item_lots sil INNER JOIN sale_items si ON si.id = sil.sale_item_id WHERE sil.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM sale_item_serials sis INNER JOIN sale_items si ON si.id = sis.sale_item_id WHERE sis.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM sale_item_bundle_components sbc INNER JOIN sale_items si ON si.id = sbc.sale_item_id WHERE sbc.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM sale_item_modifier_bom_components smb INNER JOIN sale_items si ON si.id = smb.sale_item_id WHERE smb.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
    ];
    for &sql in checks {
        let hit: Option<i64> = conn
            .query_row(sql, params![tenant_id, input.sale_id], |r| r.get(0))
            .optional()?;
        if hit.is_some() {
            return Ok(false);
        }
    }

    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub fn discard_retail_draft_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    operation_id: &str,
    idem_guard: &TxIdempotencyGuard<'_>,
    input: &DiscardDraftInput,
) -> Result<DiscardDraftOutcome, DraftLifecycleError> {
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    if parse_supported_timezone(&locale.timezone).is_none() {
        return Err(DraftLifecycleError::Draft(
            SalesDraftError::TenantTimezoneInvalid,
        ));
    }
    let now = now_iso_utc();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !is_discard_draft_fast_path_eligible(&tx, tenant_id, input)? {
        return Err(DraftLifecycleError::FallbackRequired);
    }

    struct DraftRow {
        id: String,
        sale_number: String,
        total: f64,
        status: String,
        cash_session_id: Option<String>,
        table_id: Option<String>,
        created_by: String,
        suspended_at: Option<String>,
        suspended_by: Option<String>,
        resumed_by: Option<String>,
        resumed_device_id: Option<String>,
        sync_version: Option<i64>,
    }
    let current: Option<DraftRow> = tx
        .prepare_cached(
            "SELECT id, sale_number, total, status, cash_session_id, table_id,
                    created_by, suspended_at, suspended_by, resumed_by, resumed_device_id,
                    sync_version
             FROM sales
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
        )?
        .query_row(params![input.sale_id, tenant_id], |r| {
            Ok(DraftRow {
                id: r.get(0)?,
                sale_number: r.get(1)?,
                total: r.get(2)?,
                status: r.get(3)?,
                cash_session_id: r.get(4)?,
                table_id: r.get(5)?,
                created_by: r.get(6)?,
                suspended_at: r.get(7)?,
                suspended_by: r.get(8)?,
                resumed_by: r.get(9)?,
                resumed_device_id: r.get(10)?,
                sync_version: r.get(11)?,
            })
        })
        .optional()?;

    let Some(current) = current else {
        return Err(DraftLifecycleError::Draft(SalesDraftError::SaleNotFound));
    };
    if current.status != "draft" {
        return Err(DraftLifecycleError::Draft(SalesDraftError::DraftRequired {
            operation: "discard",
            actual_status: current.status,
            message: "Only draft sales can be discarded",
        }));
    }

    let can_discard = matches!(actor_role, "manager" | "admin")
        || owns_active_draft_claim(
            current.suspended_at.as_deref(),
            current.resumed_by.as_deref(),
            current.resumed_device_id.as_deref(),
            actor_id,
            Some(idem_guard.device_id),
        )
        || owns_parked_draft(
            current.suspended_at.as_deref(),
            current.suspended_by.as_deref(),
            &current.created_by,
            actor_id,
        );
    if !can_discard {
        return Err(DraftLifecycleError::Draft(
            SalesDraftError::SuspendOwnershipRequired {
                operation: "discard",
                message: "Only the cashier who owns this draft can discard it",
            },
        ));
    }

    let draft_site = resolve_draft_site_evidence(
        &tx,
        tenant_id,
        &current.id,
        current.cash_session_id.as_deref(),
        current.table_id.as_deref(),
    )?;

    struct DiscardLine {
        product_id: String,
        quantity: f64,
        unit_equivalence: f64,
        tracks_stock: bool,
        inventory_cost_cents: Option<i64>,
        cogs_cost_cents: Option<i64>,
    }
    let items: Vec<DiscardLine> = {
        let mut stmt = tx.prepare_cached(
            "SELECT product_id, quantity, unit_equivalence, tracks_stock_snapshot,
                    inventory_cost_cents, cogs_cost_cents
             FROM sale_items
             WHERE sale_id = ?1",
        )?;
        stmt.query_map(params![input.sale_id], |r| {
            Ok(DiscardLine {
                product_id: r.get(0)?,
                quantity: r.get(1)?,
                unit_equivalence: r.get(2)?,
                tracks_stock: r.get::<_, Option<i64>>(3)?.unwrap_or(1) != 0,
                inventory_cost_cents: r.get(4)?,
                cogs_cost_cents: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    if draft_site.site_id.is_none() && items.iter().any(|i| i.tracks_stock) {
        return Err(DraftLifecycleError::Draft(
            SalesDraftError::DraftSiteUnknown {
                message: "Stock cannot be restored without verifiable draft site provenance",
                details: json!({ "saleId": input.sale_id }),
            },
        ));
    }

    let mut product_stock_state: HashMap<String, f64> = HashMap::new();
    for item in &items {
        if !item.tracks_stock || product_stock_state.contains_key(&item.product_id) {
            continue;
        }
        let exists_prod: Option<String> = tx
            .query_row(
                "SELECT id FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![item.product_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists_prod.is_none() {
            return Err(DraftLifecycleError::ReversalProductMissing {
                product_id: item.product_id.clone(),
            });
        }
        let total_stock: f64 = tx
            .query_row(
                "SELECT COALESCE(total, 0) FROM product_stock_totals
                 WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
                params![tenant_id, item.product_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0.0);
        product_stock_state.insert(item.product_id.clone(), total_stock);
    }

    let mut inventory_movement_ids = Vec::new();
    let reversal_note = format!("Discarded draft {}", current.sale_number);
    for item in &items {
        if !item.tracks_stock {
            continue;
        }
        let normalized_qty = round_quantity_12(item.quantity * item.unit_equivalence);
        let prev_stock = product_stock_state
            .get(&item.product_id)
            .copied()
            .ok_or_else(|| DraftLifecycleError::ReversalProductMissing {
                product_id: item.product_id.clone(),
            })?;
        let new_stock = round_quantity_12(prev_stock + normalized_qty);
        product_stock_state.insert(item.product_id.clone(), new_stock);

        let mv_id = nanoid_21();
        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type, quantity,
                previous_stock, new_stock, reference, notes, created_by,
                sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'return', ?5, ?6, ?7, ?8, ?9, ?10, 'pending', 1, ?11)",
            params![
                mv_id,
                tenant_id,
                item.product_id,
                draft_site.site_id,
                normalized_qty,
                prev_stock,
                new_stock,
                input.sale_id,
                reversal_note,
                actor_id,
                now,
            ],
        )?;
        inventory_movement_ids.push(mv_id.clone());

        if let Some(ref site_id) = draft_site.site_id {
            let val_delta = credit_inventory_balance_and_valuation_in_tx(
                &tx,
                tenant_id,
                site_id,
                &item.product_id,
                normalized_qty,
                item.inventory_cost_cents,
                item.cogs_cost_cents,
                &now,
            )
            .map_err(|err| match err {
                VoidSaleError::VariantParentNotSellable => {
                    DraftLifecycleError::VariantParentNotSellable
                }
                VoidSaleError::InventoryValueChanged => DraftLifecycleError::InventoryValueChanged,
                VoidSaleError::Db(e) => DraftLifecycleError::Db(e),
                _ => DraftLifecycleError::FallbackRequired,
            })?;
            let (inv_cents, cogs_cents) = match val_delta {
                Some((inv, cogs)) => (Some(inv), Some(cogs)),
                None => (item.inventory_cost_cents, item.cogs_cost_cents),
            };
            if let (Some(ic), Some(cc)) = (inv_cents, cogs_cents) {
                tx.execute(
                    "UPDATE inventory_movements
                     SET inventory_value_delta_cents = ?1, cogs_value_delta_cents = ?2
                     WHERE id = ?3 AND tenant_id = ?4",
                    params![ic, cc, mv_id, tenant_id],
                )?;
            }
        }
    }

    let next_sync_version = current.sync_version.unwrap_or(0) + 1;
    let changed = tx.execute(
        "UPDATE sales
         SET status = 'cancelled',
             suspended_at = NULL,
             suspended_by = NULL,
             resumed_by = NULL,
             resumed_device_id = NULL,
             suspended_label = NULL,
             sync_status = 'pending',
             sync_version = ?1,
             updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND status = 'draft'",
        params![next_sync_version, now, input.sale_id, tenant_id],
    )?;
    if changed != 1 {
        return Err(DraftLifecycleError::DraftConflict {
            operation: "discard",
            actual_status: "stale_snapshot".to_string(),
            message: "The draft changed while it was being discarded",
        });
    }

    let clean_reason: Option<&str> = input
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let before_val = json!({
        "saleNumber": current.sale_number,
        "total": current.total,
        "status": current.status,
        "suspendedAt": current.suspended_at,
        "suspendedBy": current.suspended_by,
        "resumedBy": current.resumed_by,
        "resumedDeviceId": current.resumed_device_id,
    });
    let after_val = json!({
        "status": "cancelled",
        "suspendedAt": Value::Null,
        "suspendedBy": Value::Null,
        "resumedBy": Value::Null,
        "resumedDeviceId": Value::Null,
    });
    let meta_val = json!({
        "controlled": false,
        "reason": clean_reason,
        "precheckPrinted": false,
        "reversedItems": items.len(),
        "writtenOffItems": 0,
    });

    let audit_log_id = write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "sale.discard",
            resource_type: "sale",
            resource_id: &input.sale_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": input.sale_id,
        "status": "cancelled",
        "discarded": true,
        "syncVersion": next_sync_version,
    });
    let (sync_outbox_id, _) = enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sales",
            entity_id: &input.sale_id,
            operation: "update",
            data: &sync_data,
            operation_id: Some(operation_id),
            idempotency_key: Some(idem_guard.idempotency_key),
            device_id: Some(idem_guard.device_id),
        },
    )?;

    let lookup = IdempotencyLookup {
        tenant_id,
        device_id: idem_guard.device_id,
        idempotency_key: idem_guard.idempotency_key,
        operation_kind: idem_guard.operation_kind,
    };
    let committed_result = json!({
        "id": input.sale_id,
        "status": "cancelled",
    });
    complete_command_in_tx(
        &tx,
        &lookup,
        &idem_guard.identity,
        idem_guard.reservation_id,
        idem_guard.request_hash,
        &committed_result,
    )?;

    tx.commit()?;

    Ok(DiscardDraftOutcome {
        id: input.sale_id.clone(),
        sale_number: current.sale_number,
        inventory_movement_ids,
        audit_log_id: Some(audit_log_id),
        sync_outbox_id,
    })
}

// ============================================================================
// sales.completeDraft (retail fast path)
// ============================================================================

#[derive(Debug, Clone)]
pub struct CompleteDraftPaymentInput {
    pub method: String,
    pub amount: f64,
    pub reference: Option<String>,
    pub loyalty_points: Option<i64>,
    pub transfer_destination_id: Option<String>,
    pub presentation_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CompleteDraftInput {
    pub sale_id: String,
    pub price_tier: Option<i64>,
    /// `None` = omitted (keep draft's stored customer); `Some(None)` = explicit null (clear);
    /// `Some(Some(id))` = attach/reassign customer.
    pub customer_id: Option<Option<String>>,
    pub payment_method: String,
    pub payment_status: String,
    pub notes: Option<String>,
    pub amount_received: Option<f64>,
    pub tip_amount: f64,
    pub tip_method: Option<String>,
    pub service_charge_amount: f64,
    pub service_charge_rate: Option<f64>,
    pub payments: Option<Vec<CompleteDraftPaymentInput>>,
    pub credit_override: bool,
    pub has_approval_requests: bool,
    pub checkout_started_at: Option<String>,
    pub has_promotion_fingerprint: bool,
    pub has_pharmacy_evidence: bool,
    pub has_electronic_invoice: bool,
}

#[derive(Debug)]
pub struct CompleteDraftOutcome {
    pub record: Box<SaleRecord>,
    pub change: f64,
    pub sale_site_id: String,
    pub cash_session_id: String,
    pub dominant_method: String,
    pub payment_status: String,
    pub cash_collected_amount: f64,
    pub cash_movement_id: Option<String>,
    pub completion_audit_id: Option<String>,
    pub payment_effects: Vec<PersistedPaymentSummary>,
    pub sync_outbox_id: String,
    pub currency_code: String,
}

pub fn is_complete_draft_fast_path_input(input: &CompleteDraftInput) -> bool {
    if input.tip_amount != 0.0
        || input.tip_method.is_some()
        || input.service_charge_amount != 0.0
        || input.service_charge_rate.is_some()
        || input.credit_override
        || input.has_approval_requests
        || input.has_promotion_fingerprint
        || input.has_pharmacy_evidence
        || input.has_electronic_invoice
    {
        return false;
    }
    if !matches!(input.payment_method.as_str(), "cash" | "card" | "other") {
        return false;
    }
    if let Some(ref list) = input.payments {
        for p in list {
            if !matches!(p.method.as_str(), "cash" | "card" | "other")
                || p.loyalty_points.is_some()
                || p.transfer_destination_id.is_some()
                || p.presentation_id.is_some()
            {
                return false;
            }
        }
    }
    true
}

/// Checks BEFORE reserving the idempotency key whether `sales.completeDraft`
/// can run natively in Rust.
pub fn is_complete_draft_fast_path_eligible(
    conn: &Connection,
    tenant_id: &str,
    input: &CompleteDraftInput,
) -> Result<bool, DbError> {
    if !is_complete_draft_fast_path_input(input) {
        return Ok(false);
    }
    if sale_record_needs_fastify_fallback(conn, tenant_id, &input.sale_id)? {
        return Ok(false);
    }

    let settings_raw: Option<String> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let settings: Value = settings_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| json!({}));

    if has_any_fiscal_enabled(&settings) {
        return Ok(false);
    }
    if settings
        .get("restaurant")
        .and_then(|r| r.get("serviceChargeRate"))
        .and_then(Value::as_f64)
        .is_some_and(|rate| rate > 0.0)
    {
        return Ok(false);
    }
    if settings
        .get("loyalty")
        .and_then(|l| l.get("enabled"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Ok(false);
    }
    if has_any_loss_prevention_rule_enabled(conn, tenant_id)? {
        return Ok(false);
    }
    if is_module_active_for_tenant(conn, tenant_id, "kds")?
        || is_module_active_for_tenant(conn, tenant_id, "events-api")?
    {
        return Ok(false);
    }

    let draft_header: Option<(Option<String>, Option<i64>, Option<f64>)> = conn
        .query_row(
            "SELECT table_id, price_tier, discount_amount FROM sales WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![input.sale_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((table_id, stored_tier, discount_amount)) = draft_header else {
        // Missing sale -> stay on Rust path so SALE_NOT_FOUND returns natively.
        return Ok(true);
    };
    if table_id.is_some() || discount_amount.unwrap_or(0.0) != 0.0 {
        return Ok(false);
    }

    let attachment_checks: &[&str] = &[
        "SELECT 1 FROM restaurant_checks WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM external_orders WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM sale_item_lots sil INNER JOIN sale_items si ON si.id = sil.sale_item_id WHERE sil.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM sale_item_serials sis INNER JOIN sale_items si ON si.id = sis.sale_item_id WHERE sis.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM pharmacy_product_profiles ppp INNER JOIN sale_items si ON si.product_id = ppp.product_id WHERE ppp.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
    ];
    for &sql in attachment_checks {
        let hit: Option<i64> = conn
            .query_row(sql, params![tenant_id, input.sale_id], |r| r.get(0))
            .optional()?;
        if hit.is_some() {
            return Ok(false);
        }
    }

    // Check for unverifiable legacy prices or price overrides so manager approvals
    // and sale.price_override audit rows stay handled by Fastify.
    let applied_tier = match stored_tier {
        Some(1..=3) => stored_tier.unwrap(),
        _ => 1,
    };
    let mut stmt = conn.prepare_cached(
        "SELECT si.unit_price, si.discount, si.restaurant_modifier_amount,
                si.catalog_unit_price1, si.catalog_unit_price2, si.catalog_unit_price3,
                uxp.price, uxp.price2, uxp.price3, uxp.is_base,
                p.price, p.price2, p.price3
         FROM sale_items si
         LEFT JOIN products p ON p.id = si.product_id AND p.tenant_id = ?1
         LEFT JOIN unit_x_product uxp ON uxp.product_id = p.id AND uxp.unit_id = si.unit_id
         WHERE si.sale_id = ?2",
    )?;
    type PriceRow = (
        f64,
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<i64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
    );
    let rows: Vec<PriceRow> = stmt
        .query_map(params![tenant_id, input.sale_id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
                r.get(12)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    for (
        unit_price,
        line_discount,
        mod_amt,
        cat1,
        cat2,
        cat3,
        assign1,
        assign2,
        assign3,
        is_base,
        prod1,
        prod2,
        prod3,
    ) in rows
    {
        if line_discount.unwrap_or(0.0) != 0.0 || cat1.is_none() || cat2.is_none() || cat3.is_none()
        {
            return Ok(false);
        }
        let modifier = round_money(mod_amt.unwrap_or(0.0));
        let base_retail = round_money(cat1.or(assign1).unwrap_or(unit_price - modifier));
        let retail_unit = round_money(base_retail + modifier);
        let fallback_prod = [
            prod1.unwrap_or(base_retail),
            prod2.unwrap_or(0.0),
            prod3.unwrap_or(0.0),
        ];
        let assign = [base_retail, assign2.unwrap_or(0.0), assign3.unwrap_or(0.0)];
        let is_base_bool = is_base == Some(1);
        let p2 = round_money(
            cat2.unwrap_or_else(|| resolve_tier_unit_price(2, assign, is_base_bool, fallback_prod))
                + modifier,
        );
        let p3 = round_money(
            cat3.unwrap_or_else(|| resolve_tier_unit_price(3, assign, is_base_bool, fallback_prod))
                + modifier,
        );
        let ref_unit = match applied_tier {
            2 => p2,
            3 => p3,
            _ => retail_unit,
        };
        if is_unit_price_override(unit_price, ref_unit, retail_unit) {
            return Ok(false);
        }
    }

    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub fn complete_retail_draft_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    actor_role: &str,
    operation_id: &str,
    idem_guard: &TxIdempotencyGuard<'_>,
    input: &CompleteDraftInput,
) -> Result<CompleteDraftOutcome, DraftLifecycleError> {
    struct ExistingDraft {
        id: String,
        sale_number: String,
        status: String,
        suspended_at: Option<String>,
        resumed_by: Option<String>,
        resumed_device_id: Option<String>,
        cash_session_id: Option<String>,
        table_id: Option<String>,
        customer_id: Option<String>,
        price_tier: Option<i64>,
        subtotal: Option<f64>,
        tax_amount: Option<f64>,
        discount_amount: Option<f64>,
        currency_code: Option<String>,
        payment_status: String,
        notes: Option<String>,
        created_by: String,
        sync_version: Option<i64>,
        updated_at: String,
    }

    let existing: Option<ExistingDraft> = conn
        .prepare_cached(
            "SELECT id, sale_number, status, suspended_at, resumed_by, resumed_device_id,
                    cash_session_id, table_id, customer_id, price_tier, subtotal, tax_amount,
                    discount_amount, currency_code, payment_status, notes, created_by,
                    sync_version, updated_at
             FROM sales
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
        )?
        .query_row(params![input.sale_id, tenant_id], |r| {
            Ok(ExistingDraft {
                id: r.get(0)?,
                sale_number: r.get(1)?,
                status: r.get(2)?,
                suspended_at: r.get(3)?,
                resumed_by: r.get(4)?,
                resumed_device_id: r.get(5)?,
                cash_session_id: r.get(6)?,
                table_id: r.get(7)?,
                customer_id: r.get(8)?,
                price_tier: r.get(9)?,
                subtotal: r.get(10)?,
                tax_amount: r.get(11)?,
                discount_amount: r.get(12)?,
                currency_code: r.get(13)?,
                payment_status: r.get(14)?,
                notes: r.get(15)?,
                created_by: r.get(16)?,
                sync_version: r.get(17)?,
                updated_at: r.get(18)?,
            })
        })
        .optional()?;

    let Some(existing) = existing else {
        return Err(DraftLifecycleError::Draft(SalesDraftError::SaleNotFound));
    };
    if existing.status != "draft" {
        return Err(DraftLifecycleError::Draft(SalesDraftError::DraftRequired {
            operation: "complete",
            actual_status: existing.status,
            message: "Only draft sales can be completed",
        }));
    }
    if existing.suspended_at.is_some() {
        return Err(DraftLifecycleError::CompleteDraftSuspended {
            sale_id: input.sale_id.clone(),
        });
    }

    let draft_site = resolve_draft_site_evidence(
        conn,
        tenant_id,
        &existing.id,
        existing.cash_session_id.as_deref(),
        existing.table_id.as_deref(),
    )?;
    let can_override = matches!(actor_role, "manager" | "admin");
    let owns_active = owns_active_draft_claim(
        existing.suspended_at.as_deref(),
        existing.resumed_by.as_deref(),
        existing.resumed_device_id.as_deref(),
        actor_id,
        Some(idem_guard.device_id),
    );
    if !owns_active && !can_override {
        return Err(DraftLifecycleError::CompleteOwnershipRequired {
            claimed: existing.resumed_by.is_some(),
        });
    }

    let active_session_id = get_active_cash_session_id(conn, tenant_id, site_id, actor_id)?
        .ok_or(DraftLifecycleError::CashSessionRequired)?;
    if let Some(ref expected_site) = draft_site.site_id
        && expected_site != site_id
    {
        return Err(DraftLifecycleError::DraftSiteMismatch {
            expected_site_id: expected_site.clone(),
            actual_site_id: site_id.to_string(),
        });
    }

    struct DraftItemCheck {
        id: String,
        product_id: String,
        tracks_stock: bool,
        product_name_snapshot: Option<String>,
        product_name: Option<String>,
        product_sku: Option<String>,
    }
    let draft_items: Vec<DraftItemCheck> = {
        let mut stmt = conn.prepare_cached(
            "SELECT si.id, si.product_id, si.tracks_stock_snapshot,
                    si.product_name_snapshot, p.name, p.sku
             FROM sale_items si
             LEFT JOIN products p ON p.id = si.product_id AND p.tenant_id = ?1
             WHERE si.sale_id = ?2
             ORDER BY si.id ASC",
        )?;
        stmt.query_map(params![tenant_id, input.sale_id], |r| {
            Ok(DraftItemCheck {
                id: r.get(0)?,
                product_id: r.get(1)?,
                tracks_stock: r.get::<_, Option<i64>>(2)?.unwrap_or(1) != 0,
                product_name_snapshot: r.get(3)?,
                product_name: r.get(4)?,
                product_sku: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    if draft_items.is_empty() {
        return Err(DraftLifecycleError::SaleWithoutItems);
    }
    if draft_site.site_id.is_none() && draft_items.iter().any(|i| i.tracks_stock) {
        return Err(DraftLifecycleError::Draft(
            SalesDraftError::DraftSiteUnknown {
                message: "A stock-managed draft cannot be completed without verifiable site provenance",
                details: json!({ "saleId": input.sale_id }),
            },
        ));
    }
    for item in &draft_items {
        if item.product_name.is_none() {
            return Err(DraftLifecycleError::ProductInvalid {
                product_id: item.product_id.clone(),
                product_name: item
                    .product_name_snapshot
                    .clone()
                    .unwrap_or_else(|| item.product_id.clone()),
            });
        }
    }

    // Resolve final customer (omitted keeps draft's customer; explicit null clears it).
    let requested_customer_id: Option<&str> = match &input.customer_id {
        None => existing.customer_id.as_deref(),
        Some(None) => None,
        Some(Some(cid)) => Some(cid.as_str()),
    };
    let final_customer_id: Option<String> = if let Some(cid) = requested_customer_id {
        let row: Option<(String, Option<i64>, String)> = conn
            .query_row(
                "SELECT id, is_active, privacy_status FROM customers
                 WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![cid, tenant_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        match row {
            Some((id, act, priv_st)) if act != Some(0) && priv_st == "active" => Some(id),
            _ => return Err(DraftLifecycleError::CustomerInvalid),
        }
    } else {
        None
    };

    let applied_price_tier = match existing.price_tier {
        Some(1..=3) => existing.price_tier.unwrap(),
        _ => 1,
    };
    if let Some(req_tier) = input.price_tier
        && req_tier != applied_price_tier
    {
        return Err(DraftLifecycleError::PriceTierMismatch {
            expected_price_tier: applied_price_tier,
            received_price_tier: req_tier,
        });
    }

    let locale = resolve_tenant_locale(conn, tenant_id)?;
    if parse_supported_timezone(&locale.timezone).is_none() {
        return Err(DraftLifecycleError::Draft(
            SalesDraftError::TenantTimezoneInvalid,
        ));
    }
    let now = now_iso_utc();
    let (checkout_started_at, checkout_completed_at) =
        resolve_checkout_timing(input.checkout_started_at.as_deref(), &now);

    let draft_subtotal = existing.subtotal.unwrap_or(0.0);
    let draft_tax_amount = existing.tax_amount.unwrap_or(0.0);
    let draft_discount_amount = existing.discount_amount.unwrap_or(0.0);
    let base_total = round_money(draft_subtotal + draft_tax_amount - draft_discount_amount);

    let sale_currency_code = match existing.currency_code.as_deref() {
        Some(c) if !c.trim().is_empty() => c.to_string(),
        _ => resolve_tenant_currency_code(conn, tenant_id)?,
    };

    let settings_raw: Option<String> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let settings: Value = settings_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| json!({}));

    let cash_rounding_step = settings
        .get("cashClose")
        .and_then(|c| c.get("cashRoundingStep"))
        .and_then(Value::as_i64)
        .filter(|&s| crate::money::is_valid_cash_rounding_step(s));
    let payment_fee_rates: HashMap<String, f64> = settings
        .get("cashClose")
        .and_then(|c| c.get("paymentFeeRates"))
        .and_then(Value::as_object)
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| {
                    let rate = round_money(v.as_f64()?);
                    if rate > 0.0 && rate <= 100.0 {
                        Some((k.clone(), rate))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let is_cash_only = match input.payments.as_deref() {
        Some(list) if !list.is_empty() => list.iter().all(|p| p.method == "cash"),
        _ => input.payment_method == "cash",
    };
    let payable = resolve_payable_total(
        base_total,
        Some(&sale_currency_code),
        if is_cash_only {
            cash_rounding_step
        } else {
            None
        },
    );
    let total = payable.total;
    let rounding_adjustment = payable.rounding_adjustment;

    // Resolve payment plan (split or legacy).
    let (
        payment_rows,
        dominant_method,
        payment_status,
        change,
        cash_collected_amount,
        cash_received_snapshot,
        cash_change_snapshot,
    ) = if let Some(ref raw_payments) = input.payments
        && !raw_payments.is_empty()
    {
        let mut rows: Vec<(String, f64, Option<String>)> = Vec::with_capacity(raw_payments.len());
        let mut sum = 0.0;
        for p in raw_payments {
            let amt = round_money(p.amount);
            if round_payable(amt, Some(&sale_currency_code), None) != amt {
                return Err(DraftLifecycleError::TenderNotPayableUnit {
                    currency_code: sale_currency_code,
                });
            }
            sum = round_money(sum + amt);
            rows.push((p.method.clone(), amt, p.reference.clone()));
        }
        if (sum - total).abs() >= PAYMENT_SUM_EPSILON {
            return Err(DraftLifecycleError::PaymentsSumMismatch { sum, total });
        }
        let mut dominant_idx = 0usize;
        for idx in 1..rows.len() {
            if rows[idx].1 > rows[dominant_idx].1 {
                dominant_idx = idx;
            }
        }
        let dominant = rows[dominant_idx].0.clone();
        let cash_sum = rows
            .iter()
            .filter(|(m, _, _)| m == "cash")
            .fold(0.0, |acc, (_, a, _)| round_money(acc + *a));
        let split_change = match input.amount_received.map(round_money) {
            Some(ar) if ar > total => round_money(ar - total),
            _ => 0.0,
        };
        (
            rows,
            dominant,
            "paid".to_string(),
            split_change,
            cash_sum,
            None,
            None,
        )
    } else {
        let amt_received = input.amount_received.map(round_money);
        if let Some(ar) = amt_received
            && input.payment_method == "cash"
            && round_payable(ar, Some(&sale_currency_code), None) != ar
        {
            return Err(DraftLifecycleError::TenderNotPayableUnit {
                currency_code: sale_currency_code,
            });
        }
        let legacy_amount = round_money(amt_received.unwrap_or(total).min(total));
        let change = if let Some(ar) = amt_received
            && ar > total
        {
            round_money(ar - total)
        } else {
            0.0
        };
        let pay_status = match amt_received {
            None => input.payment_status.clone(),
            Some(ar) if ar >= total => "paid".to_string(),
            Some(ar) if ar > 0.0 => "partial".to_string(),
            Some(_) => input.payment_status.clone(),
        };
        if let Some(ar) = amt_received
            && pay_status == "paid"
            && ar < total
        {
            return Err(DraftLifecycleError::AmountReceivedBelowTotal);
        }
        let cash_collected = if input.payment_method != "cash" {
            0.0
        } else if let Some(ar) = amt_received {
            round_money((ar - change).max(0.0))
        } else {
            total
        };
        let (cash_recv_snap, cash_chg_snap) = if input.payment_method == "cash" {
            (Some(amt_received.unwrap_or(total)), Some(change))
        } else {
            (None, None)
        };
        (
            vec![(input.payment_method.clone(), legacy_amount, None)],
            input.payment_method.clone(),
            pay_status,
            change,
            cash_collected,
            cash_recv_snap,
            cash_chg_snap,
        )
    };

    let snapshots = resolve_header_snapshots(
        conn,
        tenant_id,
        final_customer_id.as_deref(),
        site_id,
        &existing.created_by,
        &locale.locale,
    )
    .map_err(|err| match err {
        CreateSaleError::SiteRequired => DraftLifecycleError::SiteRequired,
        CreateSaleError::Db(e) => DraftLifecycleError::Db(e),
        _ => DraftLifecycleError::FallbackRequired,
    })?;

    let next_sync_version = existing.sync_version.unwrap_or(0) + 1;
    let final_notes = input.notes.as_deref().or(existing.notes.as_deref());

    // Authoritative IMMEDIATE write transaction.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !is_complete_draft_fast_path_eligible(&tx, tenant_id, input)? {
        return Err(DraftLifecycleError::FallbackRequired);
    }
    if !assert_cash_session_still_open(&tx, tenant_id, &active_session_id)? {
        return Err(DraftLifecycleError::CashSessionRequired);
    }

    struct TxDraftCheck {
        status: String,
        suspended_at: Option<String>,
        resumed_by: Option<String>,
        resumed_device_id: Option<String>,
        cash_session_id: Option<String>,
        table_id: Option<String>,
    }
    let tx_draft: Option<TxDraftCheck> = tx
        .prepare_cached(
            "SELECT status, suspended_at, resumed_by, resumed_device_id, cash_session_id, table_id
             FROM sales
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
        )?
        .query_row(params![input.sale_id, tenant_id], |r| {
            Ok(TxDraftCheck {
                status: r.get(0)?,
                suspended_at: r.get(1)?,
                resumed_by: r.get(2)?,
                resumed_device_id: r.get(3)?,
                cash_session_id: r.get(4)?,
                table_id: r.get(5)?,
            })
        })
        .optional()?;
    let Some(tx_draft) = tx_draft else {
        return Err(DraftLifecycleError::DraftConflict {
            operation: "complete",
            actual_status: "missing".to_string(),
            message: "The draft changed while checkout was being completed",
        });
    };
    if tx_draft.status != "draft" || tx_draft.suspended_at.is_some() {
        return Err(DraftLifecycleError::DraftConflict {
            operation: "complete",
            actual_status: tx_draft.status,
            message: "The draft changed while checkout was being completed",
        });
    }
    let tx_draft_site = resolve_draft_site_evidence(
        &tx,
        tenant_id,
        &input.sale_id,
        tx_draft.cash_session_id.as_deref(),
        tx_draft.table_id.as_deref(),
    )?;
    let tx_owns_active = owns_active_draft_claim(
        tx_draft.suspended_at.as_deref(),
        tx_draft.resumed_by.as_deref(),
        tx_draft.resumed_device_id.as_deref(),
        actor_id,
        Some(idem_guard.device_id),
    );
    if !tx_owns_active && !can_override {
        return Err(DraftLifecycleError::CompleteOwnershipRequired {
            claimed: tx_draft.resumed_by.is_some(),
        });
    }
    if let Some(ref expected_site) = tx_draft_site.site_id
        && expected_site != site_id
    {
        return Err(DraftLifecycleError::DraftSiteMismatch {
            expected_site_id: expected_site.clone(),
            actual_site_id: site_id.to_string(),
        });
    }
    if tx_draft_site.site_id.is_none() && draft_items.iter().any(|i| i.tracks_stock) {
        return Err(DraftLifecycleError::Draft(
            SalesDraftError::DraftSiteUnknown {
                message: "A stock-managed draft cannot be completed without verifiable site provenance",
                details: json!({ "saleId": input.sale_id }),
            },
        ));
    }

    if let Some(ref cid) = final_customer_id {
        let ok: Option<(Option<i64>, String)> = tx
            .query_row(
                "SELECT is_active, privacy_status FROM customers
                 WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![cid, tenant_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match ok {
            Some((act, priv_st)) if act != Some(0) && priv_st == "active" => {}
            _ => return Err(DraftLifecycleError::CustomerInvalid),
        }
    }

    let completed_rows = tx.execute(
        "UPDATE sales
         SET payment_method = ?1,
             payment_status = ?2,
             status = 'completed',
             resumed_by = NULL,
             resumed_device_id = NULL,
             customer_id = ?3,
             customer_name_snapshot = ?4,
             site_name_snapshot = ?5,
             cashier_name_snapshot = ?6,
             receipt_identity_snapshot_version = 1,
             company_name_snapshot = ?7,
             company_tax_id_snapshot = ?8,
             company_address_snapshot = ?9,
             company_phone_snapshot = ?10,
             company_email_snapshot = ?11,
             customer_tax_id_snapshot = ?12,
             receipt_presentation_snapshot_version = 1,
             receipt_template_id_snapshot = ?13,
             receipt_template_kind_snapshot = ?14,
             receipt_template_name_snapshot = ?15,
             receipt_template_layout_snapshot = ?16,
             receipt_logo_url_snapshot = ?17,
             receipt_locale_snapshot = ?18,
             cash_received_snapshot = ?19,
             cash_change_snapshot = ?20,
             cash_session_id = ?21,
             notes = ?22,
             tip_amount = 0,
             tip_method = NULL,
             service_charge_amount = 0,
             service_charge_rate = NULL,
             subtotal = ?23,
             tax_amount = ?24,
             total = ?25,
             rounding_adjustment = ?26,
             checkout_started_at = ?27,
             checkout_completed_at = ?28,
             sync_status = 'pending',
             sync_version = ?29,
             updated_at = ?30
         WHERE id = ?31
           AND tenant_id = ?32
           AND status = 'draft'
           AND suspended_at IS NULL
           AND sync_version IS ?33
           AND updated_at = ?34",
        params![
            dominant_method,
            payment_status,
            final_customer_id,
            snapshots.customer_name,
            snapshots.site_name,
            snapshots.cashier_name,
            snapshots.company_name,
            snapshots.company_tax_id,
            snapshots.company_address,
            snapshots.company_phone,
            snapshots.company_email,
            snapshots.customer_tax_id,
            snapshots.template_id,
            snapshots.template_kind,
            snapshots.template_name,
            snapshots.template_layout_json,
            snapshots.company_logo_url,
            snapshots.receipt_locale,
            cash_received_snapshot,
            cash_change_snapshot,
            active_session_id,
            final_notes,
            draft_subtotal,
            draft_tax_amount,
            total,
            rounding_adjustment,
            checkout_started_at,
            checkout_completed_at,
            next_sync_version,
            now,
            input.sale_id,
            tenant_id,
            existing.sync_version,
            existing.updated_at,
        ],
    )?;
    if completed_rows != 1 {
        return Err(DraftLifecycleError::DraftConflict {
            operation: "complete",
            actual_status: "stale_snapshot".to_string(),
            message: "The draft changed while checkout was being completed",
        });
    }

    for item in &draft_items {
        let updated_item = tx.execute(
            "UPDATE sale_items
             SET product_name_snapshot = ?1,
                 product_sku_snapshot = ?2
             WHERE id = ?3 AND sale_id = ?4",
            params![item.product_name, item.product_sku, item.id, input.sale_id],
        )?;
        if updated_item != 1 {
            return Err(DraftLifecycleError::DraftConflict {
                operation: "complete",
                actual_status: "stale_snapshot".to_string(),
                message: "The draft items changed while checkout was being completed",
            });
        }
    }

    tx.execute(
        "DELETE FROM sale_payments WHERE sale_id = ?1 AND tenant_id = ?2",
        params![input.sale_id, tenant_id],
    )?;

    let mut payment_effects = Vec::with_capacity(payment_rows.len());
    for (method, amount, reference) in &payment_rows {
        let payment_id = nanoid_21();
        let rate = payment_fee_rates
            .get(method.as_str())
            .copied()
            .unwrap_or(0.0);
        let (fee_rate_pct, fee_amount) = if rate > 0.0 && *amount > 0.0 {
            (rate, round_money((*amount * rate) / 100.0))
        } else {
            (0.0, 0.0)
        };
        tx.execute(
            "INSERT INTO sale_payments (
                id, tenant_id, sale_id, method, amount, reference, loyalty_points,
                transfer_destination_id, transfer_destination_label,
                fee_rate_pct, fee_amount,
                sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, NULL, ?7, ?8, 'pending', 1, ?9)",
            params![
                payment_id,
                tenant_id,
                input.sale_id,
                method,
                amount,
                reference,
                fee_rate_pct,
                fee_amount,
                now,
            ],
        )?;
        payment_effects.push(PersistedPaymentSummary {
            id: payment_id,
            method: method.clone(),
            amount: *amount,
        });
    }

    let cash_note = format!("Sale {} · completed from draft", existing.sale_number);
    let cash_movement_id = insert_cash_movement_in_tx(
        &tx,
        tenant_id,
        &active_session_id,
        "sale",
        cash_collected_amount,
        Some(&input.sale_id),
        &cash_note,
        actor_id,
        &now,
    )?;

    let before_val = json!({
        "status": "draft",
        "cashSessionId": existing.cash_session_id,
        "paymentStatus": existing.payment_status,
        "resumedBy": existing.resumed_by,
        "resumedDeviceId": existing.resumed_device_id,
        "customerId": existing.customer_id,
    });
    let after_val = json!({
        "status": "completed",
        "cashSessionId": active_session_id,
        "paymentStatus": payment_status,
        "total": total,
        "customerId": final_customer_id,
        "resumedBy": Value::Null,
        "resumedDeviceId": Value::Null,
    });
    let mut meta = Map::new();
    meta.insert("completedFromDraft".to_string(), json!(true));
    meta.insert("saleNumber".to_string(), json!(existing.sale_number));
    if let Some(ref list) = input.payments
        && !list.is_empty()
    {
        meta.insert("tenderCount".to_string(), json!(list.len()));
    }
    let meta_val = Value::Object(meta);

    let completion_audit_id = write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "sale.complete",
            resource_type: "sale",
            resource_id: &input.sale_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = normalize_js_json(&json!({
        "id": input.sale_id,
        "status": "completed",
        "completedFromDraft": true,
        "total": total,
        "subtotal": draft_subtotal,
        "taxAmount": draft_tax_amount,
        "paymentStatus": payment_status,
        "customerId": final_customer_id,
    }));
    let (sync_outbox_id, _) = enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sales",
            entity_id: &input.sale_id,
            operation: "update",
            data: &sync_data,
            operation_id: Some(operation_id),
            idempotency_key: Some(idem_guard.idempotency_key),
            device_id: Some(idem_guard.device_id),
        },
    )?;

    let lookup = IdempotencyLookup {
        tenant_id,
        device_id: idem_guard.device_id,
        idempotency_key: idem_guard.idempotency_key,
        operation_kind: idem_guard.operation_kind,
    };
    let committed_ref = json!({
        COMMAND_RESULT_REF_KEY: {
            "schemaVersion": 1,
            "kind": "sale_completion",
            "saleId": input.sale_id,
            "responseShape": "completed_draft",
            "change": change,
            "loyaltyPointsEarned": 0,
        }
    });
    complete_command_in_tx(
        &tx,
        &lookup,
        &idem_guard.identity,
        idem_guard.reservation_id,
        idem_guard.request_hash,
        &committed_ref,
    )?;

    tx.commit()?;

    let record = match get_sale_record(conn, tenant_id, &input.sale_id)? {
        GetSaleRecordOutcome::Found(r) => r,
        _ => {
            return Err(DraftLifecycleError::Db(DbError::Sqlite(
                rusqlite::Error::QueryReturnedNoRows,
            )));
        }
    };

    Ok(CompleteDraftOutcome {
        record,
        change,
        sale_site_id: site_id.to_string(),
        cash_session_id: active_session_id,
        dominant_method,
        payment_status,
        cash_collected_amount,
        cash_movement_id,
        completion_audit_id: Some(completion_audit_id),
        payment_effects,
        sync_outbox_id,
        currency_code: sale_currency_code,
    })
}
