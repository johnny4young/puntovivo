//! Inventory lots, expiry radar, untouched-lot cost adjustments, and discount suggestions.
//!
//! Mirrors `packages/server/src/trpc/routers/inventoryLots.ts`,
//! `services/inventory-lots/{receive,exact,queries,expiry,select-fefo,enqueue-updates}.ts`,
//! `services/price-suggestions.ts`, `services/discount-settings.ts`, and
//! `application/inventory/adjustUntouchedLotUnitCost.ts`.

use std::collections::HashSet;

use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::companies::read_tenant_settings_json;
use crate::idempotency::{CommandIdentity, IdempotencyLookup, complete_command_in_tx};
use crate::inventory_write::{
    InventoryWriteError, apply_inventory_balance_delta_full_in_tx, from_cents_f64,
    get_product_stock_total_in_tx, legacy_inventory_value_cents, round_quantity, to_cents_i128,
};
use crate::locale::{
    BusinessClockError, TenantBusinessClock, add_calendar_days,
    assert_tenant_business_clock_current, resolve_tenant_business_clock,
};
use crate::money::round_money;
use crate::sales_create::allocate_inventory_value_cents;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

const EPSILON: f64 = 1e-9;
const QUANTITY_EPSILON: f64 = 1e-6;
const DAY_MS: f64 = 86_400_000.0;
const LOT_COST_ADJUSTMENT_REFERENCE_PREFIX: &str = "lot-cost-adjustment:";

pub const DEFAULT_EXPIRY_DISCOUNT_TIERS: &[(i64, i64)] = &[(7, 30), (15, 20), (30, 10)];
const TIER_MAX_DAYS_LIMIT: i64 = 365;
const MAX_TIERS: usize = 5;

#[derive(Debug)]
pub enum InventoryLotsError {
    NotFound {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    BadRequest {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Forbidden {
        error_code: &'static str,
        message: String,
    },
    Conflict {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    PreconditionFailed {
        error_code: &'static str,
        message: String,
    },
    Db(DbError),
}

impl From<DbError> for InventoryLotsError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for InventoryLotsError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

impl From<BusinessClockError> for InventoryLotsError {
    fn from(value: BusinessClockError) -> Self {
        match value {
            BusinessClockError::InvalidTimezone => Self::PreconditionFailed {
                error_code: "TENANT_TIMEZONE_INVALID",
                message: "Tenant business timezone is unsupported".to_string(),
            },
            BusinessClockError::StaleLocale => Self::Conflict {
                error_code: "STALE_VERSION",
                message: "Tenant locale changed before the business-date operation acquired its transaction".to_string(),
                details: None,
            },
            BusinessClockError::StaleBusinessDate => Self::Conflict {
                error_code: "STALE_VERSION",
                message: "Tenant business date changed before the operation acquired its transaction".to_string(),
                details: None,
            },
            BusinessClockError::Db(e) => Self::Db(e),
        }
    }
}

impl From<InventoryWriteError> for InventoryLotsError {
    fn from(value: InventoryWriteError) -> Self {
        match value {
            InventoryWriteError::NotFound(msg) => Self::NotFound {
                error_code: "NOT_FOUND",
                message: msg,
                details: None,
            },
            InventoryWriteError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code: error_code.unwrap_or("BAD_REQUEST"),
                message,
                details,
            },
            InventoryWriteError::Forbidden {
                error_code,
                message,
            } => Self::Forbidden {
                error_code,
                message,
            },
            InventoryWriteError::Conflict {
                error_code,
                message,
            } => Self::Conflict {
                error_code,
                message,
                details: None,
            },
            InventoryWriteError::ValueInvalid(msg) => Self::BadRequest {
                error_code: "LOT_COST_INVALID",
                message: msg,
                details: None,
            },
            InventoryWriteError::Db(e) => Self::Db(e),
        }
    }
}

// ============================================================================
// Pure expiry & money helpers
// ============================================================================

pub(crate) fn is_iso_date_only(value: &str) -> bool {
    value.len() == 10
        && value.as_bytes()[4] == b'-'
        && value.as_bytes()[7] == b'-'
        && NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok()
}

fn parse_ascii_digits(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut acc: u32 = 0;
    for &b in bytes {
        acc = acc.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(acc)
}

fn parse_strict_iso_parts(value: &str) -> Option<(i64, bool, bool)> {
    let b = value.as_bytes();
    if b.len() == 10 && b[4] == b'-' && b[7] == b'-' {
        let year = parse_ascii_digits(&b[0..4])? as i32;
        let month = parse_ascii_digits(&b[5..7])?;
        let day = parse_ascii_digits(&b[8..10])?;
        let d = NaiveDate::from_ymd_opt(year, month, day)?;
        let ms = d.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis();
        return Some((ms, true, false));
    }
    // Mirrors ISO_TIMESTAMP_PATTERN in packages/shared/src/iso-date.ts:
    // YYYY-MM-DDTHH:mm[:ss[.d{1,9}]][Z|±HH:MM] with uppercase T/Z and second <= 59.
    if b.len() < 16 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' {
        return None;
    }
    let year = parse_ascii_digits(&b[0..4])? as i32;
    let month = parse_ascii_digits(&b[5..7])?;
    let day = parse_ascii_digits(&b[8..10])?;
    let hour = parse_ascii_digits(&b[11..13])?;
    let minute = parse_ascii_digits(&b[14..16])?;
    let d = NaiveDate::from_ymd_opt(year, month, day)?;
    if hour > 23 || minute > 59 {
        return None;
    }
    let mut idx = 16;
    let mut has_seconds = false;
    let mut second = 0_u32;
    let mut nanos = 0_u32;
    if idx < b.len() && b[idx] == b':' {
        if idx + 3 > b.len() {
            return None;
        }
        second = parse_ascii_digits(&b[idx + 1..idx + 3])?;
        if second > 59 {
            return None;
        }
        has_seconds = true;
        idx += 3;
        if idx < b.len() && b[idx] == b'.' {
            idx += 1;
            let frac_start = idx;
            while idx < b.len() && b[idx].is_ascii_digit() {
                idx += 1;
            }
            let frac_len = idx - frac_start;
            if frac_len == 0 || frac_len > 9 {
                return None;
            }
            let mut val = parse_ascii_digits(&b[frac_start..idx])?;
            for _ in frac_len..9 {
                val *= 10;
            }
            nanos = val;
        }
    }
    let mut has_offset = false;
    let offset_secs: i32 = if idx == b.len() {
        0
    } else if b[idx] == b'Z' && idx + 1 == b.len() {
        has_offset = true;
        0
    } else if (b[idx] == b'+' || b[idx] == b'-') && idx + 6 == b.len() && b[idx + 3] == b':' {
        let sign = if b[idx] == b'+' { 1 } else { -1 };
        let oh = parse_ascii_digits(&b[idx + 1..idx + 3])?;
        let om = parse_ascii_digits(&b[idx + 4..idx + 6])?;
        if oh > 23 || om > 59 {
            return None;
        }
        has_offset = true;
        sign * (oh as i32 * 3600 + om as i32 * 60)
    } else {
        return None;
    };
    let naive = d.and_hms_nano_opt(hour, minute, second, nanos)?;
    let offset = chrono::FixedOffset::east_opt(offset_secs)?;
    let dt = naive.and_local_timezone(offset).single()?;
    Some((dt.timestamp_millis(), false, has_seconds && has_offset))
}

/// Strictly parses either `YYYY-MM-DD` (UTC midnight) or an ISO timestamp matching
/// `parseStrictIsoInstant` in `packages/shared/src/iso-date.ts`.
pub fn parse_strict_iso_instant_ms(value: &str) -> Option<i64> {
    parse_strict_iso_parts(value).map(|(ms, _, _)| ms)
}

/// Validates input strings for `isoDateField()` in `trpc/schemas/common.ts`:
/// either `YYYY-MM-DD` or an uppercase-`T` ISO timestamp with seconds and explicit offset.
pub fn is_valid_iso_date_field(value: &str) -> bool {
    parse_strict_iso_parts(value)
        .is_some_and(|(_, is_date_only, has_sec_and_off)| is_date_only || has_sec_and_off)
}

/// Mirrors `isLotExpiredAt` in `services/inventory-lots/expiry.ts` (fail-closed).
pub fn is_lot_expired_at(
    expires_at: Option<&str>,
    now_iso: &str,
    business_date: Option<&str>,
) -> bool {
    let Some(exp) = expires_at else {
        return false;
    };
    let Some(now_ms) = parse_strict_iso_instant_ms(now_iso) else {
        return true;
    };
    let Some(exp_ms) = parse_strict_iso_instant_ms(exp) else {
        return true;
    };
    if is_iso_date_only(exp) {
        let fallback_day = DateTime::from_timestamp_millis(now_ms)
            .map(|dt| dt.format("%Y-%m-%d").to_string())
            .unwrap_or_default();
        let effective = business_date.unwrap_or(&fallback_day);
        if !is_iso_date_only(effective) {
            return true;
        }
        return exp < effective;
    }
    exp_ms <= now_ms
}

/// Mirrors `daysUntilLotExpiry` in `services/inventory-lots/expiry.ts`.
pub fn days_until_lot_expiry(
    expires_at: Option<&str>,
    now_iso: &str,
    business_date: Option<&str>,
) -> Option<i64> {
    let exp = expires_at?;
    if is_lot_expired_at(Some(exp), now_iso, business_date) {
        return None;
    }
    let now_ms = parse_strict_iso_instant_ms(now_iso)?;
    let exp_ms = parse_strict_iso_instant_ms(exp)?;
    if is_iso_date_only(exp) {
        let fallback_day =
            DateTime::from_timestamp_millis(now_ms).map(|dt| dt.format("%Y-%m-%d").to_string())?;
        let current_day = business_date.unwrap_or(&fallback_day);
        let cur_ms = parse_strict_iso_instant_ms(current_day)?;
        return Some(((exp_ms - cur_ms) as f64 / DAY_MS).round() as i64);
    }
    Some(((exp_ms - now_ms) as f64 / DAY_MS).ceil() as i64)
}

pub(crate) fn try_round_money_to_safe_cents(value: f64) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }
    let rounded = round_money(value);
    let cents = (rounded * 100.0).round();
    if rounded.is_finite() && cents.abs() <= 9_007_199_254_740_991.0 {
        Some(rounded)
    } else {
        None
    }
}

