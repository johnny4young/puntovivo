//! Retail POS sale return planner and atomic execution mirroring:
//! - `packages/server/src/application/sales/return-planner.ts`
//! - `packages/server/src/application/sales/return-tender-allocation.ts`
//! - `packages/server/src/application/sales/returnApproval.ts`
//! - `packages/server/src/application/sales/partialReturnSale.ts`
//!
//! Vertical/complex returns (lots, serials, bundles, modifier BOMs, pharmacy FNE,
//! credit receivables, loyalty/store-credit tenders or issuance, fiscal credit notes,
//! manager approval grants, loss-prevention triggers, and events-api projections)
//! return `false` from eligibility helpers BEFORE reserving an idempotency key so
//! Fastify handles them with 100% parity.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::cash_sessions::{
    assert_cash_session_still_open, get_active_cash_session_id, insert_cash_movement_in_tx,
};
use crate::companies::has_any_fiscal_enabled;
use crate::dashboard::parse_supported_timezone;
use crate::idempotency::{IdempotencyLookup, TxIdempotencyGuard, complete_command_in_tx};
use crate::locale::resolve_tenant_locale;
use crate::loss_prevention::{
    ShiftApprovalSummary, evaluate_shift_loss_prevention, summarize_shift_approval,
};
use crate::modules::is_module_active_for_tenant;
use crate::money::{default_cash_rounding_step, payable_decimals, round_money, round_payable};
use crate::sales_create::{allocate_inventory_value_cents, has_any_loss_prevention_rule_enabled};
use crate::sales_read::{
    GetSaleRecordOutcome, SaleRecord, create_sale_return_command_result_ref, get_sale_record,
    sale_record_needs_fastify_fallback,
};
use crate::sales_void::{VoidSaleError, credit_inventory_balance_and_valuation_in_tx};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

pub const EPSILON: f64 = 1e-8;

fn round_quantity_12(val: f64) -> f64 {
    let factor = 1e12_f64;
    (val * factor).round() / factor
}

fn clamp_zero(value: f64) -> f64 {
    if value.abs() <= EPSILON { 0.0 } else { value }
}

fn sum_money(values: impl IntoIterator<Item = f64>) -> f64 {
    values
        .into_iter()
        .fold(0.0, |sum, value| round_money(sum + value))
}

fn from_inventory_cents(cents: i64) -> f64 {
    round_money((cents as f64) / 100.0)
}

fn to_inventory_cents(value: f64) -> i64 {
    (round_money(value) * 100.0).round() as i64
}

fn cumulative_delta(original: f64, original_quantity: f64, before: f64, added: f64) -> f64 {
    let after = before + added;
    let target_before = if before <= EPSILON {
        0.0
    } else {
        round_money(original * (before / original_quantity).min(1.0))
    };
    let target_after = if original_quantity - after <= EPSILON {
        round_money(original)
    } else {
        round_money(original * (after / original_quantity).min(1.0))
    };
    round_money(target_after - target_before)
}

fn exact_return_value_cents(
    original_cents: i64,
    original_quantity: f64,
    before: f64,
    added: f64,
    prior_cents: i64,
) -> Result<i64, SaleReturnError> {
    let after = (before + added).min(original_quantity);
    let target_cents: i64 = if original_quantity - after <= EPSILON {
        original_cents
    } else {
        allocate_inventory_value_cents(i128::from(original_cents), original_quantity, after)
            .ok_or(SaleReturnError::LotCostInvalid)? as i64
    };
    let delta = target_cents - prior_cents;
    if delta < 0 || delta > original_cents {
        return Err(SaleReturnError::LotCostInvalid);
    }
    Ok(delta)
}

/// Exact integer-cent boundary allocation mirroring `allocateReturnTenderCents`
/// in `application/sales/return-tender-allocation.ts`.
pub fn allocate_return_tender_cents(
    refund_cents: i64,
    remaining_cents: &[i64],
) -> Option<Vec<i64>> {
    if refund_cents < 0 || remaining_cents.iter().any(|&v| v < 0) {
        return None;
    }
    let total: i128 = remaining_cents.iter().map(|&v| i128::from(v)).sum();
    let refund = i128::from(refund_cents);
    if total > 9_007_199_254_740_991 || refund > total {
        return None;
    }
    if refund == 0 {
        return Some(vec![0; remaining_cents.len()]);
    }
    let mut through: i128 = 0;
    let mut allocated: i128 = 0;
    let mut out = Vec::with_capacity(remaining_cents.len());
    for &cap in remaining_cents {
        through += i128::from(cap);
        let numerator = refund * through;
        let quot = numerator / total;
        let rem = numerator % total;
        let target = quot + i128::from(rem * 2 >= total);
        let delta = target - allocated;
        allocated = target;
        out.push(delta as i64);
    }
    Some(out)
}

// ============================================================================
// Errors
// ============================================================================

