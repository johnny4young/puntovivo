//! Atomic retail POS `sales.void` engine mirroring
//! `packages/server/src/application/sales/voidSale.ts` and
//! `application/sales/inventory-policy.ts`.
//!
//! Non-admin approvals, loss-prevention, fiscal credit notes, loyalty,
//! store credit, credit receivables, lots, serials, bundles, modifier BOMs,
//! KDS, and external orders fail closed to `FallbackToFastify` BEFORE
//! reserving the idempotency key.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::cash_sessions::{
    assert_cash_session_still_open, get_active_cash_session_id, insert_cash_movement_in_tx,
};
use crate::idempotency::{IdempotencyLookup, TxIdempotencyGuard, complete_command_in_tx};
use crate::modules::is_module_active_for_tenant;
use crate::money::round_money;
use crate::sales_create::has_any_loss_prevention_rule_enabled;
use crate::sales_read::COMMAND_RESULT_REF_KEY;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

const QUANTITY_EPSILON: f64 = 1e-6;

fn round_quantity_12(val: f64) -> f64 {
    let factor = 1e12_f64;
    (val * factor).round() / factor
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct VoidSaleInput {
    pub id: String,
    pub reason: Option<String>,
    pub correction_concept_code: Option<String>,
    pub approval_request_id: Option<String>,
}

/// Full `sales` table row returned by `sales.void`, matching Drizzle's
/// `typeof sales.$inferSelect` in `packages/server/src/db/schema/sales.ts`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoidedSaleRow {
    pub id: String,
    pub tenant_id: String,
    pub sale_number: String,
    pub customer_id: Option<String>,
    pub price_tier: i64,
    pub customer_name_snapshot: Option<String>,
    pub site_name_snapshot: Option<String>,
    pub cashier_name_snapshot: Option<String>,
    pub receipt_identity_snapshot_version: Option<i64>,
    pub company_name_snapshot: Option<String>,
    pub company_tax_id_snapshot: Option<String>,
    pub company_address_snapshot: Option<String>,
    pub company_phone_snapshot: Option<String>,
    pub company_email_snapshot: Option<String>,
    pub customer_tax_id_snapshot: Option<String>,
    pub receipt_presentation_snapshot_version: Option<i64>,
    pub receipt_template_id_snapshot: Option<String>,
    pub receipt_template_kind_snapshot: Option<String>,
    pub receipt_template_name_snapshot: Option<String>,
    pub receipt_template_layout_snapshot: Option<Value>,
    pub receipt_logo_url_snapshot: Option<String>,
    pub receipt_locale_snapshot: Option<String>,
    pub cash_received_snapshot: Option<f64>,
    pub cash_change_snapshot: Option<f64>,
    pub table_id: Option<String>,
    pub subtotal: f64,
    pub tax_amount: f64,
    pub discount_amount: f64,
    pub total: f64,
    pub rounding_adjustment: f64,
    pub currency_code: String,
    pub exchange_rate_at_sale: f64,
    pub settle_currency_code: Option<String>,
    pub tip_amount: f64,
    pub tip_method: Option<String>,
    pub service_charge_amount: f64,
    pub service_charge_rate: Option<f64>,
    pub payment_method: String,
    pub payment_status: String,
    pub return_state: Option<String>,
    pub status: String,
    pub cash_session_id: Option<String>,
    pub notes: Option<String>,
    pub created_by: String,
    pub checkout_started_at: Option<String>,
    pub checkout_completed_at: Option<String>,
    pub suspended_at: Option<String>,
    pub suspended_by: Option<String>,
    pub resumed_by: Option<String>,
    pub resumed_device_id: Option<String>,
    pub suspended_label: Option<String>,
    pub carried_over_at: Option<String>,
    pub carried_over_by: Option<String>,
    pub reprint_count: i64,
    pub last_reprinted_at: Option<String>,
    pub last_reprinted_by: Option<String>,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug)]
pub enum VoidSaleError {
    NotFound,
    AlreadyVoided,
    RefundedForbidden,
    NotCompleted,
    WithoutItems,
    SiteMismatch,
    CashSessionRequired,
    CashSessionInsufficientBalance,
    ReversalProductMissing { product_id: String },
    InventoryValueChanged,
    ConcurrentModification,
    FallbackRequired,
    Db(DbError),
}

