//! Restaurant check splitting, shared-dish fractional splitting, check regrouping,
//! and suspended draft splitting.
//!
//! Mirrors:
//! - `packages/server/src/application/sales/draft-split.ts`
//! - `packages/server/src/trpc/routers/sales/splitDraft.ts`
//! - `packages/server/src/application/restaurant/split-equal.ts`
//! - `packages/server/src/application/restaurant/regroup-checks.ts`

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, SecondsFormat};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::idempotency::{IdempotencyLookup, TxIdempotencyGuard, complete_command_in_tx};
use crate::kds::{
    KdsError, adopt_legacy_kitchen_sale_in_tx, reconcile_kitchen_sale_relocation_in_tx,
    reconcile_kitchen_sale_void_in_tx,
};
use crate::locale::resolve_tenant_locale;
use crate::modules::is_module_active_for_tenant;
use crate::money::{payable_decimals, round_money};
use crate::restaurant_services::{
    RESTAURANT_MAX_OPEN_CHECKS, RESTAURANT_MAX_OPEN_LINES, RESTAURANT_MAX_OPEN_MODIFIERS,
};
use crate::sales_drafts::{SalesDraftError, ensure_restaurant_check_for_suspended_sale_in_tx};
use crate::sales_read::create_sale_split_command_result_ref;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

pub const RESTAURANT_REGROUP_MAX_ACCOUNTS: i64 = 100;
const JS_MAX_SAFE_INTEGER: i64 = (1_i64 << 53) - 1;

#[derive(Debug)]
pub enum RestaurantSplitError {
    BadRequest {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Forbidden {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    NotFound {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Conflict {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Kds(KdsError),
    Db(DbError),
}

impl From<DbError> for RestaurantSplitError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for RestaurantSplitError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

impl From<KdsError> for RestaurantSplitError {
    fn from(value: KdsError) -> Self {
        Self::Kds(value)
    }
}

impl From<SalesDraftError> for RestaurantSplitError {
    fn from(value: SalesDraftError) -> Self {
        match value {
            SalesDraftError::ModuleNotActivated { module_id } => Self::Forbidden {
                error_code: "MODULE_NOT_ACTIVATED",
                message: format!("Module '{module_id}' is not activated for this tenant"),
                details: Some(json!({ "moduleId": module_id })),
            },
            SalesDraftError::RestaurantTableNotFound { message, details } => Self::NotFound {
                error_code: "RESTAURANT_TABLE_NOT_FOUND",
                message,
                details: Some(details),
            },
            SalesDraftError::ReservationTableHeld => Self::Conflict {
                error_code: "RESERVATION_TABLE_HELD",
                message: "Reservation is unavailable or has changed; refresh and review its state"
                    .to_string(),
                details: None,
            },
            SalesDraftError::RestaurantServiceLimitReached { message, details } => Self::Conflict {
                error_code: "RESTAURANT_SERVICE_LIMIT_REACHED",
                message: message.to_string(),
                details: Some(details),
            },
            SalesDraftError::RestaurantServiceStateInvalid { message, details } => Self::Conflict {
                error_code: "RESTAURANT_SERVICE_STATE_INVALID",
                message: message.to_string(),
                details,
            },
            SalesDraftError::RestaurantServiceTableRequired => Self::BadRequest {
                error_code: "RESTAURANT_SERVICE_TABLE_REQUIRED",
                message: "A normalized restaurant check cannot be detached from its physical table"
                    .to_string(),
                details: None,
            },
            SalesDraftError::RestaurantServiceCapacityExceeded {
                guest_count,
                seat_count,
            } => Self::BadRequest {
                error_code: "RESTAURANT_SERVICE_CAPACITY_EXCEEDED",
                message: "The current party does not fit at the target table".to_string(),
                details: Some(json!({ "guestCount": guest_count, "seatCount": seat_count })),
            },
            SalesDraftError::RestaurantServicePartyReassignmentRequired { details } => {
                Self::Conflict {
                    error_code: "RESTAURANT_SERVICE_PARTY_REASSIGNMENT_REQUIRED",
                    message:
                        "A shared restaurant party cannot be split or merged implicitly between tables"
                            .to_string(),
                    details: Some(details),
                }
            }
            SalesDraftError::Kds(e) => Self::Kds(e),
            SalesDraftError::Db(e) => Self::Db(e),
            other => Self::Conflict {
                error_code: "RESTAURANT_SERVICE_STATE_INVALID",
                message: other.to_string(),
                details: None,
            },
        }
    }
}

fn conflict(error_code: &'static str, message: impl Into<String>) -> RestaurantSplitError {
    RestaurantSplitError::Conflict {
        error_code,
        message: message.into(),
        details: None,
    }
}

fn conflict_details(
    error_code: &'static str,
    message: impl Into<String>,
    details: Value,
) -> RestaurantSplitError {
    RestaurantSplitError::Conflict {
        error_code,
        message: message.into(),
        details: Some(details),
    }
}

fn invalid_draft_split(message: impl Into<String>, details: Option<Value>) -> RestaurantSplitError {
    RestaurantSplitError::Conflict {
        error_code: "SALE_SPLIT_INVALID_STATUS",
        message: message.into(),
        details,
    }
}

fn to_cents(value: f64) -> Result<i64, RestaurantSplitError> {
    if !value.is_finite() {
        return Err(invalid_draft_split(
            "A draft amount is outside the exact supported cent range",
            None,
        ));
    }
    let rounded = round_money(value);
    let cents_f = (rounded * 100.0).round();
    if !cents_f.is_finite() || cents_f.abs() > (JS_MAX_SAFE_INTEGER as f64) {
        return Err(invalid_draft_split(
            "A draft amount is outside the exact supported cent range",
            None,
        ));
    }
    Ok(cents_f as i64)
}

fn from_cents(cents: i64) -> f64 {
    round_money((cents as f64) / 100.0)
}

fn round_quantity(value: f64, decimals: u32) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    let factor = 10_f64.powi(decimals as i32);
    let rounded = (value * factor).round() / factor;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn offset_iso_ms(now_iso: &str, offset_ms: i64) -> String {
    if offset_ms == 0 {
        return now_iso.to_string();
    }
    DateTime::parse_from_rfc3339(now_iso)
        .map(|dt| {
            (dt.to_utc() + Duration::milliseconds(offset_ms))
                .to_rfc3339_opts(SecondsFormat::Millis, true)
        })
        .unwrap_or_else(|_| now_iso.to_string())
}

/// Largest-remainder allocation matching `allocateCentsByWeights` in `packages/server/src/lib/money.ts`.
pub fn allocate_cents_by_weights_exact(total_cents: i64, weights: &[f64]) -> Option<Vec<i64>> {
    if total_cents.abs() > JS_MAX_SAFE_INTEGER || weights.iter().any(|w| !w.is_finite() || *w < 0.0)
    {
        return None;
    }
    if weights.is_empty() {
        return Some(Vec::new());
    }
    let sign = if total_cents < 0 { -1_i64 } else { 1_i64 };
    let amount = total_cents.abs();
    let max_weight = weights.iter().copied().fold(0.0_f64, f64::max);
    let normalized: Vec<f64> = weights
        .iter()
        .map(|&w| {
            if max_weight > 0.0 {
                w / max_weight
            } else {
                1.0
            }
        })
        .collect();
    let normalized_total: f64 = normalized.iter().sum();
    if !normalized_total.is_finite() || normalized_total <= 0.0 {
        return None;
    }
    struct Share {
        index: usize,
        cents: i64,
        remainder: f64,
    }
    let mut shares: Vec<Share> = normalized
        .iter()
        .enumerate()
        .map(|(index, &w)| {
            let exact = (amount as f64) * w / normalized_total;
            let cents = exact.floor() as i64;
            Share {
                index,
                cents,
                remainder: exact - (cents as f64),
            }
        })
        .collect();
    let allocated: i64 = shares.iter().map(|s| s.cents).sum();
    let leftover = amount - allocated;
    if leftover < 0 || (leftover as usize) > shares.len() {
        return None;
    }
    let mut order: Vec<usize> = (0..shares.len()).collect();
    order.sort_by(|&a, &b| {
        shares[b]
            .remainder
            .total_cmp(&shares[a].remainder)
            .then_with(|| shares[a].index.cmp(&shares[b].index))
    });
    for &idx in order.iter().take(leftover as usize) {
        shares[idx].cents += 1;
    }
    Some(shares.into_iter().map(|s| sign * s.cents).collect())
}

fn payable_unit_cents(
    tx: &Transaction<'_>,
    tenant_id: &str,
    currency_code: Option<&str>,
) -> Result<i64, DbError> {
    let resolved = match currency_code {
        Some(c) if !c.is_empty() => c.to_string(),
        _ => resolve_tenant_locale(tx, tenant_id)?.currency,
    };
    let dec = payable_decimals(Some(&resolved));
    Ok(10_i64.pow(2_u32.saturating_sub(dec)))
}

fn allocate_money_cents(
    total_cents: i64,
    weights: &[f64],
    unit_cents: i64,
) -> Result<Vec<i64>, RestaurantSplitError> {
    let unit = if unit_cents > 1 && total_cents % unit_cents == 0 {
        unit_cents
    } else {
        1
    };
    let shares = allocate_cents_by_weights_exact(total_cents / unit, weights).ok_or_else(|| {
        invalid_draft_split("Amounts could not be allocated across the checks", None)
    })?;
    Ok(shares.into_iter().map(|s| s * unit).collect())
}

fn allocate_integer_evenly(total: i64, parts: usize) -> Vec<i64> {
    let p = parts as i64;
    let base = total / p;
    let mut remainder = total - base * p;
    let mut out = Vec::with_capacity(parts);
    for _ in 0..parts {
        if remainder > 0 {
            remainder -= 1;
            out.push(base + 1);
        } else if remainder < 0 {
            remainder += 1;
            out.push(base - 1);
        } else {
            out.push(base);
        }
    }
    out
}

fn allocate_quantity_evenly(
    total_qty: f64,
    parts: usize,
) -> Result<Vec<f64>, RestaurantSplitError> {
    let scaled = (total_qty * 1_000_000.0).round() as i64;
    let shares = allocate_integer_evenly(scaled, parts);
    if shares.iter().any(|&v| v <= 0) {
        return Err(RestaurantSplitError::BadRequest {
            error_code: "RESTAURANT_SERVICE_LINES_INVALID",
            message: "Quantity is too small to split into the requested number of shares"
                .to_string(),
            details: None,
        });
    }
    Ok(shares
        .into_iter()
        .map(|v| round_quantity((v as f64) / 1_000_000.0, 6))
        .collect())
}

fn allocate_snapshot_quantity(total_qty: f64, parts: usize) -> Vec<f64> {
    let mut decimals: u32 = 12;
    while decimals > 6 {
        let factor = 10_f64.powi(decimals as i32);
        let scaled = (total_qty * factor).round();
        if scaled.is_finite() && scaled.abs() <= (JS_MAX_SAFE_INTEGER as f64) {
            break;
        }
        decimals -= 1;
    }
    let factor = 10_f64.powi(decimals as i32);
    let scaled = (total_qty * factor).round() as i64;
    allocate_integer_evenly(scaled, parts)
        .into_iter()
        .map(|v| round_quantity((v as f64) / factor, decimals))
        .collect()
}

fn rotate_shares<T: Clone>(shares: &[T], offset: usize) -> Vec<T> {
    let n = shares.len();
    if n <= 1 {
        return shares.to_vec();
    }
    let shift = offset % n;
    if shift == 0 {
        return shares.to_vec();
    }
    (0..n)
        .map(|idx| shares[(idx + n - shift) % n].clone())
        .collect()
}

// ============================================================================
// Shared draft-split primitives
// ============================================================================

#[derive(Debug, Clone)]
struct DraftSaleRow {
    id: String,
    sale_number: String,
    customer_id: Option<String>,
    price_tier: i64,
    table_id: Option<String>,
    subtotal: f64,
    tax_amount: f64,
    discount_amount: f64,
    tip_amount: f64,
    tip_method: Option<String>,
    service_charge_amount: f64,
    service_charge_rate: Option<f64>,
    total: f64,
    currency_code: String,
    exchange_rate_at_sale: f64,
    settle_currency_code: Option<String>,
    payment_method: String,
    status: String,
    cash_session_id: Option<String>,
    suspended_at: Option<String>,
    suspended_label: Option<String>,
    created_by: String,
    sync_version: i64,
}

fn parse_draft_sale_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DraftSaleRow> {
    Ok(DraftSaleRow {
        id: r.get(0)?,
        sale_number: r.get(1)?,
        customer_id: r.get(2)?,
        price_tier: r.get::<_, Option<i64>>(3)?.unwrap_or(1),
        table_id: r.get(4)?,
        subtotal: r.get::<_, Option<f64>>(5)?.unwrap_or(0.0),
        tax_amount: r.get::<_, Option<f64>>(6)?.unwrap_or(0.0),
        discount_amount: r.get::<_, Option<f64>>(7)?.unwrap_or(0.0),
        tip_amount: r.get::<_, Option<f64>>(8)?.unwrap_or(0.0),
        tip_method: r.get(9)?,
        service_charge_amount: r.get::<_, Option<f64>>(10)?.unwrap_or(0.0),
        service_charge_rate: r.get(11)?,
        total: r.get::<_, Option<f64>>(12)?.unwrap_or(0.0),
        currency_code: r
            .get::<_, Option<String>>(13)?
            .unwrap_or_else(|| "COP".to_string()),
        exchange_rate_at_sale: r.get::<_, Option<f64>>(14)?.unwrap_or(1.0),
        settle_currency_code: r.get(15)?,
        payment_method: r
            .get::<_, Option<String>>(16)?
            .unwrap_or_else(|| "cash".to_string()),
        status: r.get(17)?,
        cash_session_id: r.get(18)?,
        suspended_at: r.get(19)?,
        suspended_label: r.get(20)?,
        created_by: r.get(21)?,
        sync_version: r.get::<_, Option<i64>>(22)?.unwrap_or(0),
    })
}

fn read_draft_sale(
    tx: &Transaction<'_>,
    tenant_id: &str,
    sale_id: &str,
) -> Result<Option<DraftSaleRow>, DbError> {
    tx.query_row(
        "SELECT id, sale_number, customer_id, price_tier, table_id,
                subtotal, tax_amount, discount_amount, tip_amount, tip_method,
                service_charge_amount, service_charge_rate, total,
                currency_code, exchange_rate_at_sale, settle_currency_code,
                payment_method, status, cash_session_id, suspended_at,
                suspended_label, created_by, sync_version
         FROM sales
         WHERE id = ?1 AND tenant_id = ?2
         LIMIT 1",
        params![sale_id, tenant_id],
        parse_draft_sale_row,
    )
    .optional()
    .map_err(DbError::from)
}

fn assert_dine_in_active_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
) -> Result<(), RestaurantSplitError> {
    if !is_module_active_for_tenant(tx, tenant_id, "dine-in")? {
        return Err(RestaurantSplitError::Forbidden {
            error_code: "MODULE_NOT_ACTIVATED",
            message: "Module 'dine-in' is not activated for this tenant".to_string(),
            details: Some(json!({ "moduleId": "dine-in" })),
        });
    }
    Ok(())
}

fn assert_sales_not_externally_bound_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    sale_ids: &[&str],
) -> Result<(), RestaurantSplitError> {
    if sale_ids.is_empty() {
        return Ok(());
    }
    let ph = (0..sale_ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(sale_ids.len() + 1);
    vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
    for sid in sale_ids {
        vals.push(rusqlite::types::Value::Text((*sid).to_string()));
    }
    let found: Option<String> = tx
        .query_row(
            &format!(
                "SELECT id FROM external_orders
                 WHERE tenant_id = ?1 AND sale_id IN ({ph})
                 LIMIT 1"
            ),
            rusqlite::params_from_iter(vals),
            |r| r.get(0),
        )
        .optional()?;
    if found.is_some() {
        return Err(conflict(
            "EXTERNAL_ORDER_STATE_INVALID",
            "External order changed or conflicts with recorded evidence",
        ));
    }
    Ok(())
}

fn assert_draft_header_matches_lines(
    sale: &DraftSaleRow,
    line_count: usize,
    line_gross: f64,
) -> Result<(), RestaurantSplitError> {
    let expected_total = round_money(
        sale.subtotal + sale.tax_amount - sale.discount_amount
            + sale.tip_amount
            + sale.service_charge_amount,
    );
    let stored_gross = round_money(sale.subtotal + sale.tax_amount);
    if line_count == 0
        || !expected_total.is_finite()
        || expected_total != round_money(sale.total)
        || round_money(line_gross) != stored_gross
    {
        return Err(invalid_draft_split(
            "The suspended draft header is inconsistent with its frozen amounts",
            Some(json!({
                "saleId": sale.id,
                "lineCount": line_count,
                "expectedTotal": expected_total,
                "storedTotal": sale.total,
                "lineGross": line_gross,
                "storedGross": stored_gross,
            })),
        ));
    }
    Ok(())
}

fn assert_draft_tender_divisible(sale: &DraftSaleRow) -> Result<(), RestaurantSplitError> {
    if matches!(sale.payment_method.as_str(), "loyalty" | "store_credit") {
        return Err(invalid_draft_split(
            "Customer-value tenders cannot be split on a draft sale",
            Some(json!({ "paymentMethod": sale.payment_method })),
        ));
    }
    Ok(())
}

fn read_cash_session_sites_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    session_ids: &[String],
) -> Result<HashMap<String, String>, DbError> {
    let mut out = HashMap::new();
    if session_ids.is_empty() {
        return Ok(out);
    }
    let ph = (0..session_ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(session_ids.len() + 1);
    vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
    for sid in session_ids {
        vals.push(rusqlite::types::Value::Text(sid.clone()));
    }
    let mut stmt = tx.prepare(&format!(
        "SELECT id, site_id FROM cash_sessions
         WHERE tenant_id = ?1 AND id IN ({ph})"
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(vals), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (id, site_id) = row?;
        out.insert(id, site_id);
    }
    Ok(out)
}

fn assert_draft_session_at_table_site(
    session_site_id: Option<&str>,
    table_site_id: Option<&str>,
) -> Result<(), RestaurantSplitError> {
    if let (Some(ss), Some(ts)) = (session_site_id, table_site_id)
        && ss != ts
    {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Draft cash session and restaurant table belong to different sites",
        ));
    }
    Ok(())
}

fn assert_no_unnormalized_drafts_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    table_id: &str,
) -> Result<(), RestaurantSplitError> {
    let unnormalized: Option<String> = tx
        .query_row(
            "SELECT s.id
             FROM sales s
             LEFT JOIN restaurant_checks rc
               ON rc.sale_id = s.id AND rc.tenant_id = ?1
             WHERE s.tenant_id = ?1 AND s.table_id = ?2
               AND s.status = 'draft' AND rc.id IS NULL
             LIMIT 1",
            params![tenant_id, table_id],
            |r| r.get(0),
        )
        .optional()?;
    if unnormalized.is_some() {
        return Err(conflict_details(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "A table draft is not represented by the restaurant service graph",
            json!({ "tableId": table_id }),
        ));
    }
    Ok(())
}

fn require_active_sale_sequential_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
) -> Result<String, RestaurantSplitError> {
    let seq_id: Option<String> = tx
        .query_row(
            "SELECT seq.id
             FROM sequentials seq
             INNER JOIN sites s ON s.id = seq.site_id
             WHERE seq.tenant_id = ?1
               AND seq.document_type = 'sale'
               AND seq.site_id = ?2
               AND s.tenant_id = ?1
               AND s.is_active = 1
             ORDER BY seq.id ASC
             LIMIT 1",
            params![tenant_id, site_id],
            |r| r.get(0),
        )
        .optional()?;
    seq_id.ok_or_else(|| RestaurantSplitError::BadRequest {
        error_code: "SALE_SEQUENTIAL_MISSING",
        message: "No active sale sequential is configured for the draft source site".to_string(),
        details: None,
    })
}