#[derive(Debug, Error)]
pub enum SaleReturnError {
    #[error("Select an active site before preparing a return")]
    SiteRequiredForPreview,
    #[error("Sale not found")]
    SaleNotFound,
    #[error("Voided sales cannot be refunded")]
    VoidedForbidden,
    #[error("Only completed sales can be refunded")]
    NotCompleted,
    #[error("Sale is already fully refunded")]
    AlreadyRefunded,
    #[error("Store credit requires a customer on the original sale")]
    CustomerRequired,
    #[error("Returns must be processed at the original sale site")]
    SiteMismatch,
    #[error("The original inventory site is unavailable; stock was not changed")]
    OriginalSiteRequired,
    #[error("Cannot refund a sale without line items")]
    SaleWithoutItems,
    #[error("A sale line can be selected only once per return")]
    LineDuplicate,
    #[error("A selected line does not belong to this sale")]
    LineNotFound { sale_item_id: String },
    #[error("The return quantity exceeds the remaining sale quantity")]
    QuantityExceedsAvailable {
        sale_item_id: String,
        remaining: f64,
        requested: f64,
    },
    #[error("{message}")]
    TaxComponentMismatch {
        message: &'static str,
        details: Value,
    },
    #[error("Frozen return value does not reconcile with prior returns")]
    LotCostInvalid,
    #[error("No returnable quantity remains on this sale")]
    NothingAvailable { message: &'static str },
    #[error("{message}")]
    PaymentAllocationMismatch {
        message: &'static str,
        details: Option<Value>,
    },
    #[error("An external refund reference is required for card, transfer and other tenders")]
    ExternalReferenceRequired {
        sale_payment_id: Option<String>,
        method: String,
    },
    #[error(
        "DIAN annulment concept code 2 is only valid when returning an entire unreturned sale in one operation"
    )]
    CorrectionConceptInvalid { message: &'static str },
    #[error("An open cash session is required for a cash refund")]
    CashSessionRequired { conflict: bool },
    #[error("Tenant business timezone is unsupported")]
    TenantTimezoneInvalid,
    #[error("{message}")]
    ReturnChanged { message: &'static str },
    #[error("Product {product_id} was not found while refunding the sale")]
    ReversalProductMissing { product_id: String },
    #[error("A variant matrix parent cannot hold stock")]
    VariantParentNotSellable,
    #[error("Inventory valuation changed concurrently; retry the return")]
    InventoryValueChanged,
    #[error("Fastify fallback required")]
    FallbackRequired,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for SaleReturnError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

// ============================================================================
// Input & Output DTOs
// ============================================================================

#[derive(Debug, Clone)]
pub struct ReturnLineSelection {
    pub sale_item_id: String,
    pub quantity: f64,
    pub has_lot_allocations: bool,
    pub has_serial_ids: bool,
}

#[derive(Debug, Clone)]
pub struct ReturnExternalReference {
    pub sale_payment_id: Option<String>,
    pub reference: String,
}

#[derive(Debug, Clone)]
pub struct ExpectedReturnSettlement {
    pub customer_ledger_receivable_amount: f64,
    pub store_credit_issue_amount: f64,
}

#[derive(Debug, Clone)]
pub struct ReturnPlanRequest {
    pub sale_id: String,
    pub items: Option<Vec<ReturnLineSelection>>,
    pub destination: String,
    pub external_references: Vec<ReturnExternalReference>,
    pub require_external_references: bool,
}

#[derive(Debug, Clone)]
pub struct ReturnSaleRequest {
    pub plan: ReturnPlanRequest,
    pub reason: Option<String>,
    pub correction_concept_code: Option<String>,
    pub approval_request_id: Option<String>,
    pub expected_settlement: Option<ExpectedReturnSettlement>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedTaxComponentDto {
    pub component_key: String,
    pub vat_rate_id: Option<String>,
    pub tax_kind: String,
    pub tax_rate: f64,
    pub taxable_amount: f64,
    pub tax_amount: f64,
    pub position: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedReturnLineDto {
    pub sale_item_id: String,
    pub product_id: String,
    pub product_name_snapshot: Option<String>,
    pub product_sku_snapshot: Option<String>,
    pub tracks_stock: bool,
    pub quantity: f64,
    pub base_quantity: f64,
    pub unit_price: f64,
    pub unit_equivalence: f64,
    pub unit_standard_code: Option<String>,
    pub discount_rate: f64,
    pub tax_kind: String,
    pub tax_rate: f64,
    pub subtotal: f64,
    pub discount_amount: f64,
    pub tax_amount: f64,
    pub total: f64,
    pub cost_amount: f64,
    pub inventory_cost_cents: Option<i64>,
    pub cogs_cost_cents: Option<i64>,
    pub currency_code: String,
    pub tax_components: Vec<PlannedTaxComponentDto>,
    pub lots: Vec<Value>,
    pub serials: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedReturnPaymentAllocationDto {
    pub sale_payment_id: Option<String>,
    pub original_method: String,
    pub destination: String,
    pub amount: f64,
    pub loyalty_points: Option<i64>,
    pub external_reference: Option<String>,
    pub affects_customer_ledger: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReturnPlanDto {
    pub lines: Vec<PlannedReturnLineDto>,
    pub allocations: Vec<PlannedReturnPaymentAllocationDto>,
    pub currency_code: String,
    pub subtotal: f64,
    pub tip_amount: f64,
    pub service_charge_amount: f64,
    pub discount_amount: f64,
    pub tax_amount: f64,
    pub refund_amount: f64,
    pub gross_refund_amount: f64,
    pub rounding_adjustment: f64,
    pub cash_amount: f64,
    pub external_amount: f64,
    pub receivable_amount: f64,
    pub customer_ledger_receivable_amount: f64,
    pub loyalty_amount: f64,
    pub loyalty_points: i64,
    pub store_credit_issue_amount: f64,
    pub store_credit_restore_amount: f64,
    pub store_credit_amount: f64,
    pub fully_returned: bool,
    pub next_return_state: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewReturnResponseDto {
    #[serde(flatten)]
    pub plan: ReturnPlanDto,
    pub approval: ShiftApprovalSummary,
}

#[derive(Debug)]
pub struct ReturnSaleOutcome {
    pub record: Box<SaleRecord>,
    pub sale_return_id: String,
    pub sale_site_id: String,
    pub cash_session_id: Option<String>,
    pub refunded_amount: f64,
    pub cash_amount: f64,
    pub currency_code: String,
    pub destination: String,
    pub next_return_state: String,
    pub fully_returned: bool,
    pub cash_movement_id: Option<String>,
    pub inventory_movement_ids: Vec<String>,
    pub audit_log_id: Option<String>,
    pub sync_outbox_ids: Vec<String>,
}

// ============================================================================
// Eligibility checks (run BEFORE reserving idempotency keys)
// ============================================================================

fn has_complex_return_provenance(
    conn: &Connection,
    tenant_id: &str,
    sale_id: &str,
    items: Option<&[ReturnLineSelection]>,
) -> Result<bool, DbError> {
    if let Some(list) = items
        && list
            .iter()
            .any(|i| i.has_lot_allocations || i.has_serial_ids)
    {
        return Ok(true);
    }

    let sale_method: Option<String> = conn
        .query_row(
            "SELECT payment_method FROM sales WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![sale_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if sale_method
        .as_deref()
        .is_some_and(|m| matches!(m, "credit" | "loyalty" | "store_credit"))
    {
        return Ok(true);
    }

    let checks: &[&str] = &[
        "SELECT 1 FROM sale_payments WHERE tenant_id = ?1 AND sale_id = ?2 AND method IN ('credit', 'loyalty', 'store_credit') LIMIT 1",
        "SELECT 1 FROM customer_ledger_entries WHERE tenant_id = ?1 AND reference_sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM sale_item_lots sil INNER JOIN sale_items si ON si.id = sil.sale_item_id WHERE sil.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM sale_item_serials sis INNER JOIN sale_items si ON si.id = sis.sale_item_id WHERE sis.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM sale_items si INNER JOIN products p ON p.id = si.product_id AND p.tenant_id = ?1 WHERE si.sale_id = ?2 AND (p.tracks_lots = 1 OR p.tracks_serials = 1) LIMIT 1",
    ];
    for &sql in checks {
        let hit: Option<i64> = conn
            .query_row(sql, params![tenant_id, sale_id], |r| r.get(0))
            .optional()?;
        if hit.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn is_preview_return_fast_path_eligible(
    conn: &Connection,
    tenant_id: &str,
    req: &ReturnPlanRequest,
) -> Result<bool, DbError> {
    Ok(!has_complex_return_provenance(
        conn,
        tenant_id,
        &req.sale_id,
        req.items.as_deref(),
    )?)
}

pub fn is_return_sale_fast_path_eligible(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    req: &ReturnSaleRequest,
) -> Result<bool, DbError> {
    // Cashiers always require a manager approval grant for sale_refund.
    if !matches!(actor_role, "manager" | "admin")
        || req.approval_request_id.is_some()
        || req.plan.destination != "original"
    {
        return Ok(false);
    }
    if sale_record_needs_fastify_fallback(conn, tenant_id, &req.plan.sale_id)? {
        return Ok(false);
    }
    if has_complex_return_provenance(
        conn,
        tenant_id,
        &req.plan.sale_id,
        req.plan.items.as_deref(),
    )? {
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
    if is_module_active_for_tenant(conn, tenant_id, "events-api")? {
        return Ok(false);
    }

    let write_checks: &[&str] = &[
        "SELECT 1 FROM loyalty_movements WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM store_credit_movements WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM fiscal_documents WHERE tenant_id = ?1 AND source_id = ?2 LIMIT 1",
        "SELECT 1 FROM fiscal_emission_intents WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM sale_item_bundle_components sbc INNER JOIN sale_items si ON si.id = sbc.sale_item_id WHERE sbc.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM sale_item_modifier_bom_components smb INNER JOIN sale_items si ON si.id = smb.sale_item_id WHERE smb.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
        "SELECT 1 FROM pharmacy_product_profiles ppp INNER JOIN sale_items si ON si.product_id = ppp.product_id WHERE ppp.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
    ];
    for &sql in write_checks {
        let hit: Option<i64> = conn
            .query_row(sql, params![tenant_id, req.plan.sale_id], |r| r.get(0))
            .optional()?;
        if hit.is_some() {
            return Ok(false);
        }
    }

    // Legacy partial-payment sales with an untendered receivable portion belong on Fastify.
    let untendered_check: Option<(f64, i64, f64)> = conn
        .query_row(
            "SELECT s.total,
                    (SELECT COUNT(*) FROM sale_payments sp WHERE sp.tenant_id = ?1 AND sp.sale_id = s.id),
                    (SELECT COALESCE(SUM(sp.amount), 0.0) FROM sale_payments sp WHERE sp.tenant_id = ?1 AND sp.sale_id = s.id)
             FROM sales s
             WHERE s.id = ?2 AND s.tenant_id = ?1
             LIMIT 1",
            params![tenant_id, req.plan.sale_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((sale_total, payment_count, payment_sum)) = untendered_check
        && payment_count > 0
        && round_money(sale_total - round_money(payment_sum)) > 0.0
    {
        return Ok(false);
    }

    Ok(true)
}

// ============================================================================
// Core planner (`build_retail_return_plan`)
// ============================================================================

struct SaleHeaderForReturn {
    id: String,
    sale_number: String,
    status: String,
    return_state: Option<String>,
    customer_id: Option<String>,
    cash_session_id: Option<String>,
    payment_method: String,
    payment_status: String,
    discount_amount: f64,
    tip_amount: f64,
    service_charge_amount: f64,
    total: f64,
    rounding_adjustment: f64,
    currency_code: String,
    sync_version: Option<i64>,
    updated_at: String,
}

fn load_sale_for_return(
    conn: &Connection,
    tenant_id: &str,
    sale_id: &str,
) -> Result<Option<SaleHeaderForReturn>, DbError> {
    conn.prepare_cached(
        "SELECT id, sale_number, status, return_state, customer_id, cash_session_id,
                payment_method, payment_status, discount_amount, tip_amount,
                service_charge_amount, total, rounding_adjustment, currency_code,
                sync_version, updated_at
         FROM sales
         WHERE id = ?1 AND tenant_id = ?2
         LIMIT 1",
    )?
    .query_row(params![sale_id, tenant_id], |r| {
        Ok(SaleHeaderForReturn {
            id: r.get(0)?,
            sale_number: r.get(1)?,
            status: r.get(2)?,
            return_state: r.get(3)?,
            customer_id: r.get(4)?,
            cash_session_id: r.get(5)?,
            payment_method: r.get(6)?,
            payment_status: r.get(7)?,
            discount_amount: r.get(8)?,
            tip_amount: r.get(9)?,
            service_charge_amount: r.get(10)?,
            total: r.get(11)?,
            rounding_adjustment: r.get(12)?,
            currency_code: r.get(13)?,
            sync_version: r.get(14)?,
            updated_at: r.get(15)?,
        })
    })
    .optional()
    .map_err(DbError::from)
}

fn assert_returnable_sale(sale: Option<&SaleHeaderForReturn>) -> Result<(), SaleReturnError> {
    let Some(existing) = sale else {
        return Err(SaleReturnError::SaleNotFound);
    };
    if existing.status == "voided" {
        return Err(SaleReturnError::VoidedForbidden);
    }
    if existing.status != "completed" {
        return Err(SaleReturnError::NotCompleted);
    }
    if existing.return_state.as_deref() == Some("refunded") {
        return Err(SaleReturnError::AlreadyRefunded);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn component_delta(
    original_amount: f64,
    prior_amount: f64,
    original_quantity: f64,
    returned_quantity_after: f64,
    final_line: bool,
    sale_item_id: &str,
    component_key: &str,
    field: &'static str,
) -> Result<f64, SaleReturnError> {
    let cumulative_target = if final_line {
        round_money(original_amount)
    } else {
        round_money(original_amount * (returned_quantity_after / original_quantity).min(1.0))
    };
    let amount = round_money(cumulative_target - prior_amount);
    if amount < -EPSILON {
        return Err(SaleReturnError::TaxComponentMismatch {
            message: "Prior return tax components exceed the frozen sale component",
            details: json!({
                "saleItemId": sale_item_id,
                "componentKey": component_key,
                "field": field,
                "originalAmount": original_amount,
                "priorAmount": prior_amount,
            }),
        });
    }
    Ok(clamp_zero(amount))
}

struct CompState {
    planned: PlannedTaxComponentDto,
    original_tax_amount: f64,
    prior_tax_amount: f64,
}

fn reconcile_component_tax(
    sale_item_id: &str,
    expected_tax_amount: f64,
    mut components: Vec<CompState>,
) -> Result<Vec<PlannedTaxComponentDto>, SaleReturnError> {
    let current_sum = sum_money(components.iter().map(|c| c.planned.tax_amount));
    let mut remaining_cents =
        (round_money(expected_tax_amount - current_sum) * 100.0).round() as i64;
    components.sort_by_key(|c| c.planned.position);

    if remaining_cents > 0 {
        for row in &mut components {
            let cap = (round_money(
                row.original_tax_amount - row.prior_tax_amount - row.planned.tax_amount,
            ) * 100.0)
                .round() as i64;
            let applied = remaining_cents.min(cap.max(0));
            row.planned.tax_amount = round_money(row.planned.tax_amount + (applied as f64) / 100.0);
            remaining_cents -= applied;
            if remaining_cents == 0 {
                break;
            }
        }
    } else if remaining_cents < 0 {
        for row in components.iter_mut().rev() {
            let removable = (row.planned.tax_amount * 100.0).round() as i64;
            let applied = (-remaining_cents).min(removable.max(0));
            row.planned.tax_amount = round_money(row.planned.tax_amount - (applied as f64) / 100.0);
            remaining_cents += applied;
            if remaining_cents == 0 {
                break;
            }
        }
    }

    if remaining_cents != 0 {
        return Err(SaleReturnError::TaxComponentMismatch {
            message: "Frozen tax components cannot reconcile the selected return line tax",
            details: json!({
                "saleItemId": sale_item_id,
                "expectedTaxAmount": expected_tax_amount,
            }),
        });
    }
    Ok(components.into_iter().map(|c| c.planned).collect())
}

fn build_retail_return_plan(
    conn: &Connection,
    tenant_id: &str,
    sale: &SaleHeaderForReturn,
    req: &ReturnPlanRequest,
) -> Result<ReturnPlanDto, SaleReturnError> {
    struct SaleLineRow {
        id: String,
        product_id: String,
        product_name_snapshot: Option<String>,
        product_sku_snapshot: Option<String>,
        tracks_stock: bool,
        quantity: f64,
        unit_price: f64,
        unit_equivalence: f64,
        unit_standard_code: Option<String>,
        live_unit_standard_code: Option<String>,
        discount: f64,
        tax_rate: f64,
        tax_kind: String,
        tax_amount: f64,
        cost_at_sale: f64,
        inventory_cost_cents: Option<i64>,
        cogs_cost_cents: Option<i64>,
        total: f64,
        currency_code: String,
    }
    let line_rows: Vec<SaleLineRow> = {
        let mut stmt = conn.prepare_cached(
            "SELECT si.id, si.product_id, si.product_name_snapshot, si.product_sku_snapshot,
                    si.tracks_stock_snapshot, si.quantity, si.unit_price, si.unit_equivalence,
                    si.unit_standard_code, u.standard_code, si.discount, si.tax_rate, si.tax_kind,
                    si.tax_amount, si.cost_at_sale, si.inventory_cost_cents, si.cogs_cost_cents,
                    si.total, si.currency_code
             FROM sale_items si
             INNER JOIN sales s ON si.sale_id = s.id AND s.tenant_id = ?1
             INNER JOIN products p ON si.product_id = p.id AND p.tenant_id = ?1
             LEFT JOIN units u ON si.unit_id = u.id AND u.tenant_id = ?1
             WHERE si.sale_id = ?2 AND s.id = ?2
             ORDER BY si.id ASC",
        )?;
        stmt.query_map(params![tenant_id, sale.id], |r| {
            Ok(SaleLineRow {
                id: r.get(0)?,
                product_id: r.get(1)?,
                product_name_snapshot: r.get(2)?,
                product_sku_snapshot: r.get(3)?,
                tracks_stock: r.get::<_, Option<i64>>(4)?.unwrap_or(1) != 0,
                quantity: r.get(5)?,
                unit_price: r.get(6)?,
                unit_equivalence: r.get(7)?,
                unit_standard_code: r.get(8)?,
                live_unit_standard_code: r.get(9)?,
                discount: r.get(10)?,
                tax_rate: r.get(11)?,
                tax_kind: r.get(12)?,
                tax_amount: r.get(13)?,
                cost_at_sale: r.get(14)?,
                inventory_cost_cents: r.get(15)?,
                cogs_cost_cents: r.get(16)?,
                total: r.get(17)?,
                currency_code: r.get(18)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    if line_rows.is_empty() {
        return Err(SaleReturnError::SaleWithoutItems);
    }

    let line_id_set: HashSet<&str> = line_rows.iter().map(|r| r.id.as_str()).collect();
    let line_ids: Vec<&str> = line_rows.iter().map(|r| r.id.as_str()).collect();

    struct PriorReturnLineRow {
        sale_return_id: String,
        sale_item_id: String,
        quantity: f64,
        cost_amount: f64,
        inventory_cost_cents: Option<i64>,
        tax_amount: f64,
        total: f64,
    }
    let prior_rows: Vec<PriorReturnLineRow> = {
        let mut stmt = conn.prepare_cached(
            "SELECT sri.sale_return_id, sri.sale_item_id, sri.quantity, sri.cost_amount,
                    sri.inventory_cost_cents, sri.tax_amount, sri.total
             FROM sale_return_items sri
             INNER JOIN sale_returns sr
               ON sri.sale_return_id = sr.id AND sr.tenant_id = ?1 AND sr.sale_id = ?2
             WHERE sri.tenant_id = ?1",
        )?;
        stmt.query_map(params![tenant_id, sale.id], |r| {
            Ok(PriorReturnLineRow {
                sale_return_id: r.get(0)?,
                sale_item_id: r.get(1)?,
                quantity: r.get(2)?,
                cost_amount: r.get(3)?,
                inventory_cost_cents: r.get(4)?,
                tax_amount: r.get(5)?,
                total: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let mut returned_by_line: HashMap<&str, f64> = HashMap::new();
    let mut returned_cost_cents_by_line: HashMap<&str, i64> = HashMap::new();
    let mut returned_inv_cents_by_line: HashMap<&str, i64> = HashMap::new();
    let mut normalized_return_ids: HashSet<&str> = HashSet::new();
    for row in &prior_rows {
        normalized_return_ids.insert(row.sale_return_id.as_str());
        *returned_by_line
            .entry(row.sale_item_id.as_str())
            .or_insert(0.0) += row.quantity;
        *returned_cost_cents_by_line
            .entry(row.sale_item_id.as_str())
            .or_insert(0) += to_inventory_cents(row.cost_amount);
        if let Some(ic) = row.inventory_cost_cents {
            *returned_inv_cents_by_line
                .entry(row.sale_item_id.as_str())
                .or_insert(0) += ic;
        }
    }

    let prior_headers: Vec<(String, f64)> = {
        let mut stmt = conn.prepare_cached(
            "SELECT id, refund_amount FROM sale_returns WHERE tenant_id = ?1 AND sale_id = ?2",
        )?;
        stmt.query_map(params![tenant_id, sale.id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?
    };
    let prior_refund_amount = sum_money(prior_headers.iter().map(|(_, amt)| *amt));
    if prior_headers
        .iter()
        .any(|(id, _)| !normalized_return_ids.contains(id.as_str()))
    {
        return Err(SaleReturnError::AlreadyRefunded);
    }

    let mut requested_by_line: HashMap<&str, &ReturnLineSelection> = HashMap::new();
    if let Some(ref req_items) = req.items {
        for item in req_items {
            if requested_by_line
                .insert(item.sale_item_id.as_str(), item)
                .is_some()
            {
                return Err(SaleReturnError::LineDuplicate);
            }
            if !line_id_set.contains(item.sale_item_id.as_str()) {
                return Err(SaleReturnError::LineNotFound {
                    sale_item_id: item.sale_item_id.clone(),
                });
            }
        }
    }

    // Load original tax components per sale_item.
    let line_ids_json = serde_json::to_string(&line_ids).unwrap_or_else(|_| "[]".to_string());
    struct OrigTaxComp {
        sale_item_id: String,
        component_key: String,
        vat_rate_id: Option<String>,
        tax_kind: String,
        tax_rate: f64,
        taxable_amount: f64,
        tax_amount: f64,
        position: i64,
    }
    let orig_comp_rows: Vec<OrigTaxComp> = {
        let mut stmt = conn.prepare_cached(
            "SELECT sale_item_id, component_key, vat_rate_id, tax_kind, tax_rate,
                    taxable_amount, tax_amount, position
             FROM sale_item_tax_components
             WHERE tenant_id = ?1
               AND sale_item_id IN (SELECT value FROM json_each(?2))
             ORDER BY sale_item_id ASC, position ASC",
        )?;
        stmt.query_map(params![tenant_id, line_ids_json], |r| {
            Ok(OrigTaxComp {
                sale_item_id: r.get(0)?,
                component_key: r.get(1)?,
                vat_rate_id: r.get(2)?,
                tax_kind: r.get(3)?,
                tax_rate: r.get(4)?,
                taxable_amount: r.get(5)?,
                tax_amount: r.get(6)?,
                position: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    let mut components_by_line: HashMap<&str, Vec<&OrigTaxComp>> = HashMap::new();
    for comp in &orig_comp_rows {
        components_by_line
            .entry(comp.sale_item_id.as_str())
            .or_default()
            .push(comp);
    }
    for line in &line_rows {
        if let Some(frozen) = components_by_line.get(line.id.as_str())
            && !frozen.is_empty()
        {
            let comp_tax = sum_money(frozen.iter().map(|c| c.tax_amount));
            if comp_tax != round_money(line.tax_amount) {
                return Err(SaleReturnError::TaxComponentMismatch {
                    message: "Frozen tax components do not match the sale line tax total",
                    details: json!({
                        "saleItemId": line.id,
                        "lineTaxAmount": round_money(line.tax_amount),
                        "componentTaxAmount": comp_tax,
                    }),
                });
            }
        }
    }

    struct PriorTaxComp {
        sale_item_id: String,
        component_key: String,
        taxable_amount: f64,
        tax_amount: f64,
    }
    let prior_comp_rows: Vec<PriorTaxComp> = {
        let mut stmt = conn.prepare_cached(
            "SELECT sri.sale_item_id, sritc.component_key, sritc.taxable_amount, sritc.tax_amount
             FROM sale_return_item_tax_components sritc
             INNER JOIN sale_return_items sri
               ON sritc.sale_return_item_id = sri.id AND sri.tenant_id = ?1
             INNER JOIN sale_returns sr
               ON sri.sale_return_id = sr.id AND sr.tenant_id = ?1 AND sr.sale_id = ?2
             WHERE sritc.tenant_id = ?1",
        )?;
        stmt.query_map(params![tenant_id, sale.id], |r| {
            Ok(PriorTaxComp {
                sale_item_id: r.get(0)?,
                component_key: r.get(1)?,
                taxable_amount: r.get(2)?,
                tax_amount: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    let mut prior_components: HashMap<(String, String), (f64, f64)> = HashMap::new();
    for row in &prior_comp_rows {
        let entry = prior_components
            .entry((row.sale_item_id.clone(), row.component_key.clone()))
            .or_insert((0.0, 0.0));
        entry.0 = round_money(entry.0 + row.taxable_amount);
        entry.1 = round_money(entry.1 + row.tax_amount);
    }

    let mut valid_keys_by_line: HashMap<&str, HashSet<String>> = HashMap::new();
    for line in &line_rows {
        let mut keys: HashSet<String> = components_by_line
            .get(line.id.as_str())
            .map(|v| v.iter().map(|c| c.component_key.clone()).collect())
            .unwrap_or_default();
        if keys.is_empty() {
            keys.insert(format!("legacy:{}:{:.6}", line.tax_kind, line.tax_rate));
        }
        valid_keys_by_line.insert(line.id.as_str(), keys);
    }
    for row in &prior_comp_rows {
        let valid = valid_keys_by_line
            .get(row.sale_item_id.as_str())
            .is_some_and(|keys| keys.contains(&row.component_key));
        if !valid {
            return Err(SaleReturnError::TaxComponentMismatch {
                message: "A prior return references a tax component absent from the frozen sale line",
                details: json!({
                    "saleItemId": row.sale_item_id,
                    "componentKey": row.component_key,
                }),
            });
        }
    }
    for line in &line_rows {
        let expected_prior_tax = sum_money(
            prior_rows
                .iter()
                .filter(|r| r.sale_item_id == line.id)
                .map(|r| r.tax_amount),
        );
        let actual_prior_tax = sum_money(
            prior_comp_rows
                .iter()
                .filter(|r| r.sale_item_id == line.id)
                .map(|r| r.tax_amount),
        );
        if expected_prior_tax != actual_prior_tax {
            return Err(SaleReturnError::TaxComponentMismatch {
                message: "Prior return tax components do not match their frozen return lines",
                details: json!({
                    "saleItemId": line.id,
                    "expectedPriorTax": expected_prior_tax,
                    "actualPriorTax": actual_prior_tax,
                }),
            });
        }
    }

    // Plan each selected line.
    let mut lines: Vec<PlannedReturnLineDto> = Vec::new();
    for line in &line_rows {
        let already_returned = returned_by_line
            .get(line.id.as_str())
            .copied()
            .unwrap_or(0.0);
        let remaining = clamp_zero(line.quantity - already_returned);
        let quantity = match req.items {
            None => remaining,
            Some(_) => requested_by_line
                .get(line.id.as_str())
                .map_or(0.0, |r| r.quantity),
        };
        if quantity <= EPSILON {
            continue;
        }
        if quantity - remaining > EPSILON {
            return Err(SaleReturnError::QuantityExceedsAvailable {
                sale_item_id: line.id.clone(),
                remaining,
                requested: quantity,
            });
        }

        let base_quantity = quantity * line.unit_equivalence;
        let subtotal_original = round_money(line.total - line.tax_amount);
        let total = cumulative_delta(line.total, line.quantity, already_returned, quantity);
        let tax_amount =
            cumulative_delta(line.tax_amount, line.quantity, already_returned, quantity);
        let subtotal = round_money(total - tax_amount);
        let gross_original = round_money(line.unit_price * line.quantity);
        let discount_original = round_money((gross_original * line.discount) / 100.0);
        let discount_amount =
            cumulative_delta(discount_original, line.quantity, already_returned, quantity);

        let final_line = line.quantity - (already_returned + quantity) <= EPSILON;
        let fallback_legacy_key = format!("legacy:{}:{:.6}", line.tax_kind, line.tax_rate);
        let mut comp_states: Vec<CompState> = Vec::new();
        if let Some(origs) = components_by_line.get(line.id.as_str())
            && !origs.is_empty()
        {
            for comp in origs {
                let (prior_taxable, prior_tax) = prior_components
                    .get(&(line.id.clone(), comp.component_key.clone()))
                    .copied()
                    .unwrap_or((0.0, 0.0));
                let planned = PlannedTaxComponentDto {
                    component_key: comp.component_key.clone(),
                    vat_rate_id: comp.vat_rate_id.clone(),
                    tax_kind: comp.tax_kind.clone(),
                    tax_rate: comp.tax_rate,
                    taxable_amount: component_delta(
                        comp.taxable_amount,
                        prior_taxable,
                        line.quantity,
                        already_returned + quantity,
                        final_line,
                        &line.id,
                        &comp.component_key,
                        "taxableAmount",
                    )?,
                    tax_amount: component_delta(
                        comp.tax_amount,
                        prior_tax,
                        line.quantity,
                        already_returned + quantity,
                        final_line,
                        &line.id,
                        &comp.component_key,
                        "taxAmount",
                    )?,
                    position: comp.position,
                };
                comp_states.push(CompState {
                    planned,
                    original_tax_amount: comp.tax_amount,
                    prior_tax_amount: prior_tax,
                });
            }
        } else {
            let (prior_taxable, prior_tax) = prior_components
                .get(&(line.id.clone(), fallback_legacy_key.clone()))
                .copied()
                .unwrap_or((0.0, 0.0));
            let planned = PlannedTaxComponentDto {
                component_key: fallback_legacy_key.clone(),
                vat_rate_id: None,
                tax_kind: line.tax_kind.clone(),
                tax_rate: line.tax_rate,
                taxable_amount: component_delta(
                    subtotal_original,
                    prior_taxable,
                    line.quantity,
                    already_returned + quantity,
                    final_line,
                    &line.id,
                    &fallback_legacy_key,
                    "taxableAmount",
                )?,
                tax_amount: component_delta(
                    line.tax_amount,
                    prior_tax,
                    line.quantity,
                    already_returned + quantity,
                    final_line,
                    &line.id,
                    &fallback_legacy_key,
                    "taxAmount",
                )?,
                position: 0,
            };
            comp_states.push(CompState {
                planned,
                original_tax_amount: line.tax_amount,
                prior_tax_amount: prior_tax,
            });
        }
        let tax_components = reconcile_component_tax(&line.id, tax_amount, comp_states)?;

        let (cost_amount, cogs_cost_cents) = match line.cogs_cost_cents {
            None => {
                let cost_orig =
                    round_money(line.cost_at_sale * line.quantity * line.unit_equivalence);
                (
                    cumulative_delta(cost_orig, line.quantity, already_returned, quantity),
                    None,
                )
            }
            Some(orig_cogs_cents) => {
                let prior_cogs = returned_cost_cents_by_line
                    .get(line.id.as_str())
                    .copied()
                    .unwrap_or(0);
                let delta_cents = exact_return_value_cents(
                    orig_cogs_cents,
                    line.quantity,
                    already_returned,
                    quantity,
                    prior_cogs,
                )?;
                (from_inventory_cents(delta_cents), Some(delta_cents))
            }
        };
        let inventory_cost_cents = match line.inventory_cost_cents {
            None => None,
            Some(orig_inv_cents) => {
                let prior_inv = returned_inv_cents_by_line
                    .get(line.id.as_str())
                    .copied()
                    .unwrap_or(0);
                Some(exact_return_value_cents(
                    orig_inv_cents,
                    line.quantity,
                    already_returned,
                    quantity,
                    prior_inv,
                )?)
            }
        };

        lines.push(PlannedReturnLineDto {
            sale_item_id: line.id.clone(),
            product_id: line.product_id.clone(),
            product_name_snapshot: line.product_name_snapshot.clone(),
            product_sku_snapshot: line.product_sku_snapshot.clone(),
            tracks_stock: line.tracks_stock,
            quantity,
            base_quantity,
            unit_price: line.unit_price,
            unit_equivalence: line.unit_equivalence,
            unit_standard_code: line
                .unit_standard_code
                .clone()
                .or_else(|| line.live_unit_standard_code.clone()),
            discount_rate: line.discount,
            tax_kind: line.tax_kind.clone(),
            tax_rate: line.tax_rate,
            subtotal,
            discount_amount,
            tax_amount,
            total,
            cost_amount,
            inventory_cost_cents,
            cogs_cost_cents,
            currency_code: line.currency_code.clone(),
            tax_components,
            lots: Vec::new(),
            serials: Vec::new(),
        });
    }

    if lines.is_empty() {
        if sale.total - prior_refund_amount <= EPSILON {
            return Err(SaleReturnError::AlreadyRefunded);
        }
        return Err(SaleReturnError::NothingAvailable {
            message: "No returnable quantity remains on this sale",
        });
    }

    let line_refund_amount = sum_money(lines.iter().map(|l| l.total));
    let original_line_amount = sum_money(line_rows.iter().map(|l| l.total));
    let prior_returned_line_amount = sum_money(prior_rows.iter().map(|r| r.total));
    let remaining_sale_amount = round_money(sale.total - prior_refund_amount);
    let all_line_quantities_returned = line_rows.iter().all(|line| {
        let current = lines
            .iter()
            .find(|item| item.sale_item_id == line.id)
            .map_or(0.0, |item| item.quantity);
        let prior = returned_by_line
            .get(line.id.as_str())
            .copied()
            .unwrap_or(0.0);
        line.quantity - (prior + current) <= EPSILON
    });

    let allocate_header_delta = |original: f64| {
        if original_line_amount <= EPSILON {
            if all_line_quantities_returned {
                round_money(original)
            } else {
                0.0
            }
        } else {
            cumulative_delta(
                original,
                original_line_amount,
                prior_returned_line_amount,
                line_refund_amount,
            )
        }
    };
    let header_discount_amount = allocate_header_delta(sale.discount_amount);
    let tip_amount = allocate_header_delta(sale.tip_amount);
    let service_charge_amount = allocate_header_delta(sale.service_charge_amount);
    let gross_refund_amount = round_money(
        line_refund_amount - header_discount_amount + tip_amount + service_charge_amount,
    );

    // Load original sale payments.
    let payment_rows: Vec<(String, String, f64)> = {
        let mut stmt = conn.prepare_cached(
            "SELECT id, method, amount
             FROM sale_payments
             WHERE tenant_id = ?1 AND sale_id = ?2
             ORDER BY created_at ASC, id ASC",
        )?;
        stmt.query_map(params![tenant_id, sale.id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let is_cash_only = if !payment_rows.is_empty() {
        payment_rows.iter().all(|(_, m, _)| m == "cash")
    } else {
        sale.payment_method == "cash"
    };
    let current_cash_step = if req.destination == "original" && is_cash_only {
        let settings_raw: Option<String> = conn
            .query_row(
                "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
                params![tenant_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        settings_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| {
                v.get("cashClose")
                    .and_then(|c| c.get("cashRoundingStep"))
                    .and_then(Value::as_i64)
            })
            .filter(|&step| crate::money::is_valid_cash_rounding_step(step))
    } else {
        None
    };

    let cash_rounding_step = current_cash_step.filter(|&step| {
        default_cash_rounding_step(Some(&sale.currency_code)).is_some()
            && round_payable(sale.total, Some(&sale.currency_code), Some(step))
                == round_money(sale.total)
    });

    let whole_unit_currency =
        payable_decimals(Some(&sale.currency_code)) < 2 || cash_rounding_step.is_some();
    let cumulative_share = |original: f64| {
        if all_line_quantities_returned {
            return round_money(original);
        }
        if original_line_amount <= EPSILON {
            return 0.0;
        }
        let after = prior_returned_line_amount + line_refund_amount;
        round_money(original * (after / original_line_amount).min(1.0))
    };
    let cumulative_refund_target = round_money(
        prior_returned_line_amount + line_refund_amount - cumulative_share(sale.discount_amount)
            + cumulative_share(sale.tip_amount)
            + cumulative_share(sale.service_charge_amount)
            + cumulative_share(sale.rounding_adjustment),
    );
    let raw_refund = if whole_unit_currency {
        if all_line_quantities_returned {
            remaining_sale_amount
        } else {
            round_money(
                round_payable(
                    cumulative_refund_target,
                    Some(&sale.currency_code),
                    cash_rounding_step,
                ) - prior_refund_amount,
            )
        }
    } else {
        gross_refund_amount
    };
    let refund_amount = raw_refund.min(remaining_sale_amount);
    let rounding_adjustment = if whole_unit_currency {
        round_money(refund_amount - gross_refund_amount)
    } else {
        0.0
    };
    if refund_amount < -EPSILON {
        return Err(SaleReturnError::NothingAvailable {
            message: "No refundable balance remains on this sale",
        });
    }
    let fully_returned =
        remaining_sale_amount - refund_amount <= EPSILON && all_line_quantities_returned;

    let sources: Vec<(Option<String>, String, f64)> = if !payment_rows.is_empty() {
        payment_rows
            .into_iter()
            .map(|(id, method, amount)| (Some(id), method, amount))
            .collect()
    } else {
        vec![(None, sale.payment_method.clone(), sale.total)]
    };

    let persisted_tender_total = sum_money(sources.iter().map(|(_, _, amt)| *amt));
    if persisted_tender_total - sale.total > EPSILON {
        return Err(SaleReturnError::PaymentAllocationMismatch {
            message: "The original tenders exceed the frozen sale total",
            details: None,
        });
    }
    let untendered_amount = round_money(sale.total - persisted_tender_total);
    if untendered_amount > 0.0 {
        // Legacy partial-payment sale with untendered receivable portion -> Fastify.
        return Err(SaleReturnError::FallbackRequired);
    }

    let prior_alloc_rows: Vec<(Option<String>, String, f64)> = {
        let mut stmt = conn.prepare_cached(
            "SELECT srpa.sale_payment_id, srpa.original_method, srpa.amount
             FROM sale_return_payment_allocations srpa
             INNER JOIN sale_returns sr
               ON srpa.sale_return_id = sr.id AND sr.tenant_id = ?1 AND sr.sale_id = ?2
             WHERE srpa.tenant_id = ?1",
        )?;
        stmt.query_map(params![tenant_id, sale.id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    let mut prior_by_payment: HashMap<String, f64> = HashMap::new();
    for (sp_id, orig_method, amt) in prior_alloc_rows {
        let key = sp_id.unwrap_or_else(|| format!("legacy:{orig_method}"));
        let entry = prior_by_payment.entry(key).or_insert(0.0);
        *entry = round_money(*entry + amt);
    }

    let mut references: HashMap<String, String> = HashMap::new();
    for ext_ref in &req.external_references {
        let key = ext_ref
            .sale_payment_id
            .clone()
            .unwrap_or_else(|| format!("legacy:{}", sale.payment_method));
        references.insert(key, ext_ref.reference.clone());
    }

    let remaining_tender_cents: Vec<i64> = sources
        .iter()
        .map(|(sp_id, method, amt)| {
            let key = sp_id.clone().unwrap_or_else(|| format!("legacy:{method}"));
            let prior = prior_by_payment.get(&key).copied().unwrap_or(0.0);
            (round_money(*amt - prior) * 100.0).round() as i64
        })
        .collect();

    let unit_cents: i64 = 10_i64.pow(2 - payable_decimals(Some(&sale.currency_code)).min(2));
    let refund_cents = (refund_amount * 100.0).round() as i64;
    let remaining_sale_cents = (remaining_sale_amount * 100.0).round() as i64;
    let allocation_unit = if refund_cents % unit_cents == 0
        && remaining_tender_cents.iter().all(|c| c % unit_cents == 0)
    {
        unit_cents
    } else {
        1
    };
    let scaled_remaining: Vec<i64> = remaining_tender_cents
        .iter()
        .map(|c| c / allocation_unit)
        .collect();
    let allocation_cents =
        allocate_return_tender_cents(refund_cents / allocation_unit, &scaled_remaining).map(|v| {
            v.into_iter()
                .map(|c| c * allocation_unit)
                .collect::<Vec<_>>()
        });
    let remaining_sum: i64 = remaining_tender_cents.iter().sum();
    let Some(allocation_cents) = allocation_cents.filter(|_| remaining_sum == remaining_sale_cents)
    else {
        return Err(SaleReturnError::PaymentAllocationMismatch {
            message: "The original tender balance cannot fund this return",
            details: None,
        });
    };

    let mut allocations: Vec<PlannedReturnPaymentAllocationDto> = Vec::new();
    for (idx, (sp_id, method, _)) in sources.iter().enumerate() {
        let amount = round_money((allocation_cents[idx] as f64) / 100.0);
        if amount <= 0.0 {
            continue;
        }
        let alloc_dest = if req.destination == "store_credit" {
            "store_credit"
        } else if method == "cash" {
            "cash"
        } else {
            "external"
        };
        let ref_key = sp_id.clone().unwrap_or_else(|| format!("legacy:{method}"));
        let external_reference = references.get(&ref_key).cloned();
        if alloc_dest == "external"
            && external_reference.is_none()
            && req.require_external_references
        {
            return Err(SaleReturnError::ExternalReferenceRequired {
                sale_payment_id: sp_id.clone(),
                method: method.clone(),
            });
        }
        allocations.push(PlannedReturnPaymentAllocationDto {
            sale_payment_id: sp_id.clone(),
            original_method: method.clone(),
            destination: alloc_dest.to_string(),
            amount,
            loyalty_points: None,
            external_reference,
            affects_customer_ledger: false,
        });
    }
    let allocation_total = sum_money(allocations.iter().map(|a| a.amount));
    if allocation_total != refund_amount {
        return Err(SaleReturnError::PaymentAllocationMismatch {
            message: "The original tender balance cannot fund this return",
            details: Some(json!({ "expected": refund_amount, "actual": allocation_total })),
        });
    }

    let cash_amount = sum_money(
        allocations
            .iter()
            .filter(|a| a.destination == "cash")
            .map(|a| a.amount),
    );
    let external_amount = sum_money(
        allocations
            .iter()
            .filter(|a| a.destination == "external")
            .map(|a| a.amount),
    );
    let store_credit_issue_amount = sum_money(
        allocations
            .iter()
            .filter(|a| a.destination == "store_credit" && a.original_method != "store_credit")
            .map(|a| a.amount),
    );
    let subtotal = sum_money(
        lines
            .iter()
            .map(|l| l.subtotal)
            .chain([tip_amount, service_charge_amount]),
    );
    let tax_amount = sum_money(lines.iter().map(|l| l.tax_amount));

    Ok(ReturnPlanDto {
        lines,
        allocations,
        currency_code: sale.currency_code.clone(),
        subtotal,
        tip_amount,
        service_charge_amount,
        discount_amount: header_discount_amount,
        tax_amount,
        refund_amount,
        gross_refund_amount,
        rounding_adjustment,
        cash_amount,
        external_amount,
        receivable_amount: 0.0,
        customer_ledger_receivable_amount: 0.0,
        loyalty_amount: 0.0,
        loyalty_points: 0,
        store_credit_issue_amount,
        store_credit_restore_amount: 0.0,
        store_credit_amount: store_credit_issue_amount,
        fully_returned,
        next_return_state: if fully_returned {
            "refunded".to_string()
        } else {
            "partially_refunded".to_string()
        },
    })
}

// ============================================================================
// sales.previewReturn
// ============================================================================

pub fn preview_retail_sale_return(
    conn: &Connection,
    tenant_id: &str,
    active_site_id: Option<&str>,
    actor_id: &str,
    actor_role: &str,
    req: &ReturnPlanRequest,
) -> Result<PreviewReturnResponseDto, SaleReturnError> {
    let Some(site_id) = active_site_id.filter(|s| !s.is_empty()) else {
        return Err(SaleReturnError::SiteRequiredForPreview);
    };
    let sale = load_sale_for_return(conn, tenant_id, &req.sale_id)?;
    assert_returnable_sale(sale.as_ref())?;
    let sale = sale.expect("validated above");

    if req.destination == "store_credit" && sale.customer_id.is_none() {
        return Err(SaleReturnError::CustomerRequired);
    }

    let plan = build_retail_return_plan(conn, tenant_id, &sale, req)?;

    let original_session_site: Option<String> = if let Some(ref csid) = sale.cash_session_id {
        conn.prepare_cached(
            "SELECT site_id FROM cash_sessions WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
        )?
        .query_row(params![csid, tenant_id], |r| r.get(0))
        .optional()?
    } else {
        None
    };

    if let Some(ref orig_site) = original_session_site
        && orig_site != site_id
    {
        return Err(SaleReturnError::SiteMismatch);
    }
    if plan.lines.iter().any(|l| l.tracks_stock) && original_session_site.is_none() {
        return Err(SaleReturnError::OriginalSiteRequired);
    }

    let evaluation = evaluate_shift_loss_prevention(
        conn,
        tenant_id,
        site_id,
        actor_id,
        actor_role,
        "sale_refund",
        plan.refund_amount,
    )?;
    let approval = summarize_shift_approval(&evaluation);
    Ok(PreviewReturnResponseDto { plan, approval })
}

// ============================================================================
// sales.returnSale (retail fast path)
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub fn return_retail_sale_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    active_site_id: &str,
    actor_id: &str,
    actor_role: &str,
    operation_id: &str,
    idem_guard: &TxIdempotencyGuard<'_>,
    req: &ReturnSaleRequest,
) -> Result<ReturnSaleOutcome, SaleReturnError> {
    let existing = load_sale_for_return(conn, tenant_id, &req.plan.sale_id)?;
    assert_returnable_sale(existing.as_ref())?;
    let existing = existing.expect("validated above");

    if req.plan.destination == "store_credit" && existing.customer_id.is_none() {
        return Err(SaleReturnError::CustomerRequired);
    }

    let preview_plan = build_retail_return_plan(conn, tenant_id, &existing, &req.plan)?;

    let original_session: Option<(String, String, String)> =
        if let Some(ref csid) = existing.cash_session_id {
            conn.prepare_cached(
                "SELECT id, status, site_id FROM cash_sessions
                 WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            )?
            .query_row(params![csid, tenant_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?
        } else {
            None
        };
    let original_site_id = original_session.as_ref().map(|(_, _, s)| s.clone());
    if let Some(ref orig_site) = original_site_id
        && orig_site != active_site_id
    {
        return Err(SaleReturnError::SiteMismatch);
    }
    if preview_plan.lines.iter().any(|l| l.tracks_stock) && original_site_id.is_none() {
        return Err(SaleReturnError::OriginalSiteRequired);
    }

    let refund_cash_session_id: Option<String> = if round_money(preview_plan.cash_amount) <= 0.0 {
        None
    } else if let Some((ref id, ref status, _)) = original_session
        && status == "open"
    {
        Some(id.clone())
    } else {
        let active_id = get_active_cash_session_id(conn, tenant_id, active_site_id, actor_id)?
            .ok_or(SaleReturnError::CashSessionRequired { conflict: false })?;
        Some(active_id)
    };

    let is_single_shot_full =
        preview_plan.next_return_state == "refunded" && existing.return_state.is_none();
    if req.correction_concept_code.as_deref() == Some("2") && !is_single_shot_full {
        return Err(SaleReturnError::CorrectionConceptInvalid {
            message: "DIAN annulment concept code 2 is only valid when returning an entire unreturned sale in one operation",
        });
    }

    let locale = resolve_tenant_locale(conn, tenant_id)?;
    if parse_supported_timezone(&locale.timezone).is_none() {
        return Err(SaleReturnError::TenantTimezoneInvalid);
    }
    let now = now_iso_utc();
    let return_id = nanoid_21();

    // Authoritative IMMEDIATE transaction.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !is_return_sale_fast_path_eligible(&tx, tenant_id, actor_role, req)? {
        return Err(SaleReturnError::FallbackRequired);
    }

    let current = load_sale_for_return(&tx, tenant_id, &req.plan.sale_id)?;
    assert_returnable_sale(current.as_ref())?;
    let current = current.expect("validated above");
    if current.updated_at != existing.updated_at || current.sync_version != existing.sync_version {
        return Err(SaleReturnError::ReturnChanged {
            message: "The sale changed while the return was being prepared",
        });
    }

    let committed_plan = build_retail_return_plan(&tx, tenant_id, &current, &req.plan)?;
    if committed_plan.refund_amount != preview_plan.refund_amount
        || committed_plan.cash_amount != preview_plan.cash_amount
        || committed_plan.customer_ledger_receivable_amount
            != preview_plan.customer_ledger_receivable_amount
        || committed_plan.store_credit_issue_amount != preview_plan.store_credit_issue_amount
    {
        return Err(SaleReturnError::ReturnChanged {
            message: "The returnable balance changed while the return was being prepared",
        });
    }
    if let Some(ref exp) = req.expected_settlement
        && (round_money(exp.customer_ledger_receivable_amount)
            != committed_plan.customer_ledger_receivable_amount
            || round_money(exp.store_credit_issue_amount)
                != committed_plan.store_credit_issue_amount)
    {
        return Err(SaleReturnError::ReturnChanged {
            message: "The customer balance changed since the return was previewed",
        });
    }

    if committed_plan.cash_amount > 0.0 {
        let Some(ref target_session_id) = refund_cash_session_id else {
            return Err(SaleReturnError::CashSessionRequired { conflict: false });
        };
        if !assert_cash_session_still_open(&tx, tenant_id, target_session_id)? {
            return Err(SaleReturnError::CashSessionRequired { conflict: false });
        }
    }

    let next_sync_version = current.sync_version.unwrap_or(0) + 1;
    let updated_sale = tx.execute(
        "UPDATE sales
         SET return_state = ?1,
             updated_at = ?2,
             sync_status = 'pending',
             sync_version = ?3
         WHERE id = ?4
           AND tenant_id = ?5
           AND status = 'completed'
           AND (return_state IS NULL OR return_state != 'refunded')
           AND sync_version IS ?6
           AND updated_at = ?7",
        params![
            committed_plan.next_return_state,
            now,
            next_sync_version,
            req.plan.sale_id,
            tenant_id,
            current.sync_version,
            current.updated_at,
        ],
    )?;
    if updated_sale != 1 {
        return Err(SaleReturnError::ReturnChanged {
            message: "The sale changed while the return was being recorded",
        });
    }

    tx.execute(
        "INSERT INTO sale_returns (
            id, tenant_id, sale_id, destination, subtotal, tip_amount,
            service_charge_amount, discount_amount, tax_amount, refund_amount,
            rounding_adjustment, currency_code, reason, created_by,
            sync_status, sync_version, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10,
            ?11, ?12, ?13, ?14,
            'pending', 1, ?15, ?15
         )",
        params![
            return_id,
            tenant_id,
            req.plan.sale_id,
            req.plan.destination,
            committed_plan.subtotal,
            committed_plan.tip_amount,
            committed_plan.service_charge_amount,
            committed_plan.discount_amount,
            committed_plan.tax_amount,
            committed_plan.refund_amount,
            committed_plan.rounding_adjustment,
            current.currency_code,
            req.reason,
            actor_id,
            now,
        ],
    )?;

    let mut sync_items: Vec<Value> = Vec::with_capacity(committed_plan.lines.len());
    for line in &committed_plan.lines {
        let return_item_id = nanoid_21();
        tx.execute(
            "INSERT INTO sale_return_items (
                id, tenant_id, sale_return_id, sale_item_id, product_id,
                product_name_snapshot, product_sku_snapshot, quantity, base_quantity,
                unit_price, unit_equivalence, unit_standard_code, discount_rate,
                tax_kind, tax_rate, subtotal, discount_amount, tax_amount, total,
                cost_amount, inventory_cost_cents, currency_code, created_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9,
                ?10, ?11, ?12, ?13,
                ?14, ?15, ?16, ?17, ?18, ?19,
                ?20, ?21, ?22, ?23
             )",
            params![
                return_item_id,
                tenant_id,
                return_id,
                line.sale_item_id,
                line.product_id,
                line.product_name_snapshot,
                line.product_sku_snapshot,
                line.quantity,
                line.base_quantity,
                line.unit_price,
                line.unit_equivalence,
                line.unit_standard_code,
                line.discount_rate,
                line.tax_kind,
                line.tax_rate,
                line.subtotal,
                line.discount_amount,
                line.tax_amount,
                line.total,
                line.cost_amount,
                line.inventory_cost_cents,
                line.currency_code,
                now,
            ],
        )?;

        let mut sync_tax_comps = Vec::with_capacity(line.tax_components.len());
        for comp in &line.tax_components {
            let comp_id = nanoid_21();
            tx.execute(
                "INSERT INTO sale_return_item_tax_components (
                    id, tenant_id, sale_return_item_id, component_key, vat_rate_id,
                    tax_kind, tax_rate, taxable_amount, tax_amount, position, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    comp_id,
                    tenant_id,
                    return_item_id,
                    comp.component_key,
                    comp.vat_rate_id,
                    comp.tax_kind,
                    comp.tax_rate,
                    comp.taxable_amount,
                    comp.tax_amount,
                    comp.position,
                    now,
                ],
            )?;
            sync_tax_comps.push(json!({
                "id": comp_id,
                "tenantId": tenant_id,
                "saleReturnItemId": return_item_id,
                "componentKey": comp.component_key,
                "vatRateId": comp.vat_rate_id,
                "taxKind": comp.tax_kind,
                "taxRate": comp.tax_rate,
                "taxableAmount": comp.taxable_amount,
                "taxAmount": comp.tax_amount,
                "position": comp.position,
                "createdAt": now,
            }));
        }

        sync_items.push(json!({
            "id": return_item_id,
            "tenantId": tenant_id,
            "saleReturnId": return_id,
            "saleItemId": line.sale_item_id,
            "productId": line.product_id,
            "productNameSnapshot": line.product_name_snapshot,
            "productSkuSnapshot": line.product_sku_snapshot,
            "quantity": line.quantity,
            "baseQuantity": line.base_quantity,
            "unitPrice": line.unit_price,
            "unitEquivalence": line.unit_equivalence,
            "unitStandardCode": line.unit_standard_code,
            "discountRate": line.discount_rate,
            "taxKind": line.tax_kind,
            "taxRate": line.tax_rate,
            "subtotal": line.subtotal,
            "discountAmount": line.discount_amount,
            "taxAmount": line.tax_amount,
            "total": line.total,
            "costAmount": line.cost_amount,
            "inventoryCostCents": line.inventory_cost_cents,
            "currencyCode": line.currency_code,
            "createdAt": now,
            "taxComponents": sync_tax_comps,
            "lotAllocations": [],
            "serialAllocations": [],
        }));
    }

    // Reverse stock + restore WAC valuation for every stock-tracked line.
    let mut product_stock_state: HashMap<String, f64> = HashMap::new();
    for line in &committed_plan.lines {
        if !line.tracks_stock || product_stock_state.contains_key(&line.product_id) {
            continue;
        }
        let exists_prod: Option<String> = tx
            .query_row(
                "SELECT id FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![line.product_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists_prod.is_none() {
            return Err(SaleReturnError::ReversalProductMissing {
                product_id: line.product_id.clone(),
            });
        }
        let total_stock: f64 = tx
            .query_row(
                "SELECT COALESCE(total, 0) FROM product_stock_totals
                 WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
                params![tenant_id, line.product_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0.0);
        product_stock_state.insert(line.product_id.clone(), total_stock);
    }

    let mut inventory_movement_ids = Vec::new();
    let mut sync_movements: Vec<Value> = Vec::new();
    let reversal_note = format!("Refunded sale {}", current.sale_number);
    for line in &committed_plan.lines {
        if !line.tracks_stock {
            continue;
        }
        let normalized_qty = round_quantity_12(line.quantity * line.unit_equivalence);
        let prev_stock = product_stock_state
            .get(&line.product_id)
            .copied()
            .ok_or_else(|| SaleReturnError::ReversalProductMissing {
                product_id: line.product_id.clone(),
            })?;
        let new_stock = round_quantity_12(prev_stock + normalized_qty);
        product_stock_state.insert(line.product_id.clone(), new_stock);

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
                line.product_id,
                original_site_id,
                normalized_qty,
                prev_stock,
                new_stock,
                req.plan.sale_id,
                reversal_note,
                actor_id,
                now,
            ],
        )?;
        inventory_movement_ids.push(mv_id.clone());

        let mut inv_cents_written = line.inventory_cost_cents;
        let mut cogs_cents_written = line.cogs_cost_cents;
        if let Some(ref site_id) = original_site_id {
            let val_delta = credit_inventory_balance_and_valuation_in_tx(
                &tx,
                tenant_id,
                site_id,
                &line.product_id,
                normalized_qty,
                line.inventory_cost_cents,
                line.cogs_cost_cents,
                &now,
            )
            .map_err(|err| match err {
                VoidSaleError::VariantParentNotSellable => {
                    SaleReturnError::VariantParentNotSellable
                }
                VoidSaleError::InventoryValueChanged => SaleReturnError::InventoryValueChanged,
                VoidSaleError::Db(e) => SaleReturnError::Db(e),
                _ => SaleReturnError::FallbackRequired,
            })?;
            if let Some((ic, cc)) = val_delta {
                inv_cents_written = Some(ic);
                cogs_cents_written = Some(cc);
            }
            if let (Some(ic), Some(cc)) = (inv_cents_written, cogs_cents_written) {
                tx.execute(
                    "UPDATE inventory_movements
                     SET inventory_value_delta_cents = ?1, cogs_value_delta_cents = ?2
                     WHERE id = ?3 AND tenant_id = ?4",
                    params![ic, cc, mv_id, tenant_id],
                )?;
            }
        }
        sync_movements.push(json!({
            "id": mv_id,
            "tenantId": tenant_id,
            "productId": line.product_id,
            "siteId": original_site_id,
            "type": "return",
            "quantity": normalized_qty,
            "previousStock": prev_stock,
            "newStock": new_stock,
            "inventoryValueDeltaCents": inv_cents_written,
            "cogsValueDeltaCents": cogs_cents_written,
            "reference": req.plan.sale_id,
            "notes": reversal_note,
            "createdBy": actor_id,
            "syncStatus": "pending",
            "syncVersion": 1,
            "createdAt": now,
        }));
    }

    let mut sync_allocations = Vec::with_capacity(committed_plan.allocations.len());
    for alloc in &committed_plan.allocations {
        let alloc_id = nanoid_21();
        tx.execute(
            "INSERT INTO sale_return_payment_allocations (
                id, tenant_id, sale_return_id, sale_payment_id, original_method,
                destination, amount, loyalty_points, external_reference, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                alloc_id,
                tenant_id,
                return_id,
                alloc.sale_payment_id,
                alloc.original_method,
                alloc.destination,
                alloc.amount,
                alloc.loyalty_points,
                alloc.external_reference,
                now,
            ],
        )?;
        sync_allocations.push(json!({
            "id": alloc_id,
            "tenantId": tenant_id,
            "saleReturnId": return_id,
            "salePaymentId": alloc.sale_payment_id,
            "originalMethod": alloc.original_method,
            "destination": alloc.destination,
            "amount": alloc.amount,
            "loyaltyPoints": alloc.loyalty_points,
            "externalReference": alloc.external_reference,
            "createdAt": now,
        }));
    }

    let mut cash_movement_id: Option<String> = None;
    let mut sync_cash_movement: Value = Value::Null;
    if committed_plan.cash_amount > 0.0
        && let Some(ref target_session_id) = refund_cash_session_id
    {
        let cm_note = format!("Refunded sale {}", current.sale_number);
        cash_movement_id = insert_cash_movement_in_tx(
            &tx,
            tenant_id,
            target_session_id,
            "refund",
            committed_plan.cash_amount,
            Some(&req.plan.sale_id),
            &cm_note,
            actor_id,
            &now,
        )?;
        if let Some(ref cm_id) = cash_movement_id {
            sync_cash_movement = json!({
                "id": cm_id,
                "tenantId": tenant_id,
                "sessionId": target_session_id,
                "type": "refund",
                "amount": committed_plan.cash_amount,
                "referenceId": req.plan.sale_id,
                "note": cm_note,
                "createdBy": actor_id,
                "createdAt": now,
            });
        }
    }

    let cumulative_refund: f64 = round_money(tx.query_row(
        "SELECT COALESCE(SUM(refund_amount), 0) FROM sale_returns
             WHERE tenant_id = ?1 AND sale_id = ?2",
        params![tenant_id, req.plan.sale_id],
        |r| r.get(0),
    )?);

    let before_val = json!({
        "paymentStatus": current.payment_status,
        "returnState": current.return_state,
        "total": current.total,
        "returnedAmount": round_money(cumulative_refund - committed_plan.refund_amount),
    });
    let after_val = json!({
        "paymentStatus": current.payment_status,
        "returnState": committed_plan.next_return_state,
        "refundId": return_id,
        "returnId": return_id,
        "refundAmount": committed_plan.refund_amount,
        "destination": req.plan.destination,
        "lineCount": committed_plan.lines.len(),
    });
    let mut meta = Map::new();
    meta.insert("saleId".to_string(), json!(req.plan.sale_id));
    meta.insert("returnId".to_string(), json!(return_id));
    meta.insert("saleNumber".to_string(), json!(current.sale_number));
    if let Some(ref r) = req.reason
        && !r.is_empty()
    {
        meta.insert("reason".to_string(), json!(r));
    }
    if let Some(ref cs_id) = refund_cash_session_id {
        meta.insert("refundCashSessionId".to_string(), json!(cs_id));
    }
    meta.insert("lossPreventionCashSessionId".to_string(), Value::Null);
    let meta_val = Value::Object(meta);

    let audit_log_id = write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "sale.return",
            resource_type: "sale",
            resource_id: &req.plan.sale_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let return_sync_data = json!({
        "aggregateVersion": 1,
        "id": return_id,
        "tenantId": tenant_id,
        "saleId": req.plan.sale_id,
        "destination": req.plan.destination,
        "subtotal": committed_plan.subtotal,
        "tipAmount": committed_plan.tip_amount,
        "serviceChargeAmount": committed_plan.service_charge_amount,
        "discountAmount": committed_plan.discount_amount,
        "taxAmount": committed_plan.tax_amount,
        "refundAmount": committed_plan.refund_amount,
        "roundingAdjustment": committed_plan.rounding_adjustment,
        "currencyCode": current.currency_code,
        "reason": req.reason,
        "createdBy": actor_id,
        "syncStatus": "pending",
        "syncVersion": 1,
        "createdAt": now,
        "updatedAt": now,
        "items": sync_items,
        "paymentAllocations": sync_allocations,
        "cashMovement": sync_cash_movement,
        "receivableAdjustment": Value::Null,
        "loyaltyReversals": [],
        "inventoryMovements": sync_movements,
    });
    let (ret_outbox_id, _) = enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sale_returns",
            entity_id: &return_id,
            operation: "create",
            data: &return_sync_data,
            operation_id: Some(operation_id),
            idempotency_key: Some(idem_guard.idempotency_key),
            device_id: Some(idem_guard.device_id),
        },
    )?;
    let sale_sync_data = json!({
        "id": req.plan.sale_id,
        "paymentStatus": current.payment_status,
        "syncVersion": next_sync_version,
        "returnedAmount": cumulative_refund,
        "returnId": return_id,
    });
    let (sale_outbox_id, _) = enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sales",
            entity_id: &req.plan.sale_id,
            operation: "update",
            data: &sale_sync_data,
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
    let result_ref = create_sale_return_command_result_ref(&req.plan.sale_id);
    complete_command_in_tx(
        &tx,
        &lookup,
        &idem_guard.identity,
        idem_guard.reservation_id,
        idem_guard.request_hash,
        &result_ref,
    )?;

    tx.commit()?;

    let record = match get_sale_record(conn, tenant_id, &req.plan.sale_id)? {
        GetSaleRecordOutcome::Found(r) => r,
        _ => {
            return Err(SaleReturnError::Db(DbError::Sqlite(
                rusqlite::Error::QueryReturnedNoRows,
            )));
        }
    };

    Ok(ReturnSaleOutcome {
        record,
        sale_return_id: return_id,
        sale_site_id: original_site_id.unwrap_or_else(|| active_site_id.to_string()),
        cash_session_id: refund_cash_session_id,
        refunded_amount: committed_plan.refund_amount,
        cash_amount: committed_plan.cash_amount,
        currency_code: committed_plan.currency_code,
        destination: req.plan.destination.clone(),
        next_return_state: committed_plan.next_return_state,
        fully_returned: committed_plan.fully_returned,
        cash_movement_id,
        inventory_movement_ids,
        audit_log_id: Some(audit_log_id),
        sync_outbox_ids: vec![ret_outbox_id, sale_outbox_id],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocate_return_tender_cents_conserves_exact_total_across_splits() {
        assert_eq!(
            allocate_return_tender_cents(100, &[33, 33, 34]),
            Some(vec![33, 33, 34])
        );
        assert_eq!(
            allocate_return_tender_cents(50, &[33, 33, 34]),
            Some(vec![17, 16, 17])
        );
        assert_eq!(
            allocate_return_tender_cents(0, &[100, 200]),
            Some(vec![0, 0])
        );
        assert_eq!(allocate_return_tender_cents(301, &[100, 200]), None);
    }

    #[test]
    fn cumulative_delta_matches_exact_final_cent() {
        let d1 = cumulative_delta(10.0, 3.0, 0.0, 1.0);
        let d2 = cumulative_delta(10.0, 3.0, 1.0, 1.0);
        let d3 = cumulative_delta(10.0, 3.0, 2.0, 1.0);
        assert_eq!(d1, 3.33);
        assert_eq!(d2, 3.34);
        assert_eq!(d3, 3.33);
        assert_eq!(round_money(d1 + d2 + d3), 10.0);
    }
}