impl From<DbError> for VoidSaleError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for VoidSaleError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

#[derive(Debug)]
pub struct VoidSaleOutcome {
    pub sale: Box<VoidedSaleRow>,
    pub sale_site_id: Option<String>,
    pub reversed_cash_session_id: Option<String>,
    pub refund_cash_amount: f64,
    pub cash_movement_id: Option<String>,
    pub inventory_movement_ids: Vec<String>,
    pub audit_log_id: String,
    pub sync_outbox_id: String,
}

pub fn build_voided_sale_notes(existing: Option<&str>, reason: Option<&str>) -> Option<String> {
    let Some(r) = reason.filter(|s| !s.is_empty()) else {
        return existing.map(ToString::to_string);
    };
    match existing {
        Some(prev) if !prev.is_empty() => Some(format!("{prev} | Voided: {r}")),
        _ => Some(format!("Voided: {r}")),
    }
}

pub fn fallback_cash_contribution(
    payment_method: &str,
    payment_status: &str,
    return_state: Option<&str>,
    total: f64,
) -> f64 {
    if payment_method != "cash" {
        return 0.0;
    }
    if payment_status == "pending" || return_state.is_some() || payment_status == "partial" {
        return 0.0;
    }
    total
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

/// Checks BEFORE reserving the idempotency key whether `sales.void` belongs
/// to the retail POS fast path or must fall back transparently to Fastify.
pub fn is_void_fast_path_eligible(
    conn: &Connection,
    tenant_id: &str,
    user_role: &str,
    input: &VoidSaleInput,
) -> Result<bool, DbError> {
    // Non-admin voids require manager_approvals + loss-prevention grants.
    if user_role != "admin"
        || input.approval_request_id.is_some()
        || input.correction_concept_code.is_some()
    {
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
    if is_module_active_for_tenant(conn, tenant_id, "kds")? {
        return Ok(false);
    }
    // Voiding reconciles kitchen orders even after the module was turned off, and another
    // check can hold the last share of a dish, so any kitchen history goes to Fastify.
    let has_kitchen_orders: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM kds_orders WHERE tenant_id = ?1)",
        params![tenant_id],
        |r| r.get(0),
    )?;
    if has_kitchen_orders {
        return Ok(false);
    }

    // Complex sale attachments -> delegate to Fastify.
    let checks: &[(&str, &str)] = &[
        (
            "SELECT 1 FROM sale_payments WHERE tenant_id = ?1 AND sale_id = ?2 AND method IN ('loyalty', 'store_credit', 'credit') LIMIT 1",
            "payments",
        ),
        (
            "SELECT 1 FROM customer_ledger_entries WHERE tenant_id = ?1 AND reference_sale_id = ?2 LIMIT 1",
            "ledger",
        ),
        (
            "SELECT 1 FROM loyalty_movements WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
            "loyalty",
        ),
        (
            "SELECT 1 FROM store_credit_movements WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
            "store_credit",
        ),
        (
            "SELECT 1 FROM fiscal_documents WHERE tenant_id = ?1 AND source_id = ?2 LIMIT 1",
            "fiscal",
        ),
        (
            "SELECT 1 FROM fiscal_emission_intents WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
            "fiscal_intents",
        ),
        (
            "SELECT 1 FROM external_orders WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
            "external",
        ),
        (
            "SELECT 1 FROM sale_item_lots sil INNER JOIN sale_items si ON si.id = sil.sale_item_id WHERE sil.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
            "lots",
        ),
        (
            "SELECT 1 FROM sale_item_serials sis INNER JOIN sale_items si ON si.id = sis.sale_item_id WHERE sis.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
            "serials",
        ),
        (
            "SELECT 1 FROM sale_item_bundle_components sbc INNER JOIN sale_items si ON si.id = sbc.sale_item_id WHERE sbc.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
            "bundles",
        ),
        (
            "SELECT 1 FROM sale_item_modifier_bom_components smb INNER JOIN sale_items si ON si.id = smb.sale_item_id WHERE smb.tenant_id = ?1 AND si.sale_id = ?2 LIMIT 1",
            "bom",
        ),
    ];

    for &(sql, _) in checks {
        let hit: Option<i64> = conn
            .query_row(sql, params![tenant_id, input.id], |r| r.get(0))
            .optional()?;
        if hit.is_some() {
            return Ok(false);
        }
    }

    Ok(true)
}

