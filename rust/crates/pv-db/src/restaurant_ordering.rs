//! Atomic restaurant check opening (`restaurantServices.openCheck`) and
//! multi-round appending (`restaurantServices.addRound`).
//!
//! Mirrors:
//! - `packages/server/src/trpc/routers/restaurantServices.ts` (`openCheck`, `addRound`)
//! - `packages/server/src/application/restaurant/service-lifecycle.ts` (`openRestaurantCheckInTransaction`)
//! - `packages/server/src/application/restaurant/add-round.ts`
//! - `packages/server/src/application/restaurant/modifier-catalog.ts` (`assertRestaurantModifierAuthority`)
//! - `packages/server/src/application/restaurant/modifier-groups.ts` (`assertRestaurantModifierGroups`)
//! - `packages/server/src/services/restaurant/modifier-bom.ts` (`deductModifierBomInTransaction`)
//! - `packages/server/src/application/reservations/seating.ts` + `evidence.ts`

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::cash_sessions::get_active_cash_session_id;
use crate::idempotency::{IdempotencyLookup, TxIdempotencyGuard, complete_command_in_tx};
use crate::inventory_lots::{
    ExactLotAllocation, InventoryLotsError, consume_exact_inventory_lots_in_tx,
    enqueue_inventory_lot_snapshots_in_tx, is_lot_expired_at,
};
use crate::inventory_write::to_cents_i128;
use crate::kds::{KdsError, submit_kitchen_sale_in_tx};
use crate::locale::{
    BusinessClockError, assert_tenant_business_clock_current, resolve_tenant_business_clock,
    resolve_tenant_locale,
};
use crate::modules::is_module_active_for_tenant;
use crate::money::round_money;
use crate::restaurant_services::{
    PENDING_ROUND_TTL_MS, PendingRoundEntry, RESTAURANT_MAX_ACTIVE_DINERS,
    RESTAURANT_MAX_OPEN_CHECKS, RESTAURANT_MAX_OPEN_LINES, RESTAURANT_MAX_OPEN_MODIFIERS,
    RESTAURANT_MAX_OPEN_ROUNDS,
};
use crate::sales_create::{
    CreateSaleError, apply_inventory_balance_and_valuation_in_tx, resolve_header_snapshots,
    resolve_tenant_currency_code, resolve_tier_unit_price, round_quantity_12, split_line_tax,
    validate_fraction_policy,
};
use crate::sales_read::COMMAND_RESULT_REF_KEY;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

const QUANTITY_EPSILON: f64 = 1e-9;
const TAX_RATE_EPSILON: f64 = 1e-9;
const RESTAURANT_COURSE_KEYS: &[&str] = &["starter", "main", "dessert", "drink", "other"];

#[derive(Debug)]
pub enum RestaurantOrderError {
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
    PreconditionFailed {
        error_code: &'static str,
        message: String,
    },
    Kds(KdsError),
    CreateSale(CreateSaleError),
    Db(DbError),
}

impl From<DbError> for RestaurantOrderError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for RestaurantOrderError {
    fn from(value: rusqlite::Error) -> Self {
        match CreateSaleError::from(value) {
            CreateSaleError::Db(err) => Self::Db(err),
            err => Self::CreateSale(err),
        }
    }
}

impl From<BusinessClockError> for RestaurantOrderError {
    fn from(err: BusinessClockError) -> Self {
        match err {
            BusinessClockError::InvalidTimezone => Self::PreconditionFailed {
                error_code: "TENANT_TIMEZONE_INVALID",
                message: "Tenant business timezone is unsupported".to_string(),
            },
            BusinessClockError::StaleLocale | BusinessClockError::StaleBusinessDate => conflict(
                "STALE_VERSION",
                "Tenant business clock changed before transaction acquired",
            ),
            BusinessClockError::Db(e) => Self::Db(e),
        }
    }
}

impl From<KdsError> for RestaurantOrderError {
    fn from(value: KdsError) -> Self {
        Self::Kds(value)
    }
}

impl From<CreateSaleError> for RestaurantOrderError {
    fn from(value: CreateSaleError) -> Self {
        Self::CreateSale(value)
    }
}

fn conflict(error_code: &'static str, message: impl Into<String>) -> RestaurantOrderError {
    RestaurantOrderError::Conflict {
        error_code,
        message: message.into(),
        details: None,
    }
}

fn conflict_details(
    error_code: &'static str,
    message: impl Into<String>,
    details: Value,
) -> RestaurantOrderError {
    RestaurantOrderError::Conflict {
        error_code,
        message: message.into(),
        details: Some(details),
    }
}

fn modifier_changed() -> RestaurantOrderError {
    conflict(
        "RESTAURANT_MODIFIER_CHANGED",
        "Modifier configuration changed; refresh the selection",
    )
}

fn modifier_unavailable() -> RestaurantOrderError {
    RestaurantOrderError::NotFound {
        error_code: "RESTAURANT_MODIFIER_UNAVAILABLE",
        message: "Modifier is unavailable for this site".to_string(),
        details: None,
    }
}

fn reservation_err(kind: &str) -> RestaurantOrderError {
    let code = match kind {
        "missing" => "RESERVATION_NOT_FOUND",
        "conflict" => "RESERVATION_SLOT_CONFLICT",
        "state" => "RESERVATION_STATE_INVALID",
        "capacity" => "RESERVATION_CAPACITY_EXCEEDED",
        "held" => "RESERVATION_TABLE_HELD",
        _ => "STALE_VERSION",
    };
    if kind == "missing" {
        RestaurantOrderError::NotFound {
            error_code: code,
            message: "Reservation is unavailable or has changed; refresh and review its state"
                .to_string(),
            details: None,
        }
    } else {
        conflict(
            code,
            "Reservation is unavailable or has changed; refresh and review its state",
        )
    }
}

/// Mirrors Zod's `.trim()` on the ids that lines use to reference each other.
fn trimmed<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(String::deserialize(d)?.trim().to_string())
}

fn trimmed_option<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.map(|id| id.trim().to_string()))
}

/// An omitted field is `None`, an explicit `null` is invalid.
fn non_null<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReservationRefInput {
    #[serde(deserialize_with = "trimmed")]
    pub id: String,
    pub expected_version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DinerInput {
    #[serde(deserialize_with = "trimmed")]
    pub client_id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub seat_number: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredModifierGroupInput {
    #[serde(deserialize_with = "trimmed")]
    pub id: String,
    pub version: i64,
}

fn default_one_i64() -> i64 {
    1
}

fn default_zero_f64() -> f64 {
    0.0
}

fn default_main_course() -> String {
    "main".to_string()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrderModifierInput {
    #[serde(default, deserialize_with = "trimmed_option")]
    pub catalog_id: Option<String>,
    #[serde(default)]
    pub catalog_version: Option<i64>,
    #[serde(default, deserialize_with = "trimmed_option")]
    pub group_id: Option<String>,
    pub name: String,
    #[serde(default = "default_one_i64")]
    pub quantity: i64,
    #[serde(default = "default_zero_f64")]
    pub unit_price_delta: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrderItemInput {
    pub product_id: String,
    pub unit_id: String,
    pub quantity: f64,
    pub unit_price: f64,
    #[serde(default)]
    pub discount: f64,
    #[serde(default)]
    pub tax_rate: Option<f64>,
    #[serde(default)]
    pub tax_components: Option<Vec<Value>>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default, deserialize_with = "non_null")]
    pub serial_ids: Option<Vec<String>>,
    #[serde(default)]
    pub source_quotation_item_id: Option<String>,
    #[serde(default, deserialize_with = "trimmed_option")]
    pub diner_client_id: Option<String>,
    #[serde(default = "default_main_course")]
    pub course_key: String,
    #[serde(default)]
    pub modifier_groups: Option<Vec<DeclaredModifierGroupInput>>,
    #[serde(default)]
    pub modifiers: Vec<OrderModifierInput>,
}

#[derive(Debug, Clone)]
pub struct OpenCheckArgs<'a> {
    pub tenant_id: &'a str,
    pub caller_site_id: Option<&'a str>,
    pub actor_id: &'a str,
    pub table_id: &'a str,
    pub guest_count: i64,
    pub price_tier: i64,
    pub check_label: Option<&'a str>,
    pub round_label: Option<&'a str>,
    pub reservation: Option<&'a ReservationRefInput>,
    pub diners: &'a [DinerInput],
    pub items: &'a [OrderItemInput],
    pub operation_id: &'a str,
}

#[derive(Debug, Clone)]
pub struct OpenCheckOutcome {
    pub sale_id: String,
}

#[derive(Debug, Clone)]
pub struct AddRoundArgs<'a> {
    pub tenant_id: &'a str,
    pub caller_site_id: Option<&'a str>,
    pub actor_id: &'a str,
    pub table_id: &'a str,
    pub check_id: &'a str,
    pub expected_check_version: i64,
    pub round_label: Option<&'a str>,
    pub diners: &'a [DinerInput],
    pub items: &'a [OrderItemInput],
    pub operation_id: &'a str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddRoundResult {
    pub check_id: String,
    pub check_version: i64,
    pub sale_id: String,
    pub sale_number: String,
    pub round_id: String,
    pub round_sequence: i64,
    pub added_line_count: usize,
    pub subtotal: f64,
    pub tax_amount: f64,
    pub total: f64,
}

pub fn restaurant_modifier_input_amount(modifiers: &[OrderModifierInput]) -> f64 {
    modifiers.iter().fold(0.0, |sum, m| {
        round_money(sum + (m.quantity as f64) * round_money(m.unit_price_delta))
    })
}

const MAX_SAFE_CENTS: i64 = 9_007_199_254_740_991;

fn safe_serial_cost_cents(value: f64) -> Result<i64, RestaurantOrderError> {
    if !value.is_finite() || value < 0.0 {
        return Err(conflict(
            "INVENTORY_VALUE_INVALID",
            "Serial unit cost is outside the exact supported cent range",
        ));
    }
    let rounded = round_money(value);
    to_cents_i128(rounded)
        .and_then(|c| i64::try_from(c).ok())
        .filter(|&c| c.abs() <= MAX_SAFE_CENTS)
        .ok_or_else(|| {
            conflict(
                "INVENTORY_VALUE_INVALID",
                "Serial unit cost is outside the exact supported cent range",
            )
        })
}

fn checked_add_safe_cents(
    acc: i64,
    add: i64,
    error_code: &'static str,
) -> Result<i64, RestaurantOrderError> {
    acc.checked_add(add)
        .filter(|&sum| sum.abs() <= MAX_SAFE_CENTS)
        .ok_or_else(|| {
            conflict(
                error_code,
                "Inventory value exceeds the exact supported cent range",
            )
        })
}

fn map_inventory_lots_error(err: InventoryLotsError) -> RestaurantOrderError {
    match err {
        InventoryLotsError::BadRequest {
            error_code,
            message,
            details,
        } => RestaurantOrderError::BadRequest {
            error_code,
            message,
            details,
        },
        InventoryLotsError::Forbidden {
            error_code,
            message,
        } => RestaurantOrderError::Forbidden {
            error_code,
            message,
            details: None,
        },
        InventoryLotsError::NotFound {
            error_code,
            message,
            details,
        } => RestaurantOrderError::NotFound {
            error_code,
            message,
            details,
        },
        InventoryLotsError::Conflict {
            error_code,
            message,
            details,
        } => RestaurantOrderError::Conflict {
            error_code,
            message,
            details,
        },
        InventoryLotsError::PreconditionFailed {
            error_code,
            message,
        } => RestaurantOrderError::PreconditionFailed {
            error_code,
            message,
        },
        InventoryLotsError::Db(e) => RestaurantOrderError::Db(e),
    }
}

fn assert_whole_unit_count(qty: f64) -> Result<usize, RestaurantOrderError> {
    if !qty.is_finite() || qty <= 0.0 || (qty - qty.round()).abs() > QUANTITY_EPSILON {
        return Err(RestaurantOrderError::BadRequest {
            error_code: "PRODUCT_SERIAL_QUANTITY_WHOLE_REQUIRED",
            message: "Serialized products must be sold as whole base units".to_string(),
            details: Some(json!({ "quantity": qty })),
        });
    }
    Ok(qty.round() as usize)
}

#[allow(clippy::too_many_arguments)]
fn assign_product_serials_to_sale_line_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    sale_item_id: &str,
    serial_ids: &[String],
    normalized_quantity: f64,
    now: &str,
    operation_id: &str,
    idem_guard: &TxIdempotencyGuard<'_>,
) -> Result<i64, RestaurantOrderError> {
    let required_count = assert_whole_unit_count(normalized_quantity)?;
    let mut unique_ids: Vec<&str> = Vec::with_capacity(serial_ids.len());
    let mut seen: HashSet<&str> = HashSet::new();
    for sid in serial_ids {
        if seen.insert(sid.as_str()) {
            unique_ids.push(sid.as_str());
        }
    }
    if unique_ids.len() != required_count || unique_ids.len() != serial_ids.len() {
        return Err(RestaurantOrderError::BadRequest {
            error_code: "PRODUCT_SERIAL_SELECTION_REQUIRED",
            message: "Select exactly one unique serial number per serialized unit".to_string(),
            details: Some(json!({
                "requiredCount": required_count,
                "selectedCount": unique_ids.len(),
            })),
        });
    }

    let ids_json = serde_json::to_string(&unique_ids).unwrap_or_else(|_| "[]".into());
    struct SerialRow {
        id: String,
        source_purchase_item_id: Option<String>,
        serial_number: String,
        custody_version: i64,
        stock_status_before_missing: Option<String>,
        unit_cost: f64,
        warranty_expires_at: Option<String>,
        received_at: String,
        notes: Option<String>,
        sync_version: i64,
        created_at: String,
    }
    let selected: Vec<SerialRow> = {
        let mut stmt = tx.prepare(
            "SELECT id, source_purchase_item_id, serial_number, custody_version,
                    stock_status_before_missing, unit_cost, warranty_expires_at,
                    received_at, notes, COALESCE(sync_version, 0), created_at
             FROM product_serials
             WHERE tenant_id = ?1
               AND current_site_id = ?2
               AND product_id = ?3
               AND id IN (SELECT value FROM json_each(?4))
               AND status IN ('in_stock', 'returned')",
        )?;
        stmt.query_map(params![tenant_id, site_id, product_id, ids_json], |r| {
            Ok(SerialRow {
                id: r.get(0)?,
                source_purchase_item_id: r.get(1)?,
                serial_number: r.get(2)?,
                custody_version: r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                stock_status_before_missing: r.get(4)?,
                unit_cost: r.get(5)?,
                warranty_expires_at: r.get(6)?,
                received_at: r.get(7)?,
                notes: r.get(8)?,
                sync_version: r.get(9)?,
                created_at: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    if selected.len() != required_count {
        return Err(conflict_details(
            "PRODUCT_SERIAL_UNAVAILABLE",
            "A selected serial number is unavailable at this sale site",
            json!({
                "requiredCount": required_count,
                "availableCount": selected.len(),
            }),
        ));
    }

    let mut total_cents: i64 = 0;
    for s in selected {
        let cost_cents = safe_serial_cost_cents(s.unit_cost)?;
        total_cents = checked_add_safe_cents(total_cents, cost_cents, "INVENTORY_VALUE_INVALID")?;

        let next_sync = s.sync_version + 1;
        let updated = tx.execute(
            "UPDATE product_serials
             SET status = 'reserved',
                 sale_item_id = ?1,
                 sold_at = NULL,
                 returned_at = NULL,
                 sync_status = 'pending',
                 sync_version = ?2,
                 updated_at = ?3
             WHERE id = ?4
               AND tenant_id = ?5
               AND current_site_id = ?6
               AND product_id = ?7
               AND status IN ('in_stock', 'returned')",
            params![
                sale_item_id,
                next_sync,
                now,
                s.id,
                tenant_id,
                site_id,
                product_id,
            ],
        )?;
        if updated != 1 {
            return Err(conflict(
                "PRODUCT_SERIAL_UNAVAILABLE",
                "A selected serial number changed during checkout",
            ));
        }

        let hist_id = nanoid_21();
        tx.execute(
            "INSERT INTO sale_item_serials (
                id, tenant_id, sale_item_id, product_serial_id, serial_number,
                cost_cents, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                hist_id,
                tenant_id,
                sale_item_id,
                s.id,
                s.serial_number,
                cost_cents,
                now,
            ],
        )?;
        let hist_data = json!({
            "id": hist_id,
            "tenantId": tenant_id,
            "saleItemId": sale_item_id,
            "productSerialId": s.id,
            "serialNumber": s.serial_number,
            "costCents": cost_cents,
            "createdAt": now,
        });
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "sale_item_serials",
                entity_id: &hist_id,
                operation: "create",
                data: &hist_data,
                operation_id: Some(operation_id),
                idempotency_key: Some(idem_guard.idempotency_key),
                device_id: Some(idem_guard.device_id),
            },
        )?;
        let serial_data = json!({
            "id": s.id,
            "tenantId": tenant_id,
            "currentSiteId": site_id,
            "productId": product_id,
            "sourcePurchaseItemId": s.source_purchase_item_id,
            "serialNumber": s.serial_number,
            "status": "reserved",
            "custodyVersion": s.custody_version,
            "stockStatusBeforeMissing": s.stock_status_before_missing,
            "saleItemId": sale_item_id,
            "unitCost": s.unit_cost,
            "warrantyExpiresAt": s.warranty_expires_at,
            "receivedAt": s.received_at,
            "soldAt": Value::Null,
            "returnedAt": Value::Null,
            "notes": s.notes,
            "syncStatus": "pending",
            "syncVersion": next_sync,
            "createdAt": s.created_at,
            "updatedAt": now,
        });
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "product_serials",
                entity_id: &s.id,
                operation: "update",
                data: &serial_data,
                operation_id: Some(operation_id),
                idempotency_key: Some(idem_guard.idempotency_key),
                device_id: Some(idem_guard.device_id),
            },
        )?;
    }

    Ok(total_cents)
}

