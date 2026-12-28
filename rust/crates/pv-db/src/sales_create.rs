//! Atomic retail POS `sales.create` engine mirroring
//! `packages/server/src/application/sales/runFreshSale.ts`,
//! `item-resolution.ts`, `pricing.ts`, `receipt-snapshots.ts`,
//! `services/product-valuation.ts`, and `services/sequential-allocation.ts`.
//!
//! Vertical/advanced flows (drafts, fiscal emission, loyalty, promotions,
//! restaurant tables/tips/service charge, credit/transfer/store-credit tenders,
//! discounts/approvals/loss-prevention, lots, serials, bundles, pharmacy, KDS,
//! quotations, exchanges) return `CreateSaleOutcome::FallbackToFastify` before
//! reserving the idempotency key so Fastify handles them with 100% parity.

use std::collections::HashMap;

use chrono::DateTime;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::audit::normalize_js_json;
use crate::cash_sessions::{
    assert_cash_session_still_open, get_active_cash_session_id, insert_cash_movement_in_tx,
};
use crate::idempotency::{IdempotencyLookup, TxIdempotencyGuard, complete_command_in_tx};
use crate::locale::resolve_tenant_locale;
use crate::modules::is_module_active_for_tenant;
use crate::money::{resolve_payable_total, round_money, round_payable};
use crate::sales_read::{
    COMMAND_RESULT_REF_KEY, GetSaleRecordOutcome, SaleRecord, get_sale_record,
};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

const QUANTITY_EPSILON: f64 = 1e-6;
const FRACTION_EPSILON: f64 = 1e-9;
const PAYMENT_SUM_EPSILON: f64 = 0.005;
const PRICE_OVERRIDE_EPSILON: f64 = 0.005;
const MAX_CHECKOUT_DURATION_MS: i64 = 4 * 60 * 60 * 1_000;

/// Mirrors `resolveTenantCurrency` in `packages/server/src/lib/currency.ts`.
pub(crate) fn resolve_tenant_currency_code(
    conn: &Connection,
    tenant_id: &str,
) -> Result<String, DbError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT default_currency_code FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let trimmed = raw.as_deref().map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        Ok("COP".to_string())
    } else {
        Ok(trimmed.to_ascii_uppercase())
    }
}

fn json_contains_enabled_true(val: &Value) -> bool {
    match val {
        Value::Object(map) => {
            if map.get("enabled").and_then(Value::as_bool) == Some(true) {
                return true;
            }
            map.values().any(json_contains_enabled_true)
        }
        Value::Array(arr) => arr.iter().any(json_contains_enabled_true),
        _ => false,
    }
}

/// Checks `loss_prevention_settings.policy` (the authoritative LP table) so
/// after-hours checkout blocks and approval gates are never bypassed.
pub(crate) fn has_any_loss_prevention_rule_enabled(
    conn: &Connection,
    tenant_id: &str,
) -> Result<bool, DbError> {
    let table_exists: Option<String> = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'loss_prevention_settings' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if table_exists.is_none() {
        return Ok(false);
    }
    let raw: Option<String> = conn
        .query_row(
            "SELECT policy FROM loss_prevention_settings WHERE tenant_id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(policy_str) = raw else {
        return Ok(false);
    };
    let Ok(policy) = serde_json::from_str::<Value>(&policy_str) else {
        // Fail closed on unreadable policy JSON.
        return Ok(true);
    };
    Ok(json_contains_enabled_true(&policy))
}

fn is_price_override(unit_price: f64, reference_price: f64) -> bool {
    let scale = unit_price.abs().max(reference_price.abs()).max(1.0);
    let tolerance = PRICE_OVERRIDE_EPSILON - 4.0 * f64::EPSILON * scale;
    (unit_price - reference_price).abs() >= tolerance
}

/// Catalog price of a unit for a customer tier; mirrors the shared `resolveTierUnitPrice`.
fn resolve_tier_unit_price(
    tier: i64,
    assignment_prices: [f64; 3],
    is_base_unit: bool,
    product_prices: [f64; 3],
) -> f64 {
    let source = if is_base_unit {
        product_prices
    } else {
        assignment_prices
    };
    let tier_price = match tier {
        2 => source[1],
        3 => source[2],
        _ => 0.0,
    };
    round_money(if tier_price > 0.0 {
        tier_price
    } else {
        assignment_prices[0]
    })
}

fn round_quantity_12(val: f64) -> f64 {
    let factor = 1e12_f64;
    (val * factor).round() / factor
}

/// Pure line tax split matching `packages/shared/src/tax-split.ts`.
pub fn split_line_tax(
    unit_price: f64,
    quantity: f64,
    discount_percent: f64,
    tax_rate: f64,
    price_includes_tax: bool,
) -> (f64, f64, f64, f64) {
    let gross = round_money(unit_price * quantity);
    let discount_amount = round_money(gross * (discount_percent / 100.0));
    let discounted = round_money(gross - discount_amount);
    if tax_rate <= 0.0 {
        return (discounted, 0.0, discounted, discount_amount);
    }
    if price_includes_tax {
        let line_base = round_money(discounted / (1.0 + tax_rate / 100.0));
        let line_tax = round_money(discounted - line_base);
        return (line_base, line_tax, discounted, discount_amount);
    }
    let line_tax = round_money(discounted * (tax_rate / 100.0));
    let line_total = round_money(discounted + line_tax);
    (discounted, line_tax, line_total, discount_amount)
}

fn to_cents_i128(value: f64) -> Option<i128> {
    if !value.is_finite() {
        return None;
    }
    let rounded = round_money(value);
    if (rounded - value).abs() > 1e-9 {
        return None;
    }
    let c = (rounded * 100.0).round();
    if c.abs() > 9_007_199_254_740_991.0 {
        return None;
    }
    Some(c as i128)
}

fn quantity_to_units_i128(value: f64) -> Option<i128> {
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let normalized = round_quantity_12(value);
    if !normalized.is_finite() || (value > 0.0 && normalized == 0.0) {
        return None;
    }
    let scaled = (normalized * 1e12_f64).round();
    if !scaled.is_finite() || scaled < 0.0 {
        return None;
    }
    Some(scaled as i128)
}

/// Exact integer-cent debit matching `allocateInventoryValue` in `inventory-valuation.ts`.
pub fn allocate_inventory_value_cents(
    total_cents: i128,
    available_qty: f64,
    consumed_qty: f64,
) -> Option<i128> {
    let available = quantity_to_units_i128(available_qty)?;
    let consumed = quantity_to_units_i128(consumed_qty)?;
    if available == 0 || consumed > available {
        return None;
    }
    let mag = total_cents.unsigned_abs();
    let num = mag.checked_mul(consumed as u128)?;
    let avail_u = available as u128;
    let q = num / avail_u;
    let r = num % avail_u;
    let rounded = q + u128::from(r.saturating_mul(2) >= avail_u);
    let taken = i128::try_from(rounded).ok()?;
    Some(if total_cents < 0 { -taken } else { taken })
}