pub fn read_sale_row(
    conn: &Connection,
    tenant_id: &str,
    sale_id: &str,
) -> Result<Option<VoidedSaleRow>, DbError> {
    conn.query_row(
        "SELECT id, tenant_id, sale_number, customer_id, price_tier,
                customer_name_snapshot, site_name_snapshot, cashier_name_snapshot,
                receipt_identity_snapshot_version, company_name_snapshot,
                company_tax_id_snapshot, company_address_snapshot, company_phone_snapshot,
                company_email_snapshot, customer_tax_id_snapshot,
                receipt_presentation_snapshot_version, receipt_template_id_snapshot,
                receipt_template_kind_snapshot, receipt_template_name_snapshot,
                receipt_template_layout_snapshot, receipt_logo_url_snapshot,
                receipt_locale_snapshot, cash_received_snapshot, cash_change_snapshot,
                table_id, subtotal, tax_amount, discount_amount, total,
                rounding_adjustment, currency_code, exchange_rate_at_sale,
                settle_currency_code, tip_amount, tip_method, service_charge_amount,
                service_charge_rate, payment_method, payment_status, return_state,
                status, cash_session_id, notes, created_by, checkout_started_at,
                checkout_completed_at, suspended_at, suspended_by, resumed_by,
                resumed_device_id, suspended_label, carried_over_at, carried_over_by,
                reprint_count, last_reprinted_at, last_reprinted_by,
                sync_status, sync_version, created_at, updated_at
         FROM sales
         WHERE id = ?1 AND tenant_id = ?2
         LIMIT 1",
        params![sale_id, tenant_id],
        |r| {
            let layout_raw: Option<String> = r.get(19)?;
            let layout_val = layout_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            Ok(VoidedSaleRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                sale_number: r.get(2)?,
                customer_id: r.get(3)?,
                price_tier: r.get(4)?,
                customer_name_snapshot: r.get(5)?,
                site_name_snapshot: r.get(6)?,
                cashier_name_snapshot: r.get(7)?,
                receipt_identity_snapshot_version: r.get(8)?,
                company_name_snapshot: r.get(9)?,
                company_tax_id_snapshot: r.get(10)?,
                company_address_snapshot: r.get(11)?,
                company_phone_snapshot: r.get(12)?,
                company_email_snapshot: r.get(13)?,
                customer_tax_id_snapshot: r.get(14)?,
                receipt_presentation_snapshot_version: r.get(15)?,
                receipt_template_id_snapshot: r.get(16)?,
                receipt_template_kind_snapshot: r.get(17)?,
                receipt_template_name_snapshot: r.get(18)?,
                receipt_template_layout_snapshot: layout_val,
                receipt_logo_url_snapshot: r.get(20)?,
                receipt_locale_snapshot: r.get(21)?,
                cash_received_snapshot: r.get(22)?,
                cash_change_snapshot: r.get(23)?,
                table_id: r.get(24)?,
                subtotal: r.get(25)?,
                tax_amount: r.get(26)?,
                discount_amount: r.get(27)?,
                total: r.get(28)?,
                rounding_adjustment: r.get(29)?,
                currency_code: r.get(30)?,
                exchange_rate_at_sale: r.get(31)?,
                settle_currency_code: r.get(32)?,
                tip_amount: r.get(33)?,
                tip_method: r.get(34)?,
                service_charge_amount: r.get(35)?,
                service_charge_rate: r.get(36)?,
                payment_method: r.get(37)?,
                payment_status: r.get(38)?,
                return_state: r.get(39)?,
                status: r.get(40)?,
                cash_session_id: r.get(41)?,
                notes: r.get(42)?,
                created_by: r.get(43)?,
                checkout_started_at: r.get(44)?,
                checkout_completed_at: r.get(45)?,
                suspended_at: r.get(46)?,
                suspended_by: r.get(47)?,
                resumed_by: r.get(48)?,
                resumed_device_id: r.get(49)?,
                suspended_label: r.get(50)?,
                carried_over_at: r.get(51)?,
                carried_over_by: r.get(52)?,
                reprint_count: r.get(53)?,
                last_reprinted_at: r.get(54)?,
                last_reprinted_by: r.get(55)?,
                sync_status: r.get(56)?,
                sync_version: r.get(57)?,
                created_at: r.get(58)?,
                updated_at: r.get(59)?,
            })
        },
    )
    .optional()
    .map_err(DbError::from)
}