#[allow(clippy::too_many_arguments)]
fn consume_lots_for_sale_line_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    sale_item_id: &str,
    quantity: f64,
    now: &str,
    business_date: &str,
    consumed_lot_ids: &mut Vec<String>,
) -> Result<i64, RestaurantOrderError> {
    if !quantity.is_finite() {
        return Err(RestaurantOrderError::BadRequest {
            error_code: "LOT_QUANTITY_INVALID",
            message: "Lot sale quantity must be finite".to_string(),
            details: None,
        });
    }
    if quantity <= QUANTITY_EPSILON {
        return Ok(0);
    }

    struct CandidateLot {
        id: String,
        on_hand: f64,
        unit_cost: f64,
        expires_at: Option<String>,
    }
    let candidates: Vec<CandidateLot> = {
        let mut stmt = tx.prepare(
            "SELECT id, on_hand, unit_cost, expires_at
             FROM inventory_lots
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3
               AND status = 'active' AND on_hand > 0
             ORDER BY (expires_at IS NULL) ASC, expires_at ASC, received_at ASC, id ASC",
        )?;
        stmt.query_map(params![tenant_id, site_id, product_id], |r| {
            Ok(CandidateLot {
                id: r.get(0)?,
                on_hand: r.get(1)?,
                unit_cost: r.get(2)?,
                expires_at: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let mut remaining = round_quantity_12(quantity);
    let mut allocations: Vec<ExactLotAllocation> = Vec::new();
    for lot in candidates {
        if remaining <= QUANTITY_EPSILON {
            break;
        }
        if is_lot_expired_at(lot.expires_at.as_deref(), now, Some(business_date)) {
            continue;
        }
        if !lot.on_hand.is_finite() {
            return Err(conflict_details(
                "LOT_STOCK_INCONSISTENT",
                "Sellable lot on-hand quantity must be finite",
                json!({ "lotId": lot.id }),
            ));
        }
        let unit_cost_ok = lot.unit_cost.is_finite()
            && lot.unit_cost >= 0.0
            && to_cents_i128(round_money(lot.unit_cost)).is_some();
        if !unit_cost_ok {
            return Err(conflict_details(
                "LOT_COST_INVALID",
                "Sellable lot cost is outside the exact supported cent range",
                json!({ "lotId": lot.id }),
            ));
        }
        let take = round_quantity_12(remaining.min(lot.on_hand));
        if take <= QUANTITY_EPSILON {
            continue;
        }
        allocations.push(ExactLotAllocation {
            lot_id: lot.id,
            quantity: take,
        });
        remaining = round_quantity_12((remaining - take).max(0.0));
    }

    if remaining > QUANTITY_EPSILON {
        return Err(conflict(
            "LOT_STOCK_INCONSISTENT",
            "Sellable lot stock does not cover the requested quantity",
        ));
    }

    let consumed = consume_exact_inventory_lots_in_tx(
        tx,
        tenant_id,
        site_id,
        product_id,
        &allocations,
        now,
        Some(business_date),
    )
    .map_err(map_inventory_lots_error)?;

    let mut total_cents: i64 = 0;
    for debit in consumed {
        if debit.source_status != "active" {
            return Err(conflict(
                "LOT_STALE_STOCK",
                "The selected lot is no longer sellable",
            ));
        }
        let line_cents = to_cents_i128(debit.total_cost)
            .and_then(|c| i64::try_from(c).ok())
            .filter(|&c| c.abs() <= MAX_SAFE_CENTS)
            .ok_or_else(|| {
                conflict(
                    "LOT_COST_INVALID",
                    "Lot sale cost is outside the exact supported cent range",
                )
            })?;
        total_cents = checked_add_safe_cents(total_cents, line_cents, "LOT_COST_INVALID")?;
        tx.execute(
            "INSERT INTO sale_item_lots (
                id, tenant_id, sale_item_id, lot_id, quantity, unit_cost,
                total_cost_cents, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                nanoid_21(),
                tenant_id,
                sale_item_id,
                debit.lot_id,
                debit.quantity,
                debit.unit_cost,
                line_cents,
                now,
            ],
        )?;
        consumed_lot_ids.push(debit.lot_id);
    }

    Ok(total_cents)
}

#[allow(clippy::too_many_arguments)]
fn deduct_bundle_components_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    sale_id: &str,
    sale_number: &str,
    site_name: &str,
    actor_id: &str,
    now: &str,
    lines: &[ResolvedOrderLine],
    product_stock_state: &mut HashMap<String, f64>,
) -> Result<(), RestaurantOrderError> {
    let sold_ids: Vec<String> = lines
        .iter()
        .map(|l| l.product_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if sold_ids.is_empty() {
        return Ok(());
    }
    let ids_json = serde_json::to_string(&sold_ids).unwrap_or_else(|_| "[]".into());
    struct BundleDef {
        bundle_product_id: String,
        component_product_id: String,
        quantity: f64,
        component_name: String,
        tracks_stock: bool,
        unit_cost: f64,
    }
    let defs: Vec<BundleDef> = {
        let mut stmt = tx.prepare(
            "SELECT b.bundle_product_id, b.component_product_id, b.quantity,
                    p.name, p.tracks_stock, p.cost
             FROM product_bundle_components b
             INNER JOIN products p
               ON p.id = b.component_product_id AND p.tenant_id = ?1
             WHERE b.tenant_id = ?1
               AND b.bundle_product_id IN (SELECT value FROM json_each(?2))
             ORDER BY b.bundle_product_id ASC, b.id ASC",
        )?;
        stmt.query_map(params![tenant_id, ids_json], |r| {
            Ok(BundleDef {
                bundle_product_id: r.get(0)?,
                component_product_id: r.get(1)?,
                quantity: r.get(2)?,
                component_name: r.get(3)?,
                tracks_stock: r.get::<_, i64>(4)? != 0,
                unit_cost: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    if defs.is_empty() {
        return Ok(());
    }

    let mut defs_by_bundle: HashMap<&str, Vec<&BundleDef>> = HashMap::new();
    for d in &defs {
        defs_by_bundle
            .entry(d.bundle_product_id.as_str())
            .or_default()
            .push(d);
    }

    let mut required: HashMap<&str, (f64, &str)> = HashMap::new();
    for line in lines {
        let Some(comps) = defs_by_bundle.get(line.product_id.as_str()) else {
            continue;
        };
        for c in comps {
            if !c.tracks_stock {
                continue;
            }
            let qty = round_quantity_12(c.quantity * line.normalized_quantity);
            let entry = required
                .entry(c.component_product_id.as_str())
                .or_insert((0.0, c.component_name.as_str()));
            entry.0 = round_quantity_12(entry.0 + qty);
        }
    }
    if required.is_empty() {
        return Ok(());
    }

    for (&comp_id, &(req_qty, comp_name)) in &required {
        let available: f64 = tx
            .query_row(
                "SELECT on_hand FROM inventory_balances
                 WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                params![tenant_id, site_id, comp_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0.0);
        if available + QUANTITY_EPSILON < req_qty {
            return Err(conflict_details(
                "SALE_INSUFFICIENT_STOCK",
                format!(
                    "Insufficient stock for bundle component \"{comp_name}\" at the active site. Available: {available}, requested: {req_qty}"
                ),
                json!({
                    "productName": comp_name,
                    "available": available,
                    "requested": req_qty,
                }),
            ));
        }
        if !product_stock_state.contains_key(comp_id) {
            let tot: f64 = tx
                .query_row(
                    "SELECT COALESCE(total, 0) FROM product_stock_totals
                     WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
                    params![tenant_id, comp_id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0.0);
            product_stock_state.insert(comp_id.to_string(), round_quantity_12(tot));
        }
    }

    let mut line_cost_totals: HashMap<&str, (i64, i64)> = HashMap::new();
    for line in lines {
        let Some(comps) = defs_by_bundle.get(line.product_id.as_str()) else {
            continue;
        };
        for c in comps {
            if !c.tracks_stock {
                continue;
            }
            let total_deducted = round_quantity_12(c.quantity * line.normalized_quantity);
            let snapshot_id = nanoid_21();
            tx.execute(
                "INSERT INTO sale_item_bundle_components (
                    id, tenant_id, sale_item_id, component_product_id,
                    component_quantity_per_unit, total_quantity_deducted,
                    unit_cost_at_sale, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    snapshot_id,
                    tenant_id,
                    line.id,
                    c.component_product_id,
                    c.quantity,
                    total_deducted,
                    c.unit_cost,
                    now,
                ],
            )?;
            let prev_stock = product_stock_state
                .get(&c.component_product_id)
                .copied()
                .unwrap_or(0.0);
            let new_stock = round_quantity_12(prev_stock - total_deducted);
            product_stock_state.insert(c.component_product_id.clone(), new_stock);

            let movement_id = nanoid_21();
            tx.execute(
                "INSERT INTO inventory_movements (
                    id, tenant_id, product_id, site_id, type, quantity,
                    previous_stock, new_stock, reference, notes, created_by,
                    sync_status, sync_version, created_at
                 ) VALUES (?1, ?2, ?3, ?4, 'sale', ?5, ?6, ?7, ?8, ?9, ?10, 'pending', 1, ?11)",
                params![
                    movement_id,
                    tenant_id,
                    c.component_product_id,
                    site_id,
                    total_deducted,
                    prev_stock,
                    new_stock,
                    sale_id,
                    format!(
                        "Bundle {} · Sale {sale_number} · {site_name}",
                        line.product_name
                    ),
                    actor_id,
                    now,
                ],
            )?;
            if let Some((inv_delta, cogs_delta)) = apply_inventory_balance_and_valuation_in_tx(
                tx,
                tenant_id,
                site_id,
                &c.component_product_id,
                -total_deducted,
                now,
            )? {
                let inv_c = -inv_delta;
                let cogs_c = -cogs_delta;
                tx.execute(
                    "UPDATE sale_item_bundle_components
                     SET inventory_cost_cents = ?1, cogs_cost_cents = ?2
                     WHERE id = ?3 AND tenant_id = ?4",
                    params![inv_c, cogs_c, snapshot_id, tenant_id],
                )?;
                tx.execute(
                    "UPDATE inventory_movements
                     SET inventory_value_delta_cents = ?1, cogs_value_delta_cents = ?2
                     WHERE id = ?3 AND tenant_id = ?4",
                    params![inv_delta, cogs_delta, movement_id, tenant_id],
                )?;
                let entry = line_cost_totals.entry(line.id.as_str()).or_insert((0, 0));
                entry.0 = entry.0.saturating_add(inv_c);
                entry.1 = entry.1.saturating_add(cogs_c);
            }
        }
    }

    for (sale_item_id, (inv_c, cogs_c)) in line_cost_totals {
        tx.execute(
            "UPDATE sale_items SET inventory_cost_cents = ?1, cogs_cost_cents = ?2 WHERE id = ?3",
            params![inv_c, cogs_c, sale_item_id],
        )?;
    }

    Ok(())
}

// ============================================================================
// Modifier authority, modifier groups & modifier BOM deduction
// ============================================================================

fn assert_restaurant_modifier_authority_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    items: &[OrderItemInput],
) -> Result<(), RestaurantOrderError> {
    let any_mods = items.iter().any(|i| !i.modifiers.is_empty());
    if !any_mods {
        return Ok(());
    }
    let actor_role: Option<String> = tx
        .query_row(
            "SELECT role FROM users
             WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1
             LIMIT 1",
            params![tenant_id, actor_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(role) = actor_role else {
        return Err(RestaurantOrderError::Forbidden {
            error_code: "RESTAURANT_MODIFIER_APPROVAL_REQUIRED",
            message: "An authorized restaurant operator is required".to_string(),
            details: None,
        });
    };
    if !matches!(role.as_str(), "admin" | "manager" | "cashier") {
        return Err(RestaurantOrderError::Forbidden {
            error_code: "RESTAURANT_MODIFIER_APPROVAL_REQUIRED",
            message: "An authorized restaurant operator is required".to_string(),
            details: None,
        });
    }
    let privileged = matches!(role.as_str(), "admin" | "manager");

    let catalog_ids: Vec<String> = items
        .iter()
        .flat_map(|i| i.modifiers.iter())
        .filter_map(|m| m.catalog_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    struct CatEntry {
        name: String,
        unit_price_delta: f64,
        max_quantity: i64,
        requires_manager: bool,
        is_active: bool,
        version: i64,
    }
    let mut by_id: HashMap<String, CatEntry> = HashMap::new();
    if !catalog_ids.is_empty() {
        let ph = (0..catalog_ids.len())
            .map(|i| format!("?{}", i + 3))
            .collect::<Vec<_>>()
            .join(", ");
        let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(catalog_ids.len() + 2);
        vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        vals.push(rusqlite::types::Value::Text(site_id.to_string()));
        for cid in &catalog_ids {
            vals.push(rusqlite::types::Value::Text(cid.clone()));
        }
        let mut stmt = tx.prepare(&format!(
            "SELECT id, name, unit_price_delta, max_quantity, requires_manager, is_active, version
             FROM restaurant_modifier_catalog
             WHERE tenant_id = ?1 AND site_id = ?2 AND id IN ({ph})"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(vals), |r| {
            Ok((
                r.get::<_, String>(0)?,
                CatEntry {
                    name: r.get(1)?,
                    unit_price_delta: r.get(2)?,
                    max_quantity: r.get(3)?,
                    requires_manager: r.get::<_, i64>(4)? != 0,
                    is_active: r.get::<_, i64>(5)? != 0,
                    version: r.get(6)?,
                },
            ))
        })?;
        for row in rows {
            let (id, entry) = row?;
            by_id.insert(id, entry);
        }
    }

    for item in items {
        for modifier in &item.modifiers {
            let Some(ref cid) = modifier.catalog_id else {
                if !privileged && round_money(modifier.unit_price_delta) != 0.0 {
                    return Err(RestaurantOrderError::Forbidden {
                        error_code: "RESTAURANT_MODIFIER_APPROVAL_REQUIRED",
                        message: "Use a catalog modifier for a priced add-on".to_string(),
                        details: None,
                    });
                }
                continue;
            };
            let Some(entry) = by_id.get(cid) else {
                return Err(modifier_unavailable());
            };
            if !entry.is_active {
                return Err(modifier_unavailable());
            }
            if entry.requires_manager && !privileged {
                return Err(RestaurantOrderError::Forbidden {
                    error_code: "RESTAURANT_MODIFIER_APPROVAL_REQUIRED",
                    message: "This modifier requires a manager".to_string(),
                    details: None,
                });
            }
            if Some(entry.version) != modifier.catalog_version
                || entry.name != modifier.name.trim()
                || round_money(entry.unit_price_delta) != round_money(modifier.unit_price_delta)
                || modifier.quantity > entry.max_quantity
            {
                return Err(modifier_changed());
            }
        }
    }

    Ok(())
}

#[derive(Debug, Clone)]
struct ResolvedModifierGroup {
    id: String,
    kind: String,
}

fn assert_restaurant_modifier_groups_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    items: &[OrderItemInput],
) -> Result<Vec<Vec<Option<ResolvedModifierGroup>>>, RestaurantOrderError> {
    let mut resolved: Vec<Vec<Option<ResolvedModifierGroup>>> = items
        .iter()
        .map(|line| vec![None; line.modifiers.len()])
        .collect();
    let relevant = items
        .iter()
        .any(|l| l.modifier_groups.is_some() || l.modifiers.iter().any(|m| m.catalog_id.is_some()));
    if !relevant {
        return Ok(resolved);
    }

    let product_ids: Vec<String> = items
        .iter()
        .map(|i| i.product_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let ph_p = (0..product_ids.len())
        .map(|i| format!("?{}", i + 3))
        .collect::<Vec<_>>()
        .join(", ");
    let mut p_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(product_ids.len() + 2);
    p_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
    p_vals.push(rusqlite::types::Value::Text(site_id.to_string()));
    for pid in &product_ids {
        p_vals.push(rusqlite::types::Value::Text(pid.clone()));
    }

    #[derive(Clone)]
    struct GroupRow {
        id: String,
        kind: String,
        selection: String,
        min_selections: i64,
        max_selections: i64,
        version: i64,
    }
    let mut groups_by_product: HashMap<String, Vec<GroupRow>> = HashMap::new();
    let mut all_group_ids: HashSet<String> = HashSet::new();
    {
        let mut stmt = tx.prepare(&format!(
            "SELECT pmg.product_id, g.id, g.kind, g.selection,
                    g.min_selections, g.max_selections, g.version
             FROM restaurant_product_modifier_groups pmg
             INNER JOIN restaurant_modifier_groups g ON g.id = pmg.group_id
             WHERE pmg.tenant_id = ?1
               AND g.tenant_id = ?1
               AND g.site_id = ?2
               AND g.is_active = 1
               AND pmg.product_id IN ({ph_p})"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(p_vals), |r| {
            Ok((
                r.get::<_, String>(0)?,
                GroupRow {
                    id: r.get(1)?,
                    kind: r.get(2)?,
                    selection: r.get(3)?,
                    min_selections: r.get(4)?,
                    max_selections: r.get(5)?,
                    version: r.get(6)?,
                },
            ))
        })?;
        for row in rows {
            let (pid, g) = row?;
            all_group_ids.insert(g.id.clone());
            groups_by_product.entry(pid).or_default().push(g);
        }
    }

    let mut options_by_group: HashMap<String, Vec<(String, bool)>> = HashMap::new();
    if !all_group_ids.is_empty() {
        let gids: Vec<String> = all_group_ids.into_iter().collect();
        let ph_g = (0..gids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut g_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(gids.len() + 1);
        g_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        for gid in &gids {
            g_vals.push(rusqlite::types::Value::Text(gid.clone()));
        }
        let mut stmt = tx.prepare(&format!(
            "SELECT gi.group_id, c.id, c.is_active
             FROM restaurant_modifier_group_items gi
             INNER JOIN restaurant_modifier_catalog c
               ON c.id = gi.catalog_id AND c.tenant_id = ?1
             WHERE gi.tenant_id = ?1 AND gi.group_id IN ({ph_g})
             ORDER BY gi.position ASC"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(g_vals), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? != 0,
            ))
        })?;
        for row in rows {
            let (gid, cid, active) = row?;
            options_by_group.entry(gid).or_default().push((cid, active));
        }
    }

    for (line_idx, line) in items.iter().enumerate() {
        let groups = groups_by_product
            .get(&line.product_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let by_id: HashMap<&str, &GroupRow> = groups.iter().map(|g| (g.id.as_str(), g)).collect();
        if let Some(ref declared_list) = line.modifier_groups {
            let mut declared: HashMap<&str, i64> = HashMap::new();
            for d in declared_list {
                declared.insert(d.id.as_str(), d.version);
            }
            if declared.len() != declared_list.len()
                || declared.len() != groups.len()
                || groups
                    .iter()
                    .any(|g| declared.get(g.id.as_str()).copied() != Some(g.version))
            {
                return Err(modifier_changed());
            }
        }

        let mut counts: HashMap<&str, i64> = HashMap::new();
        for (mod_idx, modifier) in line.modifiers.iter().enumerate() {
            let mut chosen_group: Option<&GroupRow> = match modifier.group_id.as_deref() {
                Some(gid) => {
                    let g = by_id.get(gid).copied().ok_or_else(modifier_changed)?;
                    Some(g)
                }
                None => None,
            };
            if chosen_group.is_none()
                && let Some(ref cid) = modifier.catalog_id
            {
                let owners: Vec<&GroupRow> = groups
                    .iter()
                    .filter(|cand| {
                        options_by_group
                            .get(&cand.id)
                            .is_some_and(|opts| opts.iter().any(|(ocid, _)| ocid == cid))
                    })
                    .collect();
                if owners.len() == 1 {
                    chosen_group = Some(owners[0]);
                }
            }
            let Some(group) = chosen_group else {
                continue;
            };
            let is_opt_active = options_by_group.get(&group.id).is_some_and(|opts| {
                opts.iter().any(|(ocid, active)| {
                    Some(ocid.as_str()) == modifier.catalog_id.as_deref() && *active
                })
            });
            if !is_opt_active {
                return Err(modifier_changed());
            }
            if (group.selection == "single" || group.kind == "without") && modifier.quantity != 1 {
                return Err(RestaurantOrderError::BadRequest {
                    error_code: "RESTAURANT_MODIFIER_GROUP_SELECTION_INVALID",
                    message: "Choose one option once".to_string(),
                    details: Some(json!({ "groupId": group.id })),
                });
            }
            *counts.entry(group.id.as_str()).or_insert(0) += 1;
            resolved[line_idx][mod_idx] = Some(ResolvedModifierGroup {
                id: group.id.clone(),
                kind: group.kind.clone(),
            });
        }

        for group in groups {
            let chosen = counts.get(group.id.as_str()).copied().unwrap_or(0);
            let min = if line.modifier_groups.is_some() {
                let active_opts = options_by_group
                    .get(&group.id)
                    .map(|opts| opts.iter().filter(|(_, a)| *a).count() as i64)
                    .unwrap_or(0);
                group.min_selections.min(active_opts)
            } else {
                0
            };
            if chosen > group.max_selections || chosen < min {
                return Err(RestaurantOrderError::BadRequest {
                    error_code: "RESTAURANT_MODIFIER_GROUP_SELECTION_INVALID",
                    message: "The options chosen do not meet the group rule".to_string(),
                    details: Some(json!({
                        "groupId": group.id,
                        "min": min,
                        "max": group.max_selections,
                        "chosen": chosen,
                    })),
                });
            }
        }
    }

    Ok(resolved)
}

type BomLine<'a> = (
    &'a ResolvedOrderLine,
    &'a OrderItemInput,
    &'a [Option<ResolvedModifierGroup>],
);

#[allow(clippy::too_many_arguments)]
fn deduct_modifier_bom_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    sale_id: &str,
    sale_number: &str,
    site_name: &str,
    actor_id: &str,
    now: &str,
    lines: &[BomLine<'_>],
    product_stock_state: &mut HashMap<String, f64>,
) -> Result<(), RestaurantOrderError> {
    let catalog_ids: Vec<String> = lines
        .iter()
        .flat_map(|(_, item, groups)| {
            item.modifiers.iter().enumerate().filter_map(|(pos, m)| {
                let kind = groups
                    .get(pos)
                    .and_then(|g| g.as_ref())
                    .map(|g| g.kind.as_str());
                if kind == Some("without") {
                    None
                } else {
                    m.catalog_id.clone()
                }
            })
        })
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if catalog_ids.is_empty() {
        return Ok(());
    }

    struct BomDef {
        catalog_id: String,
        component_product_id: String,
        quantity: f64,
        component_name: String,
        tracks_stock: bool,
        unit_cost: f64,
    }
    let ph = (0..catalog_ids.len())
        .map(|i| format!("?{}", i + 3))
        .collect::<Vec<_>>()
        .join(", ");
    let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(catalog_ids.len() + 2);
    vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
    vals.push(rusqlite::types::Value::Text(site_id.to_string()));
    for cid in &catalog_ids {
        vals.push(rusqlite::types::Value::Text(cid.clone()));
    }
    let defs: Vec<BomDef> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT b.catalog_id, b.component_product_id, b.quantity,
                    p.name, p.tracks_stock, p.cost
             FROM restaurant_modifier_bom_components b
             INNER JOIN restaurant_modifier_catalog c
               ON c.id = b.catalog_id AND c.tenant_id = ?1 AND c.site_id = ?2
             INNER JOIN products p
               ON p.id = b.component_product_id AND p.tenant_id = ?1
             WHERE b.tenant_id = ?1 AND b.catalog_id IN ({ph})
             ORDER BY b.catalog_id ASC, b.id ASC"
        ))?;
        stmt.query_map(rusqlite::params_from_iter(vals), |r| {
            Ok(BomDef {
                catalog_id: r.get(0)?,
                component_product_id: r.get(1)?,
                quantity: r.get(2)?,
                component_name: r.get(3)?,
                tracks_stock: r.get::<_, i64>(4)? != 0,
                unit_cost: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    if defs.is_empty() {
        return Ok(());
    }

    let mut defs_by_catalog: HashMap<&str, Vec<&BomDef>> = HashMap::new();
    for d in &defs {
        defs_by_catalog
            .entry(d.catalog_id.as_str())
            .or_default()
            .push(d);
    }

    let mut required: HashMap<&str, (f64, &str)> = HashMap::new();
    for (line, item, groups) in lines {
        for (pos, m) in item.modifiers.iter().enumerate() {
            let kind = groups
                .get(pos)
                .and_then(|g| g.as_ref())
                .map(|g| g.kind.as_str());
            if kind == Some("without") {
                continue;
            }
            let Some(cid) = m.catalog_id.as_deref() else {
                continue;
            };
            let Some(comps) = defs_by_catalog.get(cid) else {
                continue;
            };
            for c in comps {
                if !c.tracks_stock {
                    continue;
                }
                let q =
                    round_quantity_12(c.quantity * (m.quantity as f64) * line.normalized_quantity);
                let entry = required
                    .entry(c.component_product_id.as_str())
                    .or_insert((0.0, c.component_name.as_str()));
                entry.0 = round_quantity_12(entry.0 + q);
            }
        }
    }
    if required.is_empty() {
        return Ok(());
    }

    for (&comp_id, &(req_qty, comp_name)) in &required {
        let available: f64 = tx
            .query_row(
                "SELECT on_hand FROM inventory_balances
                 WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                params![tenant_id, site_id, comp_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0.0);
        if available + QUANTITY_EPSILON < req_qty {
            return Err(conflict_details(
                "SALE_INSUFFICIENT_STOCK",
                format!(
                    "Insufficient stock for modifier ingredient \"{comp_name}\" at the active site. Available: {available}, requested: {req_qty}"
                ),
                json!({
                    "productName": comp_name,
                    "available": available,
                    "requested": req_qty,
                }),
            ));
        }
        if !product_stock_state.contains_key(comp_id) {
            let tot: f64 = tx
                .query_row(
                    "SELECT COALESCE(total, 0) FROM product_stock_totals
                     WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
                    params![tenant_id, comp_id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0.0);
            product_stock_state.insert(comp_id.to_string(), round_quantity_12(tot));
        }
    }

    for (line, item, groups) in lines {
        for (pos, m) in item.modifiers.iter().enumerate() {
            let kind = groups
                .get(pos)
                .and_then(|g| g.as_ref())
                .map(|g| g.kind.as_str());
            if kind == Some("without") {
                continue;
            }
            let Some(cid) = m.catalog_id.as_deref() else {
                continue;
            };
            let Some(comps) = defs_by_catalog.get(cid) else {
                continue;
            };
            for c in comps {
                if !c.tracks_stock {
                    continue;
                }
                let total_deducted =
                    round_quantity_12(c.quantity * (m.quantity as f64) * line.normalized_quantity);
                let snapshot_id = nanoid_21();
                tx.execute(
                    "INSERT INTO sale_item_modifier_bom_components (
                        id, tenant_id, sale_item_id, catalog_id, modifier_name,
                        component_product_id, component_quantity_per_modifier,
                        total_quantity_deducted, unit_cost_at_sale, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        snapshot_id,
                        tenant_id,
                        line.id,
                        cid,
                        m.name.trim(),
                        c.component_product_id,
                        c.quantity,
                        total_deducted,
                        c.unit_cost,
                        now,
                    ],
                )?;

                let prev_stock = product_stock_state
                    .get(&c.component_product_id)
                    .copied()
                    .unwrap_or(0.0);
                let new_stock = round_quantity_12(prev_stock - total_deducted);
                product_stock_state.insert(c.component_product_id.clone(), new_stock);

                let movement_id = nanoid_21();
                tx.execute(
                    "INSERT INTO inventory_movements (
                        id, tenant_id, product_id, site_id, type, quantity,
                        previous_stock, new_stock, reference, notes, created_by,
                        sync_status, sync_version, created_at
                     ) VALUES (?1, ?2, ?3, ?4, 'sale', ?5, ?6, ?7, ?8, ?9, ?10, 'pending', 1, ?11)",
                    params![
                        movement_id,
                        tenant_id,
                        c.component_product_id,
                        site_id,
                        total_deducted,
                        prev_stock,
                        new_stock,
                        sale_id,
                        format!(
                            "Modifier {} ({}) · Sale {sale_number} · {site_name}",
                            m.name.trim(),
                            line.product_name
                        ),
                        actor_id,
                        now,
                    ],
                )?;

                if let Some((inv_delta, cogs_delta)) = apply_inventory_balance_and_valuation_in_tx(
                    tx,
                    tenant_id,
                    site_id,
                    &c.component_product_id,
                    -total_deducted,
                    now,
                )? {
                    tx.execute(
                        "UPDATE sale_item_modifier_bom_components
                         SET inventory_cost_cents = ?1, cogs_cost_cents = ?2
                         WHERE id = ?3 AND tenant_id = ?4",
                        params![-inv_delta, -cogs_delta, snapshot_id, tenant_id],
                    )?;
                    tx.execute(
                        "UPDATE inventory_movements
                         SET inventory_value_delta_cents = ?1, cogs_value_delta_cents = ?2
                         WHERE id = ?3 AND tenant_id = ?4",
                        params![inv_delta, cogs_delta, movement_id, tenant_id],
                    )?;
                }
            }
        }
    }

    Ok(())
}

// ============================================================================
// Reservation seating + shared line resolution
// ============================================================================

struct ArrivedReservationRow {
    id: String,
    site_id: String,
    table_id: Option<String>,
    party_size: i64,
    starts_at: String,
    ends_at: String,
    status: String,
    version: i64,
}

fn find_reservation_holds_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    table_id: &str,
    now: &str,
) -> Result<Vec<String>, DbError> {
    let mut stmt = tx.prepare(
        "SELECT id FROM restaurant_reservations
         WHERE tenant_id = ?1 AND table_id = ?2
           AND (
               status = 'arrived'
               OR (status = 'booked' AND starts_at <= ?3 AND ends_at > ?3)
           )
         LIMIT 2",
    )?;
    let ids = stmt
        .query_map(params![tenant_id, table_id, now], |r| r.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    Ok(ids)
}

#[allow(clippy::too_many_arguments)]
fn prepare_reservation_seating_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    table_id: &str,
    guest_count: i64,
    sale_id: &str,
    res_ref: Option<&ReservationRefInput>,
    now: &str,
) -> Result<Option<ArrivedReservationRow>, RestaurantOrderError> {
    let Some(rref) = res_ref else {
        return Ok(None);
    };
    let row: Option<ArrivedReservationRow> = tx
        .query_row(
            "SELECT id, site_id, table_id, party_size, starts_at, ends_at, status, version
             FROM restaurant_reservations
             WHERE tenant_id = ?1 AND site_id = ?2 AND id = ?3
             LIMIT 1",
            params![tenant_id, site_id, rref.id],
            |r| {
                Ok(ArrivedReservationRow {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    table_id: r.get(2)?,
                    party_size: r.get(3)?,
                    starts_at: r.get(4)?,
                    ends_at: r.get(5)?,
                    status: r.get(6)?,
                    version: r.get(7)?,
                })
            },
        )
        .optional()?;
    let Some(row) = row else {
        return Err(reservation_err("missing"));
    };
    if row.version != rref.expected_version {
        return Err(reservation_err("version"));
    }
    if row.status != "arrived"
        || row.table_id.as_deref() != Some(table_id)
        || row.party_size != guest_count
    {
        return Err(reservation_err("state"));
    }
    // Check slot overlap against other booked/arrived reservations.
    let overlap: Option<String> = tx
        .query_row(
            "SELECT id FROM restaurant_reservations
             WHERE tenant_id = ?1 AND table_id = ?2 AND id != ?3
               AND status IN ('booked', 'arrived')
               AND starts_at < ?4 AND ends_at > ?5
             LIMIT 1",
            params![tenant_id, table_id, row.id, row.ends_at, row.starts_at],
            |r| r.get(0),
        )
        .optional()?;
    if overlap.is_some() {
        return Err(reservation_err("conflict"));
    }
    // Table must be empty (no open service or other draft).
    let open_svc: Option<String> = tx
        .query_row(
            "SELECT id FROM restaurant_services
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'open' LIMIT 1",
            params![tenant_id, table_id],
            |r| r.get(0),
        )
        .optional()?;
    let other_draft: Option<String> = tx
        .query_row(
            "SELECT id FROM sales
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'draft' AND id != ?3 LIMIT 1",
            params![tenant_id, table_id, sale_id],
            |r| r.get(0),
        )
        .optional()?;
    if open_svc.is_some() || other_draft.is_some() {
        return Err(reservation_err("state"));
    }
    let holds = find_reservation_holds_in_tx(tx, tenant_id, table_id, now)?;
    if holds.iter().any(|h| h != &row.id) {
        return Err(reservation_err("held"));
    }
    Ok(Some(row))
}

#[allow(clippy::too_many_arguments)]
fn seat_reservation_in_tx(
    tx: &Transaction<'_>,
    anchor: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    operation_id: &str,
    idem_guard: &TxIdempotencyGuard<'_>,
    before: &ArrivedReservationRow,
    service_id: &str,
    now: &str,
) -> Result<(), RestaurantOrderError> {
    let next_ver = before.version + 1;
    let changed = tx.execute(
        "UPDATE restaurant_reservations
         SET status = 'seated', service_id = ?1, seated_at = ?2,
             updated_at = ?2, version = ?3
         WHERE tenant_id = ?4 AND id = ?5 AND version = ?6 AND status = 'arrived'",
        params![
            service_id,
            now,
            next_ver,
            tenant_id,
            before.id,
            before.version,
        ],
    )?;
    if changed != 1 {
        return Err(reservation_err("version"));
    }
    tx.execute(
        "INSERT INTO reservation_events (
            id, tenant_id, site_id, reservation_id, version, kind,
            from_status, to_status, table_id, service_id, actor_id, operation_id, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, 'seated', ?6, 'seated', ?7, ?8, ?9, ?10, ?11)",
        params![
            nanoid_21(),
            tenant_id,
            before.site_id,
            before.id,
            next_ver,
            before.status,
            before.table_id,
            service_id,
            actor_id,
            operation_id,
            now,
        ],
    )?;
    let facts = json!({
        "id": before.id,
        "siteId": before.site_id,
        "tableId": before.table_id,
        "serviceId": service_id,
        "status": "seated",
        "version": next_ver,
        "partySize": before.party_size,
        "startsAt": before.starts_at,
        "endsAt": before.ends_at,
    });
    let before_audit = json!({
        "status": before.status,
        "version": before.version,
        "tableId": before.table_id,
        "startsAt": before.starts_at,
        "endsAt": before.ends_at,
    });
    let mut after_audit = facts.clone();
    if let Some(obj) = after_audit.as_object_mut() {
        obj.insert("kind".to_string(), json!("seated"));
    }
    write_audit_log_in_tx(
        tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "reservation.update",
            resource_type: "restaurant_reservation",
            resource_id: &before.id,
            before: Some(&before_audit),
            after: Some(&after_audit),
            metadata: None,
            operation_id: Some(operation_id),
            id: None,
            created_at: None,
        },
    )?;
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "restaurant_reservations",
            entity_id: &before.id,
            operation: "update",
            data: &facts,
            operation_id: Some(operation_id),
            idempotency_key: Some(idem_guard.idempotency_key),
            device_id: Some(idem_guard.device_id),
        },
    )?;
    Ok(())
}

struct ResolvedOrderLine {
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
    modifier_amount: f64,
    cat_price1: f64,
    cat_price2: f64,
    cat_price3: f64,
    discount: f64,
    tax_rate: f64,
    tax_kind: String,
    tax_amount: f64,
    cost_at_sale: f64,
    total: f64,
    notes: Option<String>,
    tracks_stock: bool,
    tracks_lots: bool,
    tracks_serials: bool,
    serial_ids: Vec<String>,
    tax_components: Vec<ResolvedOrderTaxComp>,
}

struct ResolvedOrderTaxComp {
    component_key: String,
    vat_rate_id: Option<String>,
    tax_kind: String,
    tax_rate: f64,
    taxable_amount: f64,
    tax_amount: f64,
    position: i64,
}

fn resolve_order_lines(
    conn: &Connection,
    tenant_id: &str,
    country_code: &str,
    items: &[OrderItemInput],
    price_includes_tax: bool,
) -> Result<(Vec<ResolvedOrderLine>, f64, f64), RestaurantOrderError> {
    let mut allowed_rates_by_kind: HashMap<String, Vec<f64>> = HashMap::new();
    {
        let mut vr_stmt = conn.prepare(
            "SELECT kind, rate FROM vat_rates
             WHERE tenant_id = ?1 AND is_active = 1
             ORDER BY rate ASC",
        )?;
        for row in vr_stmt.query_map(params![tenant_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
        })? {
            let (kind, rate) = row?;
            allowed_rates_by_kind.entry(kind).or_default().push(rate);
        }
    }

    let mut resolved = Vec::with_capacity(items.len());
    let mut subtotal = 0.0;
    let mut tax_amount = 0.0;

    for raw in items {
        let mod_amt = restaurant_modifier_input_amount(&raw.modifiers);
        let eff_unit_price = round_money(raw.unit_price + mod_amt);
        struct ProdRow {
            name: String,
            sku: String,
            cost: f64,
            tax_rate: f64,
            tax_kind: String,
            vat_rate_id: Option<String>,
            sell_by_fraction: bool,
            fraction_step: Option<f64>,
            fraction_minimum: Option<f64>,
            tracks_stock: bool,
            tracks_lots: bool,
            tracks_serials: bool,
            catalog_type: String,
            is_active: Option<i64>,
            price2: f64,
            price3: f64,
        }
        let prod: Option<ProdRow> = conn
            .query_row(
                "SELECT name, sku, cost, tax_rate, tax_kind, vat_rate_id,
                        sell_by_fraction, fraction_step, fraction_minimum,
                        tracks_stock, tracks_lots, tracks_serials,
                        COALESCE(catalog_type, 'standard'), is_active, price2, price3
                 FROM products
                 WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![raw.product_id, tenant_id],
                |r| {
                    Ok(ProdRow {
                        name: r.get(0)?,
                        sku: r.get(1)?,
                        cost: r.get(2)?,
                        tax_rate: r.get(3)?,
                        tax_kind: r.get(4)?,
                        vat_rate_id: r.get(5)?,
                        sell_by_fraction: r.get::<_, i64>(6)? != 0,
                        fraction_step: r.get(7)?,
                        fraction_minimum: r.get(8)?,
                        tracks_stock: r.get::<_, i64>(9)? != 0,
                        tracks_lots: r.get::<_, i64>(10)? != 0,
                        tracks_serials: r.get::<_, i64>(11)? != 0,
                        catalog_type: r.get(12)?,
                        is_active: r.get(13)?,
                        price2: r.get::<_, Option<f64>>(14)?.unwrap_or(0.0),
                        price3: r.get::<_, Option<f64>>(15)?.unwrap_or(0.0),
                    })
                },
            )
            .optional()?;
        let Some(prod) = prod else {
            return Err(CreateSaleError::ProductInvalid {
                product_id: raw.product_id.clone(),
                product_name: raw.product_id.clone(),
            }
            .into());
        };
        let ProdRow {
            name: prod_name,
            sku: prod_sku,
            cost: prod_cost,
            tax_rate: prod_tax_rate,
            tax_kind: prod_tax_kind,
            vat_rate_id: prod_vat_rate_id,
            sell_by_fraction,
            fraction_step,
            fraction_minimum,
            tracks_stock,
            tracks_lots,
            tracks_serials,
            catalog_type,
            is_active,
            price2: prod_price2,
            price3: prod_price3,
        } = prod;
        if is_active == Some(0) {
            return Err(CreateSaleError::ProductInvalid {
                product_id: raw.product_id.clone(),
                product_name: prod_name,
            }
            .into());
        }
        if catalog_type == "variant_parent" && tracks_stock {
            return Err(RestaurantOrderError::BadRequest {
                error_code: "PRODUCT_VARIANT_PARENT_NOT_SELLABLE",
                message: "A variant matrix parent cannot be sold or hold stock".to_string(),
                details: Some(json!({ "productId": raw.product_id })),
            });
        }
        if !tracks_serials && raw.serial_ids.as_ref().is_some_and(|s| !s.is_empty()) {
            return Err(RestaurantOrderError::BadRequest {
                error_code: "PRODUCT_SERIAL_SELECTION_NOT_ALLOWED",
                message: "Serial numbers can only be assigned to serialized products".to_string(),
                details: Some(json!({ "productId": raw.product_id })),
            });
        }

        type UnitRow = (f64, f64, f64, f64, i64, Option<String>, Option<i64>);
        let unit_row: Option<UnitRow> = conn
            .query_row(
                "SELECT uxp.equivalence, uxp.price, uxp.price2, uxp.price3, uxp.is_base,
                        u.standard_code, u.is_active
                 FROM unit_x_product uxp
                 INNER JOIN units u ON u.id = uxp.unit_id AND u.tenant_id = ?1
                 WHERE uxp.product_id = ?2 AND uxp.unit_id = ?3
                 LIMIT 1",
                params![tenant_id, raw.product_id, raw.unit_id],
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
                product_id: raw.product_id.clone(),
                product_name: prod_name,
                unit_id: raw.unit_id.clone(),
            }
            .into());
        };
        if unit_active == Some(0) {
            return Err(CreateSaleError::UnitInvalid {
                product_id: raw.product_id.clone(),
                product_name: prod_name,
                unit_id: raw.unit_id.clone(),
            }
            .into());
        }
        validate_fraction_policy(
            raw.quantity,
            &prod_name,
            sell_by_fraction,
            fraction_step,
            fraction_minimum,
        )?;
        if tracks_serials && (equivalence - 1.0).abs() > QUANTITY_EPSILON {
            return Err(RestaurantOrderError::BadRequest {
                error_code: "PRODUCT_SERIAL_SELECTION_REQUIRED",
                message: "Serialized products must be sold in their base unit".to_string(),
                details: Some(json!({
                    "productId": raw.product_id,
                    "unitId": raw.unit_id,
                    "equivalence": equivalence,
                })),
            });
        }

        let normalized_qty = round_quantity_12(raw.quantity * equivalence);
        if !normalized_qty.is_finite() || normalized_qty <= 0.0 {
            return Err(CreateSaleError::QuantityNonPositive.into());
        }

        let mut comp_stmt = conn.prepare(
            "SELECT component_key, vat_rate_id, tax_kind, tax_rate, position
             FROM product_tax_components
             WHERE tenant_id = ?1 AND product_id = ?2
             ORDER BY position ASC",
        )?;
        let mut defs: Vec<(String, Option<String>, String, f64, i64)> = comp_stmt
            .query_map(params![tenant_id, raw.product_id], |r| {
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

        if let Some(ref submitted_comps) = raw.tax_components {
            let requested_ids: Vec<Option<&str>> = submitted_comps
                .iter()
                .map(|c| c.get("vatRateId").and_then(Value::as_str))
                .collect();
            let unique_req: HashSet<Option<&str>> = requested_ids.iter().copied().collect();
            let catalog_ids: Vec<Option<&str>> = defs.iter().map(|d| d.1.as_deref()).collect();
            if unique_req.len() != requested_ids.len()
                || requested_ids.len() != catalog_ids.len()
                || requested_ids
                    .iter()
                    .zip(catalog_ids.iter())
                    .any(|(req, cat)| req != cat)
            {
                return Err(RestaurantOrderError::BadRequest {
                    error_code: "TAX_COMPONENTS_INVALID",
                    message: "Submitted tax components do not match the ordered product catalog"
                        .to_string(),
                    details: Some(json!({ "productId": raw.product_id })),
                });
            }
        }

        let catalog_tax_rate: f64 = defs.iter().map(|d| d.3).sum();
        let primary_tax_kind = defs[0].2.clone();
        if let Some(requested_rate) = raw.tax_rate {
            if defs.len() > 1 && (requested_rate - catalog_tax_rate).abs() > TAX_RATE_EPSILON {
                return Err(RestaurantOrderError::BadRequest {
                    error_code: "TAX_COMPONENTS_INVALID",
                    message:
                        "A legacy numeric override cannot replace a multi-component tax snapshot"
                            .to_string(),
                    details: Some(json!({ "productId": raw.product_id })),
                });
            }
            if (requested_rate - catalog_tax_rate).abs() > TAX_RATE_EPSILON {
                let allowed = allowed_rates_by_kind
                    .get(&primary_tax_kind)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let is_allowed = allowed
                    .iter()
                    .any(|&r| (r - requested_rate).abs() <= TAX_RATE_EPSILON);
                if !is_allowed {
                    return Err(RestaurantOrderError::BadRequest {
                        error_code: "TAX_RATE_KIND_INVALID",
                        message:
                            "The requested tax-rate override is not active for the product tax kind"
                                .to_string(),
                        details: Some(json!({
                            "productId": raw.product_id,
                            "taxKind": primary_tax_kind,
                            "requestedTaxRate": requested_rate,
                            "allowedTaxRates": allowed,
                        })),
                    });
                }
            }
            if defs.len() == 1 {
                defs[0].3 = requested_rate;
            }
        }

        if matches!(country_code, "MX" | "CL") {
            let effective: Vec<(&str, f64)> = defs
                .iter()
                .filter(|d| d.3 > 0.0)
                .map(|d| (d.2.as_str(), d.3))
                .collect();
            let supported =
                effective.len() <= 1 && effective.iter().all(|(kind, _)| *kind == "iva");
            if !supported {
                return Err(RestaurantOrderError::BadRequest {
                    error_code: "TAX_COMPONENTS_UNREPRESENTABLE",
                    message: format!(
                        "{country_code} fiscal output cannot represent this tax component combination"
                    ),
                    details: Some(json!({
                        "countryCode": country_code,
                        "components": effective
                            .iter()
                            .map(|(k, r)| json!({ "taxKind": k, "taxRate": r }))
                            .collect::<Vec<_>>(),
                    })),
                });
            }
        }

        let total_tax_rate: f64 = defs.iter().map(|d| d.3).sum();
        let (line_base, line_tax, line_total, _) = split_line_tax(
            eff_unit_price,
            raw.quantity,
            raw.discount,
            total_tax_rate,
            price_includes_tax,
        );
        let mut comp_snaps: Vec<ResolvedOrderTaxComp> = defs
            .into_iter()
            .map(|(key, vid, kind, rate, pos)| ResolvedOrderTaxComp {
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

        let catalog_price = |tier| {
            resolve_tier_unit_price(
                tier,
                [cat_p1, uxp_p2, uxp_p3],
                is_base_unit != 0,
                [cat_p1, prod_price2, prod_price3],
            )
        };
        let trimmed_notes = raw
            .notes
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        resolved.push(ResolvedOrderLine {
            id: nanoid_21(),
            product_id: raw.product_id.clone(),
            product_name: prod_name,
            product_sku: prod_sku,
            unit_id: raw.unit_id.clone(),
            unit_equivalence: equivalence,
            unit_standard_code,
            quantity: raw.quantity,
            normalized_quantity: normalized_qty,
            unit_price: eff_unit_price,
            modifier_amount: mod_amt,
            cat_price1: catalog_price(1),
            cat_price2: catalog_price(2),
            cat_price3: catalog_price(3),
            discount: round_money(raw.discount),
            tax_rate: total_tax_rate,
            tax_kind: primary_tax_kind,
            tax_amount: line_tax,
            cost_at_sale: round_money(prod_cost),
            total: line_total,
            notes: trimmed_notes,
            tracks_stock,
            tracks_lots,
            tracks_serials,
            serial_ids: raw.serial_ids.clone().unwrap_or_default(),
            tax_components: comp_snaps,
        });
    }

    Ok((resolved, subtotal, tax_amount))
}

fn clear_actor_pending_round_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    service_id: &str,
    raw_pending: Option<&str>,
    actor_id: &str,
) -> Result<(), DbError> {
    let Some(raw) = raw_pending else {
        return Ok(());
    };
    let Ok(mut map) = serde_json::from_str::<HashMap<String, PendingRoundEntry>>(raw) else {
        return Ok(());
    };
    if !map.contains_key(actor_id) {
        return Ok(());
    }
    let now_ms = Utc::now().timestamp_millis();
    map.retain(|k, entry| {
        k != actor_id
            && DateTime::parse_from_rfc3339(&entry.seen_at)
                .map(|dt| now_ms - dt.timestamp_millis() < PENDING_ROUND_TTL_MS)
                .unwrap_or(false)
    });
    let next = if map.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&map).expect("pending_rounds serializes"))
    };
    tx.execute(
        "UPDATE restaurant_services SET pending_rounds = ?1
         WHERE id = ?2 AND tenant_id = ?3",
        params![next, service_id, tenant_id],
    )?;
    Ok(())
}

// ============================================================================
// restaurantServices.openCheck
// ============================================================================

pub fn open_restaurant_check_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    args: &OpenCheckArgs<'_>,
    idem_guard: &TxIdempotencyGuard<'_>,
) -> Result<OpenCheckOutcome, RestaurantOrderError> {
    // Pre-tx lookups (table site, active cash session, sequential, locale, header snapshots, items).
    let caller_site_id = args.caller_site_id.ok_or(CreateSaleError::SiteRequired)?;
    let pre_table: Option<(String, String, String, Option<i64>)> = conn
        .query_row(
            "SELECT id, site_id, name, seat_count
             FROM restaurant_tables
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1
               AND site_id = ?3
             LIMIT 1",
            params![args.table_id, args.tenant_id, caller_site_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((_, table_site_id, _, _)) = pre_table else {
        return Err(RestaurantOrderError::NotFound {
            error_code: "RESTAURANT_TABLE_NOT_FOUND",
            message: "Restaurant table was not found at the active site".to_string(),
            details: Some(json!({ "tableId": args.table_id })),
        });
    };

    let active_session_id =
        get_active_cash_session_id(conn, args.tenant_id, &table_site_id, args.actor_id)?
            .ok_or(CreateSaleError::CashSessionRequired)?;

    let seq_row: Option<(String, String)> = conn
        .query_row(
            "SELECT seq.id, s.name
             FROM sequentials seq
             INNER JOIN sites s ON s.id = seq.site_id
             WHERE seq.tenant_id = ?1
               AND seq.document_type = 'sale'
               AND seq.site_id = ?2
               AND s.tenant_id = ?1
               AND s.is_active = 1
             ORDER BY seq.id ASC
             LIMIT 1",
            params![args.tenant_id, table_site_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((sequential_id, site_name_for_notes)) = seq_row else {
        return Err(CreateSaleError::SequentialMissing {
            site_id: table_site_id,
        }
        .into());
    };

    let locale = resolve_tenant_locale(conn, args.tenant_id)?;
    let sale_currency_code = resolve_tenant_currency_code(conn, args.tenant_id)?;
    let settings_raw: Option<String> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![args.tenant_id],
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

    let snapshots = resolve_header_snapshots(
        conn,
        args.tenant_id,
        None,
        &table_site_id,
        args.actor_id,
        &locale.locale,
    )?;
    let business_clock = resolve_tenant_business_clock(conn, args.tenant_id, Utc::now())?;
    let now = now_iso_utc();
    let sale_id = nanoid_21();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, args.tenant_id, &business_clock, Utc::now())?;
    let (resolved_lines, subtotal, tax_amount) = resolve_order_lines(
        &tx,
        args.tenant_id,
        &locale.country_code,
        args.items,
        price_includes_tax,
    )?;
    let total = round_money(subtotal + tax_amount);

    if !is_module_active_for_tenant(&tx, args.tenant_id, "dine-in")? {
        return Err(RestaurantOrderError::Forbidden {
            error_code: "MODULE_NOT_ACTIVATED",
            message: "Module 'dine-in' is not activated for this tenant".to_string(),
            details: Some(json!({ "moduleId": "dine-in" })),
        });
    }

    // Re-check active cash session inside writer.
    let session_open: Option<String> = tx
        .query_row(
            "SELECT id FROM cash_sessions
             WHERE id = ?1 AND tenant_id = ?2 AND status = 'open' LIMIT 1",
            params![active_session_id, args.tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if session_open.is_none() {
        return Err(CreateSaleError::CashSessionRequired.into());
    }

    // Re-check active table inside writer.
    let table_row: Option<(String, String, Option<i64>)> = tx
        .query_row(
            "SELECT id, name, seat_count FROM restaurant_tables
             WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3 AND is_active = 1
             LIMIT 1",
            params![args.table_id, args.tenant_id, table_site_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((table_id, table_name, table_seat_count)) = table_row else {
        return Err(RestaurantOrderError::NotFound {
            error_code: "RESTAURANT_TABLE_NOT_FOUND",
            message: "Restaurant table was not found at the active site".to_string(),
            details: Some(json!({ "tableId": args.table_id, "siteId": table_site_id })),
        });
    };

    // Validate modifier catalog authority + modifier groups.
    assert_restaurant_modifier_authority_in_tx(
        &tx,
        args.tenant_id,
        &table_site_id,
        args.actor_id,
        args.items,
    )?;
    let modifier_groups =
        assert_restaurant_modifier_groups_in_tx(&tx, args.tenant_id, &table_site_id, args.items)?;

    if let Some(seat_count) = table_seat_count
        && args.guest_count > seat_count
    {
        return Err(RestaurantOrderError::BadRequest {
            error_code: "RESTAURANT_SERVICE_CAPACITY_EXCEEDED",
            message: "Guest count exceeds the configured table capacity".to_string(),
            details: Some(json!({ "guestCount": args.guest_count, "seatCount": seat_count })),
        });
    }

    // Reject unnormalized drafts on this table.
    let unnormalized: Option<String> = tx
        .query_row(
            "SELECT s.id FROM sales s
             LEFT JOIN restaurant_checks rc ON rc.sale_id = s.id AND rc.tenant_id = ?1
             WHERE s.tenant_id = ?1 AND s.table_id = ?2 AND s.status = 'draft'
               AND rc.id IS NULL AND s.id != ?3
             LIMIT 1",
            params![args.tenant_id, table_id, sale_id],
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

    // Check site stock for tracked products.
    let mut required_stock: HashMap<&str, (f64, &str)> = HashMap::new();
    for line in &resolved_lines {
        if !line.tracks_stock {
            continue;
        }
        let e = required_stock
            .entry(line.product_id.as_str())
            .or_insert((0.0, line.product_name.as_str()));
        e.0 = round_quantity_12(e.0 + line.normalized_quantity);
    }
    for (&pid, &(req_qty, pname)) in &required_stock {
        let available: f64 = tx
            .query_row(
                "SELECT on_hand FROM inventory_balances
                 WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                params![args.tenant_id, table_site_id, pid],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0.0);
        if available + QUANTITY_EPSILON < req_qty {
            return Err(conflict_details(
                "SALE_INSUFFICIENT_STOCK",
                format!(
                    "Insufficient stock for \"{pname}\" at the active site. Available: {available}, requested: {req_qty}"
                ),
                json!({
                    "productName": pname,
                    "available": available,
                    "requested": req_qty,
                }),
            ));
        }
    }

    // Allocate sale number.
    let (seq_prefix, seq_val): (String, i64) = tx
        .query_row(
            "SELECT prefix, current_value FROM sequentials
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![sequential_id, args.tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| {
            conflict_details(
                "DOCUMENT_SEQUENTIAL_CHANGED",
                "The selected document sequential is no longer available",
                json!({ "sequentialId": sequential_id }),
            )
        })?;
    let next_seq = seq_val + 1;
    let adv = tx.execute(
        "UPDATE sequentials SET current_value = ?1, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND current_value = ?5",
        params![next_seq, now, sequential_id, args.tenant_id, seq_val],
    )?;
    if adv != 1 {
        return Err(conflict_details(
            "DOCUMENT_SEQUENTIAL_CHANGED",
            "The document sequential changed while its number was being allocated",
            json!({ "sequentialId": sequential_id, "expectedValue": seq_val }),
        ));
    }
    let sale_number = format!("{seq_prefix}{next_seq:06}");

    let check_label_clean = args
        .check_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    // Insert suspended draft sale row.
    tx.execute(
        "INSERT INTO sales (
            id, tenant_id, sale_number, customer_id, price_tier,
            customer_name_snapshot, site_name_snapshot, cashier_name_snapshot,
            subtotal, tax_amount, discount_amount, total, rounding_adjustment,
            currency_code, exchange_rate_at_sale, settle_currency_code,
            payment_method, payment_status, status, cash_session_id, table_id,
            suspended_at, suspended_by, suspended_label,
            created_by, sync_status, sync_version, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, NULL, ?4,
            ?5, ?6, ?7,
            ?8, ?9, 0, ?10, 0,
            ?11, 1, NULL,
            'cash', 'pending', 'draft', ?12, ?13,
            ?14, ?15, ?16,
            ?15, 'pending', 1, ?14, ?14
         )",
        params![
            sale_id,
            args.tenant_id,
            sale_number,
            args.price_tier,
            snapshots.customer_name,
            snapshots.site_name,
            snapshots.cashier_name,
            subtotal,
            tax_amount,
            total,
            sale_currency_code,
            active_session_id,
            table_id,
            now,
            args.actor_id,
            table_name,
        ],
    )?;

    // Insert provisional pending cash tender.
    tx.execute(
        "INSERT INTO sale_payments (
            id, tenant_id, sale_id, method, amount, reference, loyalty_points,
            confirmation_status, confirmation_source, confirmed_by, confirmed_at,
            sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, 'cash', ?4, NULL, NULL, NULL, NULL, NULL, NULL, 'pending', 1, ?5)",
        params![nanoid_21(), args.tenant_id, sale_id, total, now],
    )?;

    // Preload product stock totals for tracked items.
    let mut product_stock_state: HashMap<String, f64> = HashMap::new();
    for line in &resolved_lines {
        if !product_stock_state.contains_key(&line.product_id) {
            let tot: f64 = tx
                .query_row(
                    "SELECT COALESCE(total, 0) FROM product_stock_totals
                     WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
                    params![args.tenant_id, line.product_id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0.0);
            product_stock_state.insert(line.product_id.clone(), round_quantity_12(tot));
        }
    }

    // Insert sale_items, tax components, and inventory deductions.
    let mut consumed_lot_ids: Vec<String> = Vec::new();
    for line in &resolved_lines {
        tx.execute(
            "INSERT INTO sale_items (
                id, sale_id, product_id, product_name_snapshot, product_sku_snapshot,
                tracks_stock_snapshot, quantity, unit_price,
                catalog_unit_price1, catalog_unit_price2, catalog_unit_price3,
                unit_id, unit_equivalence, unit_standard_code,
                discount, manual_discount_rate, tax_rate, tax_kind, tax_amount,
                cost_at_sale, total, currency_code, exchange_rate_at_sale,
                settle_currency_code, notes, restaurant_modifier_amount
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8,
                ?9, ?10, ?11,
                ?12, ?13, ?14,
                ?15, ?15, ?16, ?17, ?18,
                ?19, ?20, ?21, 1,
                NULL, ?22, ?23
             )",
            params![
                line.id,
                sale_id,
                line.product_id,
                line.product_name,
                line.product_sku,
                if line.tracks_stock { 1 } else { 0 },
                line.quantity,
                line.unit_price,
                line.cat_price1,
                line.cat_price2,
                line.cat_price3,
                line.unit_id,
                line.unit_equivalence,
                line.unit_standard_code,
                line.discount,
                line.tax_rate,
                line.tax_kind,
                line.tax_amount,
                line.cost_at_sale,
                line.total,
                sale_currency_code,
                line.notes,
                line.modifier_amount,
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
                    args.tenant_id,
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
        let serial_cost_cents = if line.tracks_serials {
            Some(assign_product_serials_to_sale_line_in_tx(
                &tx,
                args.tenant_id,
                &table_site_id,
                &line.product_id,
                &line.id,
                &line.serial_ids,
                line.normalized_quantity,
                &now,
                args.operation_id,
                idem_guard,
            )?)
        } else {
            None
        };
        if !line.tracks_stock {
            continue;
        }
        let prev_stock = product_stock_state
            .get(&line.product_id)
            .copied()
            .unwrap_or(0.0);
        let new_stock = round_quantity_12(prev_stock - line.normalized_quantity);
        product_stock_state.insert(line.product_id.clone(), new_stock);
        let movement_id = nanoid_21();
        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type, quantity,
                previous_stock, new_stock, reference, notes, created_by,
                sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'sale', ?5, ?6, ?7, ?8, ?9, ?10, 'pending', 1, ?11)",
            params![
                movement_id,
                args.tenant_id,
                line.product_id,
                table_site_id,
                line.normalized_quantity,
                prev_stock,
                new_stock,
                sale_id,
                format!("Sale {sale_number} · {site_name_for_notes}"),
                args.actor_id,
                now,
            ],
        )?;
        if let Some(sc_cents) = serial_cost_cents {
            tx.execute(
                "UPDATE sale_items SET inventory_cost_cents = ?1, cogs_cost_cents = ?2 WHERE id = ?3",
                params![sc_cents, sc_cents, line.id],
            )?;
            tx.execute(
                "UPDATE inventory_movements
                 SET inventory_value_delta_cents = ?1, cogs_value_delta_cents = ?2
                 WHERE id = ?3 AND tenant_id = ?4",
                params![-sc_cents, -sc_cents, movement_id, args.tenant_id],
            )?;
        }
        if let Some((inv_delta, cogs_delta)) = apply_inventory_balance_and_valuation_in_tx(
            &tx,
            args.tenant_id,
            &table_site_id,
            &line.product_id,
            -line.normalized_quantity,
            &now,
        )? && serial_cost_cents.is_none()
        {
            tx.execute(
                "UPDATE sale_items SET inventory_cost_cents = ?1, cogs_cost_cents = ?2 WHERE id = ?3",
                params![-inv_delta, -cogs_delta, line.id],
            )?;
            tx.execute(
                "UPDATE inventory_movements
                 SET inventory_value_delta_cents = ?1, cogs_value_delta_cents = ?2
                 WHERE id = ?3 AND tenant_id = ?4",
                params![inv_delta, cogs_delta, movement_id, args.tenant_id],
            )?;
        }
        if line.tracks_lots {
            let lot_cost_cents = consume_lots_for_sale_line_in_tx(
                &tx,
                args.tenant_id,
                &table_site_id,
                &line.product_id,
                &line.id,
                line.normalized_quantity,
                &now,
                &business_clock.business_date,
                &mut consumed_lot_ids,
            )?;
            tx.execute(
                "UPDATE sale_items SET inventory_cost_cents = ?1, cogs_cost_cents = ?2 WHERE id = ?3",
                params![lot_cost_cents, lot_cost_cents, line.id],
            )?;
            tx.execute(
                "UPDATE inventory_movements
                 SET inventory_value_delta_cents = ?1, cogs_value_delta_cents = ?2
                 WHERE id = ?3 AND tenant_id = ?4",
                params![
                    -lot_cost_cents,
                    -lot_cost_cents,
                    movement_id,
                    args.tenant_id
                ],
            )?;
        }
    }
    if !consumed_lot_ids.is_empty() {
        let mut evidence = Map::new();
        evidence.insert("saleId".into(), json!(sale_id));
        enqueue_inventory_lot_snapshots_in_tx(
            &tx,
            args.tenant_id,
            idem_guard.device_id,
            args.operation_id,
            idem_guard.idempotency_key,
            &consumed_lot_ids,
            &evidence,
        )?;
    }

    // Deduct dish combos/bundles and modifier BOM ingredients.
    deduct_bundle_components_in_tx(
        &tx,
        args.tenant_id,
        &table_site_id,
        &sale_id,
        &sale_number,
        &site_name_for_notes,
        args.actor_id,
        &now,
        &resolved_lines,
        &mut product_stock_state,
    )?;

    let bom_lines: Vec<BomLine<'_>> = resolved_lines
        .iter()
        .enumerate()
        .map(|(idx, line)| (line, &args.items[idx], modifier_groups[idx].as_slice()))
        .collect();
    deduct_modifier_bom_in_tx(
        &tx,
        args.tenant_id,
        &table_site_id,
        &sale_id,
        &sale_number,
        &site_name_for_notes,
        args.actor_id,
        &now,
        &bom_lines,
        &mut product_stock_state,
    )?;

    // Reservation seating + resolve or create open restaurant_service.
    let reservation = prepare_reservation_seating_in_tx(
        &tx,
        args.tenant_id,
        &table_site_id,
        &table_id,
        args.guest_count,
        &sale_id,
        args.reservation,
        &now,
    )?;

    struct SvcInfo {
        id: String,
        guest_count: Option<i64>,
        pending_rounds: Option<String>,
    }
    struct ExistingSvcRow {
        id: String,
        site_id: String,
        guest_count: Option<i64>,
        pending_rounds: Option<String>,
        version: i64,
    }
    let existing_svc: Option<ExistingSvcRow> = tx
        .query_row(
            "SELECT id, site_id, guest_count, pending_rounds, version
             FROM restaurant_services
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'open'
             LIMIT 1",
            params![args.tenant_id, table_id],
            |r| {
                Ok(ExistingSvcRow {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    guest_count: r.get(2)?,
                    pending_rounds: r.get(3)?,
                    version: r.get(4)?,
                })
            },
        )
        .optional()?;
    let service = match existing_svc {
        None => {
            if reservation.is_none()
                && !find_reservation_holds_in_tx(&tx, args.tenant_id, &table_id, &now)?.is_empty()
            {
                return Err(reservation_err("held"));
            }
            let sid = nanoid_21();
            tx.execute(
                "INSERT INTO restaurant_services (
                    id, tenant_id, site_id, table_id, status, guest_count,
                    opened_by, opened_at, version, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, 'open', ?5, ?6, ?7, 1, ?7, ?7)",
                params![
                    sid,
                    args.tenant_id,
                    table_site_id,
                    table_id,
                    args.guest_count,
                    args.actor_id,
                    now,
                ],
            )?;
            SvcInfo {
                id: sid,
                guest_count: Some(args.guest_count),
                pending_rounds: None,
            }
        }
        Some(ExistingSvcRow {
            id: sid,
            site_id: svc_site,
            guest_count: svc_gc,
            pending_rounds: svc_pr,
            version: svc_ver,
        }) => {
            if svc_site != table_site_id {
                return Err(conflict(
                    "RESTAURANT_SERVICE_STATE_INVALID",
                    "The open restaurant service belongs to another site",
                ));
            }
            if let Some(gc) = svc_gc
                && gc != args.guest_count
            {
                return Err(conflict_details(
                    "RESTAURANT_SERVICE_GUEST_COUNT_CONFLICT",
                    "The table already has an open service with a different guest count",
                    json!({
                        "expectedGuestCount": gc,
                        "receivedGuestCount": args.guest_count,
                    }),
                ));
            }
            if svc_gc.is_none() {
                let updated = tx.execute(
                    "UPDATE restaurant_services
                     SET guest_count = ?1, version = ?2, updated_at = ?3
                     WHERE id = ?4 AND tenant_id = ?5 AND status = 'open' AND version = ?6",
                    params![
                        args.guest_count,
                        svc_ver + 1,
                        now,
                        sid,
                        args.tenant_id,
                        svc_ver,
                    ],
                )?;
                if updated != 1 {
                    return Err(conflict(
                        "RESTAURANT_SERVICE_STATE_INVALID",
                        "Restaurant service changed while its guest count was being established",
                    ));
                }
            }
            SvcInfo {
                id: sid,
                guest_count: Some(args.guest_count),
                pending_rounds: svc_pr,
            }
        }
    };

    if let Some(ref res_row) = reservation {
        seat_reservation_in_tx(
            &tx,
            anchor,
            args.tenant_id,
            args.actor_id,
            args.operation_id,
            idem_guard,
            res_row,
            &service.id,
            &now,
        )?;
    }
    clear_actor_pending_round_in_tx(
        &tx,
        args.tenant_id,
        &service.id,
        service.pending_rounds.as_deref(),
        args.actor_id,
    )?;

    // Check capacity ceilings.
    let open_checks: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_checks
         WHERE tenant_id = ?1 AND service_id = ?2 AND status = 'open'",
        params![args.tenant_id, service.id],
        |r| r.get(0),
    )?;
    if open_checks >= RESTAURANT_MAX_OPEN_CHECKS {
        return Err(conflict_details(
            "RESTAURANT_SERVICE_LIMIT_REACHED",
            "The restaurant service reached the maximum number of open checks",
            json!({ "maximumOpenChecks": RESTAURANT_MAX_OPEN_CHECKS }),
        ));
    }
    let current_lines: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_check_lines cl
         INNER JOIN restaurant_checks rc ON rc.id = cl.check_id AND rc.tenant_id = ?1
         WHERE cl.tenant_id = ?1 AND rc.service_id = ?2 AND rc.status = 'open'",
        params![args.tenant_id, service.id],
        |r| r.get(0),
    )?;
    let current_mods: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_line_modifiers m
         INNER JOIN restaurant_check_lines cl ON cl.id = m.check_line_id AND cl.tenant_id = ?1
         INNER JOIN restaurant_checks rc ON rc.id = cl.check_id AND rc.tenant_id = ?1
         WHERE m.tenant_id = ?1 AND rc.service_id = ?2 AND rc.status = 'open'",
        params![args.tenant_id, service.id],
        |r| r.get(0),
    )?;
    let req_lines = args.items.len() as i64;
    let req_mods: i64 = args.items.iter().map(|i| i.modifiers.len() as i64).sum();
    if current_lines + req_lines > RESTAURANT_MAX_OPEN_LINES
        || current_mods + req_mods > RESTAURANT_MAX_OPEN_MODIFIERS
    {
        return Err(conflict_details(
            "RESTAURANT_SERVICE_LIMIT_REACHED",
            "Settle or split existing checks before adding more lines to this table service",
            json!({
                "currentLineCount": current_lines,
                "requestedLineCount": req_lines,
                "maximumLineCount": RESTAURANT_MAX_OPEN_LINES,
                "currentModifierCount": current_mods,
                "requestedModifierCount": req_mods,
                "maximumModifierCount": RESTAURANT_MAX_OPEN_MODIFIERS,
            }),
        ));
    }

    // Insert check, diners, courses, round 1, check lines, and modifiers.
    let check_id = nanoid_21();
    tx.execute(
        "INSERT INTO restaurant_checks (
            id, tenant_id, service_id, sale_id, label, status,
            opened_by, opened_at, version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6, ?7, 1, ?7, ?7)",
        params![
            check_id,
            args.tenant_id,
            service.id,
            sale_id,
            check_label_clean,
            args.actor_id,
            now,
        ],
    )?;

    struct ExistingDiner {
        id: String,
        label: Option<String>,
        seat_number: Option<i64>,
        is_active: bool,
    }
    let existing_diners: Vec<ExistingDiner> = {
        let mut stmt = tx.prepare(
            "SELECT id, label, seat_number, is_active
             FROM restaurant_diners
             WHERE tenant_id = ?1 AND service_id = ?2",
        )?;
        stmt.query_map(params![args.tenant_id, service.id], |r| {
            Ok(ExistingDiner {
                id: r.get(0)?,
                label: r.get(1)?,
                seat_number: r.get(2)?,
                is_active: r.get::<_, i64>(3)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    let mut by_seat: HashMap<i64, &ExistingDiner> = HashMap::new();
    for d in &existing_diners {
        if let Some(sn) = d.seat_number {
            by_seat.insert(sn, d);
        }
    }
    let active_diner_count = existing_diners.iter().filter(|d| d.is_active).count() as i64;
    let diners_becoming_active = args
        .diners
        .iter()
        .filter(|d| {
            let ex = d.seat_number.and_then(|sn| by_seat.get(&sn).copied());
            ex.is_none_or(|e| !e.is_active)
        })
        .count() as i64;
    if active_diner_count + diners_becoming_active > args.guest_count {
        return Err(conflict_details(
            "RESTAURANT_SERVICE_DINER_INVALID",
            "Active diners cannot exceed the established guest count",
            json!({
                "activeDinerCount": active_diner_count,
                "requestedAdditionalDiners": diners_becoming_active,
                "guestCount": args.guest_count,
            }),
        ));
    }

    let mut diner_id_by_client: HashMap<&str, String> = HashMap::new();
    for diner in args.diners {
        let req_label = diner
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if let Some(ex) = diner.seat_number.and_then(|sn| by_seat.get(&sn).copied()) {
            if let (Some(rl), Some(el)) = (&req_label, &ex.label)
                && rl != el
            {
                return Err(conflict_details(
                    "RESTAURANT_SERVICE_DINER_INVALID",
                    "The requested seat belongs to a differently named diner",
                    json!({ "seatNumber": diner.seat_number }),
                ));
            }
            if !ex.is_active || (ex.label.is_none() && req_label.is_some()) {
                let next_lbl = ex.label.as_deref().or(req_label.as_deref());
                tx.execute(
                    "UPDATE restaurant_diners SET label = ?1, is_active = 1, updated_at = ?2
                     WHERE id = ?3 AND tenant_id = ?4 AND service_id = ?5",
                    params![next_lbl, now, ex.id, args.tenant_id, service.id],
                )?;
            }
            diner_id_by_client.insert(diner.client_id.as_str(), ex.id.clone());
        } else {
            let did = nanoid_21();
            tx.execute(
                "INSERT INTO restaurant_diners (
                    id, tenant_id, service_id, label, seat_number, is_active, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6)",
                params![
                    did,
                    args.tenant_id,
                    service.id,
                    req_label,
                    diner.seat_number,
                    now,
                ],
            )?;
            diner_id_by_client.insert(diner.client_id.as_str(), did);
        }
    }

    let mut course_id_by_key: HashMap<&str, String> = HashMap::new();
    for (pos, &ck) in RESTAURANT_COURSE_KEYS.iter().enumerate() {
        if !args.items.iter().any(|i| i.course_key == ck) {
            continue;
        }
        let cid = nanoid_21();
        tx.execute(
            "INSERT INTO restaurant_courses (
                id, tenant_id, check_id, course_key, name, position, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6)",
            params![cid, args.tenant_id, check_id, ck, pos as i64, now],
        )?;
        course_id_by_key.insert(ck, cid);
    }

    let round_id = nanoid_21();
    let round_label_clean = args.round_label.map(str::trim).filter(|s| !s.is_empty());
    tx.execute(
        "INSERT INTO restaurant_rounds (
            id, tenant_id, check_id, sequence, label, status,
            submitted_by, submitted_at, created_at
         ) VALUES (?1, ?2, ?3, 1, ?4, 'submitted', ?5, ?6, ?6)",
        params![
            round_id,
            args.tenant_id,
            check_id,
            round_label_clean,
            args.actor_id,
            now,
        ],
    )?;

    for (idx, line) in resolved_lines.iter().enumerate() {
        let item = &args.items[idx];
        let diner_id = match item.diner_client_id.as_deref() {
            Some(dcid) => Some(
                diner_id_by_client
                    .get(dcid)
                    .ok_or_else(|| RestaurantOrderError::BadRequest {
                        error_code: "RESTAURANT_SERVICE_DINER_INVALID",
                        message: "Restaurant line references an unknown diner".to_string(),
                        details: None,
                    })?
                    .as_str(),
            ),
            None => None,
        };
        let check_line_id = nanoid_21();
        tx.execute(
            "INSERT INTO restaurant_check_lines (
                id, tenant_id, check_id, sale_item_id, round_id, course_id, diner_id, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                check_line_id,
                args.tenant_id,
                check_id,
                line.id,
                round_id,
                course_id_by_key
                    .get(item.course_key.as_str())
                    .map(String::as_str),
                diner_id,
                now,
            ],
        )?;
        for (pos, modifier) in item.modifiers.iter().enumerate() {
            let rg = modifier_groups[idx][pos].as_ref();
            tx.execute(
                "INSERT INTO restaurant_line_modifiers (
                    id, tenant_id, check_line_id, catalog_id, catalog_version,
                    group_id, group_kind, name, quantity, unit_price_delta, position, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    nanoid_21(),
                    args.tenant_id,
                    check_line_id,
                    modifier.catalog_id,
                    modifier.catalog_version,
                    rg.map(|g| g.id.as_str()),
                    rg.map(|g| g.kind.as_str()),
                    modifier.name.trim(),
                    modifier.quantity,
                    round_money(modifier.unit_price_delta),
                    pos as i64,
                    now,
                ],
            )?;
        }
    }

    // Audit sale.park + KDS submission + sync outbox + atomic idempotency ref.
    let park_after = json!({
        "status": "draft",
        "tableId": table_id,
        "serviceId": service.id,
        "checkId": check_id,
        "guestCount": service.guest_count,
    });
    let park_meta = json!({
        "atomicRestaurantOpen": true,
        "saleNumber": sale_number,
        "tableName": table_name,
        "lineCount": resolved_lines.len(),
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.actor_id,
            action: "sale.park",
            resource_type: "sale",
            resource_id: &sale_id,
            before: None,
            after: Some(&park_after),
            metadata: Some(&park_meta),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    submit_kitchen_sale_in_tx(&tx, args.tenant_id, &table_site_id, args.actor_id, &sale_id)?;

    let sync_data = json!({
        "id": sale_id,
        "saleNumber": sale_number,
        "total": total,
        "siteId": table_site_id,
        "cashSessionId": active_session_id,
        "paymentStatus": "pending",
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "sales",
            entity_id: &sale_id,
            operation: "create",
            data: &sync_data,
            operation_id: Some(args.operation_id),
            idempotency_key: Some(idem_guard.idempotency_key),
            device_id: Some(idem_guard.device_id),
        },
    )?;

    let result_ref = json!({
        COMMAND_RESULT_REF_KEY: {
            "schemaVersion": 1,
            "kind": "sale_completion",
            "saleId": sale_id,
            "responseShape": "fresh",
            "change": 0,
            "loyaltyPointsEarned": 0,
        }
    });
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
        &result_ref,
    )?;

    tx.commit()?;
    Ok(OpenCheckOutcome { sale_id })
}

// ============================================================================
// restaurantServices.addRound
// ============================================================================

pub fn add_restaurant_round_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    args: &AddRoundArgs<'_>,
    idem_guard: &TxIdempotencyGuard<'_>,
) -> Result<AddRoundResult, RestaurantOrderError> {
    let Some(caller_site_id) = args.caller_site_id else {
        return Err(RestaurantOrderError::NotFound {
            error_code: "RESTAURANT_TABLE_NOT_FOUND",
            message: "Restaurant table was not found at the active site".to_string(),
            details: None,
        });
    };
    let pre_table: Option<(String, String, String)> = conn
        .query_row(
            "SELECT id, site_id, name FROM restaurant_tables
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1
               AND site_id = ?3
             LIMIT 1",
            params![args.table_id, args.tenant_id, caller_site_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((_, table_site_id, _)) = pre_table else {
        return Err(RestaurantOrderError::NotFound {
            error_code: "RESTAURANT_TABLE_NOT_FOUND",
            message: "Restaurant table was not found at the active site".to_string(),
            details: None,
        });
    };

    let site_name: Option<String> = conn
        .query_row(
            "SELECT name FROM sites WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
            params![table_site_id, args.tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(site_name) = site_name else {
        return Err(RestaurantOrderError::NotFound {
            error_code: "RESTAURANT_TABLE_NOT_FOUND",
            message: "Restaurant table site is not active".to_string(),
            details: None,
        });
    };

    let active_session_id =
        get_active_cash_session_id(conn, args.tenant_id, &table_site_id, args.actor_id)?
            .ok_or(CreateSaleError::CashSessionRequired)?;

    let pre_check: Option<String> = conn
        .query_row(
            "SELECT rc.id
             FROM restaurant_checks rc
             INNER JOIN restaurant_services rs
               ON rs.id = rc.service_id AND rs.tenant_id = ?1
              AND rs.table_id = ?2 AND rs.status = 'open'
             INNER JOIN sales s
               ON s.id = rc.sale_id AND s.tenant_id = ?1
             WHERE rc.id = ?3 AND rc.tenant_id = ?1 AND rc.status = 'open'
             LIMIT 1",
            params![args.tenant_id, args.table_id, args.check_id],
            |r| r.get(0),
        )
        .optional()?;
    if pre_check.is_none() {
        return Err(conflict(
            "RESTAURANT_SPLIT_STALE",
            "The restaurant check is no longer open",
        ));
    }

    let settings_raw: Option<String> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![args.tenant_id],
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

    let locale = resolve_tenant_locale(conn, args.tenant_id)?;
    let business_clock = resolve_tenant_business_clock(conn, args.tenant_id, Utc::now())?;
    let now = now_iso_utc();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, args.tenant_id, &business_clock, Utc::now())?;
    let (resolved_lines, added_subtotal, added_tax) = resolve_order_lines(
        &tx,
        args.tenant_id,
        &locale.country_code,
        args.items,
        price_includes_tax,
    )?;
    if !is_module_active_for_tenant(&tx, args.tenant_id, "dine-in")? {
        return Err(RestaurantOrderError::Forbidden {
            error_code: "MODULE_NOT_ACTIVATED",
            message: "Module 'dine-in' is not activated for this tenant".to_string(),
            details: Some(json!({ "moduleId": "dine-in" })),
        });
    }

    let table_row: Option<(String, String)> = tx
        .query_row(
            "SELECT id, name FROM restaurant_tables
             WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3 AND is_active = 1
             LIMIT 1",
            params![args.table_id, args.tenant_id, table_site_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((table_id, table_name)) = table_row else {
        return Err(RestaurantOrderError::NotFound {
            error_code: "RESTAURANT_TABLE_NOT_FOUND",
            message: "Restaurant table was not found at the active site".to_string(),
            details: None,
        });
    };

    let svc_row: Option<(String, String, Option<i64>, Option<String>)> = tx
        .query_row(
            "SELECT id, site_id, guest_count, pending_rounds
             FROM restaurant_services
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'open'
             LIMIT 1",
            params![args.tenant_id, table_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((service_id, svc_site, service_guest_count, svc_pending_rounds)) = svc_row else {
        return Err(conflict(
            "RESTAURANT_SERVICE_NOT_OPEN",
            "The table has no open service",
        ));
    };
    if svc_site != table_site_id {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant service site does not match its physical table",
        ));
    }

    let unnormalized: Option<String> = tx
        .query_row(
            "SELECT s.id FROM sales s
             LEFT JOIN restaurant_checks rc ON rc.sale_id = s.id AND rc.tenant_id = ?1
             WHERE s.tenant_id = ?1 AND s.table_id = ?2 AND s.status = 'draft' AND rc.id IS NULL
             LIMIT 1",
            params![args.tenant_id, table_id],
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

    let check_row: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT id, sale_id, version FROM restaurant_checks
             WHERE id = ?1 AND tenant_id = ?2 AND service_id = ?3 AND status = 'open'
             LIMIT 1",
            params![args.check_id, args.tenant_id, service_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((check_id, sale_id, check_version)) = check_row else {
        return Err(conflict(
            "RESTAURANT_SPLIT_STALE",
            "The restaurant check changed since it was last read",
        ));
    };
    if check_version != args.expected_check_version {
        return Err(conflict(
            "RESTAURANT_SPLIT_STALE",
            "The restaurant check changed since it was last read",
        ));
    }

    struct OpenSaleInfo {
        sale_number: String,
        status: String,
        suspended_at: Option<String>,
        table_id: Option<String>,
        cash_session_id: Option<String>,
        subtotal: f64,
        tax_amount: f64,
        discount_amount: f64,
        tip_amount: f64,
        service_charge_amount: f64,
        total: f64,
        payment_method: String,
        currency_code: String,
        sync_version: i64,
    }
    let sale: Option<OpenSaleInfo> = tx
        .query_row(
            "SELECT sale_number, status, suspended_at, table_id, cash_session_id,
                    subtotal, tax_amount, discount_amount, tip_amount,
                    service_charge_amount, total, payment_method, currency_code, sync_version
             FROM sales WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![sale_id, args.tenant_id],
            |r| {
                Ok(OpenSaleInfo {
                    sale_number: r.get(0)?,
                    status: r.get(1)?,
                    suspended_at: r.get(2)?,
                    table_id: r.get(3)?,
                    cash_session_id: r.get(4)?,
                    subtotal: r.get::<_, Option<f64>>(5)?.unwrap_or(0.0),
                    tax_amount: r.get::<_, Option<f64>>(6)?.unwrap_or(0.0),
                    discount_amount: r.get::<_, Option<f64>>(7)?.unwrap_or(0.0),
                    tip_amount: r.get::<_, Option<f64>>(8)?.unwrap_or(0.0),
                    service_charge_amount: r.get::<_, Option<f64>>(9)?.unwrap_or(0.0),
                    total: r.get::<_, Option<f64>>(10)?.unwrap_or(0.0),
                    payment_method: r
                        .get::<_, Option<String>>(11)?
                        .unwrap_or_else(|| "cash".to_string()),
                    currency_code: r
                        .get::<_, Option<String>>(12)?
                        .unwrap_or_else(|| "COP".to_string()),
                    sync_version: r.get::<_, Option<i64>>(13)?.unwrap_or(0),
                })
            },
        )
        .optional()?;
    let Some(sale) = sale else {
        return Err(conflict_details(
            "RESTAURANT_SPLIT_CHECK_IN_USE",
            "This check is currently resumed on a register",
            json!({ "saleId": sale_id }),
        ));
    };
    if sale.status != "draft" || sale.suspended_at.is_none() {
        return Err(conflict_details(
            "RESTAURANT_SPLIT_CHECK_IN_USE",
            "This check is currently resumed on a register",
            json!({ "saleId": sale_id }),
        ));
    }
    if sale.table_id.as_deref() != Some(table_id.as_str()) {
        return Err(conflict(
            "RESTAURANT_SERVICE_STATE_INVALID",
            "Restaurant check sale is not parked at this table",
        ));
    }
    let ext_bound: Option<String> = tx
        .query_row(
            "SELECT id FROM external_orders WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
            params![args.tenant_id, sale_id],
            |r| r.get(0),
        )
        .optional()?;
    if ext_bound.is_some() {
        return Err(conflict(
            "EXTERNAL_ORDER_STATE_INVALID",
            "External order changed or conflicts with recorded evidence",
        ));
    }
    let session_open: Option<String> = tx
        .query_row(
            "SELECT id FROM cash_sessions
             WHERE id = ?1 AND tenant_id = ?2 AND status = 'open' LIMIT 1",
            params![active_session_id, args.tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if session_open.is_none() {
        return Err(CreateSaleError::CashSessionRequired.into());
    }
    if let Some(ref existing_cs) = sale.cash_session_id {
        let cs_site: Option<String> = tx
            .query_row(
                "SELECT site_id FROM cash_sessions WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![existing_cs, args.tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if cs_site.as_deref().is_some_and(|s| s != table_site_id) {
            return Err(conflict(
                "RESTAURANT_SERVICE_STATE_INVALID",
                "Draft cash session and restaurant table belong to different sites",
            ));
        }
    }

    // Verify existing draft header matches frozen lines.
    let existing_totals: Vec<f64> = {
        let mut stmt = tx.prepare("SELECT total FROM sale_items WHERE sale_id = ?1")?;
        stmt.query_map(params![sale_id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    let existing_gross = existing_totals
        .iter()
        .fold(0.0, |sum, &t| round_money(sum + t));
    let expected_total = round_money(
        sale.subtotal + sale.tax_amount - sale.discount_amount
            + sale.tip_amount
            + sale.service_charge_amount,
    );
    if existing_totals.is_empty()
        || expected_total != round_money(sale.total)
        || existing_gross != round_money(sale.subtotal + sale.tax_amount)
    {
        return Err(conflict_details(
            "SALE_SPLIT_INVALID_STATUS",
            "The suspended draft header is inconsistent with its frozen amounts",
            json!({ "saleId": sale_id }),
        ));
    }

    assert_restaurant_modifier_authority_in_tx(
        &tx,
        args.tenant_id,
        &table_site_id,
        args.actor_id,
        args.items,
    )?;
    let modifier_groups =
        assert_restaurant_modifier_groups_in_tx(&tx, args.tenant_id, &table_site_id, args.items)?;

    // Projection ceilings.
    let open_lines: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_check_lines cl
         INNER JOIN restaurant_checks rc ON rc.id = cl.check_id AND rc.tenant_id = ?1
         WHERE cl.tenant_id = ?1 AND rc.service_id = ?2 AND rc.status = 'open'",
        params![args.tenant_id, service_id],
        |r| r.get(0),
    )?;
    let open_rounds: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_rounds rr
         INNER JOIN restaurant_checks rc ON rc.id = rr.check_id AND rc.tenant_id = ?1
         WHERE rr.tenant_id = ?1 AND rc.service_id = ?2 AND rc.status = 'open'",
        params![args.tenant_id, service_id],
        |r| r.get(0),
    )?;
    let open_mods: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_line_modifiers m
         INNER JOIN restaurant_check_lines cl ON cl.id = m.check_line_id AND cl.tenant_id = ?1
         INNER JOIN restaurant_checks rc ON rc.id = cl.check_id AND rc.tenant_id = ?1
         WHERE m.tenant_id = ?1 AND rc.service_id = ?2 AND rc.status = 'open'",
        params![args.tenant_id, service_id],
        |r| r.get(0),
    )?;
    let added_mods: i64 = args.items.iter().map(|i| i.modifiers.len() as i64).sum();
    if open_lines + (resolved_lines.len() as i64) > RESTAURANT_MAX_OPEN_LINES
        || open_rounds + 1 > RESTAURANT_MAX_OPEN_ROUNDS
        || open_mods + added_mods > RESTAURANT_MAX_OPEN_MODIFIERS
    {
        return Err(conflict(
            "RESTAURANT_SERVICE_LIMIT_REACHED",
            "Restaurant service reached its open line, round, or modifier projection limit",
        ));
    }

    // Check site stock for tracked items.
    let mut required_stock: HashMap<&str, (f64, &str)> = HashMap::new();
    for line in &resolved_lines {
        if !line.tracks_stock {
            continue;
        }
        let e = required_stock
            .entry(line.product_id.as_str())
            .or_insert((0.0, line.product_name.as_str()));
        e.0 = round_quantity_12(e.0 + line.normalized_quantity);
    }
    for (&pid, &(req_qty, pname)) in &required_stock {
        let available: f64 = tx
            .query_row(
                "SELECT on_hand FROM inventory_balances
                 WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                params![args.tenant_id, table_site_id, pid],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0.0);
        if available + QUANTITY_EPSILON < req_qty {
            return Err(conflict_details(
                "SALE_INSUFFICIENT_STOCK",
                format!(
                    "Insufficient stock for \"{pname}\" at the active site. Available: {available}, requested: {req_qty}"
                ),
                json!({
                    "productName": pname,
                    "available": available,
                    "requested": req_qty,
                }),
            ));
        }
    }

    let mut product_stock_state: HashMap<String, f64> = HashMap::new();
    for line in &resolved_lines {
        if !product_stock_state.contains_key(&line.product_id) {
            let tot: f64 = tx
                .query_row(
                    "SELECT COALESCE(total, 0) FROM product_stock_totals
                     WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
                    params![args.tenant_id, line.product_id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0.0);
            product_stock_state.insert(line.product_id.clone(), round_quantity_12(tot));
        }
    }

    let mut consumed_lot_ids: Vec<String> = Vec::new();
    for line in &resolved_lines {
        tx.execute(
            "INSERT INTO sale_items (
                id, sale_id, product_id, product_name_snapshot, product_sku_snapshot,
                tracks_stock_snapshot, quantity, unit_price,
                catalog_unit_price1, catalog_unit_price2, catalog_unit_price3,
                unit_id, unit_equivalence, unit_standard_code,
                discount, manual_discount_rate, tax_rate, tax_kind, tax_amount,
                cost_at_sale, total, currency_code, exchange_rate_at_sale,
                settle_currency_code, notes, restaurant_modifier_amount
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8,
                ?9, ?10, ?11,
                ?12, ?13, ?14,
                ?15, ?15, ?16, ?17, ?18,
                ?19, ?20, ?21, 1,
                NULL, ?22, ?23
             )",
            params![
                line.id,
                sale_id,
                line.product_id,
                line.product_name,
                line.product_sku,
                if line.tracks_stock { 1 } else { 0 },
                line.quantity,
                line.unit_price,
                line.cat_price1,
                line.cat_price2,
                line.cat_price3,
                line.unit_id,
                line.unit_equivalence,
                line.unit_standard_code,
                line.discount,
                line.tax_rate,
                line.tax_kind,
                line.tax_amount,
                line.cost_at_sale,
                line.total,
                sale.currency_code,
                line.notes,
                line.modifier_amount,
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
                    args.tenant_id,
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
        let serial_cost_cents = if line.tracks_serials {
            Some(assign_product_serials_to_sale_line_in_tx(
                &tx,
                args.tenant_id,
                &table_site_id,
                &line.product_id,
                &line.id,
                &line.serial_ids,
                line.normalized_quantity,
                &now,
                args.operation_id,
                idem_guard,
            )?)
        } else {
            None
        };
        if !line.tracks_stock {
            continue;
        }
        let prev_stock = product_stock_state
            .get(&line.product_id)
            .copied()
            .unwrap_or(0.0);
        let new_stock = round_quantity_12(prev_stock - line.normalized_quantity);
        product_stock_state.insert(line.product_id.clone(), new_stock);
        let movement_id = nanoid_21();
        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type, quantity,
                previous_stock, new_stock, reference, notes, created_by,
                sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'sale', ?5, ?6, ?7, ?8, ?9, ?10, 'pending', 1, ?11)",
            params![
                movement_id,
                args.tenant_id,
                line.product_id,
                table_site_id,
                line.normalized_quantity,
                prev_stock,
                new_stock,
                sale_id,
                format!("Round · Sale {} · {site_name}", sale.sale_number),
                args.actor_id,
                now,
            ],
        )?;
        if let Some(sc_cents) = serial_cost_cents {
            tx.execute(
                "UPDATE sale_items SET inventory_cost_cents = ?1, cogs_cost_cents = ?2 WHERE id = ?3",
                params![sc_cents, sc_cents, line.id],
            )?;
            tx.execute(
                "UPDATE inventory_movements
                 SET inventory_value_delta_cents = ?1, cogs_value_delta_cents = ?2
                 WHERE id = ?3 AND tenant_id = ?4",
                params![-sc_cents, -sc_cents, movement_id, args.tenant_id],
            )?;
        }
        if let Some((inv_delta, cogs_delta)) = apply_inventory_balance_and_valuation_in_tx(
            &tx,
            args.tenant_id,
            &table_site_id,
            &line.product_id,
            -line.normalized_quantity,
            &now,
        )? && serial_cost_cents.is_none()
        {
            tx.execute(
                "UPDATE sale_items SET inventory_cost_cents = ?1, cogs_cost_cents = ?2 WHERE id = ?3",
                params![-inv_delta, -cogs_delta, line.id],
            )?;
            tx.execute(
                "UPDATE inventory_movements
                 SET inventory_value_delta_cents = ?1, cogs_value_delta_cents = ?2
                 WHERE id = ?3 AND tenant_id = ?4",
                params![inv_delta, cogs_delta, movement_id, args.tenant_id],
            )?;
        }
        if line.tracks_lots {
            let lot_cost_cents = consume_lots_for_sale_line_in_tx(
                &tx,
                args.tenant_id,
                &table_site_id,
                &line.product_id,
                &line.id,
                line.normalized_quantity,
                &now,
                &business_clock.business_date,
                &mut consumed_lot_ids,
            )?;
            tx.execute(
                "UPDATE sale_items SET inventory_cost_cents = ?1, cogs_cost_cents = ?2 WHERE id = ?3",
                params![lot_cost_cents, lot_cost_cents, line.id],
            )?;
            tx.execute(
                "UPDATE inventory_movements
                 SET inventory_value_delta_cents = ?1, cogs_value_delta_cents = ?2
                 WHERE id = ?3 AND tenant_id = ?4",
                params![
                    -lot_cost_cents,
                    -lot_cost_cents,
                    movement_id,
                    args.tenant_id
                ],
            )?;
        }
    }
    if !consumed_lot_ids.is_empty() {
        let mut evidence = Map::new();
        evidence.insert("saleId".into(), json!(sale_id));
        enqueue_inventory_lot_snapshots_in_tx(
            &tx,
            args.tenant_id,
            idem_guard.device_id,
            args.operation_id,
            idem_guard.idempotency_key,
            &consumed_lot_ids,
            &evidence,
        )?;
    }

    deduct_bundle_components_in_tx(
        &tx,
        args.tenant_id,
        &table_site_id,
        &sale_id,
        &sale.sale_number,
        &site_name,
        args.actor_id,
        &now,
        &resolved_lines,
        &mut product_stock_state,
    )?;

    let bom_lines: Vec<BomLine<'_>> = resolved_lines
        .iter()
        .enumerate()
        .map(|(idx, line)| (line, &args.items[idx], modifier_groups[idx].as_slice()))
        .collect();
    deduct_modifier_bom_in_tx(
        &tx,
        args.tenant_id,
        &table_site_id,
        &sale_id,
        &sale.sale_number,
        &site_name,
        args.actor_id,
        &now,
        &bom_lines,
        &mut product_stock_state,
    )?;

    // Resolve or create diners.
    struct ExistingDiner {
        id: String,
        label: Option<String>,
        seat_number: Option<i64>,
        is_active: bool,
    }
    let existing_diners: Vec<ExistingDiner> = {
        let mut stmt = tx.prepare(
            "SELECT id, label, seat_number, is_active
             FROM restaurant_diners WHERE tenant_id = ?1 AND service_id = ?2",
        )?;
        stmt.query_map(params![args.tenant_id, service_id], |r| {
            Ok(ExistingDiner {
                id: r.get(0)?,
                label: r.get(1)?,
                seat_number: r.get(2)?,
                is_active: r.get::<_, i64>(3)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    let mut by_seat: HashMap<i64, &ExistingDiner> = HashMap::new();
    for d in &existing_diners {
        if let Some(sn) = d.seat_number {
            by_seat.insert(sn, d);
        }
    }
    let mut active_diner_count = existing_diners.iter().filter(|d| d.is_active).count() as i64;
    let mut diner_id_by_client: HashMap<&str, String> = HashMap::new();
    for diner in args.diners {
        if let (Some(gc), Some(sn)) = (service_guest_count, diner.seat_number)
            && sn > gc
        {
            return Err(conflict(
                "RESTAURANT_SERVICE_DINER_INVALID",
                "Diner seat exceeds the established guest count",
            ));
        }
        let next_label = diner
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if let Some(ex) = diner.seat_number.and_then(|sn| by_seat.get(&sn).copied()) {
            if let (Some(nl), Some(el)) = (&next_label, &ex.label)
                && nl != el
            {
                return Err(conflict(
                    "RESTAURANT_SERVICE_DINER_INVALID",
                    "Seated diner label conflicts with the existing diner on that seat",
                ));
            }
            if !ex.is_active {
                active_diner_count += 1;
                if active_diner_count > RESTAURANT_MAX_ACTIVE_DINERS {
                    return Err(conflict(
                        "RESTAURANT_SERVICE_LIMIT_REACHED",
                        "Restaurant service reached its active diner limit",
                    ));
                }
                if let Some(gc) = service_guest_count
                    && active_diner_count > gc
                {
                    return Err(conflict(
                        "RESTAURANT_SERVICE_DINER_INVALID",
                        "Active diners exceed the established guest count",
                    ));
                }
                let lbl = ex.label.as_deref().or(next_label.as_deref());
                tx.execute(
                    "UPDATE restaurant_diners SET is_active = 1, label = ?1, updated_at = ?2
                     WHERE id = ?3 AND tenant_id = ?4",
                    params![lbl, now, ex.id, args.tenant_id],
                )?;
            }
            diner_id_by_client.insert(diner.client_id.as_str(), ex.id.clone());
        } else {
            active_diner_count += 1;
            if active_diner_count > RESTAURANT_MAX_ACTIVE_DINERS {
                return Err(conflict(
                    "RESTAURANT_SERVICE_LIMIT_REACHED",
                    "Restaurant service reached its active diner limit",
                ));
            }
            if let Some(gc) = service_guest_count
                && active_diner_count > gc
            {
                return Err(conflict(
                    "RESTAURANT_SERVICE_DINER_INVALID",
                    "Active diners exceed the established guest count",
                ));
            }
            let did = nanoid_21();
            tx.execute(
                "INSERT INTO restaurant_diners (
                    id, tenant_id, service_id, label, seat_number, is_active, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6)",
                params![
                    did,
                    args.tenant_id,
                    service_id,
                    next_label,
                    diner.seat_number,
                    now,
                ],
            )?;
            diner_id_by_client.insert(diner.client_id.as_str(), did);
        }
    }

    // Reuse or insert courses on this check.
    let existing_courses: Vec<(String, String, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT id, course_key, position FROM restaurant_courses
             WHERE tenant_id = ?1 AND check_id = ?2",
        )?;
        stmt.query_map(params![args.tenant_id, check_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    let mut course_id_by_key: HashMap<String, String> = existing_courses
        .iter()
        .map(|(id, ck, _)| (ck.clone(), id.clone()))
        .collect();
    let mut used_positions: HashSet<i64> = existing_courses.iter().map(|(_, _, p)| *p).collect();
    for (idx, &ck) in RESTAURANT_COURSE_KEYS.iter().enumerate() {
        if course_id_by_key.contains_key(ck) || !args.items.iter().any(|i| i.course_key == ck) {
            continue;
        }
        let mut pos = idx as i64;
        while used_positions.contains(&pos) {
            pos = (pos + 1) % 21;
        }
        used_positions.insert(pos);
        let cid = nanoid_21();
        tx.execute(
            "INSERT INTO restaurant_courses (
                id, tenant_id, check_id, course_key, name, position, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6)",
            params![cid, args.tenant_id, check_id, ck, pos, now],
        )?;
        course_id_by_key.insert(ck.to_string(), cid);
    }

    // Insert next sequential round.
    let max_seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM restaurant_rounds
             WHERE tenant_id = ?1 AND check_id = ?2",
        params![args.tenant_id, check_id],
        |r| r.get(0),
    )?;
    let round_sequence = max_seq + 1;
    let round_id = nanoid_21();
    let round_label_clean = args.round_label.map(str::trim).filter(|s| !s.is_empty());
    tx.execute(
        "INSERT INTO restaurant_rounds (
            id, tenant_id, check_id, sequence, label, status,
            submitted_by, submitted_at, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, 'submitted', ?6, ?7, ?7)",
        params![
            round_id,
            args.tenant_id,
            check_id,
            round_sequence,
            round_label_clean,
            args.actor_id,
            now,
        ],
    )?;

    for (idx, line) in resolved_lines.iter().enumerate() {
        let item = &args.items[idx];
        let diner_id = match item.diner_client_id.as_deref() {
            Some(dcid) => Some(
                diner_id_by_client
                    .get(dcid)
                    .ok_or_else(|| RestaurantOrderError::BadRequest {
                        error_code: "RESTAURANT_SERVICE_DINER_INVALID",
                        message: "Order line references an unknown diner".to_string(),
                        details: None,
                    })?
                    .as_str(),
            ),
            None => None,
        };
        let check_line_id = nanoid_21();
        tx.execute(
            "INSERT INTO restaurant_check_lines (
                id, tenant_id, check_id, sale_item_id, round_id, course_id, diner_id, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                check_line_id,
                args.tenant_id,
                check_id,
                line.id,
                round_id,
                course_id_by_key.get(&item.course_key).map(String::as_str),
                diner_id,
                now,
            ],
        )?;
        for (pos, modifier) in item.modifiers.iter().enumerate() {
            let rg = modifier_groups[idx][pos].as_ref();
            tx.execute(
                "INSERT INTO restaurant_line_modifiers (
                    id, tenant_id, check_line_id, catalog_id, catalog_version,
                    group_id, group_kind, name, quantity, unit_price_delta, position, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    nanoid_21(),
                    args.tenant_id,
                    check_line_id,
                    modifier.catalog_id,
                    modifier.catalog_version,
                    rg.map(|g| g.id.as_str()),
                    rg.map(|g| g.kind.as_str()),
                    modifier.name.trim(),
                    modifier.quantity,
                    round_money(modifier.unit_price_delta),
                    pos as i64,
                    now,
                ],
            )?;
        }
    }

    // Update sale header + provisional tender + check version.
    let next_subtotal = round_money(sale.subtotal + added_subtotal);
    let next_tax = round_money(sale.tax_amount + added_tax);
    let next_total = round_money(
        next_subtotal + next_tax - sale.discount_amount
            + sale.tip_amount
            + sale.service_charge_amount,
    );
    let next_sync_ver = sale.sync_version + 1;
    let next_cs = sale
        .cash_session_id
        .as_deref()
        .unwrap_or(&active_session_id);
    let sale_updated = tx.execute(
        "UPDATE sales
         SET subtotal = ?1, tax_amount = ?2, total = ?3, cash_session_id = ?4,
             payment_status = 'pending', sync_status = 'pending',
             sync_version = ?5, updated_at = ?6
         WHERE id = ?7 AND tenant_id = ?8
           AND status = 'draft' AND suspended_at IS NOT NULL",
        params![
            next_subtotal,
            next_tax,
            next_total,
            next_cs,
            next_sync_ver,
            now,
            sale_id,
            args.tenant_id,
        ],
    )?;
    if sale_updated != 1 {
        return Err(conflict(
            "RESTAURANT_SPLIT_CHECK_IN_USE",
            "This check was resumed while the round was being added",
        ));
    }

    tx.execute(
        "DELETE FROM sale_payments WHERE tenant_id = ?1 AND sale_id = ?2",
        params![args.tenant_id, sale_id],
    )?;
    let conf_status: Option<&str> = if sale.payment_method == "transfer" {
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
            args.tenant_id,
            sale_id,
            sale.payment_method,
            next_total,
            conf_status,
            now,
        ],
    )?;

    let next_check_version = check_version + 1;
    let check_updated = tx.execute(
        "UPDATE restaurant_checks
         SET version = ?1, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND status = 'open' AND version = ?5",
        params![
            next_check_version,
            now,
            check_id,
            args.tenant_id,
            check_version,
        ],
    )?;
    if check_updated != 1 {
        return Err(conflict(
            "RESTAURANT_SPLIT_STALE",
            "Restaurant check changed while adding the round",
        ));
    }

    clear_actor_pending_round_in_tx(
        &tx,
        args.tenant_id,
        &service_id,
        svc_pending_rounds.as_deref(),
        args.actor_id,
    )?;

    // Dispatch ONLY the newly added round's lines to KDS.
    submit_kitchen_sale_in_tx(&tx, args.tenant_id, &table_site_id, args.actor_id, &sale_id)?;

    let before_audit = json!({ "version": check_version, "total": sale.total });
    let after_audit = json!({
        "version": next_check_version,
        "roundId": round_id,
        "roundSequence": round_sequence,
        "addedLineCount": resolved_lines.len(),
        "total": next_total,
    });
    let meta_val = json!({
        "saleId": sale_id,
        "saleNumber": sale.sale_number,
        "tableId": table_id,
        "tableName": table_name,
        "siteId": table_site_id,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.actor_id,
            action: "restaurant_check.round_added",
            resource_type: "restaurant_check",
            resource_id: &check_id,
            before: Some(&before_audit),
            after: Some(&after_audit),
            metadata: Some(&meta_val),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": sale_id,
        "saleNumber": sale.sale_number,
        "total": next_total,
        "siteId": table_site_id,
        "syncVersion": next_sync_ver,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "sales",
            entity_id: &sale_id,
            operation: "update",
            data: &sync_data,
            operation_id: Some(args.operation_id),
            idempotency_key: Some(idem_guard.idempotency_key),
            device_id: Some(idem_guard.device_id),
        },
    )?;

    let result = AddRoundResult {
        check_id,
        check_version: next_check_version,
        sale_id,
        sale_number: sale.sale_number,
        round_id,
        round_sequence,
        added_line_count: resolved_lines.len(),
        subtotal: next_subtotal,
        tax_amount: next_tax,
        total: next_total,
    };
    let result_val = serde_json::to_value(&result).expect("AddRoundResult serializes");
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