fn legacy_inventory_value_cents(quantity: f64, unit_cost: f64) -> Option<i128> {
    if !quantity.is_finite() || !unit_cost.is_finite() || unit_cost < 0.0 {
        return None;
    }
    to_cents_i128(round_money(quantity * unit_cost))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateSaleItemInput {
    pub product_id: String,
    pub unit_id: String,
    pub quantity: f64,
    pub unit_price: f64,
    #[serde(default)]
    pub discount: f64,
    pub tax_rate: Option<f64>,
    pub tax_components: Option<Vec<Value>>,
    pub notes: Option<String>,
    #[serde(default)]
    pub serial_ids: Vec<String>,
    pub source_quotation_item_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateSalePaymentInput {
    pub method: String,
    pub amount: f64,
    pub reference: Option<String>,
    pub presentation_id: Option<String>,
    pub loyalty_points: Option<i64>,
    pub transfer_destination_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateSaleInput {
    pub customer_id: Option<String>,
    pub price_tier: Option<i64>,
    pub source_quotation_id: Option<String>,
    pub source_return_id: Option<String>,
    pub items: Vec<CreateSaleItemInput>,
    pub payments: Option<Vec<CreateSalePaymentInput>>,
    #[serde(default = "default_cash_method")]
    pub payment_method: String,
    pub amount_received: Option<f64>,
    #[serde(default = "default_pending_status")]
    pub payment_status: String,
    #[serde(default)]
    pub discount_amount: f64,
    #[serde(default = "default_completed_status")]
    pub status: String,
    pub notes: Option<String>,
    pub table_id: Option<String>,
    #[serde(default)]
    pub tip_amount: f64,
    pub tip_method: Option<String>,
    #[serde(default)]
    pub service_charge_amount: f64,
    pub service_charge_rate: Option<f64>,
    #[serde(default)]
    pub credit_override: bool,
    pub approval_requests: Option<Value>,
    pub pharmacy_evidence_ids: Option<Vec<String>>,
    pub checkout_started_at: Option<String>,
    pub promotion_fingerprint: Option<String>,
    pub electronic_invoice: Option<Value>,
}

fn default_cash_method() -> String {
    "cash".to_string()
}

fn default_pending_status() -> String {
    "pending".to_string()
}

fn default_completed_status() -> String {
    "completed".to_string()
}

/// Fast input-level check for whether this `sales.create` request belongs to
/// the pure retail POS fast path (or must delegate transparently to Fastify).
pub fn is_retail_fast_path_input(input: &CreateSaleInput) -> bool {
    if input.status != "completed" {
        return false;
    }
    // Fastify owns the schema errors for a cart outside these bounds.
    if !(1..=200).contains(&input.items.len())
        || input.payments.as_ref().is_some_and(|p| p.len() > 20)
        || input
            .price_tier
            .is_some_and(|tier| !(1..=3).contains(&tier))
    {
        return false;
    }
    if input.table_id.is_some()
        || input.tip_amount > 0.0
        || input.tip_method.is_some()
        || input.service_charge_amount > 0.0
        || input.service_charge_rate.is_some()
        || input.source_quotation_id.is_some()
        || input.source_return_id.is_some()
        || input.promotion_fingerprint.is_some()
        || input.electronic_invoice.is_some()
        || input.credit_override
        || input.discount_amount != 0.0
    {
        return false;
    }
    if let Some(ref appr) = input.approval_requests
        && !appr.is_null()
        && appr.as_array().is_none_or(|a| !a.is_empty())
        && appr.as_object().is_none_or(|o| !o.is_empty())
    {
        return false;
    }
    if input
        .pharmacy_evidence_ids
        .as_ref()
        .is_some_and(|ids| !ids.is_empty())
    {
        return false;
    }
    if !matches!(input.payment_method.as_str(), "cash" | "card" | "other") {
        return false;
    }
    // Fastify owns the schema error for a status it does not accept.
    if !matches!(
        input.payment_status.as_str(),
        "pending" | "paid" | "partial"
    ) {
        return false;
    }
    if let Some(ref payments) = input.payments {
        for p in payments {
            if !matches!(p.method.as_str(), "cash" | "card" | "other")
                || p.presentation_id.is_some()
                || p.loyalty_points.is_some()
                || p.transfer_destination_id.is_some()
            {
                return false;
            }
        }
    }
    for item in &input.items {
        if item.discount != 0.0
            || !item.serial_ids.is_empty()
            || item.source_quotation_item_id.is_some()
            || item.tax_rate.is_some()
            || item.tax_components.is_some()
        {
            return false;
        }
    }
    true
}

fn is_dian_flag_on(settings: &Value) -> bool {
    let flag = settings
        .get("fiscal_dian_enabled")
        .or_else(|| settings.get("fiscalDianEnabled"));
    match flag {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s == "true",
        Some(Value::Number(n)) => n.as_i64() == Some(1),
        _ => false,
    }
}

fn has_any_fiscal_enabled(settings: &Value) -> bool {
    if is_dian_flag_on(settings) {
        return true;
    }
    if let Some(fiscal) = settings.get("fiscal").and_then(Value::as_object) {
        for val in fiscal.values() {
            if val
                .as_object()
                .and_then(|o| o.get("enabled"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                return true;
            }
        }
    }
    false
}

/// Checks tenant settings & product metadata BEFORE reserving the idempotency
/// key so vertical/complex checkouts fall back cleanly to Fastify with zero
/// side effects.
pub fn is_retail_fast_path_eligible(
    conn: &Connection,
    tenant_id: &str,
    input: &CreateSaleInput,
) -> Result<bool, DbError> {
    if !is_retail_fast_path_input(input) {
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

    let product_ids: Vec<String> = input.items.iter().map(|i| i.product_id.clone()).collect();
    let ids_json = serde_json::to_string(&product_ids).unwrap_or_else(|_| "[]".into());

    // Any lot-tracked, serial-tracked, returnable-container, bundle, or variant_parent product -> Fastify.
    let complex_product: Option<String> = conn
        .query_row(
            "SELECT id FROM products
             WHERE tenant_id = ?1
               AND id IN (SELECT value FROM json_each(?2))
               AND (tracks_lots = 1 OR tracks_serials = 1 OR is_returnable_container = 1
                    OR catalog_type IN ('bundle', 'variant_parent'))
             LIMIT 1",
            params![tenant_id, ids_json],
            |r| r.get(0),
        )
        .optional()?;
    if complex_product.is_some() {
        return Ok(false);
    }

    let has_bundle_component: Option<String> = conn
        .query_row(
            "SELECT id FROM product_bundle_components
             WHERE tenant_id = ?1
               AND bundle_product_id IN (SELECT value FROM json_each(?2))
             LIMIT 1",
            params![tenant_id, ids_json],
            |r| r.get(0),
        )
        .optional()?;
    if has_bundle_component.is_some() {
        return Ok(false);
    }

    // Mexico and Chile cannot represent every tax mix; Fastify rejects those sales.
    if matches!(
        resolve_tenant_locale(conn, tenant_id)?
            .country_code
            .as_str(),
        "MX" | "CL"
    ) {
        let unrepresentable: Option<String> = conn
            .query_row(
                "SELECT p.id FROM products p
                 LEFT JOIN product_tax_components c
                   ON c.tenant_id = p.tenant_id AND c.product_id = p.id
                 WHERE p.tenant_id = ?1
                   AND p.id IN (SELECT value FROM json_each(?2))
                   AND COALESCE(c.tax_rate, p.tax_rate) > 0
                 GROUP BY p.id
                 HAVING COUNT(*) > 1 OR SUM(COALESCE(c.tax_kind, p.tax_kind) <> 'iva') > 0
                 LIMIT 1",
                params![tenant_id, ids_json],
                |r| r.get(0),
            )
            .optional()?;
        if unrepresentable.is_some() {
            return Ok(false);
        }
    }

    let has_pharmacy: Option<String> = conn
        .query_row(
            "SELECT product_id FROM pharmacy_product_profiles
             WHERE tenant_id = ?1
               AND product_id IN (SELECT value FROM json_each(?2))
             LIMIT 1",
            params![tenant_id, ids_json],
            |r| r.get(0),
        )
        .optional()?;
    if has_pharmacy.is_some() {
        return Ok(false);
    }

    let has_active_promotion: Option<String> = conn
        .query_row(
            "SELECT id FROM promotions
             WHERE tenant_id = ?1 AND status = 'active'
             LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if has_active_promotion.is_some() {
        return Ok(false);
    }

    // Check price override up-front: if any line's unitPrice diverges from both the
    // customer-tier price and retail tier-1 price by >= 0.005, delegate to Fastify so
    // manager-approval + loss-prevention + price-override audit run natively.
    let customer_tier: i64 = if let Some(ref cid) = input.customer_id {
        conn.query_row(
            "SELECT price_tier FROM customers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![cid, tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(1)
    } else {
        1
    };
    let applied_tier = match input.price_tier.unwrap_or(customer_tier) {
        1..=3 => input.price_tier.unwrap_or(customer_tier),
        _ => 1,
    };

    for item in &input.items {
        let uxp: Option<(f64, f64, f64, i64, f64, f64)> = conn
            .query_row(
                "SELECT uxp.price, uxp.price2, uxp.price3, uxp.is_base,
                        p.price2, p.price3
                 FROM unit_x_product uxp
                 INNER JOIN products p ON p.id = uxp.product_id AND p.tenant_id = ?1
                 WHERE uxp.product_id = ?2 AND uxp.unit_id = ?3 LIMIT 1",
                params![tenant_id, item.product_id, item.unit_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                        r.get::<_, Option<f64>>(4)?.unwrap_or(0.0),
                        r.get::<_, Option<f64>>(5)?.unwrap_or(0.0),
                    ))
                },
            )
            .optional()?;
        if let Some((p1, uxp_p2, uxp_p3, is_base, prod_p2, prod_p3)) = uxp {
            let price_for = |tier| {
                resolve_tier_unit_price(
                    tier,
                    [p1, uxp_p2, uxp_p3],
                    is_base != 0,
                    [p1, prod_p2, prod_p3],
                )
            };
            let ref_price = price_for(applied_tier);
            if is_price_override(item.unit_price, ref_price)
                && is_price_override(item.unit_price, price_for(1))
            {
                return Ok(false);
            }
        }
    }

    Ok(true)
}

#[derive(Debug)]
pub enum CreateSaleError {
    PaymentStatusReturnManaged,
    SiteRequired,
    CashSessionRequired,
    CustomerInvalid,
    SequentialMissing {
        site_id: String,
    },
    ProductInvalid {
        product_id: String,
    },
    UnitInvalid {
        product_id: String,
        unit_id: String,
    },
    QuantityInvalid {
        product: String,
        quantity: f64,
    },
    QuantityNotWhole {
        product: String,
        quantity: f64,
    },
    FractionPolicyMissing {
        product: String,
    },
    QuantityBelowMinimum {
        product: String,
        fraction_minimum: f64,
        quantity: f64,
    },
    QuantityNotAligned {
        product: String,
        fraction_step: f64,
        quantity: f64,
    },
    QuantityNonPositive,
    InsufficientStock {
        product_name: String,
        available: f64,
        requested: f64,
    },
    PaymentsSumMismatch {
        sum: f64,
        total: f64,
    },
    AmountReceivedBelowTotal,
    TenderNotPayableUnit {
        currency_code: String,
    },
    SequentialChanged {
        sequential_id: String,
    },
    SaleNumberCollision,
    InventoryValueChanged,
    InvalidInput(String),
    FallbackRequired,
    Db(DbError),
}

impl From<DbError> for CreateSaleError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for CreateSaleError {
    fn from(e: rusqlite::Error) -> Self {
        if let rusqlite::Error::SqliteFailure(_, Some(ref msg)) = e
            && msg.contains("sales.tenant_id, sales.sale_number")
        {
            return Self::SaleNumberCollision;
        }
        Self::Db(DbError::Sqlite(e))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedPaymentSummary {
    pub id: String,
    pub method: String,
    pub amount: f64,
}

#[derive(Debug)]
pub struct CreateSaleOutcome {
    pub record: Box<SaleRecord>,
    pub change: f64,
    pub sale_site_id: String,
    pub cash_session_id: String,
    pub cash_collected_amount: f64,
    pub cash_movement_id: Option<String>,
    pub payment_effects: Vec<PersistedPaymentSummary>,
    pub inventory_movement_ids: Vec<String>,
    pub sync_outbox_id: String,
    pub currency_code: String,
}

struct ResolvedLine {
    id: String,
    product_id: String,
    product_name: String,
    product_sku: String,
    unit_id: String,
    unit_equivalence: f64,
    unit_standard_code: Option<String>,
    quantity: f64,
    normalized_quantity: f64,
    unit_price: f64,
    cat_price1: f64,
    cat_price2: f64,
    cat_price3: f64,
    tax_rate: f64,
    tax_kind: String,
    tax_amount: f64,
    cost_at_sale: f64,
    total: f64,
    notes: Option<String>,
    tracks_stock: bool,
    tax_components: Vec<ResolvedTaxComp>,
}

struct ResolvedTaxComp {
    component_key: String,
    vat_rate_id: Option<String>,
    tax_kind: String,
    tax_rate: f64,
    taxable_amount: f64,
    tax_amount: f64,
    position: i64,
}

struct HeaderSnapshots {
    customer_name: Option<String>,
    customer_tax_id: Option<String>,
    site_name: String,
    cashier_name: Option<String>,
    company_name: String,
    company_tax_id: Option<String>,
    company_address: Option<String>,
    company_phone: Option<String>,
    company_email: Option<String>,
    company_logo_url: Option<String>,
    template_id: Option<String>,
    template_kind: Option<String>,
    template_name: Option<String>,
    template_layout_json: Option<String>,
    receipt_locale: String,
}

fn validate_fraction_policy(
    quantity: f64,
    product_name: &str,
    sell_by_fraction: bool,
    fraction_step: Option<f64>,
    fraction_minimum: Option<f64>,
) -> Result<(), CreateSaleError> {
    if !quantity.is_finite() || quantity <= 0.0 {
        return Err(CreateSaleError::QuantityInvalid {
            product: product_name.to_string(),
            quantity,
        });
    }
    if !sell_by_fraction {
        if (quantity - quantity.round()).abs() >= FRACTION_EPSILON {
            return Err(CreateSaleError::QuantityNotWhole {
                product: product_name.to_string(),
                quantity,
            });
        }
        return Ok(());
    }
    let (Some(step), Some(minimum)) = (fraction_step, fraction_minimum) else {
        return Err(CreateSaleError::FractionPolicyMissing {
            product: product_name.to_string(),
        });
    };
    if quantity + FRACTION_EPSILON < minimum {
        return Err(CreateSaleError::QuantityBelowMinimum {
            product: product_name.to_string(),
            fraction_minimum: minimum,
            quantity,
        });
    }
    let ratio = quantity / step;
    if (ratio - ratio.round()).abs() >= FRACTION_EPSILON {
        return Err(CreateSaleError::QuantityNotAligned {
            product: product_name.to_string(),
            fraction_step: step,
            quantity,
        });
    }
    Ok(())
}

fn resolve_checkout_timing(
    started_at: Option<&str>,
    completed_at: &str,
) -> (Option<String>, String) {
    let completed_dt = DateTime::parse_from_rfc3339(completed_at)
        .ok()
        .map(|dt| dt.timestamp_millis());
    let Some(completed_ms) = completed_dt else {
        return (None, completed_at.to_string());
    };
    let Some(raw_start) = started_at else {
        return (None, completed_at.to_string());
    };
    let Ok(start_dt) = DateTime::parse_from_rfc3339(raw_start) else {
        return (None, completed_at.to_string());
    };
    let duration_ms = completed_ms - start_dt.timestamp_millis();
    if !(0..=MAX_CHECKOUT_DURATION_MS).contains(&duration_ms) {
        return (None, completed_at.to_string());
    }
    (
        Some(
            start_dt
                .to_utc()
                .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                .to_string(),
        ),
        completed_at.to_string(),
    )
}

fn apply_inventory_balance_and_valuation_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    delta: f64,
    now: &str,
) -> Result<Option<(i64, i64)>, CreateSaleError> {
    // Ensure row exists for (tenant, site, product)
    tx.execute(
        "INSERT OR IGNORE INTO inventory_balances (
            id, tenant_id, site_id, product_id, on_hand, reserved,
            sync_status, sync_version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, 0, 0, 'pending', 0, ?5, ?5)",
        params![nanoid_21(), tenant_id, site_id, product_id, now],
    )?;

    let previous_on_hand: f64 = tx
        .query_row(
            "SELECT on_hand FROM inventory_balances
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
            params![tenant_id, site_id, product_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0.0);

    let raw_next = previous_on_hand + delta;
    let next_on_hand = round_quantity_12(if raw_next.abs() <= QUANTITY_EPSILON {
        0.0
    } else {
        raw_next
    });
    let effective_delta = round_quantity_12(next_on_hand - previous_on_hand);

    // Read pre-debit product valuation state (matching readProductValuation).
    type ProductValRow = (
        f64,
        f64,
        i64,
        i64,
        Option<i64>,
        Option<i64>,
        Option<f64>,
        i64,
    );
    let val_row: Option<ProductValRow> = tx
        .query_row(
            "SELECT initial_cost, cost, tracks_lots, tracks_serials,
                    inventory_value_cents, cogs_value_cents, valuation_quantity,
                    valuation_version
             FROM products WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, product_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            },
        )
        .optional()?;

    let pre_total_stock: f64 = round_quantity_12(
        tx.query_row(
            "SELECT COALESCE(total, 0) FROM product_stock_totals
             WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
            params![tenant_id, product_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0.0),
    );

    // Update inventory_balances (migration 0008 trigger updates product_stock_totals).
    tx.execute(
        "UPDATE inventory_balances
         SET on_hand = ?1, sync_status = 'pending', version = version + 1, updated_at = ?2
         WHERE tenant_id = ?3 AND site_id = ?4 AND product_id = ?5",
        params![next_on_hand, now, tenant_id, site_id, product_id],
    )?;

    let Some((
        initial_cost,
        cost,
        tracks_lots,
        tracks_serials,
        stored_inv_cents,
        stored_cogs_cents,
        stored_val_qty,
        val_version,
    )) = val_row
    else {
        return Ok(None);
    };
    if tracks_lots != 0 || tracks_serials != 0 {
        return Ok(None);
    }

    let adopted =
        stored_inv_cents.is_some() || stored_cogs_cents.is_some() || stored_val_qty.is_some();
    if adopted
        && (stored_inv_cents.is_none()
            || stored_cogs_cents.is_none()
            || stored_val_qty != Some(pre_total_stock))
    {
        return Err(CreateSaleError::InventoryValueChanged);
    }

    let before_inv_cents: i128 = match stored_inv_cents {
        Some(c) => i128::from(c),
        None => legacy_inventory_value_cents(pre_total_stock, initial_cost)
            .ok_or(CreateSaleError::InventoryValueChanged)?,
    };
    let before_cogs_cents: i128 = match stored_cogs_cents {
        Some(c) => i128::from(c),
        None => legacy_inventory_value_cents(pre_total_stock, cost)
            .ok_or(CreateSaleError::InventoryValueChanged)?,
    };

    let debit_qty = -effective_delta;
    let debit_value_cents = |pool_cents: i128, unit_cost: f64| -> Option<i128> {
        if pre_total_stock <= 0.0 {
            return legacy_inventory_value_cents(debit_qty, unit_cost);
        }
        if debit_qty <= pre_total_stock {
            return allocate_inventory_value_cents(pool_cents, pre_total_stock, debit_qty);
        }
        let excess = round_quantity_12(debit_qty - pre_total_stock);
        let extra = legacy_inventory_value_cents(excess, unit_cost)?;
        pool_cents.checked_add(extra)
    };

    let inv_debit = debit_value_cents(before_inv_cents, initial_cost)
        .ok_or(CreateSaleError::InventoryValueChanged)?;
    let cogs_debit =
        debit_value_cents(before_cogs_cents, cost).ok_or(CreateSaleError::InventoryValueChanged)?;
    let inv_delta_cents = -inv_debit;
    let cogs_delta_cents = -cogs_debit;

    let new_qty = round_quantity_12(pre_total_stock + effective_delta);
    let post_total_stock: f64 = round_quantity_12(
        tx.query_row(
            "SELECT COALESCE(total, 0) FROM product_stock_totals
             WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
            params![tenant_id, product_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0.0),
    );
    if (post_total_stock - new_qty).abs() > QUANTITY_EPSILON {
        return Err(CreateSaleError::InventoryValueChanged);
    }

    let new_inv_cents = before_inv_cents + inv_delta_cents;
    let new_cogs_cents = before_cogs_cents + cogs_delta_cents;
    if new_qty == 0.0 && (new_inv_cents != 0 || new_cogs_cents != 0) {
        return Err(CreateSaleError::InventoryValueChanged);
    }

    let updated = tx.execute(
        "UPDATE products
         SET inventory_value_cents = ?1,
             cogs_value_cents = ?2,
             valuation_quantity = ?3,
             valuation_version = ?4
         WHERE tenant_id = ?5
           AND id = ?6
           AND valuation_version = ?7
           AND inventory_value_cents IS ?8
           AND cogs_value_cents IS ?9
           AND valuation_quantity IS ?10",
        params![
            new_inv_cents as i64,
            new_cogs_cents as i64,
            new_qty,
            val_version + 1,
            tenant_id,
            product_id,
            val_version,
            stored_inv_cents,
            stored_cogs_cents,
            stored_val_qty,
        ],
    )?;
    if updated != 1 {
        return Err(CreateSaleError::InventoryValueChanged);
    }

    Ok(Some((inv_delta_cents as i64, cogs_delta_cents as i64)))
}

#[allow(clippy::too_many_arguments)]
pub fn create_retail_sale_tx(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: &str,
    cashier_id: &str,
    device_id: Option<&str>,
    operation_id: Option<&str>,
    idempotency: Option<&TxIdempotencyGuard<'_>>,
    input: &CreateSaleInput,
) -> Result<CreateSaleOutcome, CreateSaleError> {
    if matches!(
        input.payment_status.as_str(),
        "partially_refunded" | "refunded"
    ) {
        return Err(CreateSaleError::PaymentStatusReturnManaged);
    }
    if !input.discount_amount.is_finite()
        || input.discount_amount < 0.0
        || !input.tip_amount.is_finite()
        || input.tip_amount < 0.0
        || !input.service_charge_amount.is_finite()
        || input.service_charge_amount < 0.0
    {
        return Err(CreateSaleError::InvalidInput(
            "Monetary amounts must be finite and non-negative".to_string(),
        ));
    }
    if let Some(ar) = input.amount_received
        && (!ar.is_finite() || ar < 0.0)
    {
        return Err(CreateSaleError::InvalidInput(
            "amountReceived must be finite and non-negative".to_string(),
        ));
    }
    if let Some(ref payments) = input.payments {
        for p in payments {
            if !p.amount.is_finite() || p.amount <= 0.0 {
                return Err(CreateSaleError::InvalidInput(
                    "Each payment amount must be finite and greater than zero".to_string(),
                ));
            }
        }
    }
    for item in &input.items {
        if !item.quantity.is_finite()
            || item.quantity <= 0.0
            || !item.unit_price.is_finite()
            || item.unit_price < 0.0
        {
            return Err(CreateSaleError::InvalidInput(
                "Item quantity and unitPrice must be valid finite numbers".to_string(),
            ));
        }
    }

    let now = now_iso_utc();
    let (checkout_started_at, checkout_completed_at) =
        resolve_checkout_timing(input.checkout_started_at.as_deref(), &now);
    let sale_id = nanoid_21();

    // 1. Resolve customer & tier
    let (resolved_customer_id, customer_tier) = if let Some(ref cid) = input.customer_id {
        let row: Option<(String, Option<i64>, String, i64)> = conn
            .query_row(
                "SELECT id, is_active, privacy_status, price_tier FROM customers
                 WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![cid, tenant_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((id, is_active, privacy_status, tier)) = row else {
            return Err(CreateSaleError::CustomerInvalid);
        };
        if is_active == Some(0) || privacy_status != "active" {
            return Err(CreateSaleError::CustomerInvalid);
        }
        let clean_tier = match tier {
            1..=3 => tier,
            _ => 1,
        };
        (Some(id), clean_tier)
    } else {
        (None, 1)
    };
    let applied_price_tier = match input.price_tier.unwrap_or(customer_tier) {
        1..=3 => input.price_tier.unwrap_or(customer_tier),
        _ => 1,
    };

    // 2. Require active cash session for (tenant, site, cashier)
    let active_session_id = get_active_cash_session_id(conn, tenant_id, site_id, cashier_id)?
        .ok_or(CreateSaleError::CashSessionRequired)?;
    let sale_site_id = site_id.to_string();

    // 3. Resolve active sale sequential for the site
    let seq_row: Option<(String, String)> = conn
        .query_row(
            "SELECT seq.id, s.name
             FROM sequentials seq
             INNER JOIN sites s ON seq.site_id = s.id
             WHERE seq.tenant_id = ?1
               AND seq.document_type = 'sale'
               AND seq.site_id = ?2
               AND s.tenant_id = ?1
               AND s.is_active = 1
             LIMIT 1",
            params![tenant_id, sale_site_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((sequential_id, site_name_for_notes)) = seq_row else {
        return Err(CreateSaleError::SequentialMissing {
            site_id: sale_site_id,
        });
    };

    // 4. Tenant settings (pricing.priceIncludesTax, cashClose.cashRoundingStep, paymentFeeRates) + locale/currency
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let sale_currency_code = resolve_tenant_currency_code(conn, tenant_id)?;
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

    let price_includes_tax = settings
        .get("pricing")
        .and_then(|p| p.get("priceIncludesTax"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let cash_rounding_step = settings
        .get("cashClose")
        .and_then(|c| c.get("cashRoundingStep"))
        .and_then(Value::as_i64)
        .filter(|&s| s > 0);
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

    // 5. Resolve receipt header snapshots
    let snapshots = resolve_header_snapshots(
        conn,
        tenant_id,
        resolved_customer_id.as_deref(),
        &sale_site_id,
        cashier_id,
        &locale.locale,
    )?;

    // 6. Resolve and price cart items
    let mut resolved_lines = Vec::with_capacity(input.items.len());
    let mut subtotal = 0.0;
    let mut tax_amount = 0.0;

    type SaleProductRow = (
        String,
        String,
        f64,
        f64,
        String,
        Option<String>,
        bool,
        Option<f64>,
        Option<f64>,
        bool,
        Option<i64>,
        f64,
        f64,
    );
    type SaleUnitRow = (f64, f64, f64, f64, i64, Option<String>, Option<i64>);

    for raw_item in &input.items {
        let prod: Option<SaleProductRow> = conn
            .query_row(
                "SELECT name, sku, cost, tax_rate, tax_kind, vat_rate_id,
                        sell_by_fraction, fraction_step, fraction_minimum,
                        tracks_stock, is_active, price2, price3
                 FROM products
                 WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![raw_item.product_id, tenant_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get::<_, i64>(6)? != 0,
                        r.get(7)?,
                        r.get(8)?,
                        r.get::<_, i64>(9)? != 0,
                        r.get(10)?,
                        r.get::<_, Option<f64>>(11)?.unwrap_or(0.0),
                        r.get::<_, Option<f64>>(12)?.unwrap_or(0.0),
                    ))
                },
            )
            .optional()?;
        let Some((
            prod_name,
            prod_sku,
            prod_cost,
            prod_tax_rate,
            prod_tax_kind,
            prod_vat_rate_id,
            sell_by_fraction,
            fraction_step,
            fraction_minimum,
            tracks_stock,
            is_active,
            prod_price2,
            prod_price3,
        )) = prod
        else {
            return Err(CreateSaleError::ProductInvalid {
                product_id: raw_item.product_id.clone(),
            });
        };
        if is_active == Some(0) {
            return Err(CreateSaleError::ProductInvalid {
                product_id: raw_item.product_id.clone(),
            });
        }

        let unit_row: Option<SaleUnitRow> = conn
            .query_row(
                "SELECT uxp.equivalence, uxp.price, uxp.price2, uxp.price3, uxp.is_base,
                        u.standard_code, u.is_active
                 FROM unit_x_product uxp
                 INNER JOIN units u ON u.id = uxp.unit_id AND u.tenant_id = ?1
                 WHERE uxp.product_id = ?2 AND uxp.unit_id = ?3
                 LIMIT 1",
                params![tenant_id, raw_item.product_id, raw_item.unit_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            equivalence,
            cat_p1,
            uxp_p2,
            uxp_p3,
            is_base_unit,
            unit_standard_code,
            unit_active,
        )) = unit_row
        else {
            return Err(CreateSaleError::UnitInvalid {
                product_id: raw_item.product_id.clone(),
                unit_id: raw_item.unit_id.clone(),
            });
        };
        let catalog_price = |tier| {
            resolve_tier_unit_price(
                tier,
                [cat_p1, uxp_p2, uxp_p3],
                is_base_unit != 0,
                [cat_p1, prod_price2, prod_price3],
            )
        };
        if unit_active == Some(0) {
            return Err(CreateSaleError::UnitInvalid {
                product_id: raw_item.product_id.clone(),
                unit_id: raw_item.unit_id.clone(),
            });
        }

        validate_fraction_policy(
            raw_item.quantity,
            &prod_name,
            sell_by_fraction,
            fraction_step,
            fraction_minimum,
        )?;

        let normalized_qty = round_quantity_12(raw_item.quantity * equivalence);
        if !normalized_qty.is_finite() || normalized_qty <= 0.0 {
            return Err(CreateSaleError::QuantityNonPositive);
        }

        // Load product tax components (falling back to legacy single component).
        let mut comp_stmt = conn.prepare(
            "SELECT component_key, vat_rate_id, tax_kind, tax_rate, position
             FROM product_tax_components
             WHERE tenant_id = ?1 AND product_id = ?2
             ORDER BY position ASC",
        )?;
        let mut defs: Vec<(String, Option<String>, String, f64, i64)> = comp_stmt
            .query_map(params![tenant_id, raw_item.product_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if defs.is_empty() {
            let key = match &prod_vat_rate_id {
                Some(vid) => format!("vat:{vid}"),
                None => format!("legacy:{prod_tax_kind}:{prod_tax_rate:.6}"),
            };
            defs.push((
                key,
                prod_vat_rate_id,
                prod_tax_kind.clone(),
                prod_tax_rate,
                0,
            ));
        }
        let total_tax_rate: f64 = defs.iter().map(|d| d.3).sum();
        let primary_tax_kind = defs[0].2.clone();

        let (line_base, line_tax, line_total, _) = split_line_tax(
            raw_item.unit_price,
            raw_item.quantity,
            0.0,
            total_tax_rate,
            price_includes_tax,
        );

        let mut comp_snaps: Vec<ResolvedTaxComp> = defs
            .into_iter()
            .map(|(key, vid, kind, rate, pos)| ResolvedTaxComp {
                component_key: key,
                vat_rate_id: vid,
                tax_kind: kind,
                tax_rate: rate,
                taxable_amount: line_base,
                tax_amount: round_money(line_base * (rate / 100.0)),
                position: pos,
            })
            .collect();
        let allocated: f64 = comp_snaps
            .iter()
            .fold(0.0, |sum, c| round_money(sum + c.tax_amount));
        let remainder = round_money(line_tax - allocated);
        if remainder != 0.0 && !comp_snaps.is_empty() {
            let mut target = 0usize;
            for idx in 1..comp_snaps.len() {
                if comp_snaps[idx].tax_rate > comp_snaps[target].tax_rate {
                    target = idx;
                }
            }
            comp_snaps[target].tax_amount = round_money(comp_snaps[target].tax_amount + remainder);
        }

        subtotal = round_money(subtotal + line_base);
        tax_amount = round_money(tax_amount + line_tax);

        let trimmed_notes = raw_item
            .notes
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        resolved_lines.push(ResolvedLine {
            id: nanoid_21(),
            product_id: raw_item.product_id.clone(),
            product_name: prod_name,
            product_sku: prod_sku,
            unit_id: raw_item.unit_id.clone(),
            unit_equivalence: equivalence,
            unit_standard_code,
            quantity: raw_item.quantity,
            normalized_quantity: normalized_qty,
            unit_price: round_money(raw_item.unit_price),
            cat_price1: catalog_price(1),
            cat_price2: catalog_price(2),
            cat_price3: catalog_price(3),
            tax_rate: total_tax_rate,
            tax_kind: primary_tax_kind,
            tax_amount: line_tax,
            cost_at_sale: round_money(prod_cost),
            total: line_total,
            notes: trimmed_notes,
            tracks_stock,
            tax_components: comp_snaps,
        });
    }

    // 7. Header totals & payable rounding
    let is_cash_only = match input.payments.as_deref() {
        Some(list) if !list.is_empty() => list.iter().all(|p| p.method == "cash"),
        _ => input.payment_method == "cash",
    };
    let gross_total = round_money(subtotal + tax_amount);
    let payable = resolve_payable_total(
        gross_total,
        Some(&sale_currency_code),
        if is_cash_only {
            cash_rounding_step
        } else {
            None
        },
    );
    let total = payable.total;
    let rounding_adjustment = payable.rounding_adjustment;

    // 8. Resolve payment plan
    let is_split = input.payments.as_ref().is_some_and(|p| !p.is_empty());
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
                return Err(CreateSaleError::TenderNotPayableUnit {
                    currency_code: sale_currency_code,
                });
            }
            sum = round_money(sum + amt);
            rows.push((p.method.clone(), amt, p.reference.clone()));
        }
        if (sum - total).abs() >= PAYMENT_SUM_EPSILON {
            return Err(CreateSaleError::PaymentsSumMismatch { sum, total });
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
        (
            rows,
            dominant,
            "paid".to_string(),
            0.0,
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
            return Err(CreateSaleError::TenderNotPayableUnit {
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
            return Err(CreateSaleError::AmountReceivedBelowTotal);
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
    let _ = is_split;

    // 9. Authoritative IMMEDIATE write transaction
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    // Re-verify fiscal/vertical/loss-prevention eligibility under the writer lock
    // so concurrent flag toggles never bypass fiscal_outbox or LP gates.
    if !is_retail_fast_path_eligible(&tx, tenant_id, input)? {
        return Err(CreateSaleError::FallbackRequired);
    }

    if !assert_cash_session_still_open(&tx, tenant_id, &active_session_id)? {
        return Err(CreateSaleError::CashSessionRequired);
    }

    if let Some(ref cid) = resolved_customer_id {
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
            _ => return Err(CreateSaleError::CustomerInvalid),
        }
    }

    // Re-check aggregate stock at the active site while holding the SQLite writer lock.
    let mut required_by_product: HashMap<String, (f64, String)> = HashMap::new();
    for line in &resolved_lines {
        if !line.tracks_stock {
            continue;
        }
        let entry = required_by_product
            .entry(line.product_id.clone())
            .or_insert_with(|| (0.0, line.product_name.clone()));
        entry.0 = round_quantity_12(entry.0 + line.normalized_quantity);
    }

    let mut global_stock_state: HashMap<String, f64> = HashMap::new();
    for (product_id, (requested, product_name)) in &required_by_product {
        let available: f64 = tx
            .query_row(
                "SELECT on_hand FROM inventory_balances
                 WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                params![tenant_id, sale_site_id, product_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0.0);
        if available + QUANTITY_EPSILON < *requested {
            return Err(CreateSaleError::InsufficientStock {
                product_name: product_name.clone(),
                available,
                requested: *requested,
            });
        }
        let total_stock: f64 = tx
            .query_row(
                "SELECT COALESCE(total, 0) FROM product_stock_totals
                 WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
                params![tenant_id, product_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0.0);
        global_stock_state.insert(product_id.clone(), total_stock);
    }

    // Allocate next sequential atomically.
    let seq_curr: Option<(String, i64)> = tx
        .query_row(
            "SELECT prefix, current_value FROM sequentials
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![sequential_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((seq_prefix, current_val)) = seq_curr else {
        return Err(CreateSaleError::SequentialChanged { sequential_id });
    };
    let next_val = current_val + 1;
    let seq_changes = tx.execute(
        "UPDATE sequentials SET current_value = ?1, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND current_value = ?5",
        params![next_val, now, sequential_id, tenant_id, current_val],
    )?;
    if seq_changes != 1 {
        return Err(CreateSaleError::SequentialChanged { sequential_id });
    }
    let sale_number = format!("{seq_prefix}{next_val:06}");

    // Insert sales header.
    tx.execute(
        "INSERT INTO sales (
            id, tenant_id, sale_number, customer_id, price_tier,
            customer_name_snapshot, site_name_snapshot, cashier_name_snapshot,
            receipt_identity_snapshot_version, company_name_snapshot,
            company_tax_id_snapshot, company_address_snapshot, company_phone_snapshot,
            company_email_snapshot, customer_tax_id_snapshot,
            receipt_presentation_snapshot_version, receipt_template_id_snapshot,
            receipt_template_kind_snapshot, receipt_template_name_snapshot,
            receipt_template_layout_snapshot, receipt_logo_url_snapshot,
            receipt_locale_snapshot, cash_received_snapshot, cash_change_snapshot,
            table_id, subtotal, tax_amount, discount_amount, currency_code,
            exchange_rate_at_sale, settle_currency_code, tip_amount, tip_method,
            service_charge_amount, service_charge_rate, total, rounding_adjustment,
            payment_method, payment_status, status, cash_session_id, notes,
            created_by, checkout_started_at, checkout_completed_at,
            sync_status, sync_version, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            ?6, ?7, ?8,
            1, ?9,
            ?10, ?11, ?12,
            ?13, ?14,
            1, ?15,
            ?16, ?17,
            ?18, ?19,
            ?20, ?21, ?22,
            NULL, ?23, ?24, 0, ?25,
            1, NULL, 0, NULL,
            0, NULL, ?26, ?27,
            ?28, ?29, 'completed', ?30, ?31,
            ?32, ?33, ?34,
            'pending', 1, ?35, ?35
         )",
        params![
            sale_id,
            tenant_id,
            sale_number,
            resolved_customer_id,
            applied_price_tier,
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
            subtotal,
            tax_amount,
            sale_currency_code,
            total,
            rounding_adjustment,
            dominant_method,
            payment_status,
            active_session_id,
            input.notes,
            cashier_id,
            checkout_started_at,
            checkout_completed_at,
            now,
        ],
    )?;

    // Insert sale_payments.
    let mut payment_effects = Vec::with_capacity(payment_rows.len());
    for (method, amount, reference) in payment_rows {
        let payment_id = nanoid_21();
        let rate = payment_fee_rates.get(&method).copied().unwrap_or(0.0);
        let (fee_rate_pct, fee_amount) = if rate > 0.0 && amount > 0.0 {
            (rate, round_money((amount * rate) / 100.0))
        } else {
            (0.0, 0.0)
        };
        tx.execute(
            "INSERT INTO sale_payments (
                id, tenant_id, sale_id, method, amount, reference, loyalty_points,
                transfer_destination_id, transfer_destination_label,
                fee_rate_pct, fee_amount, sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, NULL, ?7, ?8, 'pending', 1, ?9)",
            params![
                payment_id,
                tenant_id,
                sale_id,
                method,
                amount,
                reference,
                fee_rate_pct,
                fee_amount,
                now
            ],
        )?;
        payment_effects.push(PersistedPaymentSummary {
            id: payment_id,
            method,
            amount,
        });
    }

    // Insert sale_items, sale_item_tax_components, inventory_movements, inventory_balances & WAC valuation.
    let mut inventory_movement_ids = Vec::new();
    for line in &resolved_lines {
        tx.execute(
            "INSERT INTO sale_items (
                id, sale_id, product_id, product_name_snapshot, product_sku_snapshot,
                quantity, unit_price, catalog_unit_price1, catalog_unit_price2,
                catalog_unit_price3, unit_id, unit_equivalence, discount,
                manual_discount_rate, tax_rate, tax_kind, unit_standard_code,
                tax_amount, cost_at_sale, total, currency_code,
                exchange_rate_at_sale, settle_currency_code, notes,
                restaurant_modifier_amount, tracks_stock_snapshot
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9,
                ?10, ?11, ?12, 0,
                0, ?13, ?14, ?15,
                ?16, ?17, ?18, ?19,
                1, NULL, ?20,
                0, ?21
             )",
            params![
                line.id,
                sale_id,
                line.product_id,
                line.product_name,
                line.product_sku,
                line.quantity,
                line.unit_price,
                line.cat_price1,
                line.cat_price2,
                line.cat_price3,
                line.unit_id,
                line.unit_equivalence,
                line.tax_rate,
                line.tax_kind,
                line.unit_standard_code,
                line.tax_amount,
                line.cost_at_sale,
                line.total,
                sale_currency_code,
                line.notes,
                i64::from(line.tracks_stock),
            ],
        )?;

        for comp in &line.tax_components {
            tx.execute(
                "INSERT INTO sale_item_tax_components (
                    id, tenant_id, sale_item_id, component_key, vat_rate_id,
                    tax_kind, tax_rate, taxable_amount, tax_amount, position, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    nanoid_21(),
                    tenant_id,
                    line.id,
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
        }

        if !line.tracks_stock {
            continue;
        }

        let prev_stock = global_stock_state
            .get(&line.product_id)
            .copied()
            .unwrap_or(0.0);
        let new_stock = round_quantity_12(prev_stock - line.normalized_quantity);
        global_stock_state.insert(line.product_id.clone(), new_stock);

        let inv_mv_id = nanoid_21();
        let mv_note = format!("Sale {sale_number} · {site_name_for_notes}");
        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type, quantity,
                previous_stock, new_stock, reference, notes, created_by,
                sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'sale', ?5, ?6, ?7, ?8, ?9, ?10, 'pending', 1, ?11)",
            params![
                inv_mv_id,
                tenant_id,
                line.product_id,
                sale_site_id,
                line.normalized_quantity,
                prev_stock,
                new_stock,
                sale_id,
                mv_note,
                cashier_id,
                now,
            ],
        )?;
        inventory_movement_ids.push(inv_mv_id.clone());

        if let Some((inv_delta_cents, cogs_delta_cents)) =
            apply_inventory_balance_and_valuation_in_tx(
                &tx,
                tenant_id,
                &sale_site_id,
                &line.product_id,
                -line.normalized_quantity,
                &now,
            )?
        {
            tx.execute(
                "UPDATE sale_items SET inventory_cost_cents = ?1, cogs_cost_cents = ?2 WHERE id = ?3",
                params![-inv_delta_cents, -cogs_delta_cents, line.id],
            )?;
            tx.execute(
                "UPDATE inventory_movements
                 SET inventory_value_delta_cents = ?1, cogs_value_delta_cents = ?2
                 WHERE id = ?3 AND tenant_id = ?4",
                params![inv_delta_cents, cogs_delta_cents, inv_mv_id, tenant_id],
            )?;
        }
    }

    // Cash drawer movement (advances cash_sessions.expected_balance in the same tx).
    let cash_note = format!("Sale {sale_number} · {site_name_for_notes}");
    let cash_movement_id = insert_cash_movement_in_tx(
        &tx,
        tenant_id,
        &active_session_id,
        "sale",
        cash_collected_amount,
        Some(&sale_id),
        &cash_note,
        cashier_id,
        &now,
    )?;

    // Enqueue sync_outbox row atomically.
    let sync_data = normalize_js_json(&json!({
        "id": sale_id,
        "saleNumber": sale_number,
        "total": total,
        "siteId": sale_site_id,
        "cashSessionId": active_session_id,
        "paymentStatus": payment_status,
    }));
    let (sync_outbox_id, _) = enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sales",
            entity_id: &sale_id,
            operation: "create",
            data: &sync_data,
            operation_id,
            device_id,
            idempotency_key: idempotency.map(|idem| idem.idempotency_key),
        },
    )?;

    if let Some(idem) = idempotency {
        let lookup = IdempotencyLookup {
            tenant_id,
            device_id: idem.device_id,
            idempotency_key: idem.idempotency_key,
            operation_kind: idem.operation_kind,
        };
        let committed_ref = json!({
            COMMAND_RESULT_REF_KEY: {
                "schemaVersion": 1,
                "kind": "sale_completion",
                "saleId": sale_id,
                "responseShape": "fresh",
                "change": change,
                "loyaltyPointsEarned": 0,
            }
        });
        complete_command_in_tx(
            &tx,
            &lookup,
            &idem.identity,
            idem.reservation_id,
            idem.request_hash,
            &committed_ref,
        )?;
    }

    tx.commit()?;

    let record = match get_sale_record(conn, tenant_id, &sale_id)? {
        GetSaleRecordOutcome::Found(r) => r,
        _ => {
            return Err(CreateSaleError::Db(DbError::Sqlite(
                rusqlite::Error::QueryReturnedNoRows,
            )));
        }
    };

    Ok(CreateSaleOutcome {
        record,
        change,
        sale_site_id,
        cash_session_id: active_session_id,
        cash_collected_amount,
        cash_movement_id,
        payment_effects,
        inventory_movement_ids,
        sync_outbox_id,
        currency_code: sale_currency_code,
    })
}

fn resolve_header_snapshots(
    conn: &Connection,
    tenant_id: &str,
    customer_id: Option<&str>,
    site_id: &str,
    cashier_id: &str,
    receipt_locale: &str,
) -> Result<HeaderSnapshots, CreateSaleError> {
    let (customer_name, customer_tax_id) = if let Some(cid) = customer_id {
        conn.query_row(
            "SELECT name, tax_id FROM customers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![cid, tenant_id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .optional()?
        .unwrap_or((None, None))
    } else {
        (None, None)
    };

    type SiteCompanyRow = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let site_company: Option<SiteCompanyRow> = conn
        .query_row(
            "SELECT s.name, c.name, c.tax_id, c.address, c.phone, c.email, c.logo_url
             FROM sites s
             INNER JOIN companies c ON c.id = s.company_id AND c.tenant_id = ?1
             WHERE s.id = ?2 AND s.tenant_id = ?1
             LIMIT 1",
            params![tenant_id, site_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((
        site_name,
        company_name,
        company_tax_id,
        company_address,
        company_phone,
        company_email,
        company_logo_url,
    )) = site_company
    else {
        return Err(CreateSaleError::SiteRequired);
    };

    let cashier_name: Option<String> = conn
        .query_row(
            "SELECT name FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![cashier_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;

    let tpl: Option<(String, String, String)> = conn
        .query_row(
            "SELECT id, name, layout FROM receipt_templates
             WHERE tenant_id = ?1 AND kind = 'sale' AND is_active = 1
             ORDER BY is_default DESC, name ASC, updated_at DESC
             LIMIT 1",
            params![tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    let (template_id, template_kind, template_name, template_layout_json) = match tpl {
        Some((id, name, layout)) => (Some(id), Some("sale".to_string()), Some(name), Some(layout)),
        None => (None, None, None, None),
    };

    Ok(HeaderSnapshots {
        customer_name,
        customer_tax_id,
        site_name,
        cashier_name,
        company_name,
        company_tax_id,
        company_address,
        company_phone,
        company_email,
        company_logo_url,
        template_id,
        template_kind,
        template_name,
        template_layout_json,
        receipt_locale: receipt_locale.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_line_tax_matches_inclusive_and_exclusive_modes() {
        // 19% VAT inclusive on 11900 -> base 10000, tax 1900, total 11900
        let (base, tax, total, disc) = split_line_tax(11900.0, 1.0, 0.0, 19.0, true);
        assert_eq!((base, tax, total, disc), (10000.0, 1900.0, 11900.0, 0.0));

        // 19% VAT exclusive on 10000 -> base 10000, tax 1900, total 11900
        let (base2, tax2, total2, _) = split_line_tax(10000.0, 1.0, 0.0, 19.0, false);
        assert_eq!((base2, tax2, total2), (10000.0, 1900.0, 11900.0));
    }

    #[test]
    fn allocate_inventory_value_preserves_final_cent() {
        // $10.00 (1000 cents) across 3 units -> 1 unit takes 333 cents, leaving 667;
        // 1 of remaining 2 takes 334 cents (667/2 = 333.5 -> half away from zero = 334),
        // final unit takes 333 cents. Total = 333 + 334 + 333 = 1000 cents exact!
        let c1 = allocate_inventory_value_cents(1000, 3.0, 1.0).unwrap();
        let c2 = allocate_inventory_value_cents(1000 - c1, 2.0, 1.0).unwrap();
        let c3 = allocate_inventory_value_cents(1000 - c1 - c2, 1.0, 1.0).unwrap();
        assert_eq!((c1, c2, c3), (333, 334, 333));
        assert_eq!(c1 + c2 + c3, 1000);
    }

    #[test]
    fn price_override_matches_ts_floating_point_tolerance() {
        // |799.995 - 800.0| = 0.0049999999999954525 -> must still trigger override.
        assert!(is_price_override(799.995, 800.0));
        assert!(!is_price_override(799.996, 800.0));
        assert!(is_price_override(100.005, 100.0));
    }

    #[test]
    fn loss_prevention_and_currency_helpers_match_ts_tables() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE tenants (id TEXT PRIMARY KEY, default_currency_code TEXT);
             CREATE TABLE loss_prevention_settings (tenant_id TEXT PRIMARY KEY, policy TEXT NOT NULL);
             INSERT INTO tenants (id, default_currency_code) VALUES ('t1', 'COP'), ('t2', NULL);
             INSERT INTO loss_prevention_settings (tenant_id, policy) VALUES
                ('t1', '{\"roles\":{\"cashier\":{\"afterHoursSale\":{\"enabled\":true}}}}'),
                ('t2', '{\"roles\":{\"cashier\":{\"afterHoursSale\":{\"enabled\":false}}}}');",
        )
        .unwrap();

        assert_eq!(resolve_tenant_currency_code(&conn, "t1").unwrap(), "COP");
        assert_eq!(resolve_tenant_currency_code(&conn, "t2").unwrap(), "COP");
        assert!(has_any_loss_prevention_rule_enabled(&conn, "t1").unwrap());
        assert!(!has_any_loss_prevention_rule_enabled(&conn, "t2").unwrap());
    }
}