#[allow(clippy::too_many_arguments)]
fn credit_inventory_balance_and_valuation_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    credit_qty: f64,
    frozen_inv_cents: Option<i64>,
    frozen_cogs_cents: Option<i64>,
    now: &str,
) -> Result<Option<(i64, i64)>, VoidSaleError> {
    tx.execute(
        "INSERT OR IGNORE INTO inventory_balances (
            id, tenant_id, site_id, product_id, on_hand, reserved,
            sync_status, sync_version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, 0, 0, 'pending', 0, ?5, ?5)",
        params![nanoid_21(), tenant_id, site_id, product_id, now],
    )?;

    let prev_on_hand: f64 = tx
        .query_row(
            "SELECT on_hand FROM inventory_balances
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
            params![tenant_id, site_id, product_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0.0);
    let next_on_hand = round_quantity_12(prev_on_hand + credit_qty);
    let effective_delta = round_quantity_12(next_on_hand - prev_on_hand);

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
        return Err(VoidSaleError::InventoryValueChanged);
    }

    let before_inv_cents: i64 = match stored_inv_cents {
        Some(c) => c,
        None => (round_money(pre_total_stock * initial_cost) * 100.0).round() as i64,
    };
    let before_cogs_cents: i64 = match stored_cogs_cents {
        Some(c) => c,
        None => (round_money(pre_total_stock * cost) * 100.0).round() as i64,
    };
    let inv_credit_cents = frozen_inv_cents
        .unwrap_or_else(|| (round_money(effective_delta * initial_cost) * 100.0).round() as i64);
    let cogs_credit_cents = frozen_cogs_cents
        .unwrap_or_else(|| (round_money(effective_delta * cost) * 100.0).round() as i64);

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
        return Err(VoidSaleError::InventoryValueChanged);
    }

    let new_inv_cents = before_inv_cents + inv_credit_cents;
    let new_cogs_cents = before_cogs_cents + cogs_credit_cents;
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
            new_inv_cents,
            new_cogs_cents,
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
        return Err(VoidSaleError::InventoryValueChanged);
    }
    Ok(Some((inv_credit_cents, cogs_credit_cents)))
}