fn allocate_next_sequential_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    sequential_id: &str,
    updated_at: &str,
) -> Result<String, RestaurantSplitError> {
    let current: Option<(String, i64)> = tx
        .query_row(
            "SELECT prefix, current_value
             FROM sequentials
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![sequential_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((prefix, current_value)) = current else {
        return Err(conflict_details(
            "DOCUMENT_SEQUENTIAL_CHANGED",
            "The selected document sequential is no longer available",
            json!({ "sequentialId": sequential_id }),
        ));
    };
    let next_value = current_value + 1;
    let changed = tx.execute(
        "UPDATE sequentials
         SET current_value = ?1, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND current_value = ?5",
        params![
            next_value,
            updated_at,
            sequential_id,
            tenant_id,
            current_value
        ],
    )?;
    if changed != 1 {
        return Err(conflict_details(
            "DOCUMENT_SEQUENTIAL_CHANGED",
            "The document sequential changed while its number was being allocated",
            json!({ "sequentialId": sequential_id, "expectedValue": current_value }),
        ));
    }
    Ok(format!("{prefix}{next_value:06}"))
}

#[allow(clippy::too_many_arguments)]
fn insert_suspended_child_draft_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    source: &DraftSaleRow,
    sequential_id: &str,
    table_id: Option<&str>,
    label: Option<&str>,
    actor_id: &str,
    now: &str,
    explicit_id: Option<&str>,
) -> Result<DraftSaleRow, RestaurantSplitError> {
    let sale_number = allocate_next_sequential_in_tx(tx, tenant_id, sequential_id, now)?;
    let id = explicit_id
        .map(ToString::to_string)
        .unwrap_or_else(nanoid_21);
    tx.execute(
        "INSERT INTO sales (
            id, tenant_id, sale_number, customer_id, price_tier, table_id,
            subtotal, tax_amount, discount_amount, total,
            currency_code, exchange_rate_at_sale, settle_currency_code,
            payment_method, payment_status, status, cash_session_id,
            notes, suspended_at, suspended_by, suspended_label,
            created_by, sync_status, sync_version, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            0, 0, 0, 0,
            ?7, ?8, ?9,
            ?10, 'pending', 'draft', ?11,
            NULL, ?12, ?13, ?14,
            ?15, 'pending', 1, ?12, ?12
         )",
        params![
            id,
            tenant_id,
            sale_number,
            source.customer_id,
            source.price_tier,
            table_id,
            source.currency_code,
            source.exchange_rate_at_sale,
            source.settle_currency_code,
            source.payment_method,
            source.cash_session_id,
            now,
            actor_id,
            label,
            source.created_by,
        ],
    )?;
    read_draft_sale(tx, tenant_id, &id)?.ok_or_else(|| {
        conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Child draft disappeared",
        )
    })
}

fn rebuild_provisional_draft_payment_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    sale_id: &str,
    method: &str,
    amount: Option<f64>,
    now: &str,
) -> Result<(), DbError> {
    tx.execute(
        "DELETE FROM sale_payments WHERE tenant_id = ?1 AND sale_id = ?2",
        params![tenant_id, sale_id],
    )?;
    let Some(amt) = amount else {
        return Ok(());
    };
    let confirmation_status: Option<&str> = if method == "transfer" {
        Some("pending")
    } else {
        None
    };
    tx.execute(
        "INSERT INTO sale_payments (
            id, tenant_id, sale_id, method, amount, reference, loyalty_points,
            confirmation_status, confirmation_source, confirmed_by, confirmed_at,
            sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, ?6, NULL, NULL, NULL, 'pending', 1, ?7)",
        params![
            nanoid_21(),
            tenant_id,
            sale_id,
            method,
            amt,
            confirmation_status,
            now,
        ],
    )?;
    Ok(())
}

#[derive(Debug, Clone)]
struct RoundRow {
    id: String,
    tenant_id: String,
    check_id: String,
    sequence: i64,
    label: Option<String>,
    status: String,
    submitted_by: String,
    submitted_at: String,
}

#[derive(Debug, Clone)]
struct CourseRow {
    id: String,
    tenant_id: String,
    check_id: String,
    course_key: String,
    name: String,
    position: i64,
}

fn clone_restaurant_round_in_tx(
    tx: &Transaction<'_>,
    source: &RoundRow,
    target_check_id: &str,
    now: &str,
    sequence: i64,
) -> Result<RoundRow, DbError> {
    let id = nanoid_21();
    tx.execute(
        "INSERT INTO restaurant_rounds (
            id, tenant_id, check_id, sequence, label, status,
            submitted_by, submitted_at, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            id,
            source.tenant_id,
            target_check_id,
            sequence,
            source.label,
            source.status,
            source.submitted_by,
            source.submitted_at,
            now,
        ],
    )?;
    Ok(RoundRow {
        id,
        tenant_id: source.tenant_id.clone(),
        check_id: target_check_id.to_string(),
        sequence,
        label: source.label.clone(),
        status: source.status.clone(),
        submitted_by: source.submitted_by.clone(),
        submitted_at: source.submitted_at.clone(),
    })
}

fn clone_restaurant_course_in_tx(
    tx: &Transaction<'_>,
    source: &CourseRow,
    target_check_id: &str,
    now: &str,
    position: i64,
) -> Result<CourseRow, DbError> {
    let id = nanoid_21();
    tx.execute(
        "INSERT INTO restaurant_courses (
            id, tenant_id, check_id, course_key, name, position, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            id,
            source.tenant_id,
            target_check_id,
            source.course_key,
            source.name,
            position,
            now,
        ],
    )?;
    Ok(CourseRow {
        id,
        tenant_id: source.tenant_id.clone(),
        check_id: target_check_id.to_string(),
        course_key: source.course_key.clone(),
        name: source.name.clone(),
        position,
    })
}

fn close_restaurant_check_cancelled_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    sale_id: &str,
    now: &str,
) -> Result<(), RestaurantSplitError> {
    let check: Option<(String, String, String, i64)> = tx
        .query_row(
            "SELECT id, service_id, status, version
             FROM restaurant_checks
             WHERE tenant_id = ?1 AND sale_id = ?2
             LIMIT 1",
            params![tenant_id, sale_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((check_id, service_id, check_status, check_version)) = check else {
        return Ok(());
    };
    if check_status != "open" {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant check is already closed while its sale remains a draft",
        ));
    }
    let service: Option<(String, String, String, i64)> = tx
        .query_row(
            "SELECT status, site_id, table_id, version
             FROM restaurant_services
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![service_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((svc_status, svc_site, svc_table, svc_version)) = service else {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant check has no open service at its sale site",
        ));
    };
    if svc_status != "open" || svc_site != site_id {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant check has no open service at its sale site",
        ));
    }
    let sale: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT status, table_id FROM sales
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![sale_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((sale_status, sale_table)) = sale else {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant check does not match the terminal sale and table state",
        ));
    };
    if sale_status != "cancelled" || sale_table.as_deref() != Some(svc_table.as_str()) {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant check does not match the terminal sale and table state",
        ));
    }
    let changed = tx.execute(
        "UPDATE restaurant_checks
         SET status = 'cancelled', closed_by = ?1, closed_at = ?2,
             version = ?3, updated_at = ?2
         WHERE id = ?4 AND tenant_id = ?5 AND status = 'open' AND version = ?6",
        params![
            actor_id,
            now,
            check_version + 1,
            check_id,
            tenant_id,
            check_version,
        ],
    )?;
    if changed != 1 {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant check changed during its sale transition",
        ));
    }
    let other_open: Option<String> = tx
        .query_row(
            "SELECT id FROM restaurant_checks
             WHERE tenant_id = ?1 AND service_id = ?2 AND status = 'open' AND id != ?3
             LIMIT 1",
            params![tenant_id, service_id, check_id],
            |r| r.get(0),
        )
        .optional()?;
    if other_open.is_none() {
        let closed = tx.execute(
            "UPDATE restaurant_services
             SET status = 'closed', closed_by = ?1, closed_at = ?2,
                 version = ?3, updated_at = ?2
             WHERE id = ?4 AND tenant_id = ?5 AND status = 'open' AND version = ?6",
            params![
                actor_id,
                now,
                svc_version + 1,
                service_id,
                tenant_id,
                svc_version,
            ],
        )?;
        if closed != 1 {
            return Err(conflict(
                "RESTAURANT_SERVICE_STATE_INVALID",
                "Restaurant service changed while it was being closed",
            ));
        }
    }
    Ok(())
}

// ============================================================================
// sales.splitDraft
// ============================================================================

#[derive(Debug, Clone)]
pub struct SplitDraftArgs<'a> {
    pub tenant_id: &'a str,
    pub actor_id: &'a str,
    pub source_sale_id: &'a str,
    pub sale_item_ids: &'a [String],
    pub table_id: Option<&'a str>,
    pub label: Option<&'a str>,
    pub operation_id: &'a str,
}

#[derive(Debug, Clone)]
pub struct SplitDraftOutcome {
    pub source_sale_id: String,
    pub new_sale_id: String,
}