fn round_lot_money(value: f64) -> Result<f64, InventoryLotsError> {
    let Some(rounded) = try_round_money_to_safe_cents(value) else {
        return Err(InventoryLotsError::BadRequest {
            error_code: "LOT_COST_INVALID",
            message: "Lot unit cost must fit the exact supported cent range".to_string(),
            details: None,
        });
    };
    if rounded < 0.0 {
        return Err(InventoryLotsError::BadRequest {
            error_code: "LOT_COST_INVALID",
            message: "Lot unit cost must fit the exact supported cent range".to_string(),
            details: None,
        });
    }
    Ok(rounded)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpiryDiscountTier {
    pub max_days: i64,
    pub pct: i64,
}

pub fn resolve_expiry_discount_tiers(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Vec<ExpiryDiscountTier>, DbError> {
    let defaults: Vec<ExpiryDiscountTier> = DEFAULT_EXPIRY_DISCOUNT_TIERS
        .iter()
        .map(|&(max_days, pct)| ExpiryDiscountTier { max_days, pct })
        .collect();
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let Some(raw_tiers) = settings
        .get("discount")
        .and_then(|d| d.get("expiryTiers"))
        .and_then(Value::as_array)
    else {
        return Ok(defaults);
    };
    let mut seen = HashSet::new();
    let mut valid = Vec::new();
    for entry in raw_tiers {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let json_whole_i64 = |v: &Value| -> Option<i64> {
            v.as_i64().or_else(|| {
                v.as_f64()
                    .filter(|f| f.is_finite() && f.fract() == 0.0)
                    .filter(|f| *f >= i64::MIN as f64 && *f <= i64::MAX as f64)
                    .map(|f| f as i64)
            })
        };
        let Some(max_days) = obj.get("maxDays").and_then(json_whole_i64) else {
            continue;
        };
        let Some(pct) = obj.get("pct").and_then(json_whole_i64) else {
            continue;
        };
        if !(1..=TIER_MAX_DAYS_LIMIT).contains(&max_days) || !(1..=99).contains(&pct) {
            continue;
        }
        if !seen.insert(max_days) {
            continue;
        }
        valid.push(ExpiryDiscountTier { max_days, pct });
    }
    if valid.is_empty() {
        return Ok(defaults);
    }
    valid.sort_by_key(|t| t.max_days);
    valid.truncate(MAX_TIERS);
    Ok(valid)
}

pub fn suggested_discount_pct_for_expiry(
    expires_at: Option<&str>,
    now_iso: &str,
    tiers: &[ExpiryDiscountTier],
    business_date: Option<&str>,
) -> Option<i64> {
    let days = days_until_lot_expiry(expires_at, now_iso, business_date)?;
    for tier in tiers {
        if days <= tier.max_days {
            return Some(tier.pct);
        }
    }
    None
}

// ============================================================================
// Core transactional lot primitives (shared with inventory_transformations)
// ============================================================================

#[derive(Debug, Clone)]
pub(crate) struct ReceiveInventoryLotParams<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub product_id: &'a str,
    pub lot_number: &'a str,
    pub expires_at: Option<&'a str>,
    pub quantity: f64,
    pub unit_cost: f64,
    pub total_cost: Option<f64>,
    pub notes: Option<&'a str>,
    pub incoming_status: Option<&'a str>,
    pub require_exact_expiry: bool,
    pub now: &'a str,
    pub business_date: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiveLotResult {
    pub lot_id: String,
    pub created: bool,
    pub expires_at: Option<String>,
    pub previous_on_hand: Option<f64>,
    pub previous_unit_cost: Option<f64>,
    pub previous_status: Option<String>,
    pub previous_value_cents: Option<i64>,
    pub previous_valuation_quantity: Option<f64>,
    pub received_value_cents: i64,
    pub value_cents: i64,
    pub valuation_version: i64,
    pub on_hand: f64,
    pub unit_cost: f64,
    pub status: String,
}

fn normalize_incoming_status(
    incoming_status: Option<&str>,
    expires_at: Option<&str>,
    now: &str,
    business_date: Option<&str>,
) -> &'static str {
    let requested = incoming_status.unwrap_or("active");
    if requested == "recalled" {
        return "recalled";
    }
    if requested == "quarantined" {
        return "quarantined";
    }
    if requested == "expired" || is_lot_expired_at(expires_at, now, business_date) {
        return "expired";
    }
    "active"
}

fn merge_receipt_status(
    existing: &str,
    incoming: &str,
    expires_at: Option<&str>,
    now: &str,
    business_date: Option<&str>,
) -> &'static str {
    if existing == "recalled" || incoming == "recalled" {
        return "recalled";
    }
    if existing == "quarantined" || incoming == "quarantined" {
        return "quarantined";
    }
    if existing == "expired"
        || incoming == "expired"
        || is_lot_expired_at(expires_at, now, business_date)
    {
        return "expired";
    }
    "active"
}

struct StoredLotRow {
    id: String,
    site_id: String,
    product_id: String,
    lot_number: String,
    expires_at: Option<String>,
    on_hand: f64,
    unit_cost: f64,
    carrying_value_cents: Option<i64>,
    valuation_quantity: Option<f64>,
    valuation_version: i64,
    status: String,
    sync_version: Option<i64>,
}

fn read_lot_by_scope(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    lot_number: &str,
) -> Result<Option<StoredLotRow>, DbError> {
    Ok(tx
        .query_row(
            "SELECT id, site_id, product_id, lot_number, expires_at, on_hand, unit_cost,
                    carrying_value_cents, valuation_quantity, valuation_version, status, sync_version
             FROM inventory_lots
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 AND lot_number = ?4
             LIMIT 1",
            params![tenant_id, site_id, product_id, lot_number],
            |r| {
                Ok(StoredLotRow {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    product_id: r.get(2)?,
                    lot_number: r.get(3)?,
                    expires_at: r.get(4)?,
                    on_hand: r.get(5)?,
                    unit_cost: r.get(6)?,
                    carrying_value_cents: r.get(7)?,
                    valuation_quantity: r.get(8)?,
                    valuation_version: r.get(9)?,
                    status: r.get(10)?,
                    sync_version: r.get(11)?,
                })
            },
        )
        .optional()?)
}

pub(crate) fn receive_inventory_lot_in_tx(
    tx: &Transaction<'_>,
    input: &ReceiveInventoryLotParams<'_>,
) -> Result<ReceiveLotResult, InventoryLotsError> {
    if !input.quantity.is_finite() || input.quantity <= 0.0 {
        return Err(InventoryLotsError::BadRequest {
            error_code: "LOT_QUANTITY_INVALID",
            message: "Lot receipt quantity must be greater than zero".to_string(),
            details: None,
        });
    }
    let received_qty = round_quantity(input.quantity, 12);
    if !received_qty.is_finite() || received_qty <= 0.0 {
        return Err(InventoryLotsError::BadRequest {
            error_code: "LOT_QUANTITY_INVALID",
            message: "Lot receipt quantity is below the supported precision".to_string(),
            details: None,
        });
    }
    let incoming_unit_cost = round_lot_money(input.unit_cost)?;
    let incoming_value_cents: i128 = match input.total_cost {
        Some(tc) => {
            if !tc.is_finite() || tc < 0.0 {
                return Err(InventoryLotsError::BadRequest {
                    error_code: "LOT_COST_INVALID",
                    message: "Lot carrying value cannot be negative".to_string(),
                    details: None,
                });
            }
            to_cents_i128(tc).ok_or_else(|| InventoryLotsError::BadRequest {
                error_code: "LOT_COST_INVALID",
                message: "Lot carrying value must fit exact cents".to_string(),
                details: None,
            })?
        }
        None => legacy_inventory_value_cents(received_qty, incoming_unit_cost)?,
    };
    let incoming_value_cents_i64 =
        i64::try_from(incoming_value_cents).map_err(|_| InventoryLotsError::BadRequest {
            error_code: "LOT_COST_INVALID",
            message: "Lot carrying value overflow".to_string(),
            details: None,
        })?;

    if let Some(existing) = read_lot_by_scope(
        tx,
        input.tenant_id,
        input.site_id,
        input.product_id,
        input.lot_number,
    )? {
        if !existing.on_hand.is_finite() || existing.on_hand < 0.0 {
            return Err(InventoryLotsError::Conflict {
                error_code: "LOT_STOCK_INCONSISTENT",
                message: "Stored lot on-hand quantity must be finite and non-negative".to_string(),
                details: Some(json!({ "lotId": existing.id })),
            });
        }
        let existing_unit_cost = round_lot_money(existing.unit_cost)?;
        if existing.expires_at.as_deref() != input.expires_at
            && (input.require_exact_expiry
                || (existing.expires_at.is_some() && input.expires_at.is_some()))
        {
            return Err(InventoryLotsError::Conflict {
                error_code: "LOT_EXPIRY_CONFLICT",
                message: "The same physical lot cannot carry two different expiry dates"
                    .to_string(),
                details: Some(json!({
                    "lotId": existing.id,
                    "lotNumber": existing.lot_number,
                    "storedExpiresAt": existing.expires_at,
                    "receivedExpiresAt": input.expires_at,
                })),
            });
        }
        let resolved_expires_at = existing
            .expires_at
            .as_deref()
            .or(input.expires_at)
            .map(ToString::to_string);
        let incoming_status = normalize_incoming_status(
            input.incoming_status,
            resolved_expires_at.as_deref(),
            input.now,
            input.business_date,
        );
        let next_status = merge_receipt_status(
            &existing.status,
            incoming_status,
            resolved_expires_at.as_deref(),
            input.now,
            input.business_date,
        );
        let new_on_hand = round_quantity(existing.on_hand + received_qty, 12);
        if !new_on_hand.is_finite() {
            return Err(InventoryLotsError::BadRequest {
                error_code: "LOT_QUANTITY_INVALID",
                message: "Lot receipt would produce a non-finite on-hand quantity".to_string(),
                details: None,
            });
        }
        if existing.carrying_value_cents.is_some()
            && existing.valuation_quantity != Some(existing.on_hand)
        {
            return Err(InventoryLotsError::Conflict {
                error_code: "LOT_COST_INVALID",
                message: "Lot value has a stale quantity basis".to_string(),
                details: None,
            });
        }
        let previous_cents = match existing.carrying_value_cents {
            Some(c) => i128::from(c),
            None => legacy_inventory_value_cents(existing.on_hand, existing_unit_cost)?,
        };
        let resulting_cents = previous_cents + incoming_value_cents;
        let resulting_value = from_cents_f64(resulting_cents)?;
        let resulting_cents_i64 =
            i64::try_from(resulting_cents).map_err(|_| InventoryLotsError::BadRequest {
                error_code: "LOT_COST_INVALID",
                message: "Lot value overflow".to_string(),
                details: None,
            })?;
        let blended_cost = if new_on_hand > 0.0 {
            round_lot_money(resulting_value / new_on_hand)?
        } else {
            incoming_unit_cost
        };

        let next_sync_version = existing.sync_version.unwrap_or(0) + 1;
        let mut p: Vec<SqlValue> = vec![
            SqlValue::Real(new_on_hand),
            SqlValue::Real(blended_cost),
            SqlValue::Integer(resulting_cents_i64),
            SqlValue::Real(new_on_hand),
            SqlValue::Text(next_status.to_string()),
            match &resolved_expires_at {
                Some(s) => SqlValue::Text(s.clone()),
                None => SqlValue::Null,
            },
            SqlValue::Integer(next_sync_version),
            SqlValue::Text(input.now.to_string()),
            SqlValue::Text(existing.id.clone()),
            SqlValue::Text(input.tenant_id.to_string()),
            SqlValue::Real(existing.on_hand),
            SqlValue::Real(existing.unit_cost),
            SqlValue::Text(existing.status.clone()),
        ];
        let carrying_pred = match existing.carrying_value_cents {
            Some(c) => {
                p.push(SqlValue::Integer(c));
                format!("carrying_value_cents = ?{}", p.len())
            }
            None => "carrying_value_cents IS NULL".to_string(),
        };
        let sv_pred = match existing.sync_version {
            Some(v) => {
                p.push(SqlValue::Integer(v));
                format!("sync_version = ?{}", p.len())
            }
            None => "sync_version IS NULL".to_string(),
        };
        let exp_pred = match &existing.expires_at {
            Some(e) => {
                p.push(SqlValue::Text(e.clone()));
                format!("expires_at = ?{}", p.len())
            }
            None => "expires_at IS NULL".to_string(),
        };
        let changed = tx.execute(
            &format!(
                "UPDATE inventory_lots
                 SET on_hand = ?1,
                     unit_cost = ?2,
                     carrying_value_cents = ?3,
                     valuation_quantity = ?4,
                     status = ?5,
                     expires_at = ?6,
                     sync_status = 'pending',
                     sync_version = ?7,
                     updated_at = ?8
                 WHERE id = ?9
                   AND tenant_id = ?10
                   AND on_hand = ?11
                   AND unit_cost = ?12
                   AND status = ?13
                   AND {carrying_pred}
                   AND {sv_pred}
                   AND {exp_pred}"
            ),
            params_from_iter(p.iter()),
        )?;
        if changed != 1 {
            return Err(InventoryLotsError::Conflict {
                error_code: "LOT_STALE_STOCK",
                message: "The lot changed while the receipt was being recorded".to_string(),
                details: Some(json!({ "lotId": existing.id })),
            });
        }
        let val_ver: i64 = tx.query_row(
            "SELECT valuation_version FROM inventory_lots WHERE tenant_id = ?1 AND id = ?2",
            params![input.tenant_id, existing.id],
            |r| r.get(0),
        )?;
        return Ok(ReceiveLotResult {
            lot_id: existing.id,
            created: false,
            expires_at: resolved_expires_at,
            previous_on_hand: Some(existing.on_hand),
            previous_unit_cost: Some(existing.unit_cost),
            previous_status: Some(existing.status),
            previous_value_cents: existing.carrying_value_cents,
            previous_valuation_quantity: existing.valuation_quantity,
            received_value_cents: incoming_value_cents_i64,
            value_cents: resulting_cents_i64,
            valuation_version: val_ver,
            on_hand: new_on_hand,
            unit_cost: blended_cost,
            status: next_status.to_string(),
        });
    }

    let id = nanoid_21();
    let status = normalize_incoming_status(
        input.incoming_status,
        input.expires_at,
        input.now,
        input.business_date,
    );
    tx.execute(
        "INSERT INTO inventory_lots (
            id, tenant_id, site_id, product_id, lot_number, expires_at,
            on_hand, unit_cost, carrying_value_cents, valuation_quantity,
            status, received_at, notes, sync_status, sync_version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'pending', 0, ?12, ?12)",
        params![
            id,
            input.tenant_id,
            input.site_id,
            input.product_id,
            input.lot_number,
            input.expires_at,
            received_qty,
            incoming_unit_cost,
            incoming_value_cents_i64,
            received_qty,
            status,
            input.now,
            input.notes,
        ],
    )?;
    Ok(ReceiveLotResult {
        lot_id: id,
        created: true,
        expires_at: input.expires_at.map(ToString::to_string),
        previous_on_hand: None,
        previous_unit_cost: None,
        previous_status: None,
        previous_value_cents: None,
        previous_valuation_quantity: None,
        received_value_cents: incoming_value_cents_i64,
        value_cents: incoming_value_cents_i64,
        valuation_version: 0,
        on_hand: received_qty,
        unit_cost: incoming_unit_cost,
        status: status.to_string(),
    })
}