#[allow(clippy::too_many_arguments)]
pub fn void_retail_sale_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    actor_role: &str,
    device_id: Option<&str>,
    operation_id: Option<&str>,
    idempotency: Option<&TxIdempotencyGuard<'_>>,
    input: &VoidSaleInput,
) -> Result<VoidSaleOutcome, VoidSaleError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    if !is_void_fast_path_eligible(&tx, tenant_id, actor_role, input)? {
        return Err(VoidSaleError::FallbackRequired);
    }

    let existing = read_sale_row(&tx, tenant_id, &input.id)?.ok_or(VoidSaleError::NotFound)?;

    if existing.status == "voided" {
        return Err(VoidSaleError::AlreadyVoided);
    }
    if existing.return_state.is_some() {
        return Err(VoidSaleError::RefundedForbidden);
    }
    if existing.status != "completed" {
        return Err(VoidSaleError::NotCompleted);
    }

    type SaleItemLine = (String, String, f64, f64, bool, Option<i64>, Option<i64>);
    let mut item_stmt = tx.prepare(
        "SELECT id, product_id, quantity, unit_equivalence,
                tracks_stock_snapshot, inventory_cost_cents, cogs_cost_cents
         FROM sale_items
         WHERE sale_id = ?1",
    )?;
    let sale_items: Vec<SaleItemLine> = item_stmt
        .query_map(params![input.id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get::<_, Option<i64>>(4)?.unwrap_or(1) != 0,
                r.get(5)?,
                r.get(6)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(item_stmt);

    if sale_items.is_empty() {
        return Err(VoidSaleError::WithoutItems);
    }

    // Load current global stock totals under the writer lock.
    let mut product_stock_state: HashMap<String, f64> = HashMap::new();
    for (_, product_id, _, _, tracks_stock, _, _) in &sale_items {
        if !tracks_stock || product_stock_state.contains_key(product_id) {
            continue;
        }
        let exists_prod: Option<String> = tx
            .query_row(
                "SELECT id FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![product_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists_prod.is_none() {
            return Err(VoidSaleError::ReversalProductMissing {
                product_id: product_id.clone(),
            });
        }
        let total: f64 = tx
            .query_row(
                "SELECT COALESCE(total, 0) FROM product_stock_totals
                 WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
                params![tenant_id, product_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0.0);
        product_stock_state.insert(product_id.clone(), total);
    }

    // Resolve original cash session + persisted cash contribution under the writer lock.
    let original_session: Option<(String, String, String)> =
        if let Some(ref csid) = existing.cash_session_id {
            tx.query_row(
                "SELECT id, status, site_id FROM cash_sessions
                 WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![csid, tenant_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        } else {
            None
        };

    let movement_cash: Option<f64> = tx
        .query_row(
            "SELECT SUM(amount) FROM cash_movements
             WHERE tenant_id = ?1 AND reference_id = ?2 AND type = 'sale'",
            params![tenant_id, input.id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let refund_cash_amount = round_money(match movement_cash {
        Some(v) => v,
        None => fallback_cash_contribution(
            &existing.payment_method,
            &existing.payment_status,
            existing.return_state.as_deref(),
            existing.total,
        ),
    });

    let original_sale_site_id = original_session.as_ref().map(|(_, _, sid)| sid.clone());
    let original_is_open = original_session
        .as_ref()
        .is_some_and(|(_, st, _)| st == "open");

    if refund_cash_amount > 0.0
        && !original_is_open
        && let Some(ref orig_site) = original_sale_site_id
        && orig_site != site_id
    {
        return Err(VoidSaleError::SiteMismatch);
    }

    let refund_cash_session_id: Option<String> = if refund_cash_amount <= 0.0 {
        None
    } else if original_is_open {
        original_session.as_ref().map(|(id, _, _)| id.clone())
    } else {
        get_active_cash_session_id(&tx, tenant_id, site_id, actor_id)?
    };

    let next_sync_version = existing.sync_version.unwrap_or(0) + 1;
    let next_notes = build_voided_sale_notes(existing.notes.as_deref(), input.reason.as_deref());

    if refund_cash_amount > 0.0 {
        let Some(ref target_session_id) = refund_cash_session_id else {
            return Err(VoidSaleError::CashSessionRequired);
        };
        if !assert_cash_session_still_open(&tx, tenant_id, target_session_id)? {
            return Err(VoidSaleError::CashSessionRequired);
        }
        let expected_balance: Option<f64> = tx
            .query_row(
                "SELECT expected_balance FROM cash_sessions
                 WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![target_session_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(bal) = expected_balance
            && round_money(bal - refund_cash_amount) < 0.0
        {
            return Err(VoidSaleError::CashSessionInsufficientBalance);
        }
    }

    let voided_rows = tx.execute(
        "UPDATE sales
         SET status = 'voided',
             notes = ?1,
             updated_at = ?2,
             sync_status = 'pending',
             sync_version = ?3
         WHERE id = ?4
           AND tenant_id = ?5
           AND status = 'completed'
           AND return_state IS NULL
           AND sync_version IS ?6
           AND updated_at = ?7",
        params![
            next_notes,
            now,
            next_sync_version,
            input.id,
            tenant_id,
            existing.sync_version,
            existing.updated_at,
        ],
    )?;
    if voided_rows != 1 {
        return Err(VoidSaleError::ConcurrentModification);
    }

    // Reverse stock + restore WAC valuation for every stock-tracked line.
    let mut inventory_movement_ids = Vec::new();
    let rev_note = format!("Voided sale {}", existing.sale_number);
    for (_, product_id, qty, eq, tracks_stock, inv_cost_cents, cogs_cost_cents) in &sale_items {
        if !tracks_stock {
            continue;
        }
        let normalized_qty = round_quantity_12(*qty * *eq);
        let prev_stock = *product_stock_state.get(product_id).ok_or_else(|| {
            VoidSaleError::ReversalProductMissing {
                product_id: product_id.clone(),
            }
        })?;
        let new_stock = round_quantity_12(prev_stock + normalized_qty);
        product_stock_state.insert(product_id.clone(), new_stock);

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
                product_id,
                original_sale_site_id,
                normalized_qty,
                prev_stock,
                new_stock,
                input.id,
                rev_note,
                actor_id,
                now,
            ],
        )?;
        inventory_movement_ids.push(mv_id.clone());

        if let Some(ref orig_site) = original_sale_site_id
            && let Some((inv_cents, cogs_cents)) = credit_inventory_balance_and_valuation_in_tx(
                &tx,
                tenant_id,
                orig_site,
                product_id,
                normalized_qty,
                *inv_cost_cents,
                *cogs_cost_cents,
                &now,
            )?
        {
            tx.execute(
                "UPDATE inventory_movements
                 SET inventory_value_delta_cents = ?1, cogs_value_delta_cents = ?2
                 WHERE id = ?3 AND tenant_id = ?4",
                params![inv_cents, cogs_cents, mv_id, tenant_id],
            )?;
        }
    }

    let sync_data = json!({
        "id": input.id,
        "status": "voided",
        "reason": input.reason,
    });
    let (sync_outbox_id, _) = enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sales",
            entity_id: &input.id,
            operation: "update",
            data: &sync_data,
            operation_id,
            device_id,
            idempotency_key: idempotency.map(|idem| idem.idempotency_key),
        },
    )?;

    let cash_movement_id = if let Some(ref target_session_id) = refund_cash_session_id
        && refund_cash_amount > 0.0
    {
        insert_cash_movement_in_tx(
            &tx,
            tenant_id,
            target_session_id,
            "refund",
            refund_cash_amount,
            Some(&input.id),
            &rev_note,
            actor_id,
            &now,
        )?
    } else {
        None
    };

    let audit_before = json!({
        "status": existing.status,
        "paymentStatus": existing.payment_status,
        "total": existing.total,
        "saleNumber": existing.sale_number,
    });
    let audit_after = json!({ "status": "voided" });
    let mut meta_map = serde_json::Map::new();
    if let Some(ref reason) = input.reason
        && !reason.is_empty()
    {
        meta_map.insert("reason".to_string(), json!(reason));
    }
    meta_map.insert("lossPreventionCashSessionId".to_string(), Value::Null);
    if let Some(ref rev_session) = refund_cash_session_id {
        meta_map.insert("reversedCashSessionId".to_string(), json!(rev_session));
    }
    let audit_meta = Value::Object(meta_map);

    let audit_log_id = write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "sale.void",
            resource_type: "sale",
            resource_id: &input.id,
            before: Some(&audit_before),
            after: Some(&audit_after),
            metadata: Some(&audit_meta),
            operation_id,
            id: None,
            created_at: Some(&now),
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
                "kind": "sale_resource",
                "saleId": existing.id,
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

    let updated = read_sale_row(conn, tenant_id, &input.id)?.ok_or(VoidSaleError::NotFound)?;

    Ok(VoidSaleOutcome {
        sale: Box::new(updated),
        sale_site_id: original_sale_site_id,
        reversed_cash_session_id: refund_cash_session_id,
        refund_cash_amount,
        cash_movement_id,
        inventory_movement_ids,
        audit_log_id,
        sync_outbox_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_voided_notes_matching_ts_separator() {
        assert_eq!(build_voided_sale_notes(None, None), None);
        assert_eq!(
            build_voided_sale_notes(Some("Existing"), None),
            Some("Existing".to_string())
        );
        assert_eq!(
            build_voided_sale_notes(None, Some("Mistake")),
            Some("Voided: Mistake".to_string())
        );
        assert_eq!(
            build_voided_sale_notes(Some("Existing"), Some("Mistake")),
            Some("Existing | Voided: Mistake".to_string())
        );
    }

    #[test]
    fn fallback_cash_contribution_matches_ts_policy() {
        assert_eq!(
            fallback_cash_contribution("cash", "paid", None, 45_000.0),
            45_000.0
        );
        assert_eq!(
            fallback_cash_contribution("card", "paid", None, 45_000.0),
            0.0
        );
        assert_eq!(
            fallback_cash_contribution("cash", "pending", None, 45_000.0),
            0.0
        );
        assert_eq!(
            fallback_cash_contribution("cash", "partial", None, 45_000.0),
            0.0
        );
        assert_eq!(
            fallback_cash_contribution("cash", "paid", Some("partial"), 45_000.0),
            0.0
        );
    }
}