fn read_draft_line_totals_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    sale_id: &str,
) -> Result<(f64, f64, f64), DbError> {
    let (subtotal, tax_amount, gross): (f64, f64, f64) = tx.query_row(
        "SELECT
            round(COALESCE(SUM(si.total - si.tax_amount), 0), 2),
            round(COALESCE(SUM(si.tax_amount), 0), 2),
            round(COALESCE(SUM(si.total), 0), 2)
         FROM sale_items si
         INNER JOIN sales s ON s.id = si.sale_id AND s.tenant_id = ?1
         WHERE si.sale_id = ?2",
        params![tenant_id, sale_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok((
        round_money(subtotal),
        round_money(tax_amount),
        round_money(gross),
    ))
}

#[allow(clippy::too_many_arguments)]
fn split_restaurant_check_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    source_sale_id: &str,
    new_sale_id: &str,
    moved_sale_item_ids: &[String],
    target_table_id: Option<&str>,
    label: Option<&str>,
    now: &str,
) -> Result<(Option<String>, Option<String>), RestaurantSplitError> {
    if moved_sale_item_ids.is_empty() {
        return Err(RestaurantSplitError::BadRequest {
            error_code: "RESTAURANT_SERVICE_LINES_INVALID",
            message: "A restaurant check split must move at least one line".to_string(),
            details: None,
        });
    }
    let source_check: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT id, service_id, version
             FROM restaurant_checks
             WHERE tenant_id = ?1 AND sale_id = ?2 AND status = 'open'
             LIMIT 1",
            params![tenant_id, source_sale_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((source_check_id, service_id, source_check_version)) = source_check else {
        return Ok((
            target_table_id.map(ToString::to_string),
            label.map(ToString::to_string),
        ));
    };

    assert_dine_in_active_in_tx(tx, tenant_id)?;
    let source_service: Option<(String, String, String)> = tx
        .query_row(
            "SELECT status, site_id, table_id
             FROM restaurant_services
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![service_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((svc_status, svc_site, svc_table_id)) = source_service else {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant check has no open service at its sale site",
        ));
    };
    if svc_status != "open" || svc_site != site_id {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant check has no open service at its sale site",
        ));
    }

    let source_sale: Option<(String, Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT status, suspended_at, table_id
             FROM sales WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![source_sale_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((s_status, s_susp, s_tbl)) = source_sale else {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant check does not match its suspended source sale and table",
        ));
    };
    if s_status != "draft" || s_susp.is_none() || s_tbl.as_deref() != Some(svc_table_id.as_str()) {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant check does not match its suspended source sale and table",
        ));
    }

    let effective_table_id = target_table_id.unwrap_or(&svc_table_id);
    let target_table_name: Option<String> = tx
        .query_row(
            "SELECT name FROM restaurant_tables
             WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3 AND is_active = 1
             LIMIT 1",
            params![effective_table_id, tenant_id, site_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(target_table_name) = target_table_name else {
        return Err(RestaurantSplitError::NotFound {
            error_code: "RESTAURANT_TABLE_NOT_FOUND",
            message: "Restaurant table was not found at the active site".to_string(),
            details: Some(json!({ "tableId": effective_table_id, "siteId": site_id })),
        });
    };
    if svc_table_id != effective_table_id {
        return Err(conflict_details(
            "RESTAURANT_SERVICE_PARTY_REASSIGNMENT_REQUIRED",
            "A split check must remain in its current table service",
            json!({
                "sourceTableId": svc_table_id,
                "targetTableId": effective_table_id,
            }),
        ));
    }

    let open_checks: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_checks
         WHERE tenant_id = ?1 AND service_id = ?2 AND status = 'open'",
        params![tenant_id, service_id],
        |r| r.get(0),
    )?;
    if open_checks >= RESTAURANT_MAX_OPEN_CHECKS {
        return Err(conflict_details(
            "RESTAURANT_SERVICE_LIMIT_REACHED",
            "The restaurant service reached the maximum number of open checks",
            json!({ "maximumOpenChecks": RESTAURANT_MAX_OPEN_CHECKS }),
        ));
    }

    struct MovedLine {
        id: String,
        sale_item_id: String,
        round_id: Option<String>,
        course_id: Option<String>,
        diner_id: Option<String>,
    }
    let ph = (0..moved_sale_item_ids.len())
        .map(|i| format!("?{}", i + 3))
        .collect::<Vec<_>>()
        .join(", ");
    let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(moved_sale_item_ids.len() + 2);
    vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
    vals.push(rusqlite::types::Value::Text(source_check_id.clone()));
    for id in moved_sale_item_ids {
        vals.push(rusqlite::types::Value::Text(id.clone()));
    }
    let moved_lines: Vec<MovedLine> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT id, sale_item_id, round_id, course_id, diner_id
             FROM restaurant_check_lines
             WHERE tenant_id = ?1 AND check_id = ?2 AND sale_item_id IN ({ph})"
        ))?;
        stmt.query_map(rusqlite::params_from_iter(vals), |r| {
            Ok(MovedLine {
                id: r.get(0)?,
                sale_item_id: r.get(1)?,
                round_id: r.get(2)?,
                course_id: r.get(3)?,
                diner_id: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    let requested_set: HashSet<&str> = moved_sale_item_ids.iter().map(String::as_str).collect();
    if moved_lines.len() != requested_set.len()
        || moved_lines
            .iter()
            .any(|l| !requested_set.contains(l.sale_item_id.as_str()))
    {
        return Err(conflict(
            "RESTAURANT_SERVICE_LINES_INVALID",
            "Restaurant check metadata does not cover every line selected for the split",
        ));
    }
    let source_line_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_check_lines
         WHERE tenant_id = ?1 AND check_id = ?2",
        params![tenant_id, source_check_id],
        |r| r.get(0),
    )?;
    if (moved_lines.len() as i64) >= source_line_count {
        return Err(RestaurantSplitError::BadRequest {
            error_code: "RESTAURANT_SERVICE_LINES_INVALID",
            message: "A restaurant split must leave at least one line on the source check"
                .to_string(),
            details: None,
        });
    }

    let new_check_id = nanoid_21();
    let effective_label = label.unwrap_or(&target_table_name).to_string();
    tx.execute(
        "INSERT INTO restaurant_checks (
            id, tenant_id, service_id, sale_id, label, status,
            opened_by, opened_at, version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6, ?7, 1, ?7, ?7)",
        params![
            new_check_id,
            tenant_id,
            service_id,
            new_sale_id,
            effective_label,
            actor_id,
            now,
        ],
    )?;

    let mut course_id_map: HashMap<String, String> = HashMap::new();
    let source_course_ids: Vec<String> = moved_lines
        .iter()
        .filter_map(|l| l.course_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if !source_course_ids.is_empty() {
        let ph_c = (0..source_course_ids.len())
            .map(|i| format!("?{}", i + 3))
            .collect::<Vec<_>>()
            .join(", ");
        let mut c_vals: Vec<rusqlite::types::Value> =
            Vec::with_capacity(source_course_ids.len() + 2);
        c_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        c_vals.push(rusqlite::types::Value::Text(source_check_id.clone()));
        for id in &source_course_ids {
            c_vals.push(rusqlite::types::Value::Text(id.clone()));
        }
        let courses: Vec<CourseRow> = {
            let mut stmt = tx.prepare(&format!(
                "SELECT id, tenant_id, check_id, course_key, name, position
                 FROM restaurant_courses
                 WHERE tenant_id = ?1 AND check_id = ?2 AND id IN ({ph_c})"
            ))?;
            stmt.query_map(rusqlite::params_from_iter(c_vals), |r| {
                Ok(CourseRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    check_id: r.get(2)?,
                    course_key: r.get(3)?,
                    name: r.get(4)?,
                    position: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        if courses.len() != source_course_ids.len() {
            return Err(conflict(
                "RESTAURANT_SERVICE_STATE_INVALID",
                "Restaurant course metadata is incomplete during the split",
            ));
        }
        for course in &courses {
            let cloned =
                clone_restaurant_course_in_tx(tx, course, &new_check_id, now, course.position)?;
            course_id_map.insert(course.id.clone(), cloned.id);
        }
    }

    let mut round_id_map: HashMap<String, String> = HashMap::new();
    let source_round_ids: Vec<String> = moved_lines
        .iter()
        .filter_map(|l| l.round_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if !source_round_ids.is_empty() {
        let ph_r = (0..source_round_ids.len())
            .map(|i| format!("?{}", i + 3))
            .collect::<Vec<_>>()
            .join(", ");
        let mut r_vals: Vec<rusqlite::types::Value> =
            Vec::with_capacity(source_round_ids.len() + 2);
        r_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        r_vals.push(rusqlite::types::Value::Text(source_check_id.clone()));
        for id in &source_round_ids {
            r_vals.push(rusqlite::types::Value::Text(id.clone()));
        }
        let rounds: Vec<RoundRow> = {
            let mut stmt = tx.prepare(&format!(
                "SELECT id, tenant_id, check_id, sequence, label, status, submitted_by, submitted_at
                 FROM restaurant_rounds
                 WHERE tenant_id = ?1 AND check_id = ?2 AND id IN ({ph_r})"
            ))?;
            stmt.query_map(rusqlite::params_from_iter(r_vals), |r| {
                Ok(RoundRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    check_id: r.get(2)?,
                    sequence: r.get(3)?,
                    label: r.get(4)?,
                    status: r.get(5)?,
                    submitted_by: r.get(6)?,
                    submitted_at: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        if rounds.len() != source_round_ids.len() {
            return Err(conflict(
                "RESTAURANT_SERVICE_STATE_INVALID",
                "Restaurant round metadata is incomplete during the split",
            ));
        }
        for round in &rounds {
            let cloned =
                clone_restaurant_round_in_tx(tx, round, &new_check_id, now, round.sequence)?;
            round_id_map.insert(round.id.clone(), cloned.id);
        }
    }

    for line in &moved_lines {
        let next_round = line
            .round_id
            .as_deref()
            .and_then(|rid| round_id_map.get(rid))
            .map(String::as_str);
        let next_course = line
            .course_id
            .as_deref()
            .and_then(|cid| course_id_map.get(cid))
            .map(String::as_str);
        let moved = tx.execute(
            "UPDATE restaurant_check_lines
             SET check_id = ?1, round_id = ?2, course_id = ?3, diner_id = ?4
             WHERE id = ?5 AND tenant_id = ?6 AND check_id = ?7",
            params![
                new_check_id,
                next_round,
                next_course,
                line.diner_id,
                line.id,
                tenant_id,
                source_check_id,
            ],
        )?;
        if moved != 1 {
            return Err(conflict(
                "RESTAURANT_SERVICE_STATE_INVALID",
                "Restaurant line changed while its check was being split",
            ));
        }
    }

    let bumped = tx.execute(
        "UPDATE restaurant_checks
         SET version = ?1, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND status = 'open' AND version = ?5",
        params![
            source_check_version + 1,
            now,
            source_check_id,
            tenant_id,
            source_check_version,
        ],
    )?;
    if bumped != 1 {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant check changed while it was being split",
        ));
    }

    let updated_sale = tx.execute(
        "UPDATE sales SET table_id = ?1, suspended_label = ?2
         WHERE id = ?3 AND tenant_id = ?4",
        params![effective_table_id, effective_label, new_sale_id, tenant_id],
    )?;
    if updated_sale != 1 {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "The split sale disappeared while restaurant metadata was being attached",
        ));
    }

    Ok((Some(effective_table_id.to_string()), Some(effective_label)))
}

pub fn split_draft_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    args: &SplitDraftArgs<'_>,
    idem_guard: &TxIdempotencyGuard<'_>,
) -> Result<SplitDraftOutcome, RestaurantSplitError> {
    let mut unique_item_ids: Vec<String> = Vec::with_capacity(args.sale_item_ids.len());
    let mut seen_ids: HashSet<&str> = HashSet::new();
    for id in args.sale_item_ids {
        if seen_ids.insert(id.as_str()) {
            unique_item_ids.push(id.clone());
        }
    }
    if unique_item_ids.is_empty() {
        return Err(RestaurantSplitError::BadRequest {
            error_code: "SALE_SPLIT_NO_ITEMS_SELECTED",
            message: "At least one sale item must be selected to split".to_string(),
            details: None,
        });
    }

    let now = now_iso_utc();
    let new_sale_id = nanoid_21();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    assert_sales_not_externally_bound_in_tx(&tx, args.tenant_id, &[args.source_sale_id])?;

    let current_source =
        read_draft_sale(&tx, args.tenant_id, args.source_sale_id)?.ok_or_else(|| {
            RestaurantSplitError::NotFound {
                error_code: "SALE_NOT_FOUND",
                message: "Sale not found".to_string(),
                details: None,
            }
        })?;
    if current_source.status != "draft" || current_source.suspended_at.is_none() {
        return Err(RestaurantSplitError::BadRequest {
            error_code: "SALE_SPLIT_INVALID_STATUS",
            message: "Only suspended draft sales can be split".to_string(),
            details: Some(json!({
                "operation": "splitDraft",
                "actualStatus": current_source.status,
                "suspended": current_source.suspended_at.is_some(),
            })),
        });
    }

    // Verify all requested items belong to source_sale_id.
    {
        let ph = (0..unique_item_ids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(unique_item_ids.len() + 1);
        vals.push(rusqlite::types::Value::Text(args.tenant_id.to_string()));
        for id in &unique_item_ids {
            vals.push(rusqlite::types::Value::Text(id.clone()));
        }
        let mut stmt = tx.prepare(&format!(
            "SELECT si.id, si.sale_id
             FROM sale_items si
             INNER JOIN sales s ON s.id = si.sale_id AND s.tenant_id = ?1
             WHERE si.id IN ({ph})"
        ))?;
        let found: Vec<(String, String)> = stmt
            .query_map(rusqlite::params_from_iter(vals), |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let matched = found
            .iter()
            .filter(|(_, sid)| sid == args.source_sale_id)
            .count();
        if found.len() != unique_item_ids.len() || matched != unique_item_ids.len() {
            return Err(RestaurantSplitError::BadRequest {
                error_code: "SALE_SPLIT_ITEMS_NOT_FOUND",
                message: "Selected items do not belong to the source draft".to_string(),
                details: Some(json!({
                    "requestedCount": unique_item_ids.len(),
                    "matchedCount": matched,
                })),
            });
        }
    }

    let session_site: Option<String> = match current_source.cash_session_id.as_deref() {
        Some(cs_id) => {
            read_cash_session_sites_in_tx(&tx, args.tenant_id, &[cs_id.to_string()])?.remove(cs_id)
        }
        None => None,
    };
    let table_site: Option<String> = match current_source.table_id.as_deref() {
        Some(tid) => tx
            .query_row(
                "SELECT site_id FROM restaurant_tables
                 WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![tid, args.tenant_id],
                |r| r.get(0),
            )
            .optional()?,
        None => None,
    };
    assert_draft_session_at_table_site(session_site.as_deref(), table_site.as_deref())?;
    let sale_site_id = session_site.or(table_site).ok_or_else(|| {
        conflict_details(
            "SALE_DRAFT_SITE_UNKNOWN",
            "A draft without a verifiable source site cannot be split",
            json!({ "saleId": args.source_sale_id }),
        )
    })?;

    adopt_legacy_kitchen_sale_in_tx(&tx, args.tenant_id, &sale_site_id, args.source_sale_id)?;

    let source_item_count_before: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sale_items si
         INNER JOIN sales s ON s.id = si.sale_id AND s.tenant_id = ?1
         WHERE si.sale_id = ?2",
        params![args.tenant_id, args.source_sale_id],
        |r| r.get(0),
    )?;
    let (_, _, gross_before) =
        read_draft_line_totals_in_tx(&tx, args.tenant_id, args.source_sale_id)?;
    assert_draft_header_matches_lines(
        &current_source,
        source_item_count_before as usize,
        gross_before,
    )?;
    assert_draft_tender_divisible(&current_source)?;

    if current_source.table_id.is_some() || args.table_id.is_some() {
        assert_dine_in_active_in_tx(&tx, args.tenant_id)?;
    }

    let resolved_table: Option<(String, String)> = match args.table_id {
        Some(tid) => {
            let found: Option<(String, String)> = tx
                .query_row(
                    "SELECT id, name FROM restaurant_tables
                     WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3 AND is_active = 1
                     LIMIT 1",
                    params![tid, args.tenant_id, sale_site_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if found.is_none() {
                return Err(RestaurantSplitError::NotFound {
                    error_code: "RESTAURANT_TABLE_NOT_FOUND",
                    message: format!("Restaurant table {tid} not found for this tenant"),
                    details: Some(json!({
                        "tenantId": args.tenant_id,
                        "tableId": tid,
                        "siteId": sale_site_id,
                    })),
                });
            }
            found
        }
        None => None,
    };

    let sequential_id = require_active_sale_sequential_in_tx(&tx, args.tenant_id, &sale_site_id)?;

    if let Some(ref src_tid) = current_source.table_id {
        ensure_restaurant_check_for_suspended_sale_in_tx(
            &tx,
            args.tenant_id,
            &sale_site_id,
            args.actor_id,
            args.source_sale_id,
            src_tid,
            current_source.suspended_label.as_deref(),
            &now,
        )?;
    }

    let next_table_id = resolved_table.as_ref().map(|(id, _)| id.as_str());
    let new_label: Option<String> = match resolved_table.as_ref() {
        Some((_, name)) => Some(name.clone()),
        None => args
            .label
            .filter(|l| !l.is_empty())
            .map(ToString::to_string),
    };

    let child_sale = insert_suspended_child_draft_in_tx(
        &tx,
        args.tenant_id,
        &current_source,
        &sequential_id,
        next_table_id,
        new_label.as_deref(),
        args.actor_id,
        &now,
        Some(&new_sale_id),
    )?;

    // Move selected sale_items to child_sale.
    {
        let ph = (0..unique_item_ids.len())
            .map(|i| format!("?{}", i + 3))
            .collect::<Vec<_>>()
            .join(", ");
        let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(unique_item_ids.len() + 2);
        vals.push(rusqlite::types::Value::Text(new_sale_id.clone()));
        vals.push(rusqlite::types::Value::Text(
            args.source_sale_id.to_string(),
        ));
        for id in &unique_item_ids {
            vals.push(rusqlite::types::Value::Text(id.clone()));
        }
        let moved = tx.execute(
            &format!(
                "UPDATE sale_items SET sale_id = ?1
                 WHERE sale_id = ?2 AND id IN ({ph})"
            ),
            rusqlite::params_from_iter(vals),
        )?;
        if moved != unique_item_ids.len() {
            return Err(RestaurantSplitError::BadRequest {
                error_code: "SALE_SPLIT_ITEMS_NOT_FOUND",
                message: "Selected items do not belong to the source draft".to_string(),
                details: Some(json!({
                    "requestedCount": unique_item_ids.len(),
                    "movedCount": moved,
                })),
            });
        }
    }

    let (src_sub, src_tax, src_gross) =
        read_draft_line_totals_in_tx(&tx, args.tenant_id, args.source_sale_id)?;
    let (ch_sub, ch_tax, ch_gross) =
        read_draft_line_totals_in_tx(&tx, args.tenant_id, &new_sale_id)?;
    let post_split_gross = round_money(src_gross + ch_gross);
    let child_weight = if post_split_gross > 0.0 {
        ch_gross / post_split_gross
    } else {
        (unique_item_ids.len() as f64) / (source_item_count_before as f64)
    };
    let alloc_pair = |amount: f64| -> (f64, f64) {
        let ch = round_money(amount * child_weight);
        (round_money(amount - ch), ch)
    };
    let (src_disc, ch_disc) = alloc_pair(current_source.discount_amount);
    let (src_tip, ch_tip) = alloc_pair(current_source.tip_amount);
    let (src_svc, ch_svc) = alloc_pair(current_source.service_charge_amount);
    let src_total = round_money(src_gross - src_disc + src_tip + src_svc);
    let ch_total = round_money(ch_gross - ch_disc + ch_tip + ch_svc);
    if src_total < 0.0 || ch_total < 0.0 {
        return Err(invalid_draft_split(
            "The suspended draft adjustments cannot be represented after the split",
            Some(json!({ "sourceTotal": src_total, "childTotal": ch_total })),
        ));
    }

    let next_src_sync_ver = current_source.sync_version + 1;
    tx.execute(
        "UPDATE sales
         SET subtotal = ?1, tax_amount = ?2, discount_amount = ?3,
             tip_amount = ?4, tip_method = ?5,
             service_charge_amount = ?6, service_charge_rate = ?7,
             total = ?8, payment_status = 'pending', sync_status = 'pending',
             sync_version = ?9, updated_at = ?10
         WHERE id = ?11 AND tenant_id = ?12",
        params![
            src_sub,
            src_tax,
            src_disc,
            src_tip,
            if src_tip > 0.0 {
                current_source.tip_method.as_deref()
            } else {
                None
            },
            src_svc,
            if src_svc > 0.0 {
                current_source.service_charge_rate
            } else {
                None
            },
            src_total,
            next_src_sync_ver,
            now,
            args.source_sale_id,
            args.tenant_id,
        ],
    )?;
    tx.execute(
        "UPDATE sales
         SET subtotal = ?1, tax_amount = ?2, discount_amount = ?3,
             tip_amount = ?4, tip_method = ?5,
             service_charge_amount = ?6, service_charge_rate = ?7,
             total = ?8, payment_status = 'pending', sync_status = 'pending',
             sync_version = 1, updated_at = ?9
         WHERE id = ?10 AND tenant_id = ?11",
        params![
            ch_sub,
            ch_tax,
            ch_disc,
            ch_tip,
            if ch_tip > 0.0 {
                current_source.tip_method.as_deref()
            } else {
                None
            },
            ch_svc,
            if ch_svc > 0.0 {
                current_source.service_charge_rate
            } else {
                None
            },
            ch_total,
            now,
            new_sale_id,
            args.tenant_id,
        ],
    )?;

    rebuild_provisional_draft_payment_in_tx(
        &tx,
        args.tenant_id,
        args.source_sale_id,
        &current_source.payment_method,
        Some(src_total),
        &now,
    )?;
    rebuild_provisional_draft_payment_in_tx(
        &tx,
        args.tenant_id,
        &new_sale_id,
        &current_source.payment_method,
        Some(ch_total),
        &now,
    )?;

    let (eff_table_id, eff_label) = split_restaurant_check_in_tx(
        &tx,
        args.tenant_id,
        &sale_site_id,
        args.actor_id,
        args.source_sale_id,
        &new_sale_id,
        &unique_item_ids,
        next_table_id,
        new_label.as_deref(),
        &now,
    )?;
    if let Some(ref eff_tid) = eff_table_id {
        ensure_restaurant_check_for_suspended_sale_in_tx(
            &tx,
            args.tenant_id,
            &sale_site_id,
            args.actor_id,
            &new_sale_id,
            eff_tid,
            eff_label.as_deref(),
            &now,
        )?;
    }

    let before_audit = json!({ "sourceSaleId": args.source_sale_id });
    let after_audit = json!({
        "newSaleId": new_sale_id,
        "tableId": eff_table_id,
        "suspendedLabel": eff_label,
    });
    let mut meta = Map::new();
    meta.insert(
        "sourceSaleNumber".to_string(),
        json!(current_source.sale_number),
    );
    meta.insert("newSaleNumber".to_string(), json!(child_sale.sale_number));
    meta.insert("movedItemCount".to_string(), json!(unique_item_ids.len()));
    if let Some((_, ref tname)) = resolved_table {
        meta.insert("tableName".to_string(), json!(tname));
    }
    let meta_val = Value::Object(meta);
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.actor_id,
            action: "sale.splitDraft",
            resource_type: "sale",
            resource_id: &new_sale_id,
            before: Some(&before_audit),
            after: Some(&after_audit),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let src_sync_data = json!({
        "id": args.source_sale_id,
        "status": "draft",
        "tableId": current_source.table_id,
        "splitChildSaleId": new_sale_id,
        "syncVersion": next_src_sync_ver,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "sales",
            entity_id: args.source_sale_id,
            operation: "update",
            data: &src_sync_data,
            operation_id: Some(args.operation_id),
            idempotency_key: Some(idem_guard.idempotency_key),
            device_id: Some(idem_guard.device_id),
        },
    )?;
    let ch_sync_data = json!({
        "id": new_sale_id,
        "saleNumber": child_sale.sale_number,
        "status": "draft",
        "tableId": eff_table_id,
        "sourceSaleId": args.source_sale_id,
        "syncVersion": 1,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "sales",
            entity_id: &new_sale_id,
            operation: "create",
            data: &ch_sync_data,
            operation_id: Some(args.operation_id),
            idempotency_key: Some(idem_guard.idempotency_key),
            device_id: Some(idem_guard.device_id),
        },
    )?;

    reconcile_kitchen_sale_relocation_in_tx(
        &tx,
        anchor,
        args.tenant_id,
        &sale_site_id,
        args.actor_id,
        &new_sale_id,
    )?;

    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: idem_guard.device_id,
        idempotency_key: idem_guard.idempotency_key,
        operation_kind: idem_guard.operation_kind,
    };
    let result_ref = create_sale_split_command_result_ref(args.source_sale_id, &new_sale_id);
    complete_command_in_tx(
        &tx,
        &lookup,
        &idem_guard.identity,
        idem_guard.reservation_id,
        idem_guard.request_hash,
        &result_ref,
    )?;

    tx.commit()?;
    Ok(SplitDraftOutcome {
        source_sale_id: args.source_sale_id.to_string(),
        new_sale_id,
    })
}

// ============================================================================
// restaurantServices.splitEqual & restaurantServices.splitSharedLine
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitCheckSummaryItem {
    pub check_id: String,
    pub sale_id: String,
    pub sale_number: String,
    pub label: Option<String>,
    pub total: f64,
    pub version: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitChecksSummaryResult {
    pub checks: Vec<SplitCheckSummaryItem>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SplitFragment {
    sale_item_id: String,
    source_sale_item_id: String,
}

#[derive(Debug, Clone)]
struct TargetCheckHandle {
    check_id: String,
    sale_id: String,
    sale_number: String,
    label: Option<String>,
    version: i64,
    created: bool,
}

struct SaleItemSplitHeader {
    id: String,
    quantity: f64,
    total: f64,
    tax_amount: f64,
    inventory_cost_cents: Option<i64>,
    cogs_cost_cents: Option<i64>,
}

struct CheckLineSplitHeader {
    id: String,
    check_id: String,
    sale_item_id: String,
    round_id: Option<String>,
    course_id: Option<String>,
    diner_id: Option<String>,
}

fn assert_lines_not_lot_or_serial_tracked_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    sale_item_ids: &[String],
) -> Result<(), RestaurantSplitError> {
    if sale_item_ids.is_empty() {
        return Ok(());
    }
    let ph = (0..sale_item_ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(sale_item_ids.len() + 1);
    vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
    for id in sale_item_ids {
        vals.push(rusqlite::types::Value::Text(id.clone()));
    }
    let lot_found: Option<String> = tx
        .query_row(
            &format!(
                "SELECT id FROM sale_item_lots
                 WHERE tenant_id = ?1 AND sale_item_id IN ({ph}) LIMIT 1"
            ),
            rusqlite::params_from_iter(vals.clone()),
            |r| r.get(0),
        )
        .optional()?;
    let serial_found: Option<String> = tx
        .query_row(
            &format!(
                "SELECT id FROM sale_item_serials
                 WHERE tenant_id = ?1 AND sale_item_id IN ({ph}) LIMIT 1"
            ),
            rusqlite::params_from_iter(vals),
            |r| r.get(0),
        )
        .optional()?;
    if lot_found.is_some() || serial_found.is_some() {
        return Err(RestaurantSplitError::BadRequest {
            error_code: "SALE_SPLIT_INVALID_STATUS",
            message: "Lot- or serial-tracked items cannot be split fractionally across checks"
                .to_string(),
            details: None,
        });
    }
    Ok(())
}

fn count_service_projection_usage_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    service_id: &str,
) -> Result<(i64, i64), DbError> {
    let open_lines: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_check_lines cl
         INNER JOIN restaurant_checks rc ON rc.id = cl.check_id AND rc.tenant_id = ?1
         WHERE cl.tenant_id = ?1 AND rc.service_id = ?2 AND rc.status = 'open'",
        params![tenant_id, service_id],
        |r| r.get(0),
    )?;
    let open_modifiers: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_line_modifiers m
         INNER JOIN restaurant_check_lines cl ON cl.id = m.check_line_id AND cl.tenant_id = ?1
         INNER JOIN restaurant_checks rc ON rc.id = cl.check_id AND rc.tenant_id = ?1
         WHERE m.tenant_id = ?1 AND rc.service_id = ?2 AND rc.status = 'open'",
        params![tenant_id, service_id],
        |r| r.get(0),
    )?;
    Ok((open_lines, open_modifiers))
}

fn read_draft_gross_cents_in_tx(
    tx: &Transaction<'_>,
    sale_id: &str,
) -> Result<i64, RestaurantSplitError> {
    let totals: Vec<f64> = {
        let mut stmt = tx.prepare("SELECT total FROM sale_items WHERE sale_id = ?1")?;
        stmt.query_map(params![sale_id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut sum = 0_i64;
    for t in totals {
        sum += to_cents(t)?;
    }
    Ok(sum)
}

#[allow(clippy::too_many_arguments)]
fn split_one_sale_item_across_targets_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    now: &str,
    source_item: &SaleItemSplitHeader,
    source_check_line: &CheckLineSplitHeader,
    targets: &[TargetCheckHandle],
    line_index: usize,
    unit_cents: i64,
) -> Result<Vec<SplitFragment>, RestaurantSplitError> {
    let mut fragments = Vec::new();
    let parts = targets.len();
    let weights = vec![1.0_f64; parts];

    let quantities = rotate_shares(
        &allocate_quantity_evenly(source_item.quantity, parts)?,
        line_index,
    );
    let raw_total_cents = allocate_money_cents(to_cents(source_item.total)?, &weights, unit_cents)?;
    let raw_tax_cents = allocate_money_cents(to_cents(source_item.tax_amount)?, &weights, 1)?;
    let total_cents = rotate_shares(&raw_total_cents, line_index);
    let inv_cost_shares = source_item
        .inventory_cost_cents
        .map(|v| rotate_shares(&allocate_integer_evenly(v, parts), line_index));
    let cogs_cost_shares = source_item
        .cogs_cost_cents
        .map(|v| rotate_shares(&allocate_integer_evenly(v, parts), line_index));

    struct TaxCompRow {
        id: String,
        taxable_amount: f64,
        tax_amount: f64,
    }
    let tax_components: Vec<TaxCompRow> = {
        let mut stmt = tx.prepare(
            "SELECT id, taxable_amount, tax_amount
             FROM sale_item_tax_components
             WHERE tenant_id = ?1 AND sale_item_id = ?2
             ORDER BY position ASC",
        )?;
        stmt.query_map(params![tenant_id, source_item.id], |r| {
            Ok(TaxCompRow {
                id: r.get(0)?,
                taxable_amount: r.get(1)?,
                tax_amount: r.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let mut comp_taxes: Vec<Vec<i64>> = Vec::with_capacity(tax_components.len());
    for (comp_idx, comp) in tax_components.iter().enumerate() {
        let alloc = allocate_money_cents(to_cents(comp.tax_amount)?, &weights, 1)?;
        comp_taxes.push(rotate_shares(&alloc, line_index + comp_idx));
    }
    let tax_cents: Vec<i64> = if !tax_components.is_empty() {
        (0..parts)
            .map(|idx| comp_taxes.iter().map(|t| t[idx]).sum())
            .collect()
    } else {
        rotate_shares(&raw_tax_cents, line_index)
    };
    let source_base_cents = to_cents(source_item.total)? - to_cents(source_item.tax_amount)?;
    let mut tax_comp_allocs: Vec<(String, Vec<i64>, Vec<i64>)> =
        Vec::with_capacity(tax_components.len());
    for (comp_idx, comp) in tax_components.iter().enumerate() {
        let taxable = if to_cents(comp.taxable_amount)? == source_base_cents {
            (0..parts)
                .map(|idx| total_cents[idx] - tax_cents[idx])
                .collect()
        } else {
            let alloc = allocate_money_cents(to_cents(comp.taxable_amount)?, &weights, 1)?;
            rotate_shares(&alloc, line_index + comp_idx)
        };
        tax_comp_allocs.push((comp.id.clone(), taxable, comp_taxes[comp_idx].clone()));
    }

    struct SnapAlloc {
        id: String,
        qty: Vec<f64>,
        inv: Option<Vec<i64>>,
        cogs: Option<Vec<i64>>,
    }
    let bundle_allocs: Vec<SnapAlloc> = {
        let mut stmt = tx.prepare(
            "SELECT id, total_quantity_deducted, inventory_cost_cents, cogs_cost_cents
             FROM sale_item_bundle_components
             WHERE tenant_id = ?1 AND sale_item_id = ?2",
        )?;
        stmt.query_map(params![tenant_id, source_item.id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|(id, total_qty, inv, cogs)| SnapAlloc {
            id,
            qty: allocate_snapshot_quantity(total_qty, parts),
            inv: inv.map(|v| allocate_integer_evenly(v, parts)),
            cogs: cogs.map(|v| allocate_integer_evenly(v, parts)),
        })
        .collect()
    };
    let mod_bom_allocs: Vec<SnapAlloc> = {
        let mut stmt = tx.prepare(
            "SELECT id, total_quantity_deducted, inventory_cost_cents, cogs_cost_cents
             FROM sale_item_modifier_bom_components
             WHERE tenant_id = ?1 AND sale_item_id = ?2",
        )?;
        stmt.query_map(params![tenant_id, source_item.id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|(id, total_qty, inv, cogs)| SnapAlloc {
            id,
            qty: allocate_snapshot_quantity(total_qty, parts),
            inv: inv.map(|v| allocate_integer_evenly(v, parts)),
            cogs: cogs.map(|v| allocate_integer_evenly(v, parts)),
        })
        .collect()
    };

    let line_modifier_ids: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT id FROM restaurant_line_modifiers
             WHERE tenant_id = ?1 AND check_line_id = ?2
             ORDER BY position ASC",
        )?;
        stmt.query_map(params![tenant_id, source_check_line.id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?
    };

    let source_round: Option<RoundRow> = match source_check_line.round_id.as_deref() {
        Some(rid) => tx
            .query_row(
                "SELECT id, tenant_id, check_id, sequence, label, status, submitted_by, submitted_at
                 FROM restaurant_rounds WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![rid, tenant_id],
                |r| {
                    Ok(RoundRow {
                        id: r.get(0)?,
                        tenant_id: r.get(1)?,
                        check_id: r.get(2)?,
                        sequence: r.get(3)?,
                        label: r.get(4)?,
                        status: r.get(5)?,
                        submitted_by: r.get(6)?,
                        submitted_at: r.get(7)?,
                    })
                },
            )
            .optional()?,
        None => None,
    };
    let source_course: Option<CourseRow> = match source_check_line.course_id.as_deref() {
        Some(cid) => tx
            .query_row(
                "SELECT id, tenant_id, check_id, course_key, name, position
                 FROM restaurant_courses WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![cid, tenant_id],
                |r| {
                    Ok(CourseRow {
                        id: r.get(0)?,
                        tenant_id: r.get(1)?,
                        check_id: r.get(2)?,
                        course_key: r.get(3)?,
                        name: r.get(4)?,
                        position: r.get(5)?,
                    })
                },
            )
            .optional()?,
        None => None,
    };

    let ensure_round_on_target =
        |tx: &Transaction<'_>, target_check_id: &str| -> Result<Option<String>, DbError> {
            let Some(ref sr) = source_round else {
                return Ok(None);
            };
            if target_check_id == source_check_line.check_id {
                return Ok(Some(sr.id.clone()));
            }
            let existing: Vec<(String, i64, String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT id, sequence, submitted_at, submitted_by
                 FROM restaurant_rounds
                 WHERE tenant_id = ?1 AND check_id = ?2",
                )?;
                stmt.query_map(params![tenant_id, target_check_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<Result<Vec<_>, _>>()?
            };
            if let Some((rid, _, _, _)) = existing
                .iter()
                .find(|(_, _, sat, sby)| sat == &sr.submitted_at && sby == &sr.submitted_by)
            {
                return Ok(Some(rid.clone()));
            }
            let taken: HashSet<i64> = existing.iter().map(|(_, seq, _, _)| *seq).collect();
            let seq = if taken.contains(&sr.sequence) {
                taken.iter().copied().max().unwrap_or(0) + 1
            } else {
                sr.sequence
            };
            let cloned = clone_restaurant_round_in_tx(tx, sr, target_check_id, now, seq)?;
            Ok(Some(cloned.id))
        };

    let ensure_course_on_target =
        |tx: &Transaction<'_>, target_check_id: &str| -> Result<Option<String>, DbError> {
            let Some(ref sc) = source_course else {
                return Ok(None);
            };
            if target_check_id == source_check_line.check_id {
                return Ok(Some(sc.id.clone()));
            }
            let existing: Vec<(String, String, i64)> = {
                let mut stmt = tx.prepare(
                    "SELECT id, course_key, position
                 FROM restaurant_courses
                 WHERE tenant_id = ?1 AND check_id = ?2",
                )?;
                stmt.query_map(params![tenant_id, target_check_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<Result<Vec<_>, _>>()?
            };
            if let Some((cid, _, _)) = existing.iter().find(|(_, ck, _)| ck == &sc.course_key) {
                return Ok(Some(cid.clone()));
            }
            let taken: HashSet<i64> = existing.iter().map(|(_, _, pos)| *pos).collect();
            let mut pos = sc.position;
            while taken.contains(&pos) {
                pos = (pos + 1) % 21;
            }
            let cloned = clone_restaurant_course_in_tx(tx, sc, target_check_id, now, pos)?;
            Ok(Some(cloned.id))
        };

    // Mutate target 0 in place so KDS source_sale_item_id identity is preserved.
    let first_target = &targets[0];
    let inv0 = inv_cost_shares
        .as_ref()
        .map(|s| s[0])
        .or(source_item.inventory_cost_cents);
    let cogs0 = cogs_cost_shares
        .as_ref()
        .map(|s| s[0])
        .or(source_item.cogs_cost_cents);
    tx.execute(
        "UPDATE sale_items
         SET sale_id = ?1, quantity = ?2, total = ?3, tax_amount = ?4,
             inventory_cost_cents = ?5, cogs_cost_cents = ?6
         WHERE id = ?7",
        params![
            first_target.sale_id,
            quantities[0],
            from_cents(total_cents[0]),
            from_cents(tax_cents[0]),
            inv0,
            cogs0,
            source_item.id,
        ],
    )?;
    if first_target.check_id != source_check_line.check_id {
        let r0 = ensure_round_on_target(tx, &first_target.check_id)?;
        let c0 = ensure_course_on_target(tx, &first_target.check_id)?;
        tx.execute(
            "UPDATE restaurant_check_lines
             SET check_id = ?1, round_id = ?2, course_id = ?3
             WHERE id = ?4 AND tenant_id = ?5",
            params![
                first_target.check_id,
                r0,
                c0,
                source_check_line.id,
                tenant_id
            ],
        )?;
    }

    for (comp_id, taxable, tax) in &tax_comp_allocs {
        tx.execute(
            "UPDATE sale_item_tax_components
             SET taxable_amount = ?1, tax_amount = ?2
             WHERE id = ?3 AND tenant_id = ?4",
            params![
                from_cents(taxable[0]),
                from_cents(tax[0]),
                comp_id,
                tenant_id
            ],
        )?;
    }
    for alloc in &bundle_allocs {
        tx.execute(
            "UPDATE sale_item_bundle_components
             SET total_quantity_deducted = ?1,
                 inventory_cost_cents = COALESCE(?2, inventory_cost_cents),
                 cogs_cost_cents = COALESCE(?3, cogs_cost_cents)
             WHERE id = ?4 AND tenant_id = ?5",
            params![
                alloc.qty[0],
                alloc.inv.as_ref().map(|v| v[0]),
                alloc.cogs.as_ref().map(|v| v[0]),
                alloc.id,
                tenant_id,
            ],
        )?;
    }
    for alloc in &mod_bom_allocs {
        tx.execute(
            "UPDATE sale_item_modifier_bom_components
             SET total_quantity_deducted = ?1,
                 inventory_cost_cents = COALESCE(?2, inventory_cost_cents),
                 cogs_cost_cents = COALESCE(?3, cogs_cost_cents)
             WHERE id = ?4 AND tenant_id = ?5",
            params![
                alloc.qty[0],
                alloc.inv.as_ref().map(|v| v[0]),
                alloc.cogs.as_ref().map(|v| v[0]),
                alloc.id,
                tenant_id,
            ],
        )?;
    }

    for (i, target) in targets.iter().enumerate().skip(1) {
        let new_sale_item_id = nanoid_21();
        fragments.push(SplitFragment {
            sale_item_id: new_sale_item_id.clone(),
            source_sale_item_id: source_item.id.clone(),
        });
        let inv_i = inv_cost_shares
            .as_ref()
            .map(|s| s[i])
            .or(source_item.inventory_cost_cents);
        let cogs_i = cogs_cost_shares
            .as_ref()
            .map(|s| s[i])
            .or(source_item.cogs_cost_cents);

        tx.execute(
            "INSERT INTO sale_items (
                id, sale_id, product_id, product_name_snapshot, product_sku_snapshot,
                tracks_stock_snapshot, quantity, unit_price,
                catalog_unit_price1, catalog_unit_price2, catalog_unit_price3,
                unit_id, unit_equivalence, unit_standard_code,
                discount, manual_discount_rate, tax_rate, tax_kind, tax_amount,
                cost_at_sale, inventory_cost_cents, cogs_cost_cents, total,
                currency_code, exchange_rate_at_sale, settle_currency_code,
                notes, restaurant_modifier_amount
             )
             SELECT
                ?1, ?2, product_id, product_name_snapshot, product_sku_snapshot,
                tracks_stock_snapshot, ?3, unit_price,
                catalog_unit_price1, catalog_unit_price2, catalog_unit_price3,
                unit_id, unit_equivalence, unit_standard_code,
                discount, manual_discount_rate, tax_rate, tax_kind, ?4,
                cost_at_sale, ?5, ?6, ?7,
                currency_code, exchange_rate_at_sale, settle_currency_code,
                notes, restaurant_modifier_amount
             FROM sale_items WHERE id = ?8",
            params![
                new_sale_item_id,
                target.sale_id,
                quantities[i],
                from_cents(tax_cents[i]),
                inv_i,
                cogs_i,
                from_cents(total_cents[i]),
                source_item.id,
            ],
        )?;

        tx.execute(
            "INSERT INTO kds_line_dispatches (
                id, tenant_id, site_id, source_sale_item_id, route, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'exclude', ?5)",
            params![nanoid_21(), tenant_id, site_id, new_sale_item_id, now],
        )?;

        for (comp_id, taxable, tax) in &tax_comp_allocs {
            tx.execute(
                "INSERT INTO sale_item_tax_components (
                    id, tenant_id, sale_item_id, component_key, vat_rate_id,
                    tax_kind, tax_rate, taxable_amount, tax_amount, position, created_at
                 )
                 SELECT
                    ?1, tenant_id, ?2, component_key, vat_rate_id,
                    tax_kind, tax_rate, ?3, ?4, position, ?5
                 FROM sale_item_tax_components WHERE id = ?6 AND tenant_id = ?7",
                params![
                    nanoid_21(),
                    new_sale_item_id,
                    from_cents(taxable[i]),
                    from_cents(tax[i]),
                    now,
                    comp_id,
                    tenant_id,
                ],
            )?;
        }
        for alloc in &bundle_allocs {
            tx.execute(
                "INSERT INTO sale_item_bundle_components (
                    id, tenant_id, sale_item_id, component_product_id,
                    component_quantity_per_unit, total_quantity_deducted,
                    unit_cost_at_sale, inventory_cost_cents, cogs_cost_cents, created_at
                 )
                 SELECT
                    ?1, tenant_id, ?2, component_product_id,
                    component_quantity_per_unit, ?3,
                    unit_cost_at_sale, COALESCE(?4, inventory_cost_cents),
                    COALESCE(?5, cogs_cost_cents), ?6
                 FROM sale_item_bundle_components WHERE id = ?7 AND tenant_id = ?8",
                params![
                    nanoid_21(),
                    new_sale_item_id,
                    alloc.qty[i],
                    alloc.inv.as_ref().map(|v| v[i]),
                    alloc.cogs.as_ref().map(|v| v[i]),
                    now,
                    alloc.id,
                    tenant_id,
                ],
            )?;
        }
        for alloc in &mod_bom_allocs {
            tx.execute(
                "INSERT INTO sale_item_modifier_bom_components (
                    id, tenant_id, sale_item_id, catalog_id, modifier_name,
                    component_product_id, component_quantity_per_modifier,
                    total_quantity_deducted, unit_cost_at_sale,
                    inventory_cost_cents, cogs_cost_cents, created_at
                 )
                 SELECT
                    ?1, tenant_id, ?2, catalog_id, modifier_name,
                    component_product_id, component_quantity_per_modifier,
                    ?3, unit_cost_at_sale,
                    COALESCE(?4, inventory_cost_cents),
                    COALESCE(?5, cogs_cost_cents), ?6
                 FROM sale_item_modifier_bom_components WHERE id = ?7 AND tenant_id = ?8",
                params![
                    nanoid_21(),
                    new_sale_item_id,
                    alloc.qty[i],
                    alloc.inv.as_ref().map(|v| v[i]),
                    alloc.cogs.as_ref().map(|v| v[i]),
                    now,
                    alloc.id,
                    tenant_id,
                ],
            )?;
        }

        let new_check_line_id = nanoid_21();
        let ri = ensure_round_on_target(tx, &target.check_id)?;
        let ci = ensure_course_on_target(tx, &target.check_id)?;
        tx.execute(
            "INSERT INTO restaurant_check_lines (
                id, tenant_id, check_id, sale_item_id, round_id, course_id, diner_id, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                new_check_line_id,
                tenant_id,
                target.check_id,
                new_sale_item_id,
                ri,
                ci,
                source_check_line.diner_id,
                now,
            ],
        )?;
        for mod_id in &line_modifier_ids {
            tx.execute(
                "INSERT INTO restaurant_line_modifiers (
                    id, tenant_id, check_line_id, name, quantity, unit_price_delta,
                    position, catalog_id, catalog_version, group_id, group_kind, created_at
                 )
                 SELECT
                    ?1, tenant_id, ?2, name, quantity, unit_price_delta,
                    position, catalog_id, catalog_version, group_id, group_kind, ?3
                 FROM restaurant_line_modifiers WHERE id = ?4 AND tenant_id = ?5",
                params![nanoid_21(), new_check_line_id, now, mod_id, tenant_id],
            )?;
        }
    }

    Ok(fragments)
}

#[allow(clippy::too_many_arguments)]
fn recalculate_draft_header_from_lines_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    sale_id: &str,
    discount_amount: f64,
    tip_amount: f64,
    tip_method: Option<&str>,
    service_charge_amount: f64,
    service_charge_rate: Option<f64>,
    payment_method: &str,
    sync_version: i64,
    now: &str,
) -> Result<f64, RestaurantSplitError> {
    let rows: Vec<(f64, f64)> = {
        let mut stmt = tx.prepare("SELECT total, tax_amount FROM sale_items WHERE sale_id = ?1")?;
        stmt.query_map(params![sale_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut gross_cents = 0_i64;
    let mut tax_cents = 0_i64;
    for (t, tx_amt) in rows {
        gross_cents += to_cents(t)?;
        tax_cents += to_cents(tx_amt)?;
    }
    let subtotal = from_cents(gross_cents - tax_cents);
    let tax_amount = from_cents(tax_cents);
    let total =
        round_money(from_cents(gross_cents) - discount_amount + tip_amount + service_charge_amount);
    if total < 0.0 {
        return Err(invalid_draft_split(
            "Split draft total cannot be negative",
            Some(json!({ "saleId": sale_id, "total": total })),
        ));
    }
    let updated = tx.execute(
        "UPDATE sales
         SET subtotal = ?1, tax_amount = ?2, discount_amount = ?3,
             tip_amount = ?4, tip_method = ?5,
             service_charge_amount = ?6, service_charge_rate = ?7,
             total = ?8, payment_status = 'pending', sync_status = 'pending',
             sync_version = ?9, updated_at = ?10
         WHERE id = ?11 AND tenant_id = ?12
           AND status = 'draft' AND suspended_at IS NOT NULL",
        params![
            subtotal,
            tax_amount,
            discount_amount,
            tip_amount,
            if tip_amount > 0.0 { tip_method } else { None },
            service_charge_amount,
            if service_charge_amount > 0.0 {
                service_charge_rate
            } else {
                None
            },
            total,
            sync_version,
            now,
            sale_id,
            tenant_id,
        ],
    )?;
    if updated != 1 {
        return Err(conflict(
            "RESTAURANT_SPLIT_CHECK_IN_USE",
            "A check of this table is resumed on a register",
        ));
    }
    rebuild_provisional_draft_payment_in_tx(
        tx,
        tenant_id,
        sale_id,
        payment_method,
        Some(total),
        now,
    )?;
    Ok(total)
}

#[derive(Debug, Clone)]
pub struct SplitEqualArgs<'a> {
    pub tenant_id: &'a str,
    pub caller_site_id: Option<&'a str>,
    pub actor_id: &'a str,
    pub table_id: &'a str,
    pub check_id: &'a str,
    pub expected_check_version: i64,
    pub parts: usize,
    pub operation_id: &'a str,
}

pub fn split_restaurant_check_equal_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    args: &SplitEqualArgs<'_>,
    idem_guard: &TxIdempotencyGuard<'_>,
) -> Result<SplitChecksSummaryResult, RestaurantSplitError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_dine_in_active_in_tx(&tx, args.tenant_id)?;

    let has_site = args.caller_site_id.is_some();
    let site_filter = args.caller_site_id.unwrap_or("");
    let table: Option<(String, String, String)> = tx
        .query_row(
            "SELECT id, site_id, name
             FROM restaurant_tables
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1
               AND (?3 = 0 OR site_id = ?4)
             LIMIT 1",
            params![
                args.table_id,
                args.tenant_id,
                if has_site { 1 } else { 0 },
                site_filter,
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((table_id, table_site_id, table_name)) = table else {
        return Err(RestaurantSplitError::NotFound {
            error_code: "RESTAURANT_TABLE_NOT_FOUND",
            message: "Restaurant table was not found for this tenant".to_string(),
            details: None,
        });
    };

    let service: Option<(String, String)> = tx
        .query_row(
            "SELECT id, site_id FROM restaurant_services
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'open'
             LIMIT 1",
            params![args.tenant_id, table_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((service_id, service_site_id)) = service else {
        return Err(conflict(
            "RESTAURANT_SERVICE_NOT_OPEN",
            "The table has no open service to split",
        ));
    };
    if service_site_id != table_site_id {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant service site does not match its physical table",
        ));
    }
    assert_no_unnormalized_drafts_in_tx(&tx, args.tenant_id, &table_id)?;

    let open_check_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_checks
         WHERE tenant_id = ?1 AND service_id = ?2 AND status = 'open'",
        params![args.tenant_id, service_id],
        |r| r.get(0),
    )?;
    if open_check_count + ((args.parts - 1) as i64) > RESTAURANT_REGROUP_MAX_ACCOUNTS {
        return Err(conflict(
            "RESTAURANT_SERVICE_LIMIT_REACHED",
            "Splitting this check equally would exceed the maximum open checks for the table",
        ));
    }

    let source_check: Option<(String, String, Option<String>, i64)> = tx
        .query_row(
            "SELECT id, sale_id, label, version
             FROM restaurant_checks
             WHERE id = ?1 AND tenant_id = ?2 AND service_id = ?3 AND status = 'open'
             LIMIT 1",
            params![args.check_id, args.tenant_id, service_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((source_check_id, source_sale_id, source_check_label, source_check_version)) =
        source_check
    else {
        return Err(conflict(
            "RESTAURANT_SPLIT_STALE",
            "The check changed since it was last read",
        ));
    };
    if source_check_version != args.expected_check_version {
        return Err(conflict(
            "RESTAURANT_SPLIT_STALE",
            "The check changed since it was last read",
        ));
    }

    let source_sale = read_draft_sale(&tx, args.tenant_id, &source_sale_id)?.ok_or_else(|| {
        conflict(
            "RESTAURANT_SPLIT_CHECK_IN_USE",
            "This check is currently resumed on a register",
        )
    })?;
    if source_sale.status != "draft" || source_sale.suspended_at.is_none() {
        return Err(conflict(
            "RESTAURANT_SPLIT_CHECK_IN_USE",
            "This check is currently resumed on a register",
        ));
    }
    if source_sale.table_id.as_deref() != Some(table_id.as_str()) {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant check sale is not parked at this table",
        ));
    }
    assert_sales_not_externally_bound_in_tx(&tx, args.tenant_id, &[&source_sale.id])?;
    assert_draft_tender_divisible(&source_sale)?;
    if let Some(ref cs_id) = source_sale.cash_session_id {
        let sites_map =
            read_cash_session_sites_in_tx(&tx, args.tenant_id, std::slice::from_ref(cs_id))?;
        assert_draft_session_at_table_site(
            sites_map.get(cs_id).map(String::as_str),
            Some(&table_site_id),
        )?;
    }

    let source_items: Vec<SaleItemSplitHeader> = {
        let mut stmt = tx.prepare(
            "SELECT id, quantity, total, tax_amount, inventory_cost_cents, cogs_cost_cents
             FROM sale_items WHERE sale_id = ?1 ORDER BY id ASC",
        )?;
        stmt.query_map(params![source_sale.id], |r| {
            Ok(SaleItemSplitHeader {
                id: r.get(0)?,
                quantity: r.get(1)?,
                total: r.get(2)?,
                tax_amount: r.get(3)?,
                inventory_cost_cents: r.get(4)?,
                cogs_cost_cents: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    let source_check_lines: Vec<CheckLineSplitHeader> = {
        let mut stmt = tx.prepare(
            "SELECT id, check_id, sale_item_id, round_id, course_id, diner_id
             FROM restaurant_check_lines
             WHERE tenant_id = ?1 AND check_id = ?2",
        )?;
        stmt.query_map(params![args.tenant_id, source_check_id], |r| {
            Ok(CheckLineSplitHeader {
                id: r.get(0)?,
                check_id: r.get(1)?,
                sale_item_id: r.get(2)?,
                round_id: r.get(3)?,
                course_id: r.get(4)?,
                diner_id: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    let check_line_by_item: HashMap<&str, &CheckLineSplitHeader> = source_check_lines
        .iter()
        .map(|l| (l.sale_item_id.as_str(), l))
        .collect();
    if source_items.is_empty()
        || source_check_lines.len() != source_items.len()
        || source_items
            .iter()
            .any(|it| !check_line_by_item.contains_key(it.id.as_str()))
    {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant check metadata does not cover every line of this check",
        ));
    }

    let mut gross_cents_before = 0_i64;
    for item in &source_items {
        gross_cents_before += to_cents(item.total)?;
    }
    assert_draft_header_matches_lines(
        &source_sale,
        source_items.len(),
        from_cents(gross_cents_before),
    )?;
    let source_item_ids: Vec<String> = source_items.iter().map(|i| i.id.clone()).collect();
    assert_lines_not_lot_or_serial_tracked_in_tx(&tx, args.tenant_id, &source_item_ids)?;

    let (open_lines, open_modifiers) =
        count_service_projection_usage_in_tx(&tx, args.tenant_id, &service_id)?;
    let source_mod_count: i64 = {
        let ph = (0..source_check_lines.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut vals: Vec<rusqlite::types::Value> =
            Vec::with_capacity(source_check_lines.len() + 1);
        vals.push(rusqlite::types::Value::Text(args.tenant_id.to_string()));
        for l in &source_check_lines {
            vals.push(rusqlite::types::Value::Text(l.id.clone()));
        }
        tx.query_row(
            &format!(
                "SELECT COUNT(*) FROM restaurant_line_modifiers
                 WHERE tenant_id = ?1 AND check_line_id IN ({ph})"
            ),
            rusqlite::params_from_iter(vals),
            |r| r.get(0),
        )?
    };
    let extra_parts = (args.parts - 1) as i64;
    if open_lines + (source_items.len() as i64) * extra_parts > RESTAURANT_MAX_OPEN_LINES
        || open_modifiers + source_mod_count * extra_parts > RESTAURANT_MAX_OPEN_MODIFIERS
    {
        return Err(conflict(
            "RESTAURANT_SERVICE_LIMIT_REACHED",
            "Splitting this check equally would exceed the open line or modifier limit",
        ));
    }

    adopt_legacy_kitchen_sale_in_tx(&tx, args.tenant_id, &table_site_id, &source_sale.id)?;

    let sequential_id = require_active_sale_sequential_in_tx(&tx, args.tenant_id, &table_site_id)?;
    let mut targets = Vec::with_capacity(args.parts);
    targets.push(TargetCheckHandle {
        check_id: source_check_id.clone(),
        sale_id: source_sale.id.clone(),
        sale_number: source_sale.sale_number.clone(),
        label: source_check_label.or_else(|| Some(format!("{table_name} (1/{})", args.parts))),
        version: source_check_version + 1,
        created: false,
    });
    for i in 1..args.parts {
        let label = format!("{table_name} ({}/{})", i + 1, args.parts);
        let child_sale = insert_suspended_child_draft_in_tx(
            &tx,
            args.tenant_id,
            &source_sale,
            &sequential_id,
            Some(&table_id),
            Some(&label),
            args.actor_id,
            &now,
            None,
        )?;
        let child_check_id = nanoid_21();
        let opened_at = offset_iso_ms(&now, i as i64);
        tx.execute(
            "INSERT INTO restaurant_checks (
                id, tenant_id, service_id, sale_id, label, status,
                opened_by, opened_at, version, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6, ?7, 1, ?8, ?8)",
            params![
                child_check_id,
                args.tenant_id,
                service_id,
                child_sale.id,
                label,
                args.actor_id,
                opened_at,
                now,
            ],
        )?;
        targets.push(TargetCheckHandle {
            check_id: child_check_id,
            sale_id: child_sale.id,
            sale_number: child_sale.sale_number,
            label: Some(label),
            version: 1,
            created: true,
        });
    }

    let unit_cents = payable_unit_cents(&tx, args.tenant_id, Some(&source_sale.currency_code))?;
    let mut fragments: Vec<SplitFragment> = Vec::new();
    for (line_index, item) in source_items.iter().enumerate() {
        let cl = check_line_by_item[item.id.as_str()];
        let f = split_one_sale_item_across_targets_in_tx(
            &tx,
            args.tenant_id,
            &table_site_id,
            &now,
            item,
            cl,
            &targets,
            line_index,
            unit_cents,
        )?;
        fragments.extend(f);
    }

    let mut target_gross_cents = Vec::with_capacity(targets.len());
    for t in &targets {
        target_gross_cents.push(read_draft_gross_cents_in_tx(&tx, &t.sale_id)?);
    }
    let total_post_gross: i64 = target_gross_cents.iter().sum();
    let header_weights: Vec<f64> = if total_post_gross > 0 {
        target_gross_cents.iter().map(|&g| g as f64).collect()
    } else {
        vec![1.0; args.parts]
    };
    let discount_shares = allocate_money_cents(
        to_cents(source_sale.discount_amount)?,
        &header_weights,
        unit_cents,
    )?;
    let tip_shares = allocate_money_cents(
        to_cents(source_sale.tip_amount)?,
        &header_weights,
        unit_cents,
    )?;
    let service_shares = allocate_money_cents(
        to_cents(source_sale.service_charge_amount)?,
        &header_weights,
        unit_cents,
    )?;

    let mut result_checks = Vec::with_capacity(targets.len());
    for (idx, target) in targets.iter().enumerate() {
        let sync_version = if target.created {
            1
        } else {
            source_sale.sync_version + 1
        };
        let total = recalculate_draft_header_from_lines_in_tx(
            &tx,
            args.tenant_id,
            &target.sale_id,
            from_cents(discount_shares[idx]),
            from_cents(tip_shares[idx]),
            source_sale.tip_method.as_deref(),
            from_cents(service_shares[idx]),
            source_sale.service_charge_rate,
            &source_sale.payment_method,
            sync_version,
            &now,
        )?;
        if !target.created {
            let bumped = tx.execute(
                "UPDATE restaurant_checks
                 SET version = ?1, label = ?2, updated_at = ?3
                 WHERE id = ?4 AND tenant_id = ?5 AND version = ?6",
                params![
                    target.version,
                    target.label,
                    now,
                    target.check_id,
                    args.tenant_id,
                    source_check_version,
                ],
            )?;
            if bumped != 1 {
                return Err(conflict(
                    "RESTAURANT_SPLIT_STALE",
                    "Check changed during equal split",
                ));
            }
        }
        reconcile_kitchen_sale_relocation_in_tx(
            &tx,
            anchor,
            args.tenant_id,
            &table_site_id,
            args.actor_id,
            &target.sale_id,
        )?;
        let sync_data = json!({
            "id": target.sale_id,
            "saleNumber": target.sale_number,
            "total": total,
            "siteId": table_site_id,
            "syncVersion": sync_version,
        });
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "sales",
                entity_id: &target.sale_id,
                operation: if target.created { "create" } else { "update" },
                data: &sync_data,
                operation_id: Some(args.operation_id),
                idempotency_key: Some(idem_guard.idempotency_key),
                device_id: Some(idem_guard.device_id),
            },
        )?;
        result_checks.push(SplitCheckSummaryItem {
            check_id: target.check_id.clone(),
            sale_id: target.sale_id.clone(),
            sale_number: target.sale_number.clone(),
            label: target.label.clone(),
            total,
            version: target.version,
        });
    }

    let before_audit = json!({ "total": source_sale.total, "parts": 1 });
    let after_checks: Vec<Value> = result_checks
        .iter()
        .map(|c| json!({ "checkId": c.check_id, "saleId": c.sale_id, "total": c.total }))
        .collect();
    let after_audit = json!({ "parts": args.parts, "checks": after_checks });
    let meta_val = json!({
        "tableId": table_id,
        "tableName": table_name,
        "siteId": table_site_id,
        "fragments": fragments,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.actor_id,
            action: "restaurant_check.split_equal",
            resource_type: "restaurant_check",
            resource_id: &source_check_id,
            before: Some(&before_audit),
            after: Some(&after_audit),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let result = SplitChecksSummaryResult {
        checks: result_checks,
    };
    let result_val = serde_json::to_value(&result).expect("SplitChecksSummaryResult serializes");
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: idem_guard.device_id,
        idempotency_key: idem_guard.idempotency_key,
        operation_kind: idem_guard.operation_kind,
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &idem_guard.identity,
        idem_guard.reservation_id,
        idem_guard.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckVersionView {
    pub check_id: String,
    pub version: i64,
}

#[derive(Debug, Clone)]
pub struct SplitSharedLineArgs<'a> {
    pub tenant_id: &'a str,
    pub caller_site_id: Option<&'a str>,
    pub actor_id: &'a str,
    pub table_id: &'a str,
    pub checks: &'a [CheckVersionView],
    pub sale_item_id: &'a str,
    pub target_check_ids: &'a [Option<String>],
    pub operation_id: &'a str,
}

pub fn split_restaurant_shared_line_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    args: &SplitSharedLineArgs<'_>,
    idem_guard: &TxIdempotencyGuard<'_>,
) -> Result<SplitChecksSummaryResult, RestaurantSplitError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_dine_in_active_in_tx(&tx, args.tenant_id)?;

    let has_site = args.caller_site_id.is_some();
    let site_filter = args.caller_site_id.unwrap_or("");
    let table: Option<(String, String, String)> = tx
        .query_row(
            "SELECT id, site_id, name
             FROM restaurant_tables
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1
               AND (?3 = 0 OR site_id = ?4)
             LIMIT 1",
            params![
                args.table_id,
                args.tenant_id,
                if has_site { 1 } else { 0 },
                site_filter,
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((table_id, table_site_id, table_name)) = table else {
        return Err(RestaurantSplitError::NotFound {
            error_code: "RESTAURANT_TABLE_NOT_FOUND",
            message: "Restaurant table was not found for this tenant".to_string(),
            details: None,
        });
    };

    let service: Option<(String, String)> = tx
        .query_row(
            "SELECT id, site_id FROM restaurant_services
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'open'
             LIMIT 1",
            params![args.tenant_id, table_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((service_id, service_site_id)) = service else {
        return Err(conflict(
            "RESTAURANT_SERVICE_NOT_OPEN",
            "The table has no open service",
        ));
    };
    if service_site_id != table_site_id {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant service site does not match its physical table",
        ));
    }
    assert_no_unnormalized_drafts_in_tx(&tx, args.tenant_id, &table_id)?;

    struct OpenCheckEntry {
        check_id: String,
        label: Option<String>,
        version: i64,
        sale: DraftSaleRow,
    }
    let open_checks: Vec<OpenCheckEntry> = {
        let mut stmt = tx.prepare(
            "SELECT rc.id, rc.label, rc.version,
                    s.id, s.sale_number, s.customer_id, s.price_tier, s.table_id,
                    s.subtotal, s.tax_amount, s.discount_amount, s.tip_amount, s.tip_method,
                    s.service_charge_amount, s.service_charge_rate, s.total,
                    s.currency_code, s.exchange_rate_at_sale, s.settle_currency_code,
                    s.payment_method, s.status, s.cash_session_id, s.suspended_at,
                    s.suspended_label, s.created_by, s.sync_version
             FROM restaurant_checks rc
             INNER JOIN sales s ON s.id = rc.sale_id AND s.tenant_id = ?1
             WHERE rc.tenant_id = ?1 AND rc.service_id = ?2 AND rc.status = 'open'
             ORDER BY rc.opened_at ASC, rc.id ASC",
        )?;
        stmt.query_map(params![args.tenant_id, service_id], |r| {
            Ok(OpenCheckEntry {
                check_id: r.get(0)?,
                label: r.get(1)?,
                version: r.get(2)?,
                sale: DraftSaleRow {
                    id: r.get(3)?,
                    sale_number: r.get(4)?,
                    customer_id: r.get(5)?,
                    price_tier: r.get::<_, Option<i64>>(6)?.unwrap_or(1),
                    table_id: r.get(7)?,
                    subtotal: r.get::<_, Option<f64>>(8)?.unwrap_or(0.0),
                    tax_amount: r.get::<_, Option<f64>>(9)?.unwrap_or(0.0),
                    discount_amount: r.get::<_, Option<f64>>(10)?.unwrap_or(0.0),
                    tip_amount: r.get::<_, Option<f64>>(11)?.unwrap_or(0.0),
                    tip_method: r.get(12)?,
                    service_charge_amount: r.get::<_, Option<f64>>(13)?.unwrap_or(0.0),
                    service_charge_rate: r.get(14)?,
                    total: r.get::<_, Option<f64>>(15)?.unwrap_or(0.0),
                    currency_code: r
                        .get::<_, Option<String>>(16)?
                        .unwrap_or_else(|| "COP".to_string()),
                    exchange_rate_at_sale: r.get::<_, Option<f64>>(17)?.unwrap_or(1.0),
                    settle_currency_code: r.get(18)?,
                    payment_method: r
                        .get::<_, Option<String>>(19)?
                        .unwrap_or_else(|| "cash".to_string()),
                    status: r.get(20)?,
                    cash_session_id: r.get(21)?,
                    suspended_at: r.get(22)?,
                    suspended_label: r.get(23)?,
                    created_by: r.get(24)?,
                    sync_version: r.get::<_, Option<i64>>(25)?.unwrap_or(0),
                },
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let seen: HashMap<&str, i64> = args
        .checks
        .iter()
        .map(|v| (v.check_id.as_str(), v.version))
        .collect();
    if seen.len() != open_checks.len()
        || open_checks
            .iter()
            .any(|c| seen.get(c.check_id.as_str()).copied() != Some(c.version))
    {
        return Err(conflict(
            "RESTAURANT_SPLIT_STALE",
            "The open checks of this table changed since the split was prepared",
        ));
    }

    let new_account_count = args
        .target_check_ids
        .iter()
        .filter(|id| id.is_none())
        .count();
    if (open_checks.len() + new_account_count) as i64 > RESTAURANT_REGROUP_MAX_ACCOUNTS {
        return Err(conflict(
            "RESTAURANT_SERVICE_LIMIT_REACHED",
            "Splitting this dish would exceed the maximum open checks for the table",
        ));
    }

    let check_by_id: HashMap<&str, &OpenCheckEntry> = open_checks
        .iter()
        .map(|c| (c.check_id.as_str(), c))
        .collect();
    for target_id in args.target_check_ids {
        if let Some(tid) = target_id.as_deref()
            && !check_by_id.contains_key(tid)
        {
            return Err(conflict(
                "RESTAURANT_SPLIT_STALE",
                "One of the target checks is no longer open on this table",
            ));
        }
    }

    let source_check_line: Option<CheckLineSplitHeader> = tx
        .query_row(
            "SELECT id, check_id, sale_item_id, round_id, course_id, diner_id
             FROM restaurant_check_lines
             WHERE tenant_id = ?1 AND sale_item_id = ?2
             LIMIT 1",
            params![args.tenant_id, args.sale_item_id],
            |r| {
                Ok(CheckLineSplitHeader {
                    id: r.get(0)?,
                    check_id: r.get(1)?,
                    sale_item_id: r.get(2)?,
                    round_id: r.get(3)?,
                    course_id: r.get(4)?,
                    diner_id: r.get(5)?,
                })
            },
        )
        .optional()?;
    let Some(source_check_line) = source_check_line else {
        return Err(RestaurantSplitError::NotFound {
            error_code: "RESTAURANT_SERVICE_LINES_INVALID",
            message: "Shared dish line was not found on an open check of this table".to_string(),
            details: None,
        });
    };
    let Some(source_entry) = check_by_id
        .get(source_check_line.check_id.as_str())
        .copied()
    else {
        return Err(RestaurantSplitError::NotFound {
            error_code: "RESTAURANT_SERVICE_LINES_INVALID",
            message: "Shared dish line was not found on an open check of this table".to_string(),
            details: None,
        });
    };
    let source_item: Option<SaleItemSplitHeader> = tx
        .query_row(
            "SELECT id, quantity, total, tax_amount, inventory_cost_cents, cogs_cost_cents
             FROM sale_items WHERE id = ?1 AND sale_id = ?2 LIMIT 1",
            params![args.sale_item_id, source_entry.sale.id],
            |r| {
                Ok(SaleItemSplitHeader {
                    id: r.get(0)?,
                    quantity: r.get(1)?,
                    total: r.get(2)?,
                    tax_amount: r.get(3)?,
                    inventory_cost_cents: r.get(4)?,
                    cogs_cost_cents: r.get(5)?,
                })
            },
        )
        .optional()?;
    let Some(source_item) = source_item else {
        return Err(RestaurantSplitError::NotFound {
            error_code: "RESTAURANT_SERVICE_LINES_INVALID",
            message: "Shared dish sale item was not found".to_string(),
            details: None,
        });
    };

    let all_sale_ids: Vec<&str> = open_checks.iter().map(|c| c.sale.id.as_str()).collect();
    assert_sales_not_externally_bound_in_tx(&tx, args.tenant_id, &all_sale_ids)?;
    let session_ids: Vec<String> = open_checks
        .iter()
        .filter_map(|c| c.sale.cash_session_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let session_sites = read_cash_session_sites_in_tx(&tx, args.tenant_id, &session_ids)?;
    for entry in &open_checks {
        if entry.sale.status != "draft" || entry.sale.suspended_at.is_none() {
            return Err(conflict(
                "RESTAURANT_SPLIT_CHECK_IN_USE",
                "A check of this table is resumed on a register",
            ));
        }
        if entry.sale.table_id.as_deref() != Some(table_id.as_str()) {
            return Err(conflict(
                "RESTAURANT_SERVICE_STATE_INVALID",
                "Restaurant check sale is not parked at this table",
            ));
        }
        assert_draft_tender_divisible(&entry.sale)?;
        assert_draft_session_at_table_site(
            entry
                .sale
                .cash_session_id
                .as_deref()
                .and_then(|id| session_sites.get(id).map(String::as_str)),
            Some(&table_site_id),
        )?;
        let items: Vec<f64> = {
            let mut stmt = tx.prepare("SELECT total FROM sale_items WHERE sale_id = ?1")?;
            stmt.query_map(params![entry.sale.id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        let mut g = 0_i64;
        for t in &items {
            g += to_cents(*t)?;
        }
        assert_draft_header_matches_lines(&entry.sale, items.len(), from_cents(g))?;
    }
    assert_lines_not_lot_or_serial_tracked_in_tx(
        &tx,
        args.tenant_id,
        std::slice::from_ref(&source_item.id),
    )?;

    let (open_lines, open_modifiers) =
        count_service_projection_usage_in_tx(&tx, args.tenant_id, &service_id)?;
    let source_mod_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_line_modifiers
         WHERE tenant_id = ?1 AND check_line_id = ?2",
        params![args.tenant_id, source_check_line.id],
        |r| r.get(0),
    )?;
    let added_shares = (args.target_check_ids.len() - 1) as i64;
    if open_lines + added_shares > RESTAURANT_MAX_OPEN_LINES
        || open_modifiers + source_mod_count * added_shares > RESTAURANT_MAX_OPEN_MODIFIERS
    {
        return Err(conflict(
            "RESTAURANT_SERVICE_LIMIT_REACHED",
            "Splitting this dish would exceed the open line or modifier limit",
        ));
    }

    let source_item_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sale_items WHERE sale_id = ?1",
        params![source_entry.sale.id],
        |r| r.get(0),
    )?;
    let source_included = args
        .target_check_ids
        .iter()
        .any(|id| id.as_deref() == Some(source_entry.check_id.as_str()));
    if source_item_count == 1 && !source_included {
        return Err(RestaurantSplitError::BadRequest {
            error_code: "RESTAURANT_SERVICE_LINES_INVALID",
            message: "Source check must receive one of the shares when it has only one line"
                .to_string(),
            details: None,
        });
    }

    adopt_legacy_kitchen_sale_in_tx(&tx, args.tenant_id, &table_site_id, &source_entry.sale.id)?;

    let mut ordered_targets: Vec<Option<String>> = args.target_check_ids.to_vec();
    if let Some(pos) = ordered_targets
        .iter()
        .position(|id| id.as_deref() == Some(source_entry.check_id.as_str()))
        && pos > 0
    {
        let item = ordered_targets.remove(pos);
        ordered_targets.insert(0, item);
    }

    let mut sequential_id: Option<String> = None;
    let mut created_idx: usize = 0;
    let mut targets: Vec<TargetCheckHandle> = Vec::with_capacity(ordered_targets.len());
    let mut touched_order: Vec<String> = vec![source_entry.check_id.clone()];
    let mut touched_set: HashSet<String> = HashSet::from([source_entry.check_id.clone()]);
    let mut created_by_id: HashMap<String, TargetCheckHandle> = HashMap::new();

    for target_opt in &ordered_targets {
        if let Some(target_id) = target_opt.as_deref() {
            let entry = check_by_id[target_id];
            if entry.sale.currency_code != source_entry.sale.currency_code
                || entry.sale.price_tier != source_entry.sale.price_tier
                || entry.sale.customer_id != source_entry.sale.customer_id
            {
                return Err(conflict(
                    "RESTAURANT_SPLIT_TERMS_DIFFER",
                    "Shared dish cannot split across checks with different price tiers or customers",
                ));
            }
            if touched_set.insert(entry.check_id.clone()) {
                touched_order.push(entry.check_id.clone());
            }
            targets.push(TargetCheckHandle {
                check_id: entry.check_id.clone(),
                sale_id: entry.sale.id.clone(),
                sale_number: entry.sale.sale_number.clone(),
                label: entry.label.clone(),
                version: entry.version + 1,
                created: false,
            });
        } else {
            let seq = match sequential_id.as_deref() {
                Some(s) => s.to_string(),
                None => {
                    let s =
                        require_active_sale_sequential_in_tx(&tx, args.tenant_id, &table_site_id)?;
                    sequential_id = Some(s.clone());
                    s
                }
            };
            created_idx += 1;
            let label = format!("{table_name} · Cuenta {}", open_checks.len() + created_idx);
            let child_sale = insert_suspended_child_draft_in_tx(
                &tx,
                args.tenant_id,
                &source_entry.sale,
                &seq,
                Some(&table_id),
                Some(&label),
                args.actor_id,
                &now,
                None,
            )?;
            let child_check_id = nanoid_21();
            let opened_at = offset_iso_ms(&now, created_idx as i64);
            tx.execute(
                "INSERT INTO restaurant_checks (
                    id, tenant_id, service_id, sale_id, label, status,
                    opened_by, opened_at, version, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6, ?7, 1, ?8, ?8)",
                params![
                    child_check_id,
                    args.tenant_id,
                    service_id,
                    child_sale.id,
                    label,
                    args.actor_id,
                    opened_at,
                    now,
                ],
            )?;
            if touched_set.insert(child_check_id.clone()) {
                touched_order.push(child_check_id.clone());
            }
            let handle = TargetCheckHandle {
                check_id: child_check_id.clone(),
                sale_id: child_sale.id,
                sale_number: child_sale.sale_number,
                label: Some(label),
                version: 1,
                created: true,
            };
            created_by_id.insert(child_check_id, handle.clone());
            targets.push(handle);
        }
    }

    let unit_cents =
        payable_unit_cents(&tx, args.tenant_id, Some(&source_entry.sale.currency_code))?;
    let mut pre_gross_by_sale: HashMap<String, i64> = HashMap::new();
    for t in &targets {
        pre_gross_by_sale.insert(
            t.sale_id.clone(),
            read_draft_gross_cents_in_tx(&tx, &t.sale_id)?,
        );
    }
    pre_gross_by_sale.insert(
        source_entry.sale.id.clone(),
        read_draft_gross_cents_in_tx(&tx, &source_entry.sale.id)?,
    );

    let fragments = split_one_sale_item_across_targets_in_tx(
        &tx,
        args.tenant_id,
        &table_site_id,
        &now,
        &source_item,
        &source_check_line,
        &targets,
        0,
        unit_cents,
    )?;

    let mut header_weights: Vec<f64> = Vec::with_capacity(touched_order.len());
    for cid in &touched_order {
        let sid = check_by_id
            .get(cid.as_str())
            .map(|e| e.sale.id.as_str())
            .unwrap_or_else(|| created_by_id[cid].sale_id.as_str());
        let post = read_draft_gross_cents_in_tx(&tx, sid)?;
        let w = if sid == source_entry.sale.id {
            post
        } else {
            (post - pre_gross_by_sale.get(sid).copied().unwrap_or(0)).max(0)
        };
        header_weights.push(w as f64);
    }
    let discount_shares = allocate_money_cents(
        to_cents(source_entry.sale.discount_amount)?,
        &header_weights,
        unit_cents,
    )?;
    let tip_shares = allocate_money_cents(
        to_cents(source_entry.sale.tip_amount)?,
        &header_weights,
        unit_cents,
    )?;
    let service_shares = allocate_money_cents(
        to_cents(source_entry.sale.service_charge_amount)?,
        &header_weights,
        unit_cents,
    )?;

    let mut result_checks = Vec::with_capacity(touched_order.len());
    for (idx, cid) in touched_order.iter().enumerate() {
        let existing_opt = check_by_id.get(cid.as_str()).copied();
        let keep_disc = match existing_opt {
            Some(e) if cid != &source_entry.check_id => to_cents(e.sale.discount_amount)?,
            _ => 0,
        };
        let keep_tip = match existing_opt {
            Some(e) if cid != &source_entry.check_id => to_cents(e.sale.tip_amount)?,
            _ => 0,
        };
        let keep_svc = match existing_opt {
            Some(e) if cid != &source_entry.check_id => to_cents(e.sale.service_charge_amount)?,
            _ => 0,
        };
        let discount_amount = from_cents(discount_shares[idx] + keep_disc);
        let tip_amount = from_cents(tip_shares[idx] + keep_tip);
        let service_charge_amount = from_cents(service_shares[idx] + keep_svc);

        if let Some(existing) = existing_opt {
            let sync_version = existing.sale.sync_version + 1;
            let total = recalculate_draft_header_from_lines_in_tx(
                &tx,
                args.tenant_id,
                &existing.sale.id,
                discount_amount,
                tip_amount,
                existing
                    .sale
                    .tip_method
                    .as_deref()
                    .or(source_entry.sale.tip_method.as_deref()),
                service_charge_amount,
                existing
                    .sale
                    .service_charge_rate
                    .or(source_entry.sale.service_charge_rate),
                &existing.sale.payment_method,
                sync_version,
                &now,
            )?;
            let next_ver = existing.version + 1;
            let bumped = tx.execute(
                "UPDATE restaurant_checks
                 SET version = ?1, updated_at = ?2
                 WHERE id = ?3 AND tenant_id = ?4 AND version = ?5",
                params![
                    next_ver,
                    now,
                    existing.check_id,
                    args.tenant_id,
                    existing.version
                ],
            )?;
            if bumped != 1 {
                return Err(conflict(
                    "RESTAURANT_SPLIT_STALE",
                    "Check changed during shared dish split",
                ));
            }
            reconcile_kitchen_sale_relocation_in_tx(
                &tx,
                anchor,
                args.tenant_id,
                &table_site_id,
                args.actor_id,
                &existing.sale.id,
            )?;
            let sync_data = json!({
                "id": existing.sale.id,
                "saleNumber": existing.sale.sale_number,
                "total": total,
                "siteId": table_site_id,
                "syncVersion": sync_version,
            });
            enqueue_sync_in_tx(
                &tx,
                &EnqueueSyncArgs {
                    tenant_id: args.tenant_id,
                    entity_type: "sales",
                    entity_id: &existing.sale.id,
                    operation: "update",
                    data: &sync_data,
                    operation_id: Some(args.operation_id),
                    idempotency_key: Some(idem_guard.idempotency_key),
                    device_id: Some(idem_guard.device_id),
                },
            )?;
            result_checks.push(SplitCheckSummaryItem {
                check_id: existing.check_id.clone(),
                sale_id: existing.sale.id.clone(),
                sale_number: existing.sale.sale_number.clone(),
                label: existing.label.clone(),
                total,
                version: next_ver,
            });
        } else if let Some(created) = created_by_id.get(cid) {
            let total = recalculate_draft_header_from_lines_in_tx(
                &tx,
                args.tenant_id,
                &created.sale_id,
                discount_amount,
                tip_amount,
                source_entry.sale.tip_method.as_deref(),
                service_charge_amount,
                source_entry.sale.service_charge_rate,
                &source_entry.sale.payment_method,
                1,
                &now,
            )?;
            reconcile_kitchen_sale_relocation_in_tx(
                &tx,
                anchor,
                args.tenant_id,
                &table_site_id,
                args.actor_id,
                &created.sale_id,
            )?;
            let sync_data = json!({
                "id": created.sale_id,
                "saleNumber": created.sale_number,
                "total": total,
                "siteId": table_site_id,
                "syncVersion": 1,
            });
            enqueue_sync_in_tx(
                &tx,
                &EnqueueSyncArgs {
                    tenant_id: args.tenant_id,
                    entity_type: "sales",
                    entity_id: &created.sale_id,
                    operation: "create",
                    data: &sync_data,
                    operation_id: Some(args.operation_id),
                    idempotency_key: Some(idem_guard.idempotency_key),
                    device_id: Some(idem_guard.device_id),
                },
            )?;
            result_checks.push(SplitCheckSummaryItem {
                check_id: created.check_id.clone(),
                sale_id: created.sale_id.clone(),
                sale_number: created.sale_number.clone(),
                label: created.label.clone(),
                total,
                version: 1,
            });
        }
    }

    let before_audit = json!({
        "saleItemId": source_item.id,
        "quantity": source_item.quantity,
        "total": source_item.total,
    });
    let after_checks: Vec<Value> = result_checks
        .iter()
        .map(|c| json!({ "checkId": c.check_id, "total": c.total }))
        .collect();
    let after_audit = json!({ "shares": targets.len(), "checks": after_checks });
    let meta_val = json!({
        "tableId": table_id,
        "tableName": table_name,
        "siteId": table_site_id,
        "fragments": fragments,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.actor_id,
            action: "restaurant_check.split_shared_line",
            resource_type: "restaurant_table",
            resource_id: &table_id,
            before: Some(&before_audit),
            after: Some(&after_audit),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let result = SplitChecksSummaryResult {
        checks: result_checks,
    };
    let result_val = serde_json::to_value(&result).expect("SplitChecksSummaryResult serializes");
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: idem_guard.device_id,
        idempotency_key: idem_guard.idempotency_key,
        operation_kind: idem_guard.operation_kind,
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &idem_guard.identity,
        idem_guard.reservation_id,
        idem_guard.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

// ============================================================================
// restaurantServices.regroupChecks
// ============================================================================

#[derive(Debug, Clone)]
pub struct RegroupAccountTarget {
    pub check_id: Option<String>,
    pub sale_item_ids: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum RegroupPlan {
    ByDiner,
    Accounts(Vec<RegroupAccountTarget>),
}

#[derive(Debug, Clone)]
pub struct RegroupChecksArgs<'a> {
    pub tenant_id: &'a str,
    pub caller_site_id: Option<&'a str>,
    pub actor_id: &'a str,
    pub table_id: &'a str,
    pub checks: &'a [CheckVersionView],
    pub plan: &'a RegroupPlan,
    pub operation_id: &'a str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegroupCheckResultItem {
    pub check_id: String,
    pub sale_id: String,
    pub sale_number: String,
    pub total: f64,
    pub sale_item_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegroupChecksResult {
    pub checks: Vec<RegroupCheckResultItem>,
    pub cancelled_check_ids: Vec<String>,
}

#[derive(Debug, Clone)]
struct RegroupCheckState {
    id: String,
    opened_at: String,
    version: i64,
    sale: DraftSaleRow,
    created: bool,
}

#[derive(Debug, Clone)]
struct RegroupLineState {
    id: String,
    sale_item_id: String,
    check_id: String,
    round_id: Option<String>,
    course_id: Option<String>,
    diner_id: Option<String>,
    tax_amount: f64,
    gross_cents: i64,
    origin_check_id: String,
    discount_cents: i64,
    tip_cents: i64,
    service_cents: i64,
}

struct RegroupTarget {
    check_id: Option<String>,
    line_indices: Vec<usize>,
}

pub fn regroup_restaurant_checks_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    args: &RegroupChecksArgs<'_>,
    idem_guard: &TxIdempotencyGuard<'_>,
) -> Result<RegroupChecksResult, RestaurantSplitError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_dine_in_active_in_tx(&tx, args.tenant_id)?;

    let has_site = args.caller_site_id.is_some();
    let site_filter = args.caller_site_id.unwrap_or("");
    let table: Option<(String, String, String)> = tx
        .query_row(
            "SELECT id, site_id, name
             FROM restaurant_tables
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1
               AND (?3 = 0 OR site_id = ?4)
             LIMIT 1",
            params![
                args.table_id,
                args.tenant_id,
                if has_site { 1 } else { 0 },
                site_filter,
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((table_id, table_site_id, table_name)) = table else {
        return Err(RestaurantSplitError::NotFound {
            error_code: "RESTAURANT_TABLE_NOT_FOUND",
            message: "Restaurant table was not found for this tenant".to_string(),
            details: None,
        });
    };

    let service: Option<(String, String)> = tx
        .query_row(
            "SELECT id, site_id FROM restaurant_services
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'open'
             LIMIT 1",
            params![args.tenant_id, table_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((service_id, service_site_id)) = service else {
        return Err(conflict(
            "RESTAURANT_SERVICE_NOT_OPEN",
            "The table has no open service to regroup",
        ));
    };
    if service_site_id != table_site_id {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant service site does not match its physical table",
        ));
    }
    assert_no_unnormalized_drafts_in_tx(&tx, args.tenant_id, &table_id)?;

    let mut checks: Vec<RegroupCheckState> = {
        let mut stmt = tx.prepare(
            "SELECT rc.id, rc.opened_at, rc.version,
                    s.id, s.sale_number, s.customer_id, s.price_tier, s.table_id,
                    s.subtotal, s.tax_amount, s.discount_amount, s.tip_amount, s.tip_method,
                    s.service_charge_amount, s.service_charge_rate, s.total,
                    s.currency_code, s.exchange_rate_at_sale, s.settle_currency_code,
                    s.payment_method, s.status, s.cash_session_id, s.suspended_at,
                    s.suspended_label, s.created_by, s.sync_version
             FROM restaurant_checks rc
             INNER JOIN sales s ON s.id = rc.sale_id AND s.tenant_id = ?1
             WHERE rc.tenant_id = ?1 AND rc.service_id = ?2 AND rc.status = 'open'
             ORDER BY rc.opened_at ASC, rc.id ASC",
        )?;
        stmt.query_map(params![args.tenant_id, service_id], |r| {
            Ok(RegroupCheckState {
                id: r.get(0)?,
                opened_at: r.get(1)?,
                version: r.get(2)?,
                created: false,
                sale: DraftSaleRow {
                    id: r.get(3)?,
                    sale_number: r.get(4)?,
                    customer_id: r.get(5)?,
                    price_tier: r.get::<_, Option<i64>>(6)?.unwrap_or(1),
                    table_id: r.get(7)?,
                    subtotal: r.get::<_, Option<f64>>(8)?.unwrap_or(0.0),
                    tax_amount: r.get::<_, Option<f64>>(9)?.unwrap_or(0.0),
                    discount_amount: r.get::<_, Option<f64>>(10)?.unwrap_or(0.0),
                    tip_amount: r.get::<_, Option<f64>>(11)?.unwrap_or(0.0),
                    tip_method: r.get(12)?,
                    service_charge_amount: r.get::<_, Option<f64>>(13)?.unwrap_or(0.0),
                    service_charge_rate: r.get(14)?,
                    total: r.get::<_, Option<f64>>(15)?.unwrap_or(0.0),
                    currency_code: r
                        .get::<_, Option<String>>(16)?
                        .unwrap_or_else(|| "COP".to_string()),
                    exchange_rate_at_sale: r.get::<_, Option<f64>>(17)?.unwrap_or(1.0),
                    settle_currency_code: r.get(18)?,
                    payment_method: r
                        .get::<_, Option<String>>(19)?
                        .unwrap_or_else(|| "cash".to_string()),
                    status: r.get(20)?,
                    cash_session_id: r.get(21)?,
                    suspended_at: r.get(22)?,
                    suspended_label: r.get(23)?,
                    created_by: r.get(24)?,
                    sync_version: r.get::<_, Option<i64>>(25)?.unwrap_or(0),
                },
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    if checks.is_empty() {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant service has no open check",
        ));
    }

    let seen: HashMap<&str, i64> = args
        .checks
        .iter()
        .map(|v| (v.check_id.as_str(), v.version))
        .collect();
    if seen.len() != checks.len()
        || checks
            .iter()
            .any(|c| seen.get(c.id.as_str()).copied() != Some(c.version))
    {
        return Err(conflict(
            "RESTAURANT_SPLIT_STALE",
            "The open checks of this table changed since the plan was built",
        ));
    }

    let first_currency = checks[0].sale.currency_code.clone();
    let sale_ids: Vec<&str> = checks.iter().map(|c| c.sale.id.as_str()).collect();
    assert_sales_not_externally_bound_in_tx(&tx, args.tenant_id, &sale_ids)?;
    let session_ids: Vec<String> = checks
        .iter()
        .filter_map(|c| c.sale.cash_session_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let session_sites = read_cash_session_sites_in_tx(&tx, args.tenant_id, &session_ids)?;

    for chk in &checks {
        if chk.sale.status != "draft" || chk.sale.suspended_at.is_none() {
            return Err(conflict_details(
                "RESTAURANT_SPLIT_CHECK_IN_USE",
                "A check of this table is resumed on a register",
                json!({ "saleId": chk.sale.id }),
            ));
        }
        if chk.sale.table_id.as_deref() != Some(table_id.as_str()) {
            return Err(conflict(
                "RESTAURANT_SERVICE_STATE_INVALID",
                "Restaurant check sale is not parked at this table",
            ));
        }
        assert_draft_tender_divisible(&chk.sale)?;
        if chk.sale.currency_code != first_currency {
            return Err(invalid_draft_split(
                "Checks priced in different currencies cannot be regrouped",
                None,
            ));
        }
        assert_draft_session_at_table_site(
            chk.sale
                .cash_session_id
                .as_deref()
                .and_then(|id| session_sites.get(id).map(String::as_str)),
            Some(&table_site_id),
        )?;
        adopt_legacy_kitchen_sale_in_tx(&tx, args.tenant_id, &table_site_id, &chk.sale.id)?;
    }

    let check_ids: Vec<String> = checks.iter().map(|c| c.id.clone()).collect();
    let ph_checks = (0..check_ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut check_params: Vec<rusqlite::types::Value> = Vec::with_capacity(check_ids.len() + 1);
    check_params.push(rusqlite::types::Value::Text(args.tenant_id.to_string()));
    for cid in &check_ids {
        check_params.push(rusqlite::types::Value::Text(cid.clone()));
    }

    let mut lines: Vec<RegroupLineState> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT cl.id, cl.sale_item_id, cl.check_id, cl.round_id, cl.course_id, cl.diner_id,
                    si.total, si.tax_amount
             FROM restaurant_check_lines cl
             INNER JOIN restaurant_checks rc ON rc.id = cl.check_id AND rc.tenant_id = ?1
             INNER JOIN sale_items si ON si.id = cl.sale_item_id AND si.sale_id = rc.sale_id
             WHERE cl.tenant_id = ?1 AND cl.check_id IN ({ph_checks})
             ORDER BY cl.created_at ASC, cl.id ASC"
        ))?;
        struct RawRegroupLine {
            id: String,
            sale_item_id: String,
            check_id: String,
            round_id: Option<String>,
            course_id: Option<String>,
            diner_id: Option<String>,
            total: f64,
            tax_amount: f64,
        }
        let raw_rows: Vec<RawRegroupLine> = stmt
            .query_map(rusqlite::params_from_iter(check_params.clone()), |r| {
                Ok(RawRegroupLine {
                    id: r.get(0)?,
                    sale_item_id: r.get(1)?,
                    check_id: r.get(2)?,
                    round_id: r.get(3)?,
                    course_id: r.get(4)?,
                    diner_id: r.get(5)?,
                    total: r.get(6)?,
                    tax_amount: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::with_capacity(raw_rows.len());
        for row in raw_rows {
            out.push(RegroupLineState {
                id: row.id,
                sale_item_id: row.sale_item_id,
                origin_check_id: row.check_id.clone(),
                check_id: row.check_id,
                round_id: row.round_id,
                course_id: row.course_id,
                diner_id: row.diner_id,
                tax_amount: row.tax_amount,
                gross_cents: to_cents(row.total)?,
                discount_cents: 0,
                tip_cents: 0,
                service_cents: 0,
            });
        }
        out
    };

    let sale_item_count: i64 = {
        let ph_sales = (0..sale_ids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut s_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(sale_ids.len() + 1);
        s_vals.push(rusqlite::types::Value::Text(args.tenant_id.to_string()));
        for sid in &sale_ids {
            s_vals.push(rusqlite::types::Value::Text((*sid).to_string()));
        }
        tx.query_row(
            &format!(
                "SELECT COUNT(*) FROM sale_items si
                 INNER JOIN sales s ON s.id = si.sale_id AND s.tenant_id = ?1
                 WHERE si.sale_id IN ({ph_sales})"
            ),
            rusqlite::params_from_iter(s_vals),
            |r| r.get(0),
        )?
    };
    if (lines.len() as i64) != sale_item_count || (lines.len() as i64) > RESTAURANT_MAX_OPEN_LINES {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant line metadata does not cover its tenant-scoped check sales",
        ));
    }

    // Freeze each draft's header shares onto its lines before moving anything.
    let mut lines_before_idx: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, line) in lines.iter().enumerate() {
        lines_before_idx
            .entry(line.check_id.clone())
            .or_default()
            .push(idx);
    }
    for chk in &checks {
        let own = lines_before_idx
            .get(&chk.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let gross_sum: i64 = own.iter().map(|&i| lines[i].gross_cents).sum();
        assert_draft_header_matches_lines(&chk.sale, own.len(), from_cents(gross_sum))?;
        let weights: Vec<f64> = own.iter().map(|&i| lines[i].gross_cents as f64).collect();
        let share = |amount: f64| -> Result<Vec<i64>, RestaurantSplitError> {
            allocate_cents_by_weights_exact(to_cents(amount)?, &weights).ok_or_else(|| {
                invalid_draft_split(
                    "A draft line total cannot weigh its header amounts",
                    Some(json!({ "saleId": chk.sale.id })),
                )
            })
        };
        let disc = share(chk.sale.discount_amount)?;
        let tip = share(chk.sale.tip_amount)?;
        let svc = share(chk.sale.service_charge_amount)?;
        for (pos, &line_idx) in own.iter().enumerate() {
            lines[line_idx].discount_cents = disc[pos];
            lines[line_idx].tip_cents = tip[pos];
            lines[line_idx].service_cents = svc[pos];
        }
    }

    // Build target accounts from plan.
    let mut targets: Vec<RegroupTarget> = match args.plan {
        RegroupPlan::ByDiner => {
            let mut seats: HashMap<String, Option<i64>> = HashMap::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT id, seat_number FROM restaurant_diners
                     WHERE tenant_id = ?1 AND service_id = ?2",
                )?;
                let rows = stmt.query_map(params![args.tenant_id, service_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
                })?;
                for row in rows {
                    let (id, seat) = row?;
                    seats.insert(id, seat);
                }
            }
            let mut by_diner: HashMap<Option<String>, Vec<usize>> = HashMap::new();
            for (idx, line) in lines.iter().enumerate() {
                by_diner.entry(line.diner_id.clone()).or_default().push(idx);
            }
            let mut diner_groups: Vec<(Option<String>, Vec<usize>)> =
                by_diner.into_iter().collect();
            diner_groups.sort_by(|(a, _), (b, _)| match (a, b) {
                (None, None) => std::cmp::Ordering::Equal,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some(_), None) => std::cmp::Ordering::Less,
                (Some(da), Some(db)) => {
                    let sa = seats.get(da).copied().flatten().unwrap_or(i64::MAX);
                    let sb = seats.get(db).copied().flatten().unwrap_or(i64::MAX);
                    sa.cmp(&sb).then_with(|| da.cmp(db))
                }
            });
            if diner_groups.len() < 2 {
                return Err(RestaurantSplitError::BadRequest {
                    error_code: "RESTAURANT_SPLIT_SINGLE_DINER",
                    message: "Every line of this table belongs to the same diner".to_string(),
                    details: None,
                });
            }
            let mut pairs: Vec<(usize, usize, usize)> = Vec::new();
            for (gi, (_, g_lines)) in diner_groups.iter().enumerate() {
                for (ci, chk) in checks.iter().enumerate() {
                    let overlap = g_lines
                        .iter()
                        .filter(|&&li| lines[li].check_id == chk.id)
                        .count();
                    pairs.push((overlap, gi, ci));
                }
            }
            pairs.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
            let mut check_by_group: HashMap<usize, String> = HashMap::new();
            let mut used_checks: HashSet<String> = HashSet::new();
            for (_, gi, ci) in pairs {
                let cid = &checks[ci].id;
                if check_by_group.contains_key(&gi) || used_checks.contains(cid) {
                    continue;
                }
                used_checks.insert(cid.clone());
                check_by_group.insert(gi, cid.clone());
            }
            diner_groups
                .into_iter()
                .enumerate()
                .map(|(gi, (_, idxs))| RegroupTarget {
                    check_id: check_by_group.remove(&gi),
                    line_indices: idxs,
                })
                .collect()
        }
        RegroupPlan::Accounts(accounts) => {
            let line_by_sale_item: HashMap<&str, usize> = lines
                .iter()
                .enumerate()
                .map(|(i, l)| (l.sale_item_id.as_str(), i))
                .collect();
            let known_checks: HashSet<&str> = checks.iter().map(|c| c.id.as_str()).collect();
            let mut seen_checks: HashSet<&str> = HashSet::new();
            let mut seen_items: HashSet<&str> = HashSet::new();
            let mut out = Vec::new();
            for account in accounts {
                if let Some(ref cid) = account.check_id
                    && (!known_checks.contains(cid.as_str()) || !seen_checks.insert(cid.as_str()))
                {
                    return Err(conflict(
                        "RESTAURANT_SPLIT_STALE",
                        "An account of the plan is no longer an open check of this table",
                    ));
                }
                let mut acc_indices = Vec::new();
                for sid in &account.sale_item_ids {
                    let Some(&li) = line_by_sale_item.get(sid.as_str()) else {
                        return Err(conflict(
                            "RESTAURANT_SPLIT_STALE",
                            "The plan does not match the open lines of this table",
                        ));
                    };
                    if !seen_items.insert(sid.as_str()) {
                        return Err(conflict(
                            "RESTAURANT_SPLIT_STALE",
                            "The plan does not match the open lines of this table",
                        ));
                    }
                    acc_indices.push(li);
                }
                if !acc_indices.is_empty() {
                    out.push(RegroupTarget {
                        check_id: account.check_id.clone(),
                        line_indices: acc_indices,
                    });
                }
            }
            if seen_items.len() != lines.len() {
                return Err(conflict(
                    "RESTAURANT_SPLIT_STALE",
                    "The plan does not cover every open line of this table",
                ));
            }
            out
        }
    };

    let describe = |all_checks: &[RegroupCheckState],
                    by_check: &HashMap<String, Vec<usize>>,
                    all_lines: &[RegroupLineState]|
     -> Vec<RegroupCheckResultItem> {
        let mut active: Vec<&RegroupCheckState> = all_checks
            .iter()
            .filter(|c| by_check.contains_key(&c.id))
            .collect();
        active.sort_by(|a, b| a.opened_at.cmp(&b.opened_at).then_with(|| a.id.cmp(&b.id)));
        active
            .into_iter()
            .map(|c| RegroupCheckResultItem {
                check_id: c.id.clone(),
                sale_id: c.sale.id.clone(),
                sale_number: c.sale.sale_number.clone(),
                total: round_money(c.sale.total),
                sale_item_ids: by_check[&c.id]
                    .iter()
                    .map(|&li| all_lines[li].sale_item_id.clone())
                    .collect(),
            })
            .collect()
    };

    let unchanged = targets.iter().all(|t| {
        t.check_id
            .as_ref()
            .is_some_and(|cid| t.line_indices.iter().all(|&li| lines[li].check_id == *cid))
    });
    if unchanged {
        let result = RegroupChecksResult {
            checks: describe(&checks, &lines_before_idx, &lines),
            cancelled_check_ids: Vec::new(),
        };
        let result_val = serde_json::to_value(&result).expect("RegroupChecksResult serializes");
        let lookup = IdempotencyLookup {
            tenant_id: args.tenant_id,
            device_id: idem_guard.device_id,
            idempotency_key: idem_guard.idempotency_key,
            operation_kind: idem_guard.operation_kind,
        };
        complete_command_in_tx(
            &tx,
            &lookup,
            &idem_guard.identity,
            idem_guard.reservation_id,
            idem_guard.request_hash,
            &result_val,
        )?;
        tx.commit()?;
        return Ok(result);
    }

    if (targets.len() as i64) > RESTAURANT_MAX_OPEN_CHECKS {
        return Err(conflict_details(
            "RESTAURANT_SERVICE_LIMIT_REACHED",
            "The regrouped service would exceed the maximum number of open checks",
            json!({ "maximumOpenChecks": RESTAURANT_MAX_OPEN_CHECKS }),
        ));
    }

    let check_index_by_id: HashMap<String, usize> = checks
        .iter()
        .enumerate()
        .map(|(i, c)| (c.id.clone(), i))
        .collect();

    // Verify commercial terms match for every line joining an account.
    for target in &targets {
        let terms_sale = match target.check_id.as_deref() {
            Some(cid) => &checks[check_index_by_id[cid]].sale,
            None => &checks[check_index_by_id[&lines[target.line_indices[0]].origin_check_id]].sale,
        };
        for &li in &target.line_indices {
            let origin_sale = &checks[check_index_by_id[&lines[li].origin_check_id]].sale;
            if origin_sale.price_tier != terms_sale.price_tier
                || origin_sale.customer_id != terms_sale.customer_id
            {
                return Err(conflict(
                    "RESTAURANT_SPLIT_TERMS_DIFFER",
                    "Lines cannot move between checks with a different price tier or customer",
                ));
            }
        }
    }

    let mut grand_total_before = 0_i64;
    for chk in &checks {
        grand_total_before += to_cents(chk.sale.total)?;
    }
    let before_summary: Vec<Value> = checks
        .iter()
        .map(|c| {
            json!({
                "checkId": c.id,
                "lineCount": lines_before_idx.get(&c.id).map(Vec::len).unwrap_or(0),
            })
        })
        .collect();

    // Create new suspended drafts for null check_id targets.
    let mut sequential_id: Option<String> = None;
    let mut created_count: i64 = 0;
    let orig_check_len = checks.len();
    for target in &mut targets {
        if target.check_id.is_some() {
            continue;
        }
        let mut gross_by_src: HashMap<usize, i64> = HashMap::new();
        for &li in &target.line_indices {
            let src_idx = check_index_by_id[&lines[li].origin_check_id];
            *gross_by_src.entry(src_idx).or_insert(0) += lines[li].gross_cents;
        }
        let best_src_idx = (0..orig_check_len)
            .filter(|i| gross_by_src.contains_key(i))
            .max_by(|a, b| gross_by_src[a].cmp(&gross_by_src[b]).then_with(|| b.cmp(a)))
            .unwrap_or(0);
        let seq = match sequential_id.as_deref() {
            Some(s) => s.to_string(),
            None => {
                let s = require_active_sale_sequential_in_tx(&tx, args.tenant_id, &table_site_id)?;
                sequential_id = Some(s.clone());
                s
            }
        };
        let child_sale = insert_suspended_child_draft_in_tx(
            &tx,
            args.tenant_id,
            &checks[best_src_idx].sale,
            &seq,
            Some(&table_id),
            Some(&table_name),
            args.actor_id,
            &now,
            None,
        )?;
        let opened_at = offset_iso_ms(&now, created_count);
        created_count += 1;
        let new_check_id = nanoid_21();
        tx.execute(
            "INSERT INTO restaurant_checks (
                id, tenant_id, service_id, sale_id, label, status,
                opened_by, opened_at, version, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6, ?7, 1, ?8, ?8)",
            params![
                new_check_id,
                args.tenant_id,
                service_id,
                child_sale.id,
                table_name,
                args.actor_id,
                opened_at,
                now,
            ],
        )?;
        checks.push(RegroupCheckState {
            id: new_check_id.clone(),
            opened_at,
            version: 1,
            sale: child_sale,
            created: true,
        });
        target.check_id = Some(new_check_id);
    }

    let check_index_by_id: HashMap<String, usize> = checks
        .iter()
        .enumerate()
        .map(|(i, c)| (c.id.clone(), i))
        .collect();

    let mut rounds_by_check: HashMap<String, Vec<RoundRow>> = HashMap::new();
    {
        let mut stmt = tx.prepare(&format!(
            "SELECT id, tenant_id, check_id, sequence, label, status, submitted_by, submitted_at
             FROM restaurant_rounds
             WHERE tenant_id = ?1 AND check_id IN ({ph_checks})"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(check_params.clone()), |r| {
            Ok(RoundRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                check_id: r.get(2)?,
                sequence: r.get(3)?,
                label: r.get(4)?,
                status: r.get(5)?,
                submitted_by: r.get(6)?,
                submitted_at: r.get(7)?,
            })
        })?;
        for row in rows {
            let r = row?;
            rounds_by_check
                .entry(r.check_id.clone())
                .or_default()
                .push(r);
        }
    }
    let mut courses_by_check: HashMap<String, Vec<CourseRow>> = HashMap::new();
    {
        let mut stmt = tx.prepare(&format!(
            "SELECT id, tenant_id, check_id, course_key, name, position
             FROM restaurant_courses
             WHERE tenant_id = ?1 AND check_id IN ({ph_checks})"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(check_params), |r| {
            Ok(CourseRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                check_id: r.get(2)?,
                course_key: r.get(3)?,
                name: r.get(4)?,
                position: r.get(5)?,
            })
        })?;
        for row in rows {
            let c = row?;
            courses_by_check
                .entry(c.check_id.clone())
                .or_default()
                .push(c);
        }
    }

    // Group moves by (source_check, target_check, round_id, course_id).
    type MoveKey = (String, String, Option<String>, Option<String>);
    let mut move_keys: Vec<MoveKey> = Vec::new();
    let mut move_groups: HashMap<MoveKey, Vec<usize>> = HashMap::new();
    for target in &targets {
        let Some(ref target_cid) = target.check_id else {
            continue;
        };
        for &li in &target.line_indices {
            if lines[li].check_id == *target_cid {
                continue;
            }
            let key = (
                lines[li].check_id.clone(),
                target_cid.clone(),
                lines[li].round_id.clone(),
                lines[li].course_id.clone(),
            );
            if !move_groups.contains_key(&key) {
                move_keys.push(key.clone());
            }
            move_groups.entry(key).or_default().push(li);
        }
    }

    let mut affected_check_ids: HashSet<String> = HashSet::new();
    let mut vacated_round_ids: HashSet<String> = HashSet::new();
    let mut vacated_course_ids: HashSet<String> = HashSet::new();

    for key in move_keys {
        let moved = &move_groups[&key];
        let (src_cid, dst_cid, src_rid, src_cid_course) = &key;
        let src_sale_id = checks[check_index_by_id[src_cid]].sale.id.clone();
        let dst_sale_id = checks[check_index_by_id[dst_cid]].sale.id.clone();

        let next_round_id = match src_rid.as_deref() {
            Some(rid) => {
                let source_round = rounds_by_check
                    .get(src_cid)
                    .and_then(|v| v.iter().find(|r| r.id == rid))
                    .cloned()
                    .ok_or_else(|| {
                        conflict(
                            "RESTAURANT_SERVICE_STATE_INVALID",
                            "Restaurant round metadata is incomplete during the regroup",
                        )
                    })?;
                let target_rounds = rounds_by_check.entry(dst_cid.clone()).or_default();
                let same: Vec<&RoundRow> = target_rounds
                    .iter()
                    .filter(|r| {
                        r.submitted_at == source_round.submitted_at
                            && r.submitted_by == source_round.submitted_by
                            && r.label == source_round.label
                            && r.status == source_round.status
                    })
                    .collect();
                if let Some(reused) = same
                    .iter()
                    .find(|r| r.sequence == source_round.sequence)
                    .or_else(|| same.first())
                {
                    Some(reused.id.clone())
                } else {
                    let taken: HashSet<i64> = target_rounds.iter().map(|r| r.sequence).collect();
                    let seq = if taken.contains(&source_round.sequence) {
                        taken.iter().copied().max().unwrap_or(0) + 1
                    } else {
                        source_round.sequence
                    };
                    let clone =
                        clone_restaurant_round_in_tx(&tx, &source_round, dst_cid, &now, seq)?;
                    let cid = clone.id.clone();
                    target_rounds.push(clone);
                    Some(cid)
                }
            }
            None => None,
        };

        let next_course_id = match src_cid_course.as_deref() {
            Some(cid) => {
                let source_course = courses_by_check
                    .get(src_cid)
                    .and_then(|v| v.iter().find(|c| c.id == cid))
                    .cloned()
                    .ok_or_else(|| {
                        conflict(
                            "RESTAURANT_SERVICE_STATE_INVALID",
                            "Restaurant course metadata is incomplete during the regroup",
                        )
                    })?;
                let target_courses = courses_by_check.entry(dst_cid.clone()).or_default();
                if let Some(reused) = target_courses
                    .iter()
                    .find(|c| c.course_key == source_course.course_key)
                {
                    Some(reused.id.clone())
                } else {
                    let taken: HashSet<i64> = target_courses.iter().map(|c| c.position).collect();
                    let mut pos = source_course.position;
                    while taken.contains(&pos) {
                        pos = (pos + 1) % 21;
                    }
                    let clone =
                        clone_restaurant_course_in_tx(&tx, &source_course, dst_cid, &now, pos)?;
                    let id = clone.id.clone();
                    target_courses.push(clone);
                    Some(id)
                }
            }
            None => None,
        };

        let ph_si = (0..moved.len())
            .map(|i| format!("?{}", i + 3))
            .collect::<Vec<_>>()
            .join(", ");
        let mut si_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(moved.len() + 2);
        si_vals.push(rusqlite::types::Value::Text(dst_sale_id));
        si_vals.push(rusqlite::types::Value::Text(src_sale_id));
        for &li in moved {
            si_vals.push(rusqlite::types::Value::Text(lines[li].sale_item_id.clone()));
        }
        let moved_items = tx.execute(
            &format!("UPDATE sale_items SET sale_id = ?1 WHERE sale_id = ?2 AND id IN ({ph_si})"),
            rusqlite::params_from_iter(si_vals),
        )?;

        let ph_cl = (0..moved.len())
            .map(|i| format!("?{}", i + 6))
            .collect::<Vec<_>>()
            .join(", ");
        let mut cl_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(moved.len() + 5);
        cl_vals.push(rusqlite::types::Value::Text(dst_cid.clone()));
        cl_vals.push(match next_round_id.as_deref() {
            Some(v) => rusqlite::types::Value::Text(v.to_string()),
            None => rusqlite::types::Value::Null,
        });
        cl_vals.push(match next_course_id.as_deref() {
            Some(v) => rusqlite::types::Value::Text(v.to_string()),
            None => rusqlite::types::Value::Null,
        });
        cl_vals.push(rusqlite::types::Value::Text(args.tenant_id.to_string()));
        cl_vals.push(rusqlite::types::Value::Text(src_cid.clone()));
        for &li in moved {
            cl_vals.push(rusqlite::types::Value::Text(lines[li].id.clone()));
        }
        let moved_lines = tx.execute(
            &format!(
                "UPDATE restaurant_check_lines
                 SET check_id = ?1, round_id = ?2, course_id = ?3
                 WHERE tenant_id = ?4 AND check_id = ?5 AND id IN ({ph_cl})"
            ),
            rusqlite::params_from_iter(cl_vals),
        )?;
        if moved_items != moved.len() || moved_lines != moved.len() {
            return Err(conflict(
                "RESTAURANT_SPLIT_STALE",
                "A line changed while the table was being regrouped",
            ));
        }

        if let Some(r) = src_rid {
            vacated_round_ids.insert(r.clone());
        }
        if let Some(c) = src_cid_course {
            vacated_course_ids.insert(c.clone());
        }
        affected_check_ids.insert(src_cid.clone());
        affected_check_ids.insert(dst_cid.clone());
        for &li in moved {
            lines[li].check_id = dst_cid.clone();
            lines[li].round_id = next_round_id.clone();
            lines[li].course_id = next_course_id.clone();
        }
    }

    let mut lines_after_idx: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, line) in lines.iter().enumerate() {
        lines_after_idx
            .entry(line.check_id.clone())
            .or_default()
            .push(idx);
    }

    let surviving_indices: Vec<usize> = checks
        .iter()
        .enumerate()
        .filter(|(_, c)| affected_check_ids.contains(&c.id) && lines_after_idx.contains_key(&c.id))
        .map(|(i, _)| i)
        .collect();
    let cancelled_indices: Vec<usize> = checks
        .iter()
        .enumerate()
        .filter(|(_, c)| affected_check_ids.contains(&c.id) && !lines_after_idx.contains_key(&c.id))
        .map(|(i, _)| i)
        .collect();

    // Clean up unused rounds (not referenced by KDS) and unused courses on surviving checks.
    let used_rounds: HashSet<&str> = lines.iter().filter_map(|l| l.round_id.as_deref()).collect();
    let used_courses: HashSet<&str> = lines
        .iter()
        .filter_map(|l| l.course_id.as_deref())
        .collect();
    let mut idle_round_ids: Vec<String> = Vec::new();
    let mut idle_course_ids: Vec<String> = Vec::new();
    for &ci in &surviving_indices {
        let cid = &checks[ci].id;
        if let Some(rs) = rounds_by_check.get(cid) {
            for r in rs {
                if vacated_round_ids.contains(&r.id) && !used_rounds.contains(r.id.as_str()) {
                    idle_round_ids.push(r.id.clone());
                }
            }
        }
        if let Some(cs) = courses_by_check.get(cid) {
            for c in cs {
                if vacated_course_ids.contains(&c.id) && !used_courses.contains(c.id.as_str()) {
                    idle_course_ids.push(c.id.clone());
                }
            }
        }
    }
    if !idle_round_ids.is_empty() {
        let ph = (0..idle_round_ids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(idle_round_ids.len() + 1);
        vals.push(rusqlite::types::Value::Text(args.tenant_id.to_string()));
        for id in &idle_round_ids {
            vals.push(rusqlite::types::Value::Text(id.clone()));
        }
        let kds_named: HashSet<String> = {
            let mut stmt = tx.prepare(&format!(
                "SELECT round_id FROM kds_order_lines
                 WHERE tenant_id = ?1 AND round_id IN ({ph})"
            ))?;
            stmt.query_map(rusqlite::params_from_iter(vals), |r| {
                r.get::<_, Option<String>>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flatten()
            .collect()
        };
        let removable: Vec<String> = idle_round_ids
            .into_iter()
            .filter(|id| !kds_named.contains(id))
            .collect();
        if !removable.is_empty() {
            let ph_del = (0..removable.len())
                .map(|i| format!("?{}", i + 2))
                .collect::<Vec<_>>()
                .join(", ");
            let mut d_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(removable.len() + 1);
            d_vals.push(rusqlite::types::Value::Text(args.tenant_id.to_string()));
            for id in &removable {
                d_vals.push(rusqlite::types::Value::Text(id.clone()));
            }
            tx.execute(
                &format!("DELETE FROM restaurant_rounds WHERE tenant_id = ?1 AND id IN ({ph_del})"),
                rusqlite::params_from_iter(d_vals),
            )?;
        }
    }
    if !idle_course_ids.is_empty() {
        let ph_del = (0..idle_course_ids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut d_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(idle_course_ids.len() + 1);
        d_vals.push(rusqlite::types::Value::Text(args.tenant_id.to_string()));
        for id in &idle_course_ids {
            d_vals.push(rusqlite::types::Value::Text(id.clone()));
        }
        tx.execute(
            &format!("DELETE FROM restaurant_courses WHERE tenant_id = ?1 AND id IN ({ph_del})"),
            rusqlite::params_from_iter(d_vals),
        )?;
    }

    // Update surviving checks.
    for &ci in &surviving_indices {
        let own = &lines_after_idx[&checks[ci].id];
        let mut tax_cents = 0_i64;
        let mut gross_cents = 0_i64;
        let mut disc_cents = 0_i64;
        let mut tip_cents = 0_i64;
        let mut svc_cents = 0_i64;
        for &li in own {
            tax_cents += to_cents(lines[li].tax_amount)?;
            gross_cents += lines[li].gross_cents;
            disc_cents += lines[li].discount_cents;
            tip_cents += lines[li].tip_cents;
            svc_cents += lines[li].service_cents;
        }
        let subtotal = from_cents(gross_cents - tax_cents);
        let tax_amount = from_cents(tax_cents);
        let discount_amount = from_cents(disc_cents);
        let tip_amount = from_cents(tip_cents);
        let service_charge_amount = from_cents(svc_cents);
        let total = round_money(
            from_cents(gross_cents) - discount_amount + tip_amount + service_charge_amount,
        );
        if total < 0.0 {
            return Err(invalid_draft_split(
                "The suspended draft adjustments cannot be represented after the regroup",
                Some(json!({ "saleId": checks[ci].sale.id, "total": total })),
            ));
        }
        let tip_method = checks[ci].sale.tip_method.clone().or_else(|| {
            own.iter().find_map(|&li| {
                checks[check_index_by_id[&lines[li].origin_check_id]]
                    .sale
                    .tip_method
                    .clone()
            })
        });
        let service_charge_rate = checks[ci].sale.service_charge_rate.or_else(|| {
            own.iter().find_map(|&li| {
                checks[check_index_by_id[&lines[li].origin_check_id]]
                    .sale
                    .service_charge_rate
            })
        });
        let sync_version = if checks[ci].created {
            1
        } else {
            checks[ci].sale.sync_version + 1
        };
        let updated = tx.execute(
            "UPDATE sales
             SET subtotal = ?1, tax_amount = ?2, discount_amount = ?3,
                 tip_amount = ?4, tip_method = ?5,
                 service_charge_amount = ?6, service_charge_rate = ?7,
                 total = ?8, payment_status = 'pending', sync_status = 'pending',
                 sync_version = ?9, updated_at = ?10
             WHERE id = ?11 AND tenant_id = ?12
               AND status = 'draft' AND suspended_at IS NOT NULL",
            params![
                subtotal,
                tax_amount,
                discount_amount,
                tip_amount,
                if tip_amount > 0.0 {
                    tip_method.as_deref()
                } else {
                    None
                },
                service_charge_amount,
                if service_charge_amount > 0.0 {
                    service_charge_rate
                } else {
                    None
                },
                total,
                sync_version,
                now,
                checks[ci].sale.id,
                args.tenant_id,
            ],
        )?;
        if updated != 1 {
            return Err(conflict_details(
                "RESTAURANT_SPLIT_CHECK_IN_USE",
                "A check of this table is resumed on a register",
                json!({ "saleId": checks[ci].sale.id }),
            ));
        }
        checks[ci].sale.total = total;
        checks[ci].sale.sync_version = sync_version;
        if !checks[ci].created {
            let bumped = tx.execute(
                "UPDATE restaurant_checks
                 SET version = ?1, updated_at = ?2
                 WHERE id = ?3 AND tenant_id = ?4 AND status = 'open' AND version = ?5",
                params![
                    checks[ci].version + 1,
                    now,
                    checks[ci].id,
                    args.tenant_id,
                    checks[ci].version,
                ],
            )?;
            if bumped != 1 {
                return Err(conflict(
                    "RESTAURANT_SPLIT_STALE",
                    "A check changed while the table was being regrouped",
                ));
            }
        }
        rebuild_provisional_draft_payment_in_tx(
            &tx,
            args.tenant_id,
            &checks[ci].sale.id,
            &checks[ci].sale.payment_method,
            Some(total),
            &now,
        )?;
    }

    // Cancel emptied checks.
    for &ci in &cancelled_indices {
        let sync_version = checks[ci].sale.sync_version + 1;
        let updated = tx.execute(
            "UPDATE sales
             SET status = 'cancelled', subtotal = 0, tax_amount = 0,
                 discount_amount = 0, tip_amount = 0, tip_method = NULL,
                 service_charge_amount = 0, service_charge_rate = NULL,
                 total = 0, suspended_at = NULL, suspended_by = NULL,
                 resumed_by = NULL, resumed_device_id = NULL, suspended_label = NULL,
                 sync_status = 'pending', sync_version = ?1, updated_at = ?2
             WHERE id = ?3 AND tenant_id = ?4
               AND status = 'draft' AND suspended_at IS NOT NULL",
            params![sync_version, now, checks[ci].sale.id, args.tenant_id],
        )?;
        if updated != 1 {
            return Err(conflict_details(
                "RESTAURANT_SPLIT_CHECK_IN_USE",
                "A check of this table is resumed on a register",
                json!({ "saleId": checks[ci].sale.id }),
            ));
        }
        checks[ci].sale.status = "cancelled".to_string();
        checks[ci].sale.total = 0.0;
        checks[ci].sale.sync_version = sync_version;
        rebuild_provisional_draft_payment_in_tx(
            &tx,
            args.tenant_id,
            &checks[ci].sale.id,
            &checks[ci].sale.payment_method,
            None,
            &now,
        )?;
        close_restaurant_check_cancelled_in_tx(
            &tx,
            args.tenant_id,
            &table_site_id,
            args.actor_id,
            &checks[ci].sale.id,
            &now,
        )?;
    }

    let mut grand_total_after = 0_i64;
    for chk in &checks {
        grand_total_after += to_cents(chk.sale.total)?;
    }
    if grand_total_after != grand_total_before {
        return Err(invalid_draft_split(
            "Regrouping the checks would change the amount owed by the table",
            Some(json!({
                "before": from_cents(grand_total_before),
                "after": from_cents(grand_total_after),
            })),
        ));
    }

    for &ci in &surviving_indices {
        reconcile_kitchen_sale_relocation_in_tx(
            &tx,
            anchor,
            args.tenant_id,
            &table_site_id,
            args.actor_id,
            &checks[ci].sale.id,
        )?;
    }
    for &ci in &cancelled_indices {
        reconcile_kitchen_sale_void_in_tx(
            &tx,
            anchor,
            args.tenant_id,
            &table_site_id,
            args.actor_id,
            &checks[ci].sale.id,
            "discard",
        )?;
    }

    for &ci in surviving_indices.iter().chain(cancelled_indices.iter()) {
        let chk = &checks[ci];
        let sync_data = json!({
            "id": chk.sale.id,
            "saleNumber": chk.sale.sale_number,
            "status": chk.sale.status,
            "tableId": table_id,
            "regroupedServiceId": service_id,
            "syncVersion": chk.sale.sync_version,
        });
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "sales",
                entity_id: &chk.sale.id,
                operation: if chk.created { "create" } else { "update" },
                data: &sync_data,
                operation_id: Some(args.operation_id),
                idempotency_key: Some(idem_guard.idempotency_key),
                device_id: Some(idem_guard.device_id),
            },
        )?;
    }

    let cancelled_check_ids: Vec<String> = cancelled_indices
        .iter()
        .map(|&ci| checks[ci].id.clone())
        .collect();
    let result = RegroupChecksResult {
        checks: describe(&checks, &lines_after_idx, &lines),
        cancelled_check_ids,
    };

    let after_summary: Vec<Value> = result
        .checks
        .iter()
        .map(|c| json!({ "checkId": c.check_id, "lineCount": c.sale_item_ids.len() }))
        .collect();
    let plan_kind = match args.plan {
        RegroupPlan::ByDiner => "byDiner",
        RegroupPlan::Accounts(_) => "accounts",
    };
    let meta_val = json!({
        "siteId": table_site_id,
        "tableId": table_id,
        "planKind": plan_kind,
        "before": before_summary,
        "after": after_summary,
        "cancelledCheckIds": result.cancelled_check_ids,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.actor_id,
            action: "restaurant.checks.regrouped",
            resource_type: "restaurant_service",
            resource_id: &service_id,
            before: None,
            after: None,
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let result_val = serde_json::to_value(&result).expect("RegroupChecksResult serializes");
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: idem_guard.device_id,
        idempotency_key: idem_guard.idempotency_key,
        operation_kind: idem_guard.operation_kind,
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &idem_guard.identity,
        idem_guard.reservation_id,
        idem_guard.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}