#[derive(Debug, Clone)]
pub(crate) struct ExactLotAllocation {
    pub lot_id: String,
    pub quantity: f64,
}

#[derive(Debug, Clone)]
pub(crate) struct ExactLotConsumption {
    pub lot_id: String,
    pub lot_number: String,
    pub expires_at: Option<String>,
    pub source_status: String,
    pub quantity: f64,
    pub unit_cost: f64,
    pub total_cost: f64,
}

pub(crate) fn consume_exact_inventory_lots_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    allocations: &[ExactLotAllocation],
    now: &str,
    business_date: Option<&str>,
) -> Result<Vec<ExactLotConsumption>, InventoryLotsError> {
    if allocations.is_empty() {
        return Err(InventoryLotsError::BadRequest {
            error_code: "LOT_ALLOCATION_REQUIRED",
            message: "Select at least one exact lot allocation".to_string(),
            details: None,
        });
    }
    let mut seen = HashSet::new();
    for alloc in allocations {
        if !seen.insert(alloc.lot_id.as_str()) {
            return Err(InventoryLotsError::BadRequest {
                error_code: "LOT_ALLOCATION_DUPLICATE",
                message: "A lot can only appear once in the same stock mutation".to_string(),
                details: None,
            });
        }
        if !alloc.quantity.is_finite() || alloc.quantity <= EPSILON {
            return Err(InventoryLotsError::BadRequest {
                error_code: "LOT_QUANTITY_INVALID",
                message: "Every lot allocation must have a finite positive quantity".to_string(),
                details: Some(json!({ "lotId": alloc.lot_id, "quantity": alloc.quantity })),
            });
        }
    }

    let mut out = Vec::with_capacity(allocations.len());
    for alloc in allocations {
        let lot = tx
            .query_row(
                "SELECT id, site_id, product_id, lot_number, expires_at, on_hand, unit_cost,
                        carrying_value_cents, valuation_quantity, valuation_version, status, sync_version
                 FROM inventory_lots
                 WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 AND id = ?4
                 LIMIT 1",
                params![tenant_id, site_id, product_id, alloc.lot_id],
                |r| {
                    Ok(StoredLotRow {
                        id: r.get(0)?,
                        site_id: r.get(1)?,
                        product_id: r.get(2)?,
                        lot_number: r.get(3)?,
                        expires_at: r.get(4)?,
                        on_hand: r.get(5)?,
                        unit_cost: r.get(6)?,
                        carrying_value_cents: r.get(7)?,
                        valuation_quantity: r.get(8)?,
                        valuation_version: r.get(9)?,
                        status: r.get(10)?,
                        sync_version: r.get(11)?,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| InventoryLotsError::NotFound {
                error_code: "LOT_NOT_FOUND",
                message: "The selected lot was not found for this tenant, site, and product"
                    .to_string(),
                details: Some(json!({ "lotId": alloc.lot_id })),
            })?;

        if !lot.on_hand.is_finite() || lot.on_hand < 0.0 {
            return Err(InventoryLotsError::Conflict {
                error_code: "LOT_STOCK_INCONSISTENT",
                message: "Stored exact-lot quantity must be finite and non-negative".to_string(),
                details: Some(json!({ "lotId": lot.id })),
            });
        }
        if lot.on_hand + EPSILON < alloc.quantity {
            return Err(InventoryLotsError::Conflict {
                error_code: "LOT_INSUFFICIENT_STOCK",
                message: "The selected lot does not have enough on-hand quantity".to_string(),
                details: Some(json!({
                    "lotId": lot.id,
                    "lotNumber": lot.lot_number,
                    "available": lot.on_hand,
                    "requested": alloc.quantity,
                })),
            });
        }
        let Some(unit_cost) = try_round_money_to_safe_cents(lot.unit_cost) else {
            return Err(InventoryLotsError::Conflict {
                error_code: "LOT_COST_INVALID",
                message: "The stored lot cost is outside the exact supported cent range"
                    .to_string(),
                details: Some(json!({ "lotId": lot.id })),
            });
        };
        if unit_cost < 0.0 {
            return Err(InventoryLotsError::Conflict {
                error_code: "LOT_COST_INVALID",
                message: "The stored lot cost is outside the exact supported cent range"
                    .to_string(),
                details: Some(json!({ "lotId": lot.id })),
            });
        }

        let source_status = match lot.status.as_str() {
            "quarantined" | "expired" | "recalled" => lot.status.as_str(),
            _ if is_lot_expired_at(lot.expires_at.as_deref(), now, business_date) => "expired",
            _ if lot.on_hand <= EPSILON => "depleted",
            _ => "active",
        };
        let raw_next = lot.on_hand - alloc.quantity;
        let new_on_hand = if raw_next <= EPSILON {
            0.0
        } else {
            round_quantity(raw_next, 12)
        };
        if lot.carrying_value_cents.is_some() && lot.valuation_quantity != Some(lot.on_hand) {
            return Err(InventoryLotsError::Conflict {
                error_code: "LOT_COST_INVALID",
                message: "Lot value has a stale quantity basis".to_string(),
                details: None,
            });
        }
        let total_cents = match lot.carrying_value_cents {
            Some(c) => i128::from(c),
            None => legacy_inventory_value_cents(lot.on_hand, unit_cost)?,
        };
        let consumed_qty = if new_on_hand == 0.0 {
            lot.on_hand
        } else {
            alloc.quantity.min(lot.on_hand)
        };
        let consumed_cents = allocate_inventory_value_cents(total_cents, lot.on_hand, consumed_qty)
            .ok_or_else(|| InventoryLotsError::BadRequest {
                error_code: "LOT_COST_INVALID",
                message: "Lot value allocation failed".to_string(),
                details: None,
            })?;
        let remaining_cents = total_cents - consumed_cents;
        let consumed_value = from_cents_f64(consumed_cents)?;
        let _ = from_cents_f64(remaining_cents)?;
        let remaining_cents_i64 =
            i64::try_from(remaining_cents).map_err(|_| InventoryLotsError::BadRequest {
                error_code: "LOT_COST_INVALID",
                message: "Lot remaining value overflow".to_string(),
                details: None,
            })?;

        let status = match source_status {
            "quarantined" | "expired" | "recalled" => source_status,
            _ if new_on_hand == 0.0 => "depleted",
            _ => "active",
        };
        let next_sync_version = lot.sync_version.unwrap_or(0) + 1;

        let mut p: Vec<SqlValue> = vec![
            SqlValue::Real(new_on_hand),
            SqlValue::Integer(remaining_cents_i64),
            SqlValue::Real(new_on_hand),
            SqlValue::Text(status.to_string()),
            SqlValue::Integer(next_sync_version),
            SqlValue::Text(now.to_string()),
            SqlValue::Text(lot.id.clone()),
            SqlValue::Text(tenant_id.to_string()),
            SqlValue::Real(lot.on_hand),
            SqlValue::Real(lot.unit_cost),
            SqlValue::Text(lot.status.clone()),
        ];
        let carrying_pred = match lot.carrying_value_cents {
            Some(c) => {
                p.push(SqlValue::Integer(c));
                format!("carrying_value_cents = ?{}", p.len())
            }
            None => "carrying_value_cents IS NULL".to_string(),
        };
        let sv_pred = match lot.sync_version {
            Some(v) => {
                p.push(SqlValue::Integer(v));
                format!("sync_version = ?{}", p.len())
            }
            None => "sync_version IS NULL".to_string(),
        };
        let exp_pred = match &lot.expires_at {
            Some(e) => {
                p.push(SqlValue::Text(e.clone()));
                format!("expires_at = ?{}", p.len())
            }
            None => "expires_at IS NULL".to_string(),
        };
        let changed = tx.execute(
            &format!(
                "UPDATE inventory_lots
                 SET on_hand = ?1,
                     carrying_value_cents = ?2,
                     valuation_quantity = ?3,
                     status = ?4,
                     sync_status = 'pending',
                     sync_version = ?5,
                     updated_at = ?6
                 WHERE id = ?7
                   AND tenant_id = ?8
                   AND on_hand = ?9
                   AND unit_cost = ?10
                   AND status = ?11
                   AND {carrying_pred}
                   AND {sv_pred}
                   AND {exp_pred}"
            ),
            params_from_iter(p.iter()),
        )?;
        if changed != 1 {
            return Err(InventoryLotsError::Conflict {
                error_code: "LOT_STALE_STOCK",
                message: "The lot quantity changed while the operation was being recorded"
                    .to_string(),
                details: Some(json!({ "lotId": lot.id })),
            });
        }

        out.push(ExactLotConsumption {
            lot_id: lot.id,
            lot_number: lot.lot_number,
            expires_at: lot.expires_at,
            source_status: source_status.to_string(),
            quantity: alloc.quantity,
            unit_cost,
            total_cost: consumed_value,
        });
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn restore_exact_inventory_lot_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    lot_id: &str,
    quantity: f64,
    unit_cost: Option<f64>,
    total_cost: Option<f64>,
    incoming_status: Option<&str>,
    now: &str,
    business_date: Option<&str>,
) -> Result<(), InventoryLotsError> {
    let lot = tx
        .query_row(
            "SELECT id, site_id, product_id, lot_number, expires_at, on_hand, unit_cost,
                    carrying_value_cents, valuation_quantity, valuation_version, status, sync_version
             FROM inventory_lots
             WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3 AND product_id = ?4
             LIMIT 1",
            params![lot_id, tenant_id, site_id, product_id],
            |r| {
                Ok(StoredLotRow {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    product_id: r.get(2)?,
                    lot_number: r.get(3)?,
                    expires_at: r.get(4)?,
                    on_hand: r.get(5)?,
                    unit_cost: r.get(6)?,
                    carrying_value_cents: r.get(7)?,
                    valuation_quantity: r.get(8)?,
                    valuation_version: r.get(9)?,
                    status: r.get(10)?,
                    sync_version: r.get(11)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| InventoryLotsError::NotFound {
            error_code: "LOT_NOT_FOUND",
            message: "The exact lot to restore no longer exists".to_string(),
            details: Some(json!({ "lotId": lot_id })),
        })?;

    if !lot.on_hand.is_finite() || lot.on_hand < 0.0 || !quantity.is_finite() || quantity <= EPSILON
    {
        return Err(InventoryLotsError::BadRequest {
            error_code: "LOT_QUANTITY_INVALID",
            message: "Lot restoration quantity must be finite and positive".to_string(),
            details: Some(json!({ "lotId": lot_id })),
        });
    }
    let existing_unit_cost = round_lot_money(lot.unit_cost)?;
    let restored_unit_cost = match unit_cost {
        Some(u) => Some(round_lot_money(u)?),
        None => None,
    };
    let next_on_hand = round_quantity(lot.on_hand + quantity, 12);
    if !next_on_hand.is_finite() {
        return Err(InventoryLotsError::BadRequest {
            error_code: "LOT_QUANTITY_INVALID",
            message: "Lot restoration would produce a non-finite on-hand quantity".to_string(),
            details: Some(json!({ "lotId": lot_id })),
        });
    }
    let next_status = if lot.status == "recalled" || incoming_status == Some("recalled") {
        "recalled"
    } else if lot.status == "quarantined" || incoming_status == Some("quarantined") {
        "quarantined"
    } else if lot.status == "expired"
        || incoming_status == Some("expired")
        || is_lot_expired_at(lot.expires_at.as_deref(), now, business_date)
    {
        "expired"
    } else {
        "active"
    };

    if lot.carrying_value_cents.is_some() && lot.valuation_quantity != Some(lot.on_hand) {
        return Err(InventoryLotsError::Conflict {
            error_code: "LOT_COST_INVALID",
            message: "Lot value has a stale quantity basis".to_string(),
            details: None,
        });
    }
    let previous_cents = match lot.carrying_value_cents {
        Some(c) => i128::from(c),
        None => legacy_inventory_value_cents(lot.on_hand, existing_unit_cost)?,
    };
    let received_cents = match total_cost {
        Some(tc) => {
            if !tc.is_finite() || tc < 0.0 {
                return Err(InventoryLotsError::BadRequest {
                    error_code: "LOT_COST_INVALID",
                    message: "Lot carrying value cannot be negative".to_string(),
                    details: None,
                });
            }
            to_cents_i128(tc).ok_or_else(|| InventoryLotsError::BadRequest {
                error_code: "LOT_COST_INVALID",
                message: "Lot value cannot be represented safely".to_string(),
                details: None,
            })?
        }
        None => legacy_inventory_value_cents(
            quantity,
            restored_unit_cost.unwrap_or(existing_unit_cost),
        )?,
    };
    let next_cents = previous_cents + received_cents;
    let next_value = from_cents_f64(next_cents)?;
    let next_cents_i64 = i64::try_from(next_cents).map_err(|_| InventoryLotsError::Conflict {
        error_code: "LOT_COST_INVALID",
        message: "Lot value cannot be represented safely".to_string(),
        details: None,
    })?;
    let next_unit_cost = if total_cost.is_some() || restored_unit_cost.is_some() {
        round_lot_money(next_value / next_on_hand)?
    } else {
        existing_unit_cost
    };
    let next_sync_version = lot.sync_version.unwrap_or(0) + 1;

    let mut p: Vec<SqlValue> = vec![
        SqlValue::Real(next_on_hand),
        SqlValue::Real(next_unit_cost),
        SqlValue::Integer(next_cents_i64),
        SqlValue::Real(next_on_hand),
        SqlValue::Text(next_status.to_string()),
        SqlValue::Integer(next_sync_version),
        SqlValue::Text(now.to_string()),
        SqlValue::Text(lot.id.clone()),
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Real(lot.on_hand),
        SqlValue::Real(lot.unit_cost),
        SqlValue::Text(lot.status.clone()),
    ];
    let carrying_pred = match lot.carrying_value_cents {
        Some(c) => {
            p.push(SqlValue::Integer(c));
            format!("carrying_value_cents = ?{}", p.len())
        }
        None => "carrying_value_cents IS NULL".to_string(),
    };
    let sv_pred = match lot.sync_version {
        Some(v) => {
            p.push(SqlValue::Integer(v));
            format!("sync_version = ?{}", p.len())
        }
        None => "sync_version IS NULL".to_string(),
    };
    let exp_pred = match &lot.expires_at {
        Some(e) => {
            p.push(SqlValue::Text(e.clone()));
            format!("expires_at = ?{}", p.len())
        }
        None => "expires_at IS NULL".to_string(),
    };
    let changed = tx.execute(
        &format!(
            "UPDATE inventory_lots
             SET on_hand = ?1,
                 unit_cost = ?2,
                 carrying_value_cents = ?3,
                 valuation_quantity = ?4,
                 status = ?5,
                 sync_status = 'pending',
                 sync_version = ?6,
                 updated_at = ?7
             WHERE id = ?8
               AND tenant_id = ?9
               AND on_hand = ?10
               AND unit_cost = ?11
               AND status = ?12
               AND {carrying_pred}
               AND {sv_pred}
               AND {exp_pred}"
        ),
        params_from_iter(p.iter()),
    )?;
    if changed != 1 {
        return Err(InventoryLotsError::Conflict {
            error_code: "LOT_STALE_STOCK",
            message: "The lot quantity changed while the restoration was being recorded"
                .to_string(),
            details: Some(json!({ "lotId": lot.id })),
        });
    }
    Ok(())
}

pub(crate) fn enqueue_inventory_lot_snapshots_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: &str,
    operation_id: &str,
    idempotency_key: &str,
    lot_ids: &[String],
    evidence: &Map<String, Value>,
) -> Result<(), DbError> {
    let mut seen = HashSet::new();
    for lot_id in lot_ids {
        if !seen.insert(lot_id.as_str()) {
            continue;
        }
        let row: Option<Value> = tx
            .query_row(
                "SELECT id, site_id, product_id, lot_number, expires_at, on_hand, unit_cost,
                        status, received_at, notes, sync_version, created_at, updated_at
                 FROM inventory_lots
                 WHERE tenant_id = ?1 AND id = ?2
                 LIMIT 1",
                params![tenant_id, lot_id],
                |r| {
                    let mut m = Map::new();
                    m.insert("id".into(), json!(r.get::<_, String>(0)?));
                    m.insert("siteId".into(), json!(r.get::<_, String>(1)?));
                    m.insert("productId".into(), json!(r.get::<_, String>(2)?));
                    m.insert("lotNumber".into(), json!(r.get::<_, String>(3)?));
                    m.insert("expiresAt".into(), json!(r.get::<_, Option<String>>(4)?));
                    m.insert("onHand".into(), json!(r.get::<_, f64>(5)?));
                    m.insert("unitCost".into(), json!(r.get::<_, f64>(6)?));
                    m.insert("status".into(), json!(r.get::<_, String>(7)?));
                    m.insert("receivedAt".into(), json!(r.get::<_, String>(8)?));
                    m.insert("notes".into(), json!(r.get::<_, Option<String>>(9)?));
                    m.insert("syncVersion".into(), json!(r.get::<_, Option<i64>>(10)?));
                    m.insert("createdAt".into(), json!(r.get::<_, String>(11)?));
                    m.insert("updatedAt".into(), json!(r.get::<_, String>(12)?));
                    for (k, v) in evidence {
                        m.insert(k.clone(), v.clone());
                    }
                    Ok(Value::Object(m))
                },
            )
            .optional()?;
        if let Some(payload) = row {
            enqueue_sync_in_tx(
                tx,
                &EnqueueSyncArgs {
                    tenant_id,
                    device_id: Some(device_id),
                    operation_id: Some(operation_id),
                    idempotency_key: Some(idempotency_key),
                    entity_type: "inventory_lots",
                    entity_id: lot_id,
                    operation: "update",
                    data: &payload,
                },
            )?;
        }
    }
    Ok(())
}

// ============================================================================
// Pharmacy lot event / recall / FNE helpers for `inventoryLots.receive`
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn write_inventory_lot_event_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: &str,
    operation_id: &str,
    idempotency_key: &str,
    site_id: &str,
    product_id: &str,
    lot_id: &str,
    event_type: &str,
    previous_status: Option<&str>,
    next_status: &str,
    quantity_snapshot: f64,
    reason: &str,
    reference_type: Option<&str>,
    reference_id: Option<&str>,
    actor_id: &str,
    occurred_at: &str,
) -> Result<(), DbError> {
    let id = nanoid_21();
    tx.execute(
        "INSERT INTO inventory_lot_events (
            id, tenant_id, site_id, product_id, lot_id, event_type,
            previous_status, next_status, quantity_snapshot, reason,
            reference_type, reference_id, actor_id, occurred_at, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14)",
        params![
            id,
            tenant_id,
            site_id,
            product_id,
            lot_id,
            event_type,
            previous_status,
            next_status,
            quantity_snapshot,
            reason,
            reference_type,
            reference_id,
            actor_id,
            occurred_at,
        ],
    )?;
    let data = json!({
        "id": id,
        "tenantId": tenant_id,
        "siteId": site_id,
        "productId": product_id,
        "lotId": lot_id,
        "eventType": event_type,
        "previousStatus": previous_status,
        "nextStatus": next_status,
        "quantitySnapshot": quantity_snapshot,
        "reason": reason,
        "referenceType": reference_type,
        "referenceId": reference_id,
        "actorId": actor_id,
        "occurredAt": occurred_at,
    });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            device_id: Some(device_id),
            operation_id: Some(operation_id),
            idempotency_key: Some(idempotency_key),
            entity_type: "inventory_lot_events",
            entity_id: &id,
            operation: "create",
            data: &data,
        },
    )?;
    Ok(())
}

fn find_active_recall_overlays_for_lot(
    tx: &Transaction<'_>,
    tenant_id: &str,
    lot_id: &str,
) -> Result<Vec<(String, String)>, DbError> {
    let lot_info: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT l.product_id, p.sanitary_registration_normalized
             FROM inventory_lots l
             INNER JOIN pharmacy_product_profiles p
               ON p.product_id = l.product_id AND p.tenant_id = ?1
             WHERE l.id = ?2 AND l.tenant_id = ?1
             LIMIT 1",
            params![tenant_id, lot_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((product_id, sanitary_reg)) = lot_info else {
        return Ok(Vec::new());
    };
    let sanitary_reg = sanitary_reg.filter(|s| !s.is_empty());
    let mut stmt = tx.prepare(
        "SELECT id, reason
         FROM pharmacy_recalls
         WHERE tenant_id = ?1
           AND status = 'active'
           AND (
             (scope_type = 'lot' AND lot_id = ?2)
             OR (scope_type = 'product' AND product_id = ?3)
             OR (?4 IS NOT NULL AND scope_type = 'sanitary_registration' AND sanitary_registration = ?4)
           )
         ORDER BY initiated_at ASC, id ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, lot_id, product_id, sanitary_reg], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[allow(clippy::too_many_arguments)]
fn apply_recall_custody_overlays_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: &str,
    operation_id: &str,
    idempotency_key: &str,
    lot_id: &str,
    overlays: &[(String, String)],
    actor_id: &str,
    occurred_at: &str,
) -> Result<String, InventoryLotsError> {
    for (recall_id, reason) in overlays {
        let lot: Option<(String, String, f64, String, Option<i64>)> = tx
            .query_row(
                "SELECT site_id, product_id, on_hand, status, sync_version
                 FROM inventory_lots
                 WHERE id = ?1 AND tenant_id = ?2
                 LIMIT 1",
                params![lot_id, tenant_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((site_id, product_id, on_hand, status, sync_version)) = lot else {
            return Err(InventoryLotsError::Conflict {
                error_code: "LOT_STOCK_INCONSISTENT",
                message: "Transfer destination lot disappeared before recall inheritance"
                    .to_string(),
                details: Some(json!({ "lotId": lot_id })),
            });
        };
        let existing_link: Option<String> = tx
            .query_row(
                "SELECT recall_id FROM pharmacy_recall_lots
                 WHERE tenant_id = ?1 AND recall_id = ?2 AND lot_id = ?3
                 LIMIT 1",
                params![tenant_id, recall_id, lot_id],
                |r| r.get(0),
            )
            .optional()?;
        if existing_link.is_none() {
            tx.execute(
                "INSERT INTO pharmacy_recall_lots (recall_id, lot_id, tenant_id, previous_status, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![recall_id, lot_id, tenant_id, status, occurred_at],
            )?;
            let entity_id = format!("{recall_id}:{lot_id}");
            let data = json!({
                "recallId": recall_id,
                "lotId": lot_id,
                "previousStatus": status,
            });
            enqueue_sync_in_tx(
                tx,
                &EnqueueSyncArgs {
                    tenant_id,
                    device_id: Some(device_id),
                    operation_id: Some(operation_id),
                    idempotency_key: Some(idempotency_key),
                    entity_type: "pharmacy_recall_lots",
                    entity_id: &entity_id,
                    operation: "create",
                    data: &data,
                },
            )?;
        } else if status == "recalled" {
            continue;
        }

        let next_sv = sync_version.unwrap_or(0) + 1;
        let changed = match sync_version {
            Some(sv) => tx.execute(
                "UPDATE inventory_lots
                 SET status = 'recalled', sync_status = 'pending', sync_version = ?1, updated_at = ?2
                 WHERE id = ?3 AND tenant_id = ?4 AND status = ?5 AND sync_version = ?6",
                params![next_sv, occurred_at, lot_id, tenant_id, status, sv],
            )?,
            None => tx.execute(
                "UPDATE inventory_lots
                 SET status = 'recalled', sync_status = 'pending', sync_version = ?1, updated_at = ?2
                 WHERE id = ?3 AND tenant_id = ?4 AND status = ?5 AND sync_version IS NULL",
                params![next_sv, occurred_at, lot_id, tenant_id, status],
            )?,
        };
        if changed != 1 {
            return Err(InventoryLotsError::Conflict {
                error_code: "PHARMACY_LOT_STATE_INVALID",
                message: "Transfer destination lot changed during recall inheritance".to_string(),
                details: Some(json!({ "lotId": lot_id, "recallId": recall_id })),
            });
        }
        write_inventory_lot_event_in_tx(
            tx,
            tenant_id,
            device_id,
            operation_id,
            idempotency_key,
            &site_id,
            &product_id,
            lot_id,
            "recall",
            Some(&status),
            "recalled",
            on_hand,
            reason,
            Some("pharmacy_recall"),
            Some(recall_id),
            actor_id,
            occurred_at,
        )?;
    }

    tx.query_row(
        "SELECT status FROM inventory_lots WHERE id = ?1 AND tenant_id = ?2",
        params![lot_id, tenant_id],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| InventoryLotsError::Conflict {
        error_code: "LOT_STOCK_INCONSISTENT",
        message: "Transfer destination lot is missing after recall inheritance".to_string(),
        details: Some(json!({ "lotId": lot_id })),
    })
}

fn has_active_fne_authorization_candidate(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    country_code: &str,
    business_date: &str,
) -> Result<bool, DbError> {
    let found: Option<String> = tx
        .query_row(
            "SELECT a.id
             FROM pharmacy_fne_authorizations a
             INNER JOIN users u
               ON u.id = a.responsible_user_id AND u.tenant_id = ?1 AND u.is_active = 1
             WHERE a.tenant_id = ?1
               AND a.country_code = ?2
               AND a.status = 'active'
               AND a.valid_from <= ?3
               AND (a.valid_until IS NULL OR a.valid_until >= ?3)
               AND (a.site_id IS NULL OR a.site_id = ?4)
             LIMIT 1",
            params![tenant_id, country_code, business_date, site_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

#[allow(clippy::too_many_arguments)]
fn append_fne_receipt_ledger_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    lot_id: &str,
    lot_number: &str,
    business_date: &str,
    quantity_delta: f64,
    actor_id: &str,
    notes: &str,
    occurred_at: &str,
) -> Result<(), DbError> {
    let delta = round_quantity(quantity_delta, 12);
    let lot_stock: f64 = tx.query_row(
        "SELECT COALESCE(SUM(on_hand), 0) FROM inventory_lots
         WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3",
        params![tenant_id, site_id, product_id],
        |r| r.get(0),
    )?;
    let balance_before = round_quantity(lot_stock - delta, 12);
    let prev_balance: Option<f64> = tx
        .query_row(
            "SELECT balance_after FROM pharmacy_fne_ledger
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3
             ORDER BY rowid DESC LIMIT 1",
            params![tenant_id, site_id, product_id],
            |r| r.get(0),
        )
        .optional()?;
    let ledger_before = prev_balance.unwrap_or(0.0);
    let gap = round_quantity(balance_before - ledger_before, 12);
    if gap != 0.0 {
        let gap_type = if prev_balance.is_none() && gap > 0.0 {
            "opening_balance"
        } else {
            "reconciliation"
        };
        tx.execute(
            "INSERT INTO pharmacy_fne_ledger (
                id, tenant_id, site_id, product_id, lot_id, lot_number,
                business_date, movement_type, quantity_delta, balance_after,
                fne_authorization_id, sale_id, evidence_id, retained_formula_digest,
                actor_id, notes, occurred_at, created_at
             ) VALUES (?1, ?2, ?3, ?4, NULL, NULL, ?5, ?6, ?7, ?8, NULL, NULL, NULL, NULL, ?9, NULL, ?10, ?10)",
            params![
                nanoid_21(),
                tenant_id,
                site_id,
                product_id,
                business_date,
                gap_type,
                gap,
                balance_before,
                actor_id,
                occurred_at,
            ],
        )?;
    }
    let balance_after = round_quantity(balance_before + delta, 12);
    tx.execute(
        "INSERT INTO pharmacy_fne_ledger (
            id, tenant_id, site_id, product_id, lot_id, lot_number,
            business_date, movement_type, quantity_delta, balance_after,
            fne_authorization_id, sale_id, evidence_id, retained_formula_digest,
            actor_id, notes, occurred_at, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'receipt', ?8, ?9, NULL, NULL, NULL, NULL, ?10, ?11, ?12, ?12)",
        params![
            nanoid_21(),
            tenant_id,
            site_id,
            product_id,
            lot_id,
            lot_number,
            business_date,
            delta,
            balance_after,
            actor_id,
            notes,
            occurred_at,
        ],
    )?;
    Ok(())
}

// ============================================================================
// 1. inventoryLots.receive
// ============================================================================

#[derive(Debug, Clone)]
pub struct ReceiveLotCommandInput {
    pub site_id: String,
    pub product_id: String,
    pub lot_number: String,
    pub expires_at: Option<String>,
    pub quantity: f64,
    pub unit_cost: f64,
    pub notes: Option<String>,
}

#[derive(Debug)]
pub enum ReceiveLotCommandOutcome {
    Executed(Box<ReceiveLotResult>),
    FallbackToFastify,
}

#[derive(Debug, Clone)]
pub struct LotCommandMeta<'a> {
    pub lookup: IdempotencyLookup<'a>,
    pub identity: CommandIdentity<'a>,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub operation_id: &'a str,
}

/// Checks before reserving an idempotency key whether `inventoryLots.receive`
/// must fall back to Fastify to verify a sealed pharmacy FNE authorization.
pub fn needs_fne_fastify_fallback(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
) -> Result<bool, InventoryLotsError> {
    let classification: Option<String> = conn
        .query_row(
            "SELECT classification FROM pharmacy_product_profiles
             WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
            params![tenant_id, product_id],
            |r| r.get(0),
        )
        .optional()?;
    if classification.as_deref() != Some("controlled") {
        return Ok(false);
    }
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let found: Option<String> = conn
        .query_row(
            "SELECT a.id
             FROM pharmacy_fne_authorizations a
             INNER JOIN users u
               ON u.id = a.responsible_user_id AND u.tenant_id = ?1 AND u.is_active = 1
             WHERE a.tenant_id = ?1
               AND a.country_code = ?2
               AND a.status = 'active'
               AND a.valid_from <= ?3
               AND (a.valid_until IS NULL OR a.valid_until >= ?3)
               AND (a.site_id IS NULL OR a.site_id = ?4)
             LIMIT 1",
            params![tenant_id, clock.country_code, clock.business_date, site_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

#[allow(clippy::too_many_arguments)]
pub fn receive_lot_command(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    device_id: &str,
    meta: &LotCommandMeta<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    input: &ReceiveLotCommandInput,
) -> Result<ReceiveLotCommandOutcome, InventoryLotsError> {
    let business_clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let now = business_clock.now_iso.clone();
    let received_qty = round_quantity(input.quantity, 12);
    let movement_id = nanoid_21();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, tenant_id, &business_clock, Utc::now())?;

    let active_site: Option<String> = tx
        .query_row(
            "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
            params![input.site_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if active_site.is_none() {
        return Err(InventoryLotsError::NotFound {
            error_code: "AUTHORITY_SITE_NOT_FOUND",
            message: "Inventory site was not found or is inactive for this tenant".to_string(),
            details: Some(json!({ "siteId": input.site_id })),
        });
    }

    struct ProdRow {
        tracks_lots: bool,
        catalog_type: String,
        pharmacy_product_id: Option<String>,
        pharmacy_classification: Option<String>,
    }
    let prod = tx
        .query_row(
            "SELECT p.tracks_lots, p.catalog_type, pp.product_id, pp.classification
             FROM products p
             LEFT JOIN pharmacy_product_profiles pp
               ON pp.product_id = p.id AND pp.tenant_id = ?2
             WHERE p.id = ?1 AND p.tenant_id = ?2
             LIMIT 1",
            params![input.product_id, tenant_id],
            |r| {
                Ok(ProdRow {
                    tracks_lots: r.get::<_, i64>(0)? != 0,
                    catalog_type: r.get(1)?,
                    pharmacy_product_id: r.get(2)?,
                    pharmacy_classification: r.get(3)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| InventoryLotsError::NotFound {
            error_code: "LOT_PRODUCT_NOT_FOUND",
            message: "Product not found for this tenant".to_string(),
            details: Some(json!({ "productId": input.product_id })),
        })?;

    if prod.catalog_type == "variant_parent" {
        return Err(InventoryLotsError::BadRequest {
            error_code: "PRODUCT_VARIANT_PARENT_NOT_SELLABLE",
            message: "A variant matrix parent cannot hold stock".to_string(),
            details: None,
        });
    }
    if !prod.tracks_lots {
        return Err(InventoryLotsError::BadRequest {
            error_code: "PRODUCT_LOT_TRACKING_REQUIRED",
            message: "Lot tracking must be enabled before receiving a lot".to_string(),
            details: Some(json!({ "productId": input.product_id })),
        });
    }

    if prod.pharmacy_classification.as_deref() == Some("controlled")
        && has_active_fne_authorization_candidate(
            &tx,
            tenant_id,
            &input.site_id,
            &business_clock.country_code,
            &business_clock.business_date,
        )?
    {
        // Controlled-medicine FNE authorization verification requires sealed pharmacy evidence keys.
        return Ok(ReceiveLotCommandOutcome::FallbackToFastify);
    }

    let previous_stock = get_product_stock_total_in_tx(&tx, tenant_id, &input.product_id)?;
    let mut lot = receive_inventory_lot_in_tx(
        &tx,
        &ReceiveInventoryLotParams {
            tenant_id,
            site_id: &input.site_id,
            product_id: &input.product_id,
            lot_number: &input.lot_number,
            expires_at: input.expires_at.as_deref(),
            quantity: input.quantity,
            unit_cost: input.unit_cost,
            total_cost: None,
            notes: input.notes.as_deref(),
            incoming_status: None,
            require_exact_expiry: false,
            now: &now,
            business_date: Some(&business_clock.business_date),
        },
    )?;

    if prod.pharmacy_product_id.is_some() {
        write_inventory_lot_event_in_tx(
            &tx,
            tenant_id,
            device_id,
            meta.operation_id,
            meta.lookup.idempotency_key,
            &input.site_id,
            &input.product_id,
            &lot.lot_id,
            "activation",
            lot.previous_status.as_deref(),
            &lot.status,
            lot.on_hand,
            input.notes.as_deref().unwrap_or("Inventory lot receipt"),
            Some("inventory_lot_receipt"),
            Some(&movement_id),
            actor_id,
            &now,
        )?;
        let overlays = find_active_recall_overlays_for_lot(&tx, tenant_id, &lot.lot_id)?;
        if !overlays.is_empty() {
            lot.status = apply_recall_custody_overlays_in_tx(
                &tx,
                tenant_id,
                device_id,
                meta.operation_id,
                meta.lookup.idempotency_key,
                &lot.lot_id,
                &overlays,
                actor_id,
                &now,
            )?;
        }
    }

    apply_inventory_balance_delta_full_in_tx(
        &tx,
        tenant_id,
        &input.site_id,
        &input.product_id,
        received_qty,
        0.0,
        None,
        true,
        false,
        &now,
    )?;

    if prod.pharmacy_classification.as_deref() == Some("controlled") {
        append_fne_receipt_ledger_in_tx(
            &tx,
            tenant_id,
            &input.site_id,
            &input.product_id,
            &lot.lot_id,
            &input.lot_number,
            &business_clock.business_date,
            received_qty,
            actor_id,
            input.notes.as_deref().unwrap_or("Inventory lot receipt"),
            &now,
        )?;
    }

    let new_stock = get_product_stock_total_in_tx(&tx, tenant_id, &input.product_id)?;
    let movement_notes = input
        .notes
        .clone()
        .unwrap_or_else(|| format!("Lot receipt {}", input.lot_number));
    tx.execute(
        "INSERT INTO inventory_movements (
            id, tenant_id, product_id, site_id, type,
            inventory_value_delta_cents, cogs_value_delta_cents,
            quantity, previous_stock, new_stock, reference, notes,
            created_by, sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, 'purchase', ?5, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'pending', 1, ?12)",
        params![
            movement_id,
            tenant_id,
            input.product_id,
            input.site_id,
            lot.received_value_cents,
            received_qty,
            previous_stock,
            new_stock,
            lot.lot_id,
            movement_notes,
            actor_id,
            now,
        ],
    )?;

    let before_val = json!({ "stock": previous_stock });
    let after_val = json!({ "stock": new_stock });
    let meta_val = json!({
        "source": "inventory_lot_receipt",
        "siteId": input.site_id,
        "lotId": lot.lot_id,
        "movementId": movement_id,
        "quantity": received_qty,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "inventory.adjust_stock",
            resource_type: "product",
            resource_id: &input.product_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(meta.operation_id),
            created_at: None,
        },
    )?;

    let lot_sync = json!({
        "id": lot.lot_id,
        "siteId": input.site_id,
        "productId": input.product_id,
        "lotNumber": input.lot_number,
        "onHand": lot.on_hand,
        "carryingValueCents": lot.value_cents,
        "valuationQuantity": lot.on_hand,
        "valuationVersion": lot.valuation_version,
        "unitCost": lot.unit_cost,
        "status": lot.status,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            device_id: Some(device_id),
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.lookup.idempotency_key),
            entity_type: "inventory_lots",
            entity_id: &lot.lot_id,
            operation: if lot.created { "create" } else { "update" },
            data: &lot_sync,
        },
    )?;

    let mov_sync = json!({
        "id": movement_id,
        "inventoryValueDeltaCents": lot.received_value_cents,
        "cogsValueDeltaCents": lot.received_value_cents,
        "productId": input.product_id,
        "lotId": lot.lot_id,
        "quantity": received_qty,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            device_id: Some(device_id),
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.lookup.idempotency_key),
            entity_type: "inventory_movements",
            entity_id: &movement_id,
            operation: "create",
            data: &mov_sync,
        },
    )?;

    let result_json = serde_json::to_value(&lot).unwrap_or(Value::Null);
    complete_command_in_tx(
        &tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &result_json,
    )?;
    tx.commit()?;
    Ok(ReceiveLotCommandOutcome::Executed(Box::new(lot)))
}

// ============================================================================
// 2. inventoryLots.adjustUntouchedUnitCost
// ============================================================================

#[derive(Debug, Clone)]
pub struct AdjustUntouchedUnitCostInput {
    pub lot_id: String,
    pub new_unit_cost: Option<f64>,
    pub new_total_value: Option<f64>,
    pub expected_version: i64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdjustUntouchedUnitCostResult {
    pub lot_id: String,
    pub lot_number: String,
    pub site_id: String,
    pub product_id: String,
    pub on_hand: f64,
    pub previous_unit_cost: f64,
    pub unit_cost: f64,
    pub previous_value_cents: i64,
    pub carrying_value_cents: i64,
    pub delta_cents: i64,
    pub movement_id: String,
}

fn is_lot_used_in(
    conn: &Connection,
    sql: &str,
    tenant_id: &str,
    lot_id: &str,
) -> Result<bool, DbError> {
    let found: Option<i64> = conn
        .query_row(sql, params![tenant_id, lot_id], |r| r.get(0))
        .optional()?;
    Ok(found.is_some())
}

fn find_linked_payable_invoice_id(
    conn: &Connection,
    tenant_id: &str,
    purchase_id: &str,
) -> Result<Option<String>, DbError> {
    let bridge: Option<String> = conn
        .query_row(
            "SELECT invoice_id FROM provider_payable_invoice_purchases
             WHERE tenant_id = ?1 AND purchase_id = ?2 LIMIT 1",
            params![tenant_id, purchase_id],
            |r| r.get(0),
        )
        .optional()?;
    if bridge.is_some() {
        return Ok(bridge);
    }
    Ok(conn
        .query_row(
            "SELECT id FROM provider_payable_invoices
             WHERE tenant_id = ?1 AND purchase_id = ?2 LIMIT 1",
            params![tenant_id, purchase_id],
            |r| r.get(0),
        )
        .optional()?)
}

fn get_untouched_lot_blocked_reason(
    tx: &Transaction<'_>,
    tenant_id: &str,
    lot: &StoredLotRow,
) -> Result<Option<&'static str>, DbError> {
    let mut stmt = tx.prepare(
        "SELECT pil.base_quantity, pil.total_cost_cents, p.id, p.status
         FROM purchase_item_lots pil
         INNER JOIN purchase_items pi ON pi.id = pil.purchase_item_id
         INNER JOIN purchases p ON p.id = pi.purchase_id AND p.tenant_id = ?1
         WHERE pil.tenant_id = ?1 AND pil.inventory_lot_id = ?2",
    )?;
    struct PurchaseLotRow {
        base_quantity: f64,
        total_cost_cents: Option<i64>,
        purchase_id: String,
        purchase_status: String,
    }
    let purchase_rows: Vec<PurchaseLotRow> = stmt
        .query_map(params![tenant_id, lot.id], |r| {
            Ok(PurchaseLotRow {
                base_quantity: r.get(0)?,
                total_cost_cents: r.get(1)?,
                purchase_id: r.get(2)?,
                purchase_status: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if lot.status == "recalled"
        || is_lot_used_in(
            tx,
            "SELECT 1 FROM pharmacy_recall_lots WHERE tenant_id = ?1 AND lot_id = ?2 LIMIT 1",
            tenant_id,
            &lot.id,
        )?
    {
        return Ok(Some("recalled"));
    }
    if purchase_rows.len() == 1 && purchase_rows[0].purchase_status == "voided" {
        return Ok(Some("voided_purchase"));
    }

    let mut count_stmt = tx.prepare(
        "SELECT s.status, ci.expected_quantity, ci.counted_quantity, ci.applied_value_delta_cents
         FROM inventory_count_identities ci
         INNER JOIN inventory_count_lines cl ON cl.id = ci.line_id AND cl.tenant_id = ?1
         INNER JOIN inventory_count_sessions s ON s.id = cl.session_id AND s.tenant_id = ?1
         WHERE ci.tenant_id = ?1 AND ci.kind = 'lots' AND ci.source_id = ?2",
    )?;
    struct CountRow {
        status: String,
        expected: f64,
        counted: Option<f64>,
        delta_cents: Option<i64>,
    }
    let count_rows: Vec<CountRow> = count_stmt
        .query_map(params![tenant_id, lot.id], |r| {
            Ok(CountRow {
                status: r.get(0)?,
                expected: r.get(1)?,
                counted: r.get(2)?,
                delta_cents: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_approved_variance = count_rows.iter().any(|row| {
        row.status == "approved"
            && (row
                .counted
                .is_some_and(|c| (c - row.expected).abs() > QUANTITY_EPSILON)
                || row.delta_cents.is_some_and(|d| d != 0))
    });

    if has_approved_variance
        || is_lot_used_in(
            tx,
            "SELECT 1 FROM sale_item_lots WHERE tenant_id = ?1 AND lot_id = ?2 LIMIT 1",
            tenant_id,
            &lot.id,
        )?
        || is_lot_used_in(
            tx,
            "SELECT 1 FROM transfer_order_item_lots
             WHERE tenant_id = ?1 AND (source_lot_id = ?2 OR destination_lot_id = ?2) LIMIT 1",
            tenant_id,
            &lot.id,
        )?
        || is_lot_used_in(
            tx,
            "SELECT 1 FROM inventory_transformation_inputs WHERE tenant_id = ?1 AND lot_id = ?2 LIMIT 1",
            tenant_id,
            &lot.id,
        )?
        || is_lot_used_in(
            tx,
            "SELECT 1 FROM inventory_transformation_outputs WHERE tenant_id = ?1 AND lot_id = ?2 LIMIT 1",
            tenant_id,
            &lot.id,
        )?
        || is_lot_used_in(
            tx,
            "SELECT 1 FROM pharmacy_lot_fractionations
             WHERE tenant_id = ?1 AND (source_lot_id = ?2 OR target_lot_id = ?2) LIMIT 1",
            tenant_id,
            &lot.id,
        )?
    {
        return Ok(Some("consumed"));
    }

    if count_rows
        .iter()
        .any(|row| row.status != "approved" && row.status != "rejected")
    {
        return Ok(Some("active_count"));
    }
    if lot.status != "active" || !lot.on_hand.is_finite() || lot.on_hand <= 0.0 {
        return Ok(Some("not_active"));
    }
    let (Some(_), Some(val_qty)) = (lot.carrying_value_cents, lot.valuation_quantity) else {
        return Ok(Some("legacy_valuation_unadopted"));
    };

    let mut direct_stmt = tx.prepare(
        "SELECT quantity FROM inventory_movements
         WHERE tenant_id = ?1 AND product_id = ?2 AND type = 'purchase' AND reference = ?3",
    )?;
    let direct_qtys: Vec<f64> = direct_stmt
        .query_map(params![tenant_id, lot.product_id, lot.id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;

    let mut received_qtys: Vec<f64> = purchase_rows.iter().map(|r| r.base_quantity).collect();
    received_qtys.extend(direct_qtys);
    if received_qtys.len() > 1 {
        return Ok(Some("blended_lot"));
    }
    let received_qty = received_qtys.first().copied();
    if let Some(rq) = received_qty
        && rq - lot.on_hand > QUANTITY_EPSILON
    {
        return Ok(Some("consumed"));
    }
    let Some(rq) = received_qty else {
        return Ok(Some("origin_not_verifiable"));
    };
    if (val_qty - lot.on_hand).abs() > QUANTITY_EPSILON || lot.on_hand - rq > QUANTITY_EPSILON {
        return Ok(Some("origin_not_verifiable"));
    }
    let Some(origin) = purchase_rows.first() else {
        return Ok(None);
    };
    if origin.total_cost_cents.is_none() {
        return Ok(Some("legacy_valuation_unadopted"));
    }
    if find_linked_payable_invoice_id(tx, tenant_id, &origin.purchase_id)?.is_some() {
        return Ok(Some("payable_linked"));
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
pub fn adjust_untouched_lot_unit_cost(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    device_id: &str,
    meta: &LotCommandMeta<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    input: &AdjustUntouchedUnitCostInput,
) -> Result<AdjustUntouchedUnitCostResult, InventoryLotsError> {
    let business_clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let now = business_clock.now_iso.clone();
    let reason = input.reason.trim().to_string();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, tenant_id, &business_clock, Utc::now())?;

    let lot = tx
        .query_row(
            "SELECT id, site_id, product_id, lot_number, expires_at, on_hand, unit_cost,
                    carrying_value_cents, valuation_quantity, valuation_version, status, sync_version
             FROM inventory_lots
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![input.lot_id, tenant_id],
            |r| {
                Ok(StoredLotRow {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    product_id: r.get(2)?,
                    lot_number: r.get(3)?,
                    expires_at: r.get(4)?,
                    on_hand: r.get(5)?,
                    unit_cost: r.get(6)?,
                    carrying_value_cents: r.get(7)?,
                    valuation_quantity: r.get(8)?,
                    valuation_version: r.get(9)?,
                    status: r.get(10)?,
                    sync_version: r.get(11)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| InventoryLotsError::NotFound {
            error_code: "LOT_NOT_FOUND",
            message: "Inventory lot not found for this tenant".to_string(),
            details: Some(json!({ "lotId": input.lot_id })),
        })?;

    if let Some(blocked_reason) = get_untouched_lot_blocked_reason(&tx, tenant_id, &lot)? {
        return Err(match blocked_reason {
            "consumed" => InventoryLotsError::Conflict {
                error_code: "LOT_UNIT_COST_ADJUSTMENT_CONSUMED",
                message: "This lot already has sales, transfers, returns, or count variances"
                    .to_string(),
                details: Some(json!({ "lotId": lot.id, "blockedReason": blocked_reason })),
            },
            "payable_linked" => InventoryLotsError::BadRequest {
                error_code: "LOT_UNIT_COST_ADJUSTMENT_PAYABLE_LINKED",
                message:
                    "Cannot adjust unit cost for a lot whose purchase is linked to a supplier invoice"
                        .to_string(),
                details: Some(json!({ "lotId": lot.id, "blockedReason": blocked_reason })),
            },
            _ => InventoryLotsError::Conflict {
                error_code: "LOT_UNIT_COST_ADJUSTMENT_BLOCKED",
                message: "This lot is not eligible for a direct unit cost adjustment".to_string(),
                details: Some(json!({ "lotId": lot.id, "blockedReason": blocked_reason })),
            },
        });
    }

    let old_value_cents = lot.carrying_value_cents.unwrap_or(0);
    let value_opt = match input.new_total_value {
        Some(v) => Some(round_lot_money(v)?),
        None => None,
    };
    let raw_unit = match value_opt {
        Some(v) => v / lot.on_hand,
        None => input.new_unit_cost.unwrap_or(f64::NAN),
    };
    let new_unit_cost = round_lot_money(raw_unit)?;
    let new_value_cents_i128 = match value_opt {
        Some(v) => to_cents_i128(v).ok_or_else(|| InventoryLotsError::BadRequest {
            error_code: "LOT_COST_INVALID",
            message: "Lot cost must fit the exact supported cent range".to_string(),
            details: Some(json!({ "lotId": lot.id })),
        })?,
        None => legacy_inventory_value_cents(lot.on_hand, new_unit_cost)?,
    };
    let new_value_cents =
        i64::try_from(new_value_cents_i128).map_err(|_| InventoryLotsError::BadRequest {
            error_code: "LOT_COST_INVALID",
            message: "Lot cost must fit the exact supported cent range".to_string(),
            details: Some(json!({ "lotId": lot.id })),
        })?;

    let is_unchanged = if input.new_total_value.is_none() {
        new_unit_cost == round_money(lot.unit_cost)
    } else {
        new_value_cents == old_value_cents
    };
    if is_unchanged {
        return Err(InventoryLotsError::BadRequest {
            error_code: "LOT_UNIT_COST_UNCHANGED",
            message: "The correction matches the current lot cost".to_string(),
            details: Some(json!({
                "lotId": lot.id,
                "unitCost": lot.unit_cost,
                "carryingValueCents": old_value_cents,
            })),
        });
    }

    let delta_cents = new_value_cents - old_value_cents;
    let next_sv = lot.sync_version.unwrap_or(0) + 1;
    let changed = tx.execute(
        "UPDATE inventory_lots
         SET unit_cost = ?1,
             carrying_value_cents = ?2,
             valuation_quantity = ?3,
             sync_status = 'pending',
             sync_version = ?4,
             updated_at = ?5
         WHERE id = ?6 AND tenant_id = ?7 AND valuation_version = ?8",
        params![
            new_unit_cost,
            new_value_cents,
            lot.on_hand,
            next_sv,
            now,
            lot.id,
            tenant_id,
            input.expected_version,
        ],
    )?;
    if changed != 1 {
        return Err(InventoryLotsError::Conflict {
            error_code: "STALE_VERSION",
            message: format!(
                "Stale inventory_lot version: no row matched version {}",
                input.expected_version
            ),
            details: Some(json!({
                "entity": "inventory_lot",
                "suppliedVersion": input.expected_version,
            })),
        });
    }

    let updated_version: i64 = tx
        .query_row(
            "SELECT valuation_version FROM inventory_lots WHERE id = ?1 AND tenant_id = ?2",
            params![lot.id, tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(lot.valuation_version);

    let current_total_stock = get_product_stock_total_in_tx(&tx, tenant_id, &lot.product_id)?;
    let movement_id = nanoid_21();
    let movement_ref = format!("{LOT_COST_ADJUSTMENT_REFERENCE_PREFIX}{}", lot.id);
    tx.execute(
        "INSERT INTO inventory_movements (
            id, tenant_id, product_id, site_id, type, quantity,
            previous_stock, new_stock, inventory_value_delta_cents, cogs_value_delta_cents,
            reference, notes, created_by, sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, 'adjustment', 0, ?5, ?5, ?6, ?6, ?7, ?8, ?9, 'pending', 1, ?10)",
        params![
            movement_id,
            tenant_id,
            lot.product_id,
            lot.site_id,
            current_total_stock,
            delta_cents,
            movement_ref,
            reason,
            actor_id,
            now,
        ],
    )?;

    let before_val = json!({
        "unitCost": lot.unit_cost,
        "carryingValueCents": old_value_cents,
        "onHand": lot.on_hand,
    });
    let after_val = json!({
        "unitCost": new_unit_cost,
        "carryingValueCents": new_value_cents,
        "onHand": lot.on_hand,
    });
    let meta_val = json!({
        "lotNumber": lot.lot_number,
        "productId": lot.product_id,
        "siteId": lot.site_id,
        "movementId": movement_id,
        "deltaCents": delta_cents,
        "reason": reason,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "inventory_lot.adjust_unit_cost",
            resource_type: "inventory_lot",
            resource_id: &lot.id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(meta.operation_id),
            created_at: None,
        },
    )?;

    let lot_sync = json!({
        "id": lot.id,
        "siteId": lot.site_id,
        "productId": lot.product_id,
        "lotNumber": lot.lot_number,
        "onHand": lot.on_hand,
        "unitCost": new_unit_cost,
        "carryingValueCents": new_value_cents,
        "valuationQuantity": lot.on_hand,
        "valuationVersion": updated_version,
        "status": lot.status,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            device_id: Some(device_id),
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.lookup.idempotency_key),
            entity_type: "inventory_lots",
            entity_id: &lot.id,
            operation: "update",
            data: &lot_sync,
        },
    )?;
    let mov_sync = json!({
        "id": movement_id,
        "productId": lot.product_id,
        "lotId": lot.id,
        "quantity": 0,
        "inventoryValueDeltaCents": delta_cents,
        "cogsValueDeltaCents": delta_cents,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            device_id: Some(device_id),
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.lookup.idempotency_key),
            entity_type: "inventory_movements",
            entity_id: &movement_id,
            operation: "create",
            data: &mov_sync,
        },
    )?;

    let result = AdjustUntouchedUnitCostResult {
        lot_id: lot.id,
        lot_number: lot.lot_number,
        site_id: lot.site_id,
        product_id: lot.product_id,
        on_hand: lot.on_hand,
        previous_unit_cost: lot.unit_cost,
        unit_cost: new_unit_cost,
        previous_value_cents: old_value_cents,
        carrying_value_cents: new_value_cents,
        delta_cents,
        movement_id,
    };
    let result_json = serde_json::to_value(&result).unwrap_or(Value::Null);
    complete_command_in_tx(
        &tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &result_json,
    )?;
    tx.commit()?;
    Ok(result)
}

// ============================================================================
// 3. inventoryLots.list & 4. inventoryLots.expiring
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedLotRow {
    pub id: String,
    pub site_id: String,
    pub product_id: String,
    pub lot_number: String,
    pub expires_at: Option<String>,
    pub on_hand: f64,
    pub unit_cost: f64,
    pub status: String,
    pub sync_version: Option<i64>,
    pub received_at: String,
    pub active_recall_count: i64,
}

pub fn list_lots_for_product(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    active_only: bool,
) -> Result<Vec<ListedLotRow>, DbError> {
    let active_clause = if active_only {
        "AND l.status = 'active' AND l.on_hand > 0"
    } else {
        ""
    };
    let sql = format!(
        "SELECT l.id, l.site_id, l.product_id, l.lot_number, l.expires_at,
                l.on_hand, l.unit_cost, l.status, l.sync_version, l.received_at,
                COUNT(pr.id) AS active_recall_count
         FROM inventory_lots l
         LEFT JOIN pharmacy_recall_lots prl
           ON prl.tenant_id = ?1 AND prl.lot_id = l.id
         LEFT JOIN pharmacy_recalls pr
           ON pr.tenant_id = ?1 AND pr.id = prl.recall_id AND pr.status = 'active'
         WHERE l.tenant_id = ?1 AND l.site_id = ?2 AND l.product_id = ?3
           {active_clause}
         GROUP BY l.id"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows: Vec<ListedLotRow> = stmt
        .query_map(params![tenant_id, site_id, product_id], |r| {
            Ok(ListedLotRow {
                id: r.get(0)?,
                site_id: r.get(1)?,
                product_id: r.get(2)?,
                lot_number: r.get(3)?,
                expires_at: r.get(4)?,
                on_hand: r.get(5)?,
                unit_cost: r.get(6)?,
                status: r.get(7)?,
                sync_version: r.get(8)?,
                received_at: r.get(9)?,
                active_recall_count: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    rows.sort_by(|a, b| {
        let exp_cmp = match (&a.expires_at, &b.expires_at) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (Some(ae), Some(be)) => ae.cmp(be),
        };
        exp_cmp
            .then_with(|| a.received_at.cmp(&b.received_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(rows)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpiringLotRow {
    pub id: String,
    pub site_id: String,
    pub product_id: String,
    pub lot_number: String,
    pub expires_at: Option<String>,
    pub on_hand: f64,
    pub unit_cost: f64,
    pub status: String,
    pub sync_version: Option<i64>,
    pub received_at: String,
    pub product_name: String,
    pub carrying_value_cents: Option<i64>,
    pub is_pharmacy_medicine: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpiringLotsOutput {
    pub items: Vec<ExpiringLotRow>,
    pub cutoff: String,
}

pub fn list_expiring_lots(
    conn: &Connection,
    tenant_id: &str,
    within_days: i64,
    site_id: Option<&str>,
) -> Result<ExpiringLotsOutput, InventoryLotsError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let now_dt = DateTime::parse_from_rfc3339(&clock.now_iso)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    let cutoff_dt = now_dt + chrono::Duration::days(within_days);
    let cutoff_iso = cutoff_dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let cutoff_bdate = add_calendar_days(&clock.business_date, within_days)
        .unwrap_or_else(|| cutoff_iso[..10].to_string());

    let mut sql = String::from(
        "SELECT l.id, l.site_id, l.product_id, l.lot_number, l.expires_at,
                l.on_hand, l.unit_cost, l.status, l.sync_version, l.received_at,
                p.name, l.carrying_value_cents, pp.product_id
         FROM inventory_lots l
         INNER JOIN products p ON p.id = l.product_id AND p.tenant_id = ?1
         LEFT JOIN pharmacy_product_profiles pp
           ON pp.product_id = l.product_id AND pp.tenant_id = ?1
         WHERE l.tenant_id = ?1
           AND l.on_hand > 0
           AND l.status = 'active'
           AND (
             (length(l.expires_at) = 10 AND l.expires_at >= ?2 AND l.expires_at <= ?3)
             OR (length(l.expires_at) <> 10 AND l.expires_at > ?4 AND l.expires_at <= ?5)
           )",
    );
    let mut p: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(clock.business_date.clone()),
        SqlValue::Text(cutoff_bdate),
        SqlValue::Text(clock.now_iso.clone()),
        SqlValue::Text(cutoff_iso.clone()),
    ];
    if let Some(sid) = site_id {
        p.push(SqlValue::Text(sid.to_string()));
        sql.push_str(&format!(" AND l.site_id = ?{}", p.len()));
    }
    let mut stmt = conn.prepare(&sql)?;
    let mut items: Vec<ExpiringLotRow> = stmt
        .query_map(params_from_iter(p.iter()), |r| {
            let pharm_id: Option<String> = r.get(12)?;
            Ok(ExpiringLotRow {
                id: r.get(0)?,
                site_id: r.get(1)?,
                product_id: r.get(2)?,
                lot_number: r.get(3)?,
                expires_at: r.get(4)?,
                on_hand: r.get(5)?,
                unit_cost: r.get(6)?,
                status: r.get(7)?,
                sync_version: r.get(8)?,
                received_at: r.get(9)?,
                product_name: r.get(10)?,
                carrying_value_cents: r.get(11)?,
                is_pharmacy_medicine: pharm_id.is_some(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|row| {
            !is_lot_expired_at(
                row.expires_at.as_deref(),
                &clock.now_iso,
                Some(&clock.business_date),
            )
        })
        .collect();

    items.sort_by(|a, b| {
        let ax = a.expires_at.as_deref().unwrap_or("");
        let bx = b.expires_at.as_deref().unwrap_or("");
        ax.cmp(bx)
    });
    Ok(ExpiringLotsOutput {
        items,
        cutoff: cutoff_iso,
    })
}

// ============================================================================
// 5-7. suggestDiscount, dismissSuggestion, activeSuggestions
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivePriceSuggestion {
    pub id: String,
    pub product_id: String,
    pub lot_id: String,
    pub lot_number: String,
    pub discount_pct: i64,
    pub lot_expires_at: Option<String>,
    pub product_name: String,
}

pub fn create_expiry_suggestion(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    lot_id: &str,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<ActivePriceSuggestion, InventoryLotsError> {
    let tiers = resolve_expiry_discount_tiers(conn, tenant_id)?;
    let clock: TenantBusinessClock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, tenant_id, &clock, Utc::now())?;

    struct LotMeta {
        id: String,
        site_id: String,
        product_id: String,
        lot_number: String,
        expires_at: Option<String>,
        on_hand: f64,
        status: String,
        product_name: String,
    }
    let lot = tx
        .query_row(
            "SELECT l.id, l.site_id, l.product_id, l.lot_number, l.expires_at,
                    l.on_hand, l.status, p.name
             FROM inventory_lots l
             INNER JOIN products p ON p.id = l.product_id
             WHERE l.tenant_id = ?1 AND l.id = ?2
             LIMIT 1",
            params![tenant_id, lot_id],
            |r| {
                Ok(LotMeta {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    product_id: r.get(2)?,
                    lot_number: r.get(3)?,
                    expires_at: r.get(4)?,
                    on_hand: r.get(5)?,
                    status: r.get(6)?,
                    product_name: r.get(7)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| InventoryLotsError::NotFound {
            error_code: "LOT_NOT_FOUND",
            message: "Lot not found for this tenant".to_string(),
            details: Some(json!({ "lotId": lot_id })),
        })?;

    if lot.status != "active" || lot.on_hand <= 0.0 {
        return Err(InventoryLotsError::BadRequest {
            error_code: "LOT_DISCOUNT_NOT_ELIGIBLE",
            message: "The lot has no sellable stock to discount".to_string(),
            details: Some(json!({ "lotId": lot_id, "reason": "no_stock" })),
        });
    }
    let Some(discount_pct) = suggested_discount_pct_for_expiry(
        lot.expires_at.as_deref(),
        &clock.now_iso,
        &tiers,
        Some(&clock.business_date),
    ) else {
        return Err(InventoryLotsError::BadRequest {
            error_code: "LOT_DISCOUNT_NOT_ELIGIBLE",
            message: "The lot expiry is missing, already past, or outside the discount window"
                .to_string(),
            details: Some(json!({ "lotId": lot_id, "reason": "expiry_out_of_window" })),
        });
    };

    let existing_active: Option<String> = tx
        .query_row(
            "SELECT id FROM price_suggestions
             WHERE tenant_id = ?1 AND lot_id = ?2 AND status = 'active' LIMIT 1",
            params![tenant_id, lot_id],
            |r| r.get(0),
        )
        .optional()?;
    if existing_active.is_some() {
        return Err(InventoryLotsError::Conflict {
            error_code: "LOT_DISCOUNT_ALREADY_ACTIVE",
            message: "The lot already has an active discount suggestion".to_string(),
            details: Some(json!({ "lotId": lot_id })),
        });
    }
    let converted_promo: Option<String> = tx
        .query_row(
            "SELECT id FROM promotions
             WHERE tenant_id = ?1 AND source = 'expiry' AND source_lot_id = ?2 AND status != 'archived'
             LIMIT 1",
            params![tenant_id, lot_id],
            |r| r.get(0),
        )
        .optional()?;
    if converted_promo.is_some() {
        return Err(InventoryLotsError::Conflict {
            error_code: "LOT_DISCOUNT_ALREADY_ACTIVE",
            message: "The lot already has an active discount suggestion".to_string(),
            details: Some(json!({ "lotId": lot_id })),
        });
    }

    let id = nanoid_21();
    let insert_res = tx.execute(
        "INSERT INTO price_suggestions (
            id, tenant_id, site_id, product_id, lot_id, discount_pct,
            reason, lot_expires_at, status, created_by, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'expiry', ?7, 'active', ?8, ?9, ?9)",
        params![
            id,
            tenant_id,
            lot.site_id,
            lot.product_id,
            lot.id,
            discount_pct,
            lot.expires_at,
            actor_id,
            clock.now_iso,
        ],
    );
    if let Err(err) = insert_res {
        let msg = err.to_string();
        if msg.contains("UNIQUE constraint failed")
            && msg.contains("price_suggestions.tenant_id")
            && msg.contains("price_suggestions.lot_id")
        {
            return Err(InventoryLotsError::Conflict {
                error_code: "LOT_DISCOUNT_ALREADY_ACTIVE",
                message: "The lot already has an active discount suggestion".to_string(),
                details: Some(json!({ "lotId": lot_id })),
            });
        }
        return Err(InventoryLotsError::from(err));
    }

    let after_val = json!({ "discountPct": discount_pct, "status": "active" });
    let meta_val = json!({
        "lotId": lot.id,
        "lotNumber": lot.lot_number,
        "productId": lot.product_id,
        "productName": lot.product_name,
        "lotExpiresAt": lot.expires_at,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "inventory.lot.discount_suggested",
            resource_type: "price_suggestion",
            resource_id: &id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(ActivePriceSuggestion {
        id,
        product_id: lot.product_id,
        lot_id: lot.id,
        lot_number: lot.lot_number,
        discount_pct,
        lot_expires_at: lot.expires_at,
        product_name: lot.product_name,
    })
}

pub fn dismiss_suggestion(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    suggestion_id: &str,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<(), InventoryLotsError> {
    let now_iso = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    struct SugRow {
        id: String,
        lot_id: String,
        product_id: String,
        discount_pct: i64,
        status: String,
        lot_number: String,
        product_name: String,
    }
    let sug = tx
        .query_row(
            "SELECT ps.id, ps.lot_id, ps.product_id, ps.discount_pct, ps.status,
                    l.lot_number, p.name
             FROM price_suggestions ps
             INNER JOIN inventory_lots l ON l.id = ps.lot_id
             INNER JOIN products p ON p.id = ps.product_id
             WHERE ps.tenant_id = ?1 AND ps.id = ?2
             LIMIT 1",
            params![tenant_id, suggestion_id],
            |r| {
                Ok(SugRow {
                    id: r.get(0)?,
                    lot_id: r.get(1)?,
                    product_id: r.get(2)?,
                    discount_pct: r.get(3)?,
                    status: r.get(4)?,
                    lot_number: r.get(5)?,
                    product_name: r.get(6)?,
                })
            },
        )
        .optional()?;
    let Some(sug) = sug.filter(|s| s.status == "active") else {
        return Err(InventoryLotsError::NotFound {
            error_code: "PRICE_SUGGESTION_NOT_FOUND",
            message: "Active price suggestion not found for this tenant".to_string(),
            details: Some(json!({ "suggestionId": suggestion_id })),
        });
    };

    tx.execute(
        "UPDATE price_suggestions SET status = 'dismissed', updated_at = ?1
         WHERE tenant_id = ?2 AND id = ?3",
        params![now_iso, tenant_id, suggestion_id],
    )?;

    let before_val = json!({ "discountPct": sug.discount_pct, "status": "active" });
    let after_val = json!({ "status": "dismissed" });
    let meta_val = json!({
        "lotId": sug.lot_id,
        "lotNumber": sug.lot_number,
        "productId": sug.product_id,
        "productName": sug.product_name,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "inventory.lot.discount_suggestion_dismissed",
            resource_type: "price_suggestion",
            resource_id: &sug.id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(())
}

pub fn list_active_suggestions(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
) -> Result<Vec<ActivePriceSuggestion>, InventoryLotsError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let mut sql = String::from(
        "SELECT ps.id, ps.product_id, ps.lot_id, l.lot_number, ps.discount_pct,
                ps.lot_expires_at, p.name
         FROM price_suggestions ps
         INNER JOIN inventory_lots l ON l.id = ps.lot_id AND l.tenant_id = ?1
         INNER JOIN products p ON p.id = ps.product_id AND p.tenant_id = ?1
         WHERE ps.tenant_id = ?1
           AND ps.status = 'active'
           AND l.status = 'active'
           AND l.on_hand > 0",
    );
    let mut p: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(sid) = site_id {
        p.push(SqlValue::Text(sid.to_string()));
        sql.push_str(&format!(" AND ps.site_id = ?{}", p.len()));
    }
    let mut stmt = conn.prepare(&sql)?;
    let rows: Vec<ActivePriceSuggestion> = stmt
        .query_map(params_from_iter(p.iter()), |r| {
            Ok(ActivePriceSuggestion {
                id: r.get(0)?,
                product_id: r.get(1)?,
                lot_id: r.get(2)?,
                lot_number: r.get(3)?,
                discount_pct: r.get(4)?,
                lot_expires_at: r.get(5)?,
                product_name: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|row| {
            !is_lot_expired_at(
                row.lot_expires_at.as_deref(),
                &clock.now_iso,
                Some(&clock.business_date),
            )
        })
        .collect();
    Ok(rows)
}

/// Ensures a `site_id` exists and belongs to `tenant_id`.
pub fn ensure_tenant_site_exists(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<bool, DbError> {
    let found: Option<String> = conn
        .query_row(
            "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![site_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fail_closed_expiry_and_days_until() {
        assert!(!is_lot_expired_at(
            None,
            "2026-06-15T12:00:00.000Z",
            Some("2026-06-15")
        ));
        assert!(!is_lot_expired_at(
            Some("2026-06-15"),
            "2026-06-15T23:59:59.000Z",
            Some("2026-06-15")
        ));
        assert!(is_lot_expired_at(
            Some("2026-06-14"),
            "2026-06-15T01:00:00.000Z",
            Some("2026-06-15")
        ));
        // Impossible calendar date must fail closed (expired = true).
        assert!(is_lot_expired_at(
            Some("2026-02-30"),
            "2026-02-01T00:00:00.000Z",
            Some("2026-02-01")
        ));
        assert_eq!(
            days_until_lot_expiry(
                Some("2026-06-22"),
                "2026-06-15T12:00:00.000Z",
                Some("2026-06-15")
            ),
            Some(7)
        );
        let tiers: Vec<ExpiryDiscountTier> = DEFAULT_EXPIRY_DISCOUNT_TIERS
            .iter()
            .map(|&(max_days, pct)| ExpiryDiscountTier { max_days, pct })
            .collect();
        assert_eq!(
            suggested_discount_pct_for_expiry(
                Some("2026-06-22"),
                "2026-06-15T12:00:00.000Z",
                &tiers,
                Some("2026-06-15")
            ),
            Some(30)
        );
        assert_eq!(
            suggested_discount_pct_for_expiry(
                Some("2026-06-25"),
                "2026-06-15T12:00:00.000Z",
                &tiers,
                Some("2026-06-15")
            ),
            Some(20)
        );
        assert_eq!(
            suggested_discount_pct_for_expiry(
                Some("2026-08-25"),
                "2026-06-15T12:00:00.000Z",
                &tiers,
                Some("2026-06-15")
            ),
            None
        );
    }

    #[test]
    fn strict_iso_instant_matches_shared_ts_parser() {
        // Reject space separator, lowercase t/z, and leap second :60 (fail closed as expired).
        assert!(parse_strict_iso_instant_ms("2026-12-31 10:00:00Z").is_none());
        assert!(parse_strict_iso_instant_ms("2026-12-31t10:00:00z").is_none());
        assert!(parse_strict_iso_instant_ms("2026-12-31T23:59:60Z").is_none());
        // Accept legacy zone-less timestamps and HH:mm without seconds (anchored to UTC).
        assert!(parse_strict_iso_instant_ms("2026-12-31T10:00:00").is_some());
        assert!(parse_strict_iso_instant_ms("2026-12-31T10:00Z").is_some());
        assert!(!is_lot_expired_at(
            Some("2026-12-31T10:00:00"),
            "2026-06-01T00:00:00.000Z",
            Some("2026-06-01")
        ));
        // Input schema validator (`isoDateField`) requires date-only or full timestamp with offset.
        assert!(is_valid_iso_date_field("2026-12-31"));
        assert!(is_valid_iso_date_field("2026-12-31T10:00:00Z"));
        assert!(is_valid_iso_date_field("2026-12-31T10:00:00.123-05:00"));
        assert!(!is_valid_iso_date_field("2026-12-31 10:00:00Z"));
        assert!(!is_valid_iso_date_field("2026-12-31t10:00:00z"));
        assert!(!is_valid_iso_date_field("2026-12-31T23:59:60Z"));
        assert!(!is_valid_iso_date_field("2026-12-31T10:00:00"));
        assert!(!is_valid_iso_date_field("2026-12-31T10:00Z"));
        assert!(!is_valid_iso_date_field("2026-02-30"));
    }
}
