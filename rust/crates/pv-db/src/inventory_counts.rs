//! Blind physical inventory count sessions, replenishment suggestions, countable
//! product picker, and movement source resolution (`inventory.{listCountSessions,
//! getCountSession, listCountableProducts, listReplenishmentSuggestions,
//! resolveMovementSource, createCountSession, saveCountSession, submitCountSession,
//! approveCountSession, rejectCountSession}`).

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Transaction, params, types::Value as SqlValue};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::idempotency::{IdempotencyLookup, TxIdempotencyGuard, complete_command_in_tx};
use crate::inventory::ensure_inventory_balances_for_site;
use crate::inventory_lots::{
    InventoryLotsError, LOT_COST_ADJUSTMENT_REFERENCE_PREFIX, StoredLotRow,
    get_untouched_lot_blocked_reason,
};
use crate::inventory_write::{
    InventoryWriteError, apply_inventory_balance_delta_full_in_tx, legacy_inventory_value_cents,
    read_product_valuation, round_quantity,
};
use crate::locale::{
    BusinessClockError, assert_tenant_business_clock_current, resolve_tenant_business_clock,
};
use crate::pharmacy::PharmacyError;
use crate::pharmacy_compliance::{
    FneLedgerMovement, FneLedgerScope, append_fne_ledger_entries_in_tx,
    find_effective_fne_authorization,
};
use crate::product_serials::normalize_serial_number;
use crate::sales_create::allocate_inventory_value_cents;
use crate::sales_read::site_of_sale;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx, row_payload_in_tx};
use crate::{DbError, DbPool, ensure_tenant_site, nanoid_21, now_iso_utc};

const MAX_IDENTITIES: usize = 10_000;
const EPSILON: f64 = 1e-9;

#[derive(Debug)]
pub enum InventoryCountError {
    BadRequest {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    NotFound(String),
    Conflict {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Forbidden {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    PreconditionFailed {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Db(DbError),
}

impl From<DbError> for InventoryCountError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for InventoryCountError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

impl From<InventoryWriteError> for InventoryCountError {
    fn from(value: InventoryWriteError) -> Self {
        match value {
            InventoryWriteError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code,
                message,
                details,
            },
            InventoryWriteError::NotFound(message) => Self::NotFound(message),
            InventoryWriteError::Conflict {
                error_code,
                message,
            } => Self::Conflict {
                error_code,
                message,
                details: None,
            },
            InventoryWriteError::Forbidden {
                error_code,
                message,
            } => Self::Conflict {
                error_code,
                message,
                details: None,
            },
            InventoryWriteError::ValueInvalid(message) => Self::Conflict {
                error_code: "INVENTORY_VALUE_INVALID",
                message,
                details: None,
            },
            InventoryWriteError::Db(e) => Self::Db(e),
        }
    }
}

impl From<BusinessClockError> for InventoryCountError {
    fn from(value: BusinessClockError) -> Self {
        match value {
            BusinessClockError::Db(e) => Self::Db(e),
            BusinessClockError::InvalidTimezone => Self::BadRequest {
                error_code: Some("BUSINESS_CLOCK_INVALID_TIMEZONE"),
                message: "Tenant timezone is invalid".to_string(),
                details: None,
            },
            BusinessClockError::StaleLocale | BusinessClockError::StaleBusinessDate => {
                Self::Conflict {
                    error_code: "BUSINESS_CLOCK_STALE",
                    message: "Business clock changed during approval".to_string(),
                    details: None,
                }
            }
        }
    }
}

impl From<PharmacyError> for InventoryCountError {
    fn from(value: PharmacyError) -> Self {
        match value {
            PharmacyError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code: Some(error_code),
                message,
                details,
            },
            PharmacyError::NotFound { message, .. } => Self::NotFound(message),
            PharmacyError::Conflict {
                error_code,
                message,
                details,
            } => Self::Conflict {
                error_code,
                message,
                details,
            },
            PharmacyError::Forbidden {
                error_code,
                message,
                details,
            } => Self::Forbidden {
                error_code,
                message,
                details,
            },
            PharmacyError::PreconditionFailed {
                error_code,
                message,
                details,
            } => Self::PreconditionFailed {
                error_code,
                message,
                details,
            },
            PharmacyError::Db(e) => Self::Db(e),
        }
    }
}

impl From<InventoryLotsError> for InventoryCountError {
    fn from(value: InventoryLotsError) -> Self {
        match value {
            InventoryLotsError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code: Some(error_code),
                message,
                details,
            },
            InventoryLotsError::NotFound { message, .. } => Self::NotFound(message),
            InventoryLotsError::Conflict {
                error_code,
                message,
                details,
            } => Self::Conflict {
                error_code,
                message,
                details,
            },
            InventoryLotsError::Forbidden {
                error_code,
                message,
            }
            | InventoryLotsError::PreconditionFailed {
                error_code,
                message,
            } => Self::Conflict {
                error_code,
                message,
                details: None,
            },
            InventoryLotsError::Db(e) => Self::Db(e),
        }
    }
}

const MAX_SAFE_INVENTORY_CENTS: i128 = 9_007_199_254_740_991;

fn inventory_value_invalid_err() -> InventoryCountError {
    InventoryCountError::Conflict {
        error_code: "INVENTORY_VALUE_INVALID",
        message: "Inventory carrying value is outside the exact supported range".to_string(),
        details: None,
    }
}

fn legacy_inventory_cents(quantity: f64, unit_cost: f64) -> Result<i64, InventoryCountError> {
    let cents = legacy_inventory_value_cents(quantity, unit_cost)
        .map_err(|_| inventory_value_invalid_err())?;
    if cents.abs() > MAX_SAFE_INVENTORY_CENTS {
        return Err(inventory_value_invalid_err());
    }
    Ok(cents as i64)
}

fn checked_add_inventory_cents(left: i64, right: i64) -> Result<i64, InventoryCountError> {
    let sum = (left as i128)
        .checked_add(right as i128)
        .ok_or_else(inventory_value_invalid_err)?;
    if sum.abs() > MAX_SAFE_INVENTORY_CENTS {
        return Err(inventory_value_invalid_err());
    }
    Ok(sum as i64)
}

fn escape_like_pattern(value: &str) -> String {
    value
        .replace('!', "!!")
        .replace('%', "!%")
        .replace('_', "!_")
}

fn quantity_diff(left: f64, right: f64) -> f64 {
    let d = left - right;
    if d == 0.0 { 0.0 } else { d }
}

// ============================================================================
// 1. listCountableProducts
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CountableProductDto {
    pub product_id: String,
    pub product_name: String,
    pub product_sku: String,
    pub tracks_lots: bool,
    pub tracks_serials: bool,
    pub catalog_type: String,
}

pub fn list_countable_products_by_site(
    pool: &DbPool,
    tenant_id: &str,
    site_id: &str,
) -> Result<Vec<CountableProductDto>, InventoryCountError> {
    let ok = pool.with_conn(|conn| ensure_tenant_site(conn, tenant_id, site_id))?;
    if !ok {
        return Err(InventoryCountError::NotFound("Site not found".to_string()));
    }
    ensure_inventory_balances_for_site(pool, tenant_id, site_id)?;
    let rows = pool.with_conn(|conn| -> Result<Vec<CountableProductDto>, DbError> {
        let mut stmt = conn.prepare(
            "SELECT ib.product_id, p.name, p.sku, COALESCE(p.tracks_lots, 0),
                    COALESCE(p.tracks_serials, 0), COALESCE(p.catalog_type, 'standard')
             FROM inventory_balances ib
             INNER JOIN products p ON ib.product_id = p.id AND p.tenant_id = ?1
             WHERE ib.tenant_id = ?1
               AND ib.site_id = ?2
               AND COALESCE(p.is_active, 1) = 1
               AND COALESCE(p.tracks_stock, 1) = 1
             ORDER BY p.name ASC",
        )?;
        let rows = stmt
            .query_map(params![tenant_id, site_id], |r| {
                Ok(CountableProductDto {
                    product_id: r.get(0)?,
                    product_name: r.get(1)?,
                    product_sku: r.get(2)?,
                    tracks_lots: r.get::<_, i64>(3)? != 0,
                    tracks_serials: r.get::<_, i64>(4)? != 0,
                    catalog_type: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;
    Ok(rows)
}

// ============================================================================
// 2. listReplenishmentSuggestions
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplenishmentSuggestionItem {
    pub product_id: String,
    pub product_name: String,
    pub product_sku: String,
    pub tracks_lots: bool,
    pub tracks_serials: bool,
    pub catalog_type: String,
    pub min_stock: f64,
    pub unit_id: String,
    pub unit_name: String,
    pub unit_abbreviation: String,
    pub unit_cost: f64,
    pub on_hand: f64,
    pub reserved: f64,
    pub available: f64,
    pub on_order: f64,
    pub projected_available: f64,
    pub suggested_quantity: f64,
    pub can_draft: bool,
    pub blocked_reason: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplenishmentSuggestionsResponse {
    pub items: Vec<ReplenishmentSuggestionItem>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
    pub site_id: String,
}

pub fn list_replenishment_suggestions(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    search: Option<&str>,
    page: i64,
    per_page: i64,
) -> Result<ReplenishmentSuggestionsResponse, InventoryCountError> {
    if !ensure_tenant_site(conn, tenant_id, site_id)? {
        return Err(InventoryCountError::NotFound("Site not found".to_string()));
    }
    let offset = (page - 1) * per_page;
    let on_order_sql = "COALESCE((
        SELECT SUM(
            MAX(
                oi.quantity - COALESCE((
                    SELECT SUM(pi.quantity)
                    FROM purchase_items pi
                    INNER JOIN purchases pu ON pu.id = pi.purchase_id
                    WHERE pi.source_order_item_id = oi.id
                      AND pu.tenant_id = ?1
                      AND pu.status IN ('completed', 'partial_returned', 'returned')
                ), 0),
                0
            ) * oi.unit_equivalence
        )
        FROM order_items oi
        INNER JOIN orders o ON o.id = oi.order_id
        WHERE o.tenant_id = ?1
          AND o.site_id = ?2
          AND oi.product_id = p.id
          AND o.status IN ('draft', 'submitted', 'partial_received')
    ), 0)";
    let avail_sql = "MAX(COALESCE(ib.on_hand, 0) - COALESCE(ib.reserved, 0), 0)";
    let proj_sql = format!("({avail_sql} + {on_order_sql})");

    let (search_clause, search_param) = match search {
        Some(s) if !s.is_empty() => (
            " AND (p.name LIKE ?3 ESCAPE '!' OR p.sku LIKE ?3 ESCAPE '!' OR p.barcode LIKE ?3 ESCAPE '!')",
            Some(format!("%{}%", escape_like_pattern(s))),
        ),
        _ => ("", None),
    };

    let from_where = format!(
        "FROM products p
         INNER JOIN unit_x_product uxp ON uxp.product_id = p.id AND uxp.is_base = 1
         INNER JOIN units u ON uxp.unit_id = u.id AND u.tenant_id = ?1 AND COALESCE(u.is_active, 1) = 1
         LEFT JOIN inventory_balances ib ON ib.tenant_id = ?1 AND ib.site_id = ?2 AND ib.product_id = p.id
         WHERE p.tenant_id = ?1
           AND COALESCE(p.is_active, 1) = 1
           AND COALESCE(p.tracks_stock, 1) = 1
           AND p.min_stock > 0
           AND {proj_sql} < p.min_stock{search_clause}"
    );

    let count_sql = format!("SELECT COUNT(*) {from_where}");
    let total_items: i64 = if let Some(ref pat) = search_param {
        conn.query_row(&count_sql, params![tenant_id, site_id, pat], |r| r.get(0))?
    } else {
        conn.query_row(&count_sql, params![tenant_id, site_id], |r| r.get(0))?
    };

    let select_sql = format!(
        "SELECT p.id, p.name, p.sku, COALESCE(p.tracks_lots, 0), COALESCE(p.tracks_serials, 0),
                COALESCE(p.catalog_type, 'standard'), p.min_stock, uxp.unit_id, u.name, u.abbreviation,
                COALESCE(p.cost, 0), COALESCE(ib.on_hand, 0), COALESCE(ib.reserved, 0),
                {avail_sql}, {on_order_sql}, {proj_sql}
         {from_where}
         ORDER BY p.name ASC
         LIMIT ?{} OFFSET ?{}",
        if search_param.is_some() { 4 } else { 3 },
        if search_param.is_some() { 5 } else { 4 },
    );

    let mut stmt = conn.prepare(&select_sql)?;
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<ReplenishmentSuggestionItem> {
        let catalog_type: String = r.get(5)?;
        let min_stock: f64 = r.get(6)?;
        let projected: f64 = r.get(15)?;
        let blocked_reason = if catalog_type == "variant_parent" {
            Some("catalog_parent")
        } else {
            None
        };
        Ok(ReplenishmentSuggestionItem {
            product_id: r.get(0)?,
            product_name: r.get(1)?,
            product_sku: r.get(2)?,
            tracks_lots: r.get::<_, i64>(3)? != 0,
            tracks_serials: r.get::<_, i64>(4)? != 0,
            catalog_type,
            min_stock,
            unit_id: r.get(7)?,
            unit_name: r.get(8)?,
            unit_abbreviation: r.get(9)?,
            unit_cost: r.get(10)?,
            on_hand: r.get(11)?,
            reserved: r.get(12)?,
            available: r.get(13)?,
            on_order: r.get(14)?,
            projected_available: projected,
            suggested_quantity: round_quantity((min_stock - projected).max(0.0), 3),
            can_draft: blocked_reason.is_none(),
            blocked_reason,
        })
    };

    let items: Vec<ReplenishmentSuggestionItem> = if let Some(ref pat) = search_param {
        stmt.query_map(params![tenant_id, site_id, pat, per_page, offset], map_row)?
            .collect::<Result<Vec<_>, _>>()?
    } else {
        stmt.query_map(params![tenant_id, site_id, per_page, offset], map_row)?
            .collect::<Result<Vec<_>, _>>()?
    };

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + per_page - 1) / per_page
    };
    Ok(ReplenishmentSuggestionsResponse {
        items,
        page,
        per_page,
        total_items,
        total_pages,
        site_id: site_id.to_string(),
    })
}

// ============================================================================
// 3. resolveMovementSource
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MovementSourceDto {
    pub kind: &'static str,
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MovementSourceLotDto {
    pub id: String,
    pub lot_number: String,
    pub on_hand: f64,
    pub unit_cost: f64,
    pub carrying_value_cents: Option<i64>,
    pub valuation_version: i64,
    pub blocked_reason: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveMovementSourceDto {
    pub source: Option<MovementSourceDto>,
    pub lots: Vec<MovementSourceLotDto>,
}

fn is_site_visible(paired_site_id: Option<&str>, sites: &[Option<&str>]) -> bool {
    let Some(paired) = paired_site_id else {
        return true;
    };
    sites.contains(&Some(paired)) || sites.iter().all(|s| s.is_none())
}

fn find_sale_source(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    reference: &str,
) -> Result<Option<MovementSourceDto>, DbError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT id, sale_number FROM sales
             WHERE tenant_id = ?1 AND (id = ?2 OR sale_number = ?2) LIMIT 1",
            params![tenant_id, reference],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((id, label)) = row else {
        return Ok(None);
    };
    let site = site_of_sale(conn, tenant_id, &id)?;
    if !is_site_visible(paired_site_id, &[site.as_deref()]) {
        return Ok(None);
    }
    Ok(Some(MovementSourceDto {
        kind: "sale",
        id,
        label,
    }))
}

fn find_purchase_source(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    reference: &str,
) -> Result<Option<MovementSourceDto>, DbError> {
    let row: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT id, purchase_number, site_id FROM purchases
             WHERE tenant_id = ?1 AND (id = ?2 OR purchase_number = ?2) LIMIT 1",
            params![tenant_id, reference],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((id, label, site)) = row else {
        return Ok(None);
    };
    if !is_site_visible(paired_site_id, &[site.as_deref()]) {
        return Ok(None);
    }
    Ok(Some(MovementSourceDto {
        kind: "purchase",
        id,
        label,
    }))
}

fn find_transfer_source(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    reference: &str,
) -> Result<Option<MovementSourceDto>, DbError> {
    let row: Option<(String, String, String)> = conn
        .query_row(
            "SELECT id, from_site_id, to_site_id FROM transfer_orders
             WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, reference],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((id, from_id, to_id)) = row else {
        return Ok(None);
    };
    if !is_site_visible(
        paired_site_id,
        &[Some(from_id.as_str()), Some(to_id.as_str())],
    ) {
        return Ok(None);
    }
    let from_name: Option<String> = conn
        .query_row(
            "SELECT name FROM sites WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, from_id],
            |r| r.get(0),
        )
        .optional()?;
    let to_name: Option<String> = conn
        .query_row(
            "SELECT name FROM sites WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, to_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(Some(MovementSourceDto {
        kind: "transfer",
        id,
        label: format!(
            "{} → {}",
            from_name.unwrap_or_else(|| "undefined".to_string()),
            to_name.unwrap_or_else(|| "undefined".to_string())
        ),
    }))
}

pub fn resolve_movement_source(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    movement_id: &str,
) -> Result<ResolveMovementSourceDto, InventoryCountError> {
    let mov: Option<(String, String, Option<String>, bool)> = conn
        .query_row(
            "SELECT m.product_id, m.type, m.reference, COALESCE(p.tracks_lots, 0)
             FROM inventory_movements m
             INNER JOIN products p ON p.id = m.product_id AND p.tenant_id = ?1
             WHERE m.id = ?2 AND m.tenant_id = ?1 LIMIT 1",
            params![tenant_id, movement_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0)),
        )
        .optional()?;
    let Some((product_id, mov_type, reference, tracks_lots)) = mov else {
        return Err(InventoryCountError::NotFound(
            "Inventory movement not found".to_string(),
        ));
    };
    let ref_trimmed = reference.as_deref().map(str::trim).unwrap_or("");
    if ref_trimmed.is_empty() {
        return Ok(ResolveMovementSourceDto {
            source: None,
            lots: Vec::new(),
        });
    }

    let source = match mov_type.as_str() {
        "sale" => find_sale_source(conn, tenant_id, paired_site_id, ref_trimmed)?,
        "purchase" => find_purchase_source(conn, tenant_id, paired_site_id, ref_trimmed)?,
        "transfer" => find_transfer_source(conn, tenant_id, paired_site_id, ref_trimmed)?,
        "return" => {
            let pr_purchase: Option<String> = conn
                .query_row(
                    "SELECT purchase_id FROM purchase_returns
                     WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
                    params![tenant_id, ref_trimmed],
                    |r| r.get(0),
                )
                .optional()?;
            let lookup_ref = pr_purchase.as_deref().unwrap_or(ref_trimmed);
            match find_purchase_source(conn, tenant_id, paired_site_id, lookup_ref)? {
                Some(s) => Some(s),
                None => find_sale_source(conn, tenant_id, paired_site_id, ref_trimmed)?,
            }
        }
        _ => None,
    };

    let lot_ids: Vec<String> = if !tracks_lots {
        Vec::new()
    } else if mov_type == "adjustment" {
        ref_trimmed
            .strip_prefix(LOT_COST_ADJUSTMENT_REFERENCE_PREFIX)
            .map(|s| vec![s.to_string()])
            .unwrap_or_default()
    } else if mov_type == "purchase" {
        match &source {
            None => vec![ref_trimmed.to_string()],
            Some(src) => {
                let mut stmt = conn.prepare(
                    "SELECT pil.inventory_lot_id
                     FROM purchase_item_lots pil
                     INNER JOIN purchase_items pi ON pi.id = pil.purchase_item_id
                     WHERE pil.tenant_id = ?1 AND pi.purchase_id = ?2 AND pi.product_id = ?3",
                )?;
                stmt.query_map(params![tenant_id, src.id, product_id], |r| r.get(0))?
                    .collect::<Result<Vec<String>, _>>()?
            }
        }
    } else {
        Vec::new()
    };

    if lot_ids.is_empty() {
        return Ok(ResolveMovementSourceDto {
            source,
            lots: Vec::new(),
        });
    }

    let mut stored_lots = Vec::new();
    for lid in lot_ids {
        let row: Option<StoredLotRow> = conn
            .query_row(
                "SELECT id, site_id, product_id, lot_number, expires_at, on_hand, unit_cost,
                        carrying_value_cents, valuation_quantity, valuation_version, status, sync_version
                 FROM inventory_lots
                 WHERE tenant_id = ?1 AND product_id = ?2 AND id = ?3
                   AND (?4 IS NULL OR site_id = ?4)
                 LIMIT 1",
                params![tenant_id, product_id, lid, paired_site_id],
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
            .optional()?;
        if let Some(l) = row
            && !stored_lots.iter().any(|x: &StoredLotRow| x.id == l.id)
        {
            stored_lots.push(l);
        }
    }
    stored_lots.sort_by(|a, b| a.lot_number.cmp(&b.lot_number));

    let mut lots = Vec::with_capacity(stored_lots.len());
    for lot in stored_lots {
        let blocked_reason = get_untouched_lot_blocked_reason(conn, tenant_id, &lot)?;
        lots.push(MovementSourceLotDto {
            id: lot.id,
            lot_number: lot.lot_number,
            on_hand: lot.on_hand,
            unit_cost: lot.unit_cost,
            carrying_value_cents: lot.carrying_value_cents,
            valuation_version: lot.valuation_version,
            blocked_reason,
        });
    }
    Ok(ResolveMovementSourceDto { source, lots })
}

// ============================================================================
// 4. Count sessions: list & get
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CountSessionSummaryDto {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub site_name: String,
    pub status: String,
    pub is_blind: bool,
    pub notes: Option<String>,
    pub rejection_reason: Option<String>,
    pub created_by: String,
    pub submitted_by: Option<String>,
    pub approved_by: Option<String>,
    pub rejected_by: Option<String>,
    pub submitted_at: Option<String>,
    pub approved_at: Option<String>,
    pub rejected_at: Option<String>,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
    pub line_count: i64,
    pub counted_line_count: i64,
    pub discrepancy_line_count: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListCountSessionsResponse {
    pub items: Vec<CountSessionSummaryDto>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CountIdentityDto {
    pub code: String,
    pub counted_quantity: Option<f64>,
    pub expected_quantity: Option<f64>,
    pub status: Option<String>,
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CountLineDto {
    pub id: String,
    pub tenant_id: String,
    pub session_id: String,
    pub product_id: String,
    pub product_name: String,
    pub product_sku: String,
    pub unit_id: String,
    pub unit_name: String,
    pub unit_abbreviation: String,
    pub tracking_mode: String,
    pub expected_quantity: Option<f64>,
    pub counted_quantity: Option<f64>,
    pub discrepancy: Option<f64>,
    pub unit_cost_snapshot: Option<f64>,
    pub counted_by: Option<String>,
    pub counted_at: Option<String>,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
    pub identities: Vec<CountIdentityDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CountSessionDetailDto {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub site_name: String,
    pub status: String,
    pub is_blind: bool,
    pub notes: Option<String>,
    pub rejection_reason: Option<String>,
    pub created_by: String,
    pub submitted_by: Option<String>,
    pub approved_by: Option<String>,
    pub rejected_by: Option<String>,
    pub submitted_at: Option<String>,
    pub approved_at: Option<String>,
    pub rejected_at: Option<String>,
    pub version: i64,
    pub sync_status: String,
    pub sync_version: i64,
    pub created_at: String,
    pub updated_at: String,
    pub line_count: usize,
    pub counted_line_count: usize,
    pub discrepancy_line_count: Option<usize>,
    pub lines: Vec<CountLineDto>,
}

pub fn list_count_sessions(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    status: Option<&str>,
    page: i64,
    per_page: i64,
) -> Result<ListCountSessionsResponse, InventoryCountError> {
    if let Some(sid) = site_id
        && !ensure_tenant_site(conn, tenant_id, sid)?
    {
        return Err(InventoryCountError::NotFound("Site not found".to_string()));
    }
    let offset = (page - 1) * per_page;
    let mut conds = vec!["s.tenant_id = ?1".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(sid) = site_id {
        vals.push(SqlValue::Text(sid.to_string()));
        conds.push(format!("s.site_id = ?{}", vals.len()));
    }
    if let Some(st) = status {
        vals.push(SqlValue::Text(st.to_string()));
        conds.push(format!("s.status = ?{}", vals.len()));
    }
    let where_sql = conds.join(" AND ");

    let count_sql = format!("SELECT COUNT(*) FROM inventory_count_sessions s WHERE {where_sql}");
    let total_items: i64 =
        conn.query_row(&count_sql, rusqlite::params_from_iter(vals.iter()), |r| {
            r.get(0)
        })?;

    vals.push(SqlValue::Integer(per_page));
    let lim_idx = vals.len();
    vals.push(SqlValue::Integer(offset));
    let off_idx = vals.len();

    let select_sql = format!(
        "SELECT s.id, s.tenant_id, s.site_id, si.name, s.status, COALESCE(s.is_blind, 1),
                s.notes, s.rejection_reason, s.created_by, s.submitted_by, s.approved_by,
                s.rejected_by, s.submitted_at, s.approved_at, s.rejected_at, s.version,
                s.created_at, s.updated_at,
                (SELECT COUNT(*) FROM inventory_count_lines l
                 WHERE l.tenant_id = ?1 AND l.session_id = s.id),
                (SELECT COUNT(*) FROM inventory_count_lines l
                 WHERE l.tenant_id = ?1 AND l.session_id = s.id AND l.counted_quantity IS NOT NULL),
                CASE WHEN s.status = 'counting' THEN NULL
                ELSE (
                    SELECT COUNT(*) FROM inventory_count_lines l
                    WHERE l.tenant_id = ?1 AND l.session_id = s.id
                      AND (COALESCE(l.discrepancy, 0) != 0 OR EXISTS (
                        SELECT 1 FROM inventory_count_identities i
                        WHERE i.tenant_id = ?1 AND i.line_id = l.id
                          AND i.counted_quantity != i.expected_quantity
                      ))
                ) END
         FROM inventory_count_sessions s
         INNER JOIN sites si ON s.site_id = si.id AND si.tenant_id = ?1
         WHERE {where_sql}
         ORDER BY s.created_at DESC
         LIMIT ?{lim_idx} OFFSET ?{off_idx}"
    );
    let mut stmt = conn.prepare(&select_sql)?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(vals.iter()), |r| {
            Ok(CountSessionSummaryDto {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                site_name: r.get(3)?,
                status: r.get(4)?,
                is_blind: r.get::<_, i64>(5)? != 0,
                notes: r.get(6)?,
                rejection_reason: r.get(7)?,
                created_by: r.get(8)?,
                submitted_by: r.get(9)?,
                approved_by: r.get(10)?,
                rejected_by: r.get(11)?,
                submitted_at: r.get(12)?,
                approved_at: r.get(13)?,
                rejected_at: r.get(14)?,
                version: r.get(15)?,
                created_at: r.get(16)?,
                updated_at: r.get(17)?,
                line_count: r.get(18)?,
                counted_line_count: r.get(19)?,
                discrepancy_line_count: r.get(20)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + per_page - 1) / per_page
    };
    Ok(ListCountSessionsResponse {
        items,
        page,
        per_page,
        total_items,
        total_pages,
    })
}

struct SessionRowInternal {
    id: String,
    tenant_id: String,
    site_id: String,
    site_name: String,
    status: String,
    is_blind: bool,
    notes: Option<String>,
    rejection_reason: Option<String>,
    created_by: String,
    submitted_by: Option<String>,
    approved_by: Option<String>,
    rejected_by: Option<String>,
    submitted_at: Option<String>,
    approved_at: Option<String>,
    rejected_at: Option<String>,
    version: i64,
    sync_status: String,
    sync_version: i64,
    created_at: String,
    updated_at: String,
}

fn get_session_row(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<SessionRowInternal, InventoryCountError> {
    conn.query_row(
        "SELECT s.id, s.tenant_id, s.site_id, si.name, s.status, COALESCE(s.is_blind, 1),
                s.notes, s.rejection_reason, s.created_by, s.submitted_by, s.approved_by,
                s.rejected_by, s.submitted_at, s.approved_at, s.rejected_at, s.version,
                COALESCE(s.sync_status, 'pending'), COALESCE(s.sync_version, 1),
                s.created_at, s.updated_at
         FROM inventory_count_sessions s
         INNER JOIN sites si ON s.site_id = si.id AND si.tenant_id = ?1
         WHERE s.id = ?2 AND s.tenant_id = ?1 LIMIT 1",
        params![tenant_id, id],
        |r| {
            Ok(SessionRowInternal {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                site_name: r.get(3)?,
                status: r.get(4)?,
                is_blind: r.get::<_, i64>(5)? != 0,
                notes: r.get(6)?,
                rejection_reason: r.get(7)?,
                created_by: r.get(8)?,
                submitted_by: r.get(9)?,
                approved_by: r.get(10)?,
                rejected_by: r.get(11)?,
                submitted_at: r.get(12)?,
                approved_at: r.get(13)?,
                rejected_at: r.get(14)?,
                version: r.get(15)?,
                sync_status: r.get(16)?,
                sync_version: r.get(17)?,
                created_at: r.get(18)?,
                updated_at: r.get(19)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| InventoryCountError::NotFound("Inventory count not found".to_string()))
}

fn read_count_identities(
    conn: &Connection,
    tenant_id: &str,
    line_ids: &[String],
    reveal: bool,
) -> Result<HashMap<String, Vec<CountIdentityDto>>, DbError> {
    let mut map: HashMap<String, Vec<CountIdentityDto>> = HashMap::new();
    for lid in line_ids {
        let mut stmt = conn.prepare(
            "SELECT kind, code, counted_quantity, expected_quantity, expected_status, expires_at
             FROM inventory_count_identities
             WHERE tenant_id = ?1 AND line_id = ?2
             ORDER BY code ASC",
        )?;
        let rows = stmt.query_map(params![tenant_id, lid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<f64>>(2)?,
                r.get::<_, f64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })?;
        let mut list = Vec::new();
        for row in rows {
            let (kind, code, counted_qty, expected_qty, expected_status, expires_at) = row?;
            if !reveal && kind == "serials" && counted_qty != Some(1.0) {
                continue;
            }
            list.push(CountIdentityDto {
                code,
                counted_quantity: counted_qty,
                expected_quantity: if reveal { Some(expected_qty) } else { None },
                status: if reveal { Some(expected_status) } else { None },
                expires_at: if kind == "lots" { expires_at } else { None },
            });
        }
        map.insert(lid.clone(), list);
    }
    Ok(map)
}

pub fn get_count_session(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<CountSessionDetailDto, InventoryCountError> {
    let session = get_session_row(conn, tenant_id, id)?;
    let reveal = session.status != "counting";
    struct RawLine {
        id: String,
        tenant_id: String,
        session_id: String,
        product_id: String,
        product_name: String,
        product_sku: String,
        unit_id: String,
        unit_name: String,
        unit_abbreviation: String,
        tracking_mode: String,
        expected_quantity: f64,
        counted_quantity: Option<f64>,
        discrepancy: Option<f64>,
        unit_cost_snapshot: f64,
        counted_by: Option<String>,
        counted_at: Option<String>,
        version: i64,
        created_at: String,
        updated_at: String,
    }
    let mut stmt = conn.prepare(
        "SELECT l.id, l.tenant_id, l.session_id, l.product_id, p.name, p.sku,
                l.unit_id, u.name, u.abbreviation, l.tracking_mode,
                l.expected_quantity, l.counted_quantity, l.discrepancy, l.unit_cost_snapshot,
                l.counted_by, l.counted_at, l.version, l.created_at, l.updated_at
         FROM inventory_count_lines l
         INNER JOIN products p ON l.product_id = p.id AND p.tenant_id = ?1
         INNER JOIN units u ON l.unit_id = u.id AND u.tenant_id = ?1
         WHERE l.tenant_id = ?1 AND l.session_id = ?2
         ORDER BY p.name ASC",
    )?;
    let raw_lines: Vec<RawLine> = stmt
        .query_map(params![tenant_id, id], |r| {
            Ok(RawLine {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                session_id: r.get(2)?,
                product_id: r.get(3)?,
                product_name: r.get(4)?,
                product_sku: r.get(5)?,
                unit_id: r.get(6)?,
                unit_name: r.get(7)?,
                unit_abbreviation: r.get(8)?,
                tracking_mode: r.get(9)?,
                expected_quantity: r.get(10)?,
                counted_quantity: r.get(11)?,
                discrepancy: r.get(12)?,
                unit_cost_snapshot: r.get(13)?,
                counted_by: r.get(14)?,
                counted_at: r.get(15)?,
                version: r.get(16)?,
                created_at: r.get(17)?,
                updated_at: r.get(18)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let line_ids: Vec<String> = raw_lines.iter().map(|l| l.id.clone()).collect();
    let mut idents_by_line = read_count_identities(conn, tenant_id, &line_ids, reveal)?;
    let counted_line_count = raw_lines
        .iter()
        .filter(|l| l.counted_quantity.is_some())
        .count();
    let discrepancy_line_count = if reveal {
        Some(
            raw_lines
                .iter()
                .filter(|l| {
                    l.discrepancy.unwrap_or(0.0) != 0.0
                        || idents_by_line.get(&l.id).is_some_and(|ids| {
                            ids.iter()
                                .any(|x| x.counted_quantity != x.expected_quantity)
                        })
                })
                .count(),
        )
    } else {
        None
    };

    let lines: Vec<CountLineDto> = raw_lines
        .into_iter()
        .map(|l| {
            let identities = idents_by_line.remove(&l.id).unwrap_or_default();
            CountLineDto {
                id: l.id,
                tenant_id: l.tenant_id,
                session_id: l.session_id,
                product_id: l.product_id,
                product_name: l.product_name,
                product_sku: l.product_sku,
                unit_id: l.unit_id,
                unit_name: l.unit_name,
                unit_abbreviation: l.unit_abbreviation,
                tracking_mode: l.tracking_mode,
                expected_quantity: if reveal {
                    Some(l.expected_quantity)
                } else {
                    None
                },
                counted_quantity: l.counted_quantity,
                discrepancy: if reveal { l.discrepancy } else { None },
                unit_cost_snapshot: if reveal {
                    Some(l.unit_cost_snapshot)
                } else {
                    None
                },
                counted_by: l.counted_by,
                counted_at: l.counted_at,
                version: l.version,
                created_at: l.created_at,
                updated_at: l.updated_at,
                identities,
            }
        })
        .collect();

    Ok(CountSessionDetailDto {
        id: session.id,
        tenant_id: session.tenant_id,
        site_id: session.site_id,
        site_name: session.site_name,
        status: session.status,
        is_blind: session.is_blind,
        notes: session.notes,
        rejection_reason: session.rejection_reason,
        created_by: session.created_by,
        submitted_by: session.submitted_by,
        approved_by: session.approved_by,
        rejected_by: session.rejected_by,
        submitted_at: session.submitted_at,
        approved_at: session.approved_at,
        rejected_at: session.rejected_at,
        version: session.version,
        sync_status: session.sync_status,
        sync_version: session.sync_version,
        created_at: session.created_at,
        updated_at: session.updated_at,
        line_count: lines.len(),
        counted_line_count,
        discrepancy_line_count,
        lines,
    })
}

// ============================================================================
// 5. Count session mutations (create, save, submit, approve, reject)
// ============================================================================

pub struct CountCommandMeta<'a> {
    pub tenant_id: &'a str,
    pub actor_id: &'a str,
    pub operation_id: &'a str,
    pub device_id: Option<&'a str>,
    pub idempotency_guard: &'a TxIdempotencyGuard<'a>,
}

#[derive(Debug, Clone)]
pub struct SaveCountIdentityInput {
    pub code: String,
    pub quantity: f64,
}

#[derive(Debug, Clone)]
pub struct SaveCountLineInput {
    pub line_id: String,
    pub counted_quantity: f64,
    pub version: i64,
    pub identities: Option<Vec<SaveCountIdentityInput>>,
}

#[derive(Debug, Clone)]
struct CountSourceRow {
    source_id: String,
    code: String,
    expected_quantity: f64,
    expected_status: String,
    expected_custody_version: i64,
    expected_value_cents: i64,
    expires_at: Option<String>,
    unit_cost: f64,
    stock_status_before_missing: Option<String>,
}

fn count_tracking_mode(
    tracks_lots: bool,
    tracks_serials: bool,
) -> Result<&'static str, InventoryCountError> {
    if tracks_lots && tracks_serials {
        return Err(InventoryCountError::BadRequest {
            error_code: Some("INVENTORY_COUNT_IDENTITY_INVALID"),
            message:
                "Count each known identity once at this site; unknown stock requires a receipt"
                    .to_string(),
            details: None,
        });
    }
    Ok(if tracks_lots {
        "lots"
    } else if tracks_serials {
        "serials"
    } else {
        "aggregate"
    })
}

fn count_lot_value_cents(
    quantity: f64,
    unit_cost: f64,
    carrying_cents: Option<i64>,
    valuation_qty: Option<f64>,
) -> Result<i64, InventoryCountError> {
    if carrying_cents.is_some() != valuation_qty.is_some() {
        return Err(InventoryCountError::Conflict {
            error_code: "INVENTORY_COUNT_IDENTITY_CHANGED",
            message:
                "Physical custody changed after the count started; reject and start a fresh count"
                    .to_string(),
            details: None,
        });
    }
    if let (Some(c), Some(q)) = (carrying_cents, valuation_qty) {
        if (q - quantity).abs() > EPSILON {
            return Err(InventoryCountError::Conflict {
                error_code: "INVENTORY_COUNT_IDENTITY_CHANGED",
                message: "Physical custody changed after the count started; reject and start a fresh count".to_string(),
                details: None,
            });
        }
        if c < 0 || (quantity == 0.0 && c != 0) {
            return Err(InventoryCountError::Conflict {
                error_code: "INVENTORY_VALUE_INVALID",
                message: "Invalid count identity value".to_string(),
                details: None,
            });
        }
        return Ok(c);
    }
    let c = legacy_inventory_cents(quantity, unit_cost)?;
    if c < 0 || (quantity == 0.0 && c != 0) {
        return Err(InventoryCountError::Conflict {
            error_code: "INVENTORY_VALUE_INVALID",
            message: "Invalid count identity value".to_string(),
            details: None,
        });
    }
    Ok(c)
}

fn load_count_sources(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    mode: &str,
) -> Result<Vec<CountSourceRow>, InventoryCountError> {
    if mode == "aggregate" {
        return Ok(Vec::new());
    }
    let mut sources = Vec::new();
    if mode == "lots" {
        let mut stmt = conn.prepare(
            "SELECT id, lot_number, on_hand, status, custody_version, expires_at,
                    unit_cost, carrying_value_cents, valuation_quantity
             FROM inventory_lots
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3
             ORDER BY id ASC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![tenant_id, site_id, product_id, (MAX_IDENTITIES + 1) as i64],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, f64>(6)?,
                    r.get::<_, Option<i64>>(7)?,
                    r.get::<_, Option<f64>>(8)?,
                ))
            },
        )?;
        for row in rows {
            let (id, code, on_hand, status, cv, expires_at, unit_cost, cents, vqty) = row?;
            let exp_cents = count_lot_value_cents(on_hand, unit_cost, cents, vqty)?;
            sources.push(CountSourceRow {
                source_id: id,
                code,
                expected_quantity: on_hand,
                expected_status: status,
                expected_custody_version: cv,
                expected_value_cents: exp_cents,
                expires_at,
                unit_cost,
                stock_status_before_missing: None,
            });
        }
    } else {
        let mut stmt = conn.prepare(
            "SELECT id, serial_number, status, custody_version, warranty_expires_at,
                    unit_cost, stock_status_before_missing, sale_item_id
             FROM product_serials
             WHERE tenant_id = ?1 AND current_site_id = ?2 AND product_id = ?3
               AND status IN ('in_stock', 'returned', 'missing')
             ORDER BY id ASC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![tenant_id, site_id, product_id, (MAX_IDENTITIES + 1) as i64],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, f64>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                ))
            },
        )?;
        for row in rows {
            let (id, code, status, cv, exp, unit_cost, before_missing, sale_item_id) = row?;
            if sale_item_id.is_some()
                || (status == "missing"
                    && !matches!(
                        before_missing.as_deref(),
                        Some("in_stock") | Some("returned")
                    ))
            {
                return Err(InventoryCountError::Conflict {
                    error_code: "INVENTORY_COUNT_IDENTITY_CHANGED",
                    message: "Physical custody changed after the count started; reject and start a fresh count".to_string(),
                    details: None,
                });
            }
            let qty = if status == "missing" { 0.0 } else { 1.0 };
            let exp_cents = legacy_inventory_cents(qty, unit_cost)?;
            sources.push(CountSourceRow {
                source_id: id,
                code,
                expected_quantity: qty,
                expected_status: status,
                expected_custody_version: cv,
                expected_value_cents: exp_cents,
                expires_at: exp,
                unit_cost,
                stock_status_before_missing: before_missing,
            });
        }
    }

    if sources.len() > MAX_IDENTITIES {
        return Err(InventoryCountError::BadRequest {
            error_code: Some("INVENTORY_COUNT_IDENTITY_LIMIT"),
            message: "A counted product exceeds the supported identity snapshot size".to_string(),
            details: None,
        });
    }
    if sources
        .iter()
        .any(|s| !s.expected_quantity.is_finite() || s.expected_quantity < 0.0)
    {
        return Err(InventoryCountError::Conflict {
            error_code: "INVENTORY_COUNT_IDENTITY_CHANGED",
            message:
                "Physical custody changed after the count started; reject and start a fresh count"
                    .to_string(),
            details: None,
        });
    }
    Ok(sources)
}

fn finish_count_command(
    tx: &Transaction<'_>,
    meta: &CountCommandMeta<'_>,
    session_id: &str,
) -> Result<CountSessionDetailDto, InventoryCountError> {
    let result = get_count_session(tx, meta.tenant_id, session_id)?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: meta.tenant_id,
        device_id: meta.idempotency_guard.device_id,
        operation_kind: meta.idempotency_guard.operation_kind,
        idempotency_key: meta.idempotency_guard.idempotency_key,
    };
    complete_command_in_tx(
        tx,
        &lookup,
        &meta.idempotency_guard.identity,
        meta.idempotency_guard.reservation_id,
        meta.idempotency_guard.request_hash,
        &result_val,
    )?;
    Ok(result)
}

pub fn create_count_session_tx(
    tx: &Transaction<'_>,
    anchor: Option<&AuditAnchorKey>,
    meta: &CountCommandMeta<'_>,
    site_id: &str,
    product_ids: &[String],
    notes: Option<&str>,
) -> Result<CountSessionDetailDto, InventoryCountError> {
    let now = now_iso_utc();
    let session_id = nanoid_21();

    let site_active: Option<bool> = tx
        .query_row(
            "SELECT COALESCE(is_active, 1) FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![site_id, meta.tenant_id],
            |r| Ok(r.get::<_, i64>(0)? != 0),
        )
        .optional()?;
    if site_active != Some(true) {
        return Err(InventoryCountError::BadRequest {
            error_code: None,
            message: "Selected inventory site was not found or is inactive".to_string(),
            details: None,
        });
    }

    struct ProdPick {
        id: String,
        name: String,
        is_active: bool,
        tracks_stock: bool,
        tracks_lots: bool,
        tracks_serials: bool,
        catalog_type: String,
        initial_cost: f64,
        unit_id: String,
        unit_is_active: bool,
        on_hand: f64,
        balance_version: i64,
    }
    let mut picked: HashMap<String, ProdPick> = HashMap::new();
    for pid in product_ids {
        let mut stmt = tx.prepare(
            "SELECT p.id, p.name, COALESCE(p.is_active, 1), COALESCE(p.tracks_stock, 1),
                    COALESCE(p.tracks_lots, 0), COALESCE(p.tracks_serials, 0),
                    COALESCE(p.catalog_type, 'standard'), COALESCE(p.initial_cost, 0),
                    uxp.unit_id, COALESCE(u.is_active, 1),
                    COALESCE(ib.on_hand, 0), COALESCE(ib.version, 0)
             FROM products p
             INNER JOIN unit_x_product uxp ON uxp.product_id = p.id AND uxp.is_base = 1
             INNER JOIN units u ON uxp.unit_id = u.id AND u.tenant_id = ?1
             LEFT JOIN inventory_balances ib
               ON ib.tenant_id = ?1 AND ib.site_id = ?2 AND ib.product_id = p.id
             WHERE p.tenant_id = ?1 AND p.id = ?3",
        )?;
        let rows: Vec<ProdPick> = stmt
            .query_map(params![meta.tenant_id, site_id, pid], |r| {
                Ok(ProdPick {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    is_active: r.get::<_, i64>(2)? != 0,
                    tracks_stock: r.get::<_, i64>(3)? != 0,
                    tracks_lots: r.get::<_, i64>(4)? != 0,
                    tracks_serials: r.get::<_, i64>(5)? != 0,
                    catalog_type: r.get(6)?,
                    initial_cost: r.get(7)?,
                    unit_id: r.get(8)?,
                    unit_is_active: r.get::<_, i64>(9)? != 0,
                    on_hand: r.get(10)?,
                    balance_version: r.get(11)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if rows.len() != 1 {
            return Err(InventoryCountError::BadRequest {
                error_code: None,
                message: "Every counted product must have exactly one active base unit".to_string(),
                details: None,
            });
        }
        let p = rows.into_iter().next().unwrap();
        if !p.is_active || !p.tracks_stock || !p.unit_is_active {
            return Err(InventoryCountError::BadRequest {
                error_code: None,
                message: format!("Product {} is not active stock", p.name),
                details: None,
            });
        }
        if (p.tracks_lots && p.tracks_serials) || p.catalog_type == "variant_parent" {
            return Err(InventoryCountError::BadRequest {
                error_code: Some("INVENTORY_COUNT_IDENTITY_TRACKING_REQUIRED"),
                message: "Blind aggregate counts cannot change lot, serial, or matrix identity"
                    .to_string(),
                details: Some(json!({ "productId": p.id, "productName": p.name })),
            });
        }
        picked.insert(pid.clone(), p);
    }

    let mut open_conflict = Vec::new();
    for pid in product_ids {
        let found: Option<String> = tx
            .query_row(
                "SELECT l.product_id
                 FROM inventory_count_lines l
                 INNER JOIN inventory_count_sessions s ON l.session_id = s.id AND s.tenant_id = ?1
                 WHERE l.tenant_id = ?1 AND s.site_id = ?2
                   AND s.status IN ('counting', 'submitted') AND l.product_id = ?3
                 LIMIT 1",
                params![meta.tenant_id, site_id, pid],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(p) = found {
            open_conflict.push(p);
        }
    }
    if !open_conflict.is_empty() {
        return Err(InventoryCountError::Conflict {
            error_code: "INVENTORY_COUNT_ALREADY_OPEN",
            message: "A product already belongs to an unfinished count at this site".to_string(),
            details: Some(json!({ "productIds": open_conflict })),
        });
    }

    tx.execute(
        "INSERT INTO inventory_count_sessions
         (id, tenant_id, site_id, status, is_blind, notes, created_by, version,
          sync_status, sync_version, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'counting', 1, ?4, ?5, 0, 'pending', 1, ?6, ?6)",
        params![
            session_id,
            meta.tenant_id,
            site_id,
            notes,
            meta.actor_id,
            now
        ],
    )?;

    let mut remaining_identities = MAX_IDENTITIES;
    for pid in product_ids {
        let p = &picked[pid];
        let line_id = nanoid_21();
        let mode = count_tracking_mode(p.tracks_lots, p.tracks_serials)?;
        let val = read_product_valuation(tx, meta.tenant_id, pid)?;
        let (exp_v_ver, exp_v_qty, exp_inv_c, exp_cogs_c, cogs_cost) = match val {
            Some(v) => (
                Some(v.version),
                Some(v.quantity),
                Some(v.inventory_value_cents as i64),
                Some(v.cogs_value_cents as i64),
                Some(v.cost),
            ),
            None => (None, None, None, None, None),
        };
        tx.execute(
            "INSERT INTO inventory_count_lines
             (id, tenant_id, session_id, product_id, unit_id, tracking_mode,
              expected_quantity, expected_balance_version, counted_quantity, discrepancy,
              unit_cost_snapshot, expected_valuation_version, expected_valuation_quantity,
              expected_inventory_value_cents, expected_cogs_value_cents, cogs_unit_cost_snapshot,
              version, sync_status, sync_version, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, NULL, ?9, ?10, ?11, ?12, ?13, ?14,
                     0, 'pending', 1, ?15, ?15)",
            params![
                line_id,
                meta.tenant_id,
                session_id,
                pid,
                p.unit_id,
                mode,
                p.on_hand,
                p.balance_version,
                p.initial_cost,
                exp_v_ver,
                exp_v_qty,
                exp_inv_c,
                exp_cogs_c,
                cogs_cost,
                now,
            ],
        )?;

        if mode != "aggregate" {
            let sources = load_count_sources(tx, meta.tenant_id, site_id, pid, mode)?;
            if sources.len() > remaining_identities {
                return Err(InventoryCountError::BadRequest {
                    error_code: Some("INVENTORY_COUNT_IDENTITY_LIMIT"),
                    message: "Split this count into fewer products before capturing identities"
                        .to_string(),
                    details: None,
                });
            }
            let total: f64 = sources.iter().map(|s| s.expected_quantity).sum();
            if (total - p.on_hand).abs() > EPSILON {
                return Err(InventoryCountError::Conflict {
                    error_code: "INVENTORY_COUNT_IDENTITY_TRACKING_REQUIRED",
                    message: "Book balance and physical identity stock must reconcile before opening a count"
                        .to_string(),
                    details: None,
                });
            }
            remaining_identities -= sources.len();
            for src in sources {
                let ident_id = nanoid_21();
                tx.execute(
                    "INSERT INTO inventory_count_identities
                     (id, tenant_id, line_id, kind, source_id, code, expected_quantity,
                      expected_status, expected_custody_version, expected_value_cents,
                      expires_at, unit_cost, stock_status_before_missing, counted_quantity,
                      sync_status, sync_version, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL,
                             'pending', 1, ?14, ?14)",
                    params![
                        ident_id,
                        meta.tenant_id,
                        line_id,
                        mode,
                        src.source_id,
                        src.code,
                        src.expected_quantity,
                        src.expected_status,
                        src.expected_custody_version,
                        src.expected_value_cents,
                        src.expires_at,
                        src.unit_cost,
                        src.stock_status_before_missing,
                        now,
                    ],
                )?;
                let ident_sync = json!({
                    "id": ident_id,
                    "tenantId": meta.tenant_id,
                    "lineId": line_id,
                    "kind": mode,
                    "sourceId": src.source_id,
                    "code": src.code,
                    "expectedQuantity": src.expected_quantity,
                    "expectedStatus": src.expected_status,
                    "expectedCustodyVersion": src.expected_custody_version,
                    "expectedValueCents": src.expected_value_cents,
                    "expiresAt": src.expires_at,
                    "unitCost": src.unit_cost,
                    "stockStatusBeforeMissing": src.stock_status_before_missing,
                    "countedQuantity": Value::Null,
                    "syncStatus": "pending",
                    "syncVersion": 1,
                    "createdAt": now,
                    "updatedAt": now,
                });
                enqueue_sync_in_tx(
                    tx,
                    &EnqueueSyncArgs {
                        tenant_id: meta.tenant_id,
                        entity_type: "inventory_count_identities",
                        entity_id: &ident_id,
                        operation: "create",
                        data: &ident_sync,
                        operation_id: Some(meta.operation_id),
                        idempotency_key: Some(meta.idempotency_guard.idempotency_key),
                        device_id: meta.device_id,
                    },
                )?;
            }
        }

        // expectedQuantity deliberately omitted from sync payload while blind.
        let line_sync = json!({
            "id": line_id,
            "tenantId": meta.tenant_id,
            "sessionId": session_id,
            "productId": pid,
            "unitId": p.unit_id,
            "trackingMode": mode,
            "expectedBalanceVersion": p.balance_version,
            "version": 0,
        });
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id: meta.tenant_id,
                entity_type: "inventory_count_lines",
                entity_id: &line_id,
                operation: "create",
                data: &line_sync,
                operation_id: Some(meta.operation_id),
                idempotency_key: Some(meta.idempotency_guard.idempotency_key),
                device_id: meta.device_id,
            },
        )?;
    }

    let after_snap = json!({ "status": "counting", "isBlind": true });
    let meta_snap = json!({ "siteId": site_id, "lineCount": product_ids.len() });
    write_audit_log_in_tx(
        tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "inventory.count.create",
            resource_type: "inventory_count_session",
            resource_id: &session_id,
            before: None,
            after: Some(&after_snap),
            metadata: Some(&meta_snap),
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let sess_sync = json!({
        "id": session_id,
        "tenantId": meta.tenant_id,
        "siteId": site_id,
        "status": "counting",
        "isBlind": true,
        "version": 0,
    });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "inventory_count_sessions",
            entity_id: &session_id,
            operation: "create",
            data: &sess_sync,
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.idempotency_guard.idempotency_key),
            device_id: meta.device_id,
        },
    )?;

    finish_count_command(tx, meta, &session_id)
}

fn count_status_err(status: &str, expected: &str) -> InventoryCountError {
    InventoryCountError::Conflict {
        error_code: "INVENTORY_COUNT_INVALID_STATUS",
        message: format!("Inventory count is {status}; expected {expected}"),
        details: Some(json!({ "status": status, "expected": expected })),
    }
}

fn count_version_err(entity: &str, id: &str) -> InventoryCountError {
    InventoryCountError::Conflict {
        error_code: "INVENTORY_COUNT_STALE_VERSION",
        message: "Inventory count changed after it was loaded".to_string(),
        details: Some(json!({ "entity": entity, "id": id })),
    }
}

pub fn save_count_session_tx(
    tx: &Transaction<'_>,
    anchor: Option<&AuditAnchorKey>,
    meta: &CountCommandMeta<'_>,
    session_id: &str,
    expected_version: i64,
    lines: &[SaveCountLineInput],
) -> Result<CountSessionDetailDto, InventoryCountError> {
    let now = now_iso_utc();
    let session = get_session_row(tx, meta.tenant_id, session_id)?;
    if session.status != "counting" {
        return Err(count_status_err(&session.status, "counting"));
    }
    if session.version != expected_version {
        return Err(count_version_err("session", &session.id));
    }

    for line in lines {
        let stored: Option<(i64, i64, String)> = tx
            .query_row(
                "SELECT version, COALESCE(sync_version, 0), tracking_mode
                 FROM inventory_count_lines
                 WHERE id = ?1 AND tenant_id = ?2 AND session_id = ?3 LIMIT 1",
                params![line.line_id, meta.tenant_id, session_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((cur_ver, cur_sync_ver, mode)) = stored else {
            return Err(InventoryCountError::NotFound(
                "Inventory count line not found".to_string(),
            ));
        };
        if cur_ver != line.version {
            return Err(count_version_err("line", &line.line_id));
        }
        let counted_qty = round_quantity(line.counted_quantity, 3);
        if !counted_qty.is_finite() {
            return Err(InventoryCountError::BadRequest {
                error_code: Some("INVENTORY_QUANTITY_OUT_OF_RANGE"),
                message: "Counted quantity exceeds supported precision".to_string(),
                details: None,
            });
        }

        if mode == "aggregate" {
            if line.identities.is_some() {
                return Err(InventoryCountError::BadRequest {
                    error_code: Some("INVENTORY_COUNT_IDENTITY_INVALID"),
                    message: "Count each known identity once at this site; unknown stock requires a receipt".to_string(),
                    details: None,
                });
            }
        } else {
            let Some(ref raw_idents) = line.identities else {
                return Err(InventoryCountError::BadRequest {
                    error_code: Some("INVENTORY_COUNT_IDENTITY_INVALID"),
                    message: "Count each known identity once at this site; unknown stock requires a receipt".to_string(),
                    details: None,
                });
            };
            let mut by_code: HashMap<String, f64> = HashMap::new();
            let mut obs_total = 0.0_f64;
            for obs in raw_idents {
                let code = if mode == "serials" {
                    normalize_serial_number(&obs.code)
                } else {
                    obs.code.trim().to_string()
                };
                let q = round_quantity(obs.quantity, 3);
                if !q.is_finite()
                    || q < 0.0
                    || (mode == "serials" && (q - 1.0).abs() > EPSILON)
                    || by_code.insert(code, q).is_some()
                {
                    return Err(InventoryCountError::BadRequest {
                        error_code: Some("INVENTORY_COUNT_IDENTITY_INVALID"),
                        message: "Count each known identity once at this site; unknown stock requires a receipt".to_string(),
                        details: None,
                    });
                }
                obs_total += q;
            }
            if (round_quantity(obs_total, 3) - counted_qty).abs() > EPSILON {
                return Err(InventoryCountError::BadRequest {
                    error_code: Some("INVENTORY_COUNT_IDENTITY_INVALID"),
                    message: "Count each known identity once at this site; unknown stock requires a receipt".to_string(),
                    details: None,
                });
            }
            let mut id_stmt = tx.prepare(
                "SELECT id, code, COALESCE(sync_version, 0)
                 FROM inventory_count_identities
                 WHERE tenant_id = ?1 AND line_id = ?2
                 ORDER BY source_id ASC",
            )?;
            let stored_idents: Vec<(String, String, i64)> = id_stmt
                .query_map(params![meta.tenant_id, line.line_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            drop(id_stmt);

            let known: HashSet<&str> = stored_idents.iter().map(|(_, c, _)| c.as_str()).collect();
            if by_code.keys().any(|k| !known.contains(k.as_str()))
                || (mode == "lots" && stored_idents.len() != by_code.len())
            {
                return Err(InventoryCountError::BadRequest {
                    error_code: Some("INVENTORY_COUNT_IDENTITY_INVALID"),
                    message: "Count each known identity once at this site; unknown stock requires a receipt".to_string(),
                    details: None,
                });
            }

            for (iid, code, isync) in stored_idents {
                let q = by_code.get(&code).copied().unwrap_or(0.0);
                let next_sync = isync + 1;
                tx.execute(
                    "UPDATE inventory_count_identities
                     SET counted_quantity = ?1, sync_status = 'pending', sync_version = ?2, updated_at = ?3
                     WHERE id = ?4 AND tenant_id = ?5 AND line_id = ?6",
                    params![q, next_sync, now, iid, meta.tenant_id, line.line_id],
                )?;
                let isync_val =
                    row_payload_in_tx(tx, "inventory_count_identities", meta.tenant_id, &iid)?;
                enqueue_sync_in_tx(
                    tx,
                    &EnqueueSyncArgs {
                        tenant_id: meta.tenant_id,
                        entity_type: "inventory_count_identities",
                        entity_id: &iid,
                        operation: "update",
                        data: &isync_val,
                        operation_id: Some(meta.operation_id),
                        idempotency_key: Some(meta.idempotency_guard.idempotency_key),
                        device_id: meta.device_id,
                    },
                )?;
            }
        }

        let updated = tx.execute(
            "UPDATE inventory_count_lines
             SET counted_quantity = ?1, counted_by = ?2, counted_at = ?3,
                 version = ?4, sync_status = 'pending', sync_version = ?5, updated_at = ?3
             WHERE id = ?6 AND tenant_id = ?7 AND session_id = ?8 AND version = ?9",
            params![
                counted_qty,
                meta.actor_id,
                now,
                cur_ver + 1,
                cur_sync_ver + 1,
                line.line_id,
                meta.tenant_id,
                session_id,
                line.version,
            ],
        )?;
        if updated != 1 {
            return Err(count_version_err("line", &line.line_id));
        }

        let lsync = json!({
            "id": line.line_id,
            "sessionId": session_id,
            "countedQuantity": counted_qty,
            "countedBy": meta.actor_id,
            "countedAt": now,
            "version": cur_ver + 1,
        });
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id: meta.tenant_id,
                entity_type: "inventory_count_lines",
                entity_id: &line.line_id,
                operation: "update",
                data: &lsync,
                operation_id: Some(meta.operation_id),
                idempotency_key: Some(meta.idempotency_guard.idempotency_key),
                device_id: meta.device_id,
            },
        )?;
    }

    let s_upd = tx.execute(
        "UPDATE inventory_count_sessions
         SET version = ?1, sync_status = 'pending', sync_version = ?2, updated_at = ?3
         WHERE id = ?4 AND tenant_id = ?5 AND status = 'counting' AND version = ?6",
        params![
            session.version + 1,
            session.sync_version + 1,
            now,
            session_id,
            meta.tenant_id,
            expected_version,
        ],
    )?;
    if s_upd != 1 {
        return Err(count_version_err("session", session_id));
    }

    let before_snap = json!({ "version": session.version });
    let after_snap = json!({ "version": session.version + 1 });
    let meta_snap = json!({ "siteId": session.site_id, "savedLineCount": lines.len() });
    write_audit_log_in_tx(
        tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "inventory.count.save",
            resource_type: "inventory_count_session",
            resource_id: session_id,
            before: Some(&before_snap),
            after: Some(&after_snap),
            metadata: Some(&meta_snap),
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let ssync = json!({ "id": session_id, "status": "counting", "version": session.version + 1 });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "inventory_count_sessions",
            entity_id: session_id,
            operation: "update",
            data: &ssync,
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.idempotency_guard.idempotency_key),
            device_id: meta.device_id,
        },
    )?;

    finish_count_command(tx, meta, session_id)
}

pub fn submit_count_session_tx(
    tx: &Transaction<'_>,
    anchor: Option<&AuditAnchorKey>,
    meta: &CountCommandMeta<'_>,
    session_id: &str,
    expected_version: i64,
) -> Result<CountSessionDetailDto, InventoryCountError> {
    let now = now_iso_utc();
    let session = get_session_row(tx, meta.tenant_id, session_id)?;
    if session.status != "counting" {
        return Err(count_status_err(&session.status, "counting"));
    }
    if session.version != expected_version {
        return Err(count_version_err("session", &session.id));
    }

    struct SubLine {
        id: String,
        expected_quantity: f64,
        counted_quantity: Option<f64>,
        version: i64,
        sync_version: i64,
    }
    let mut stmt = tx.prepare(
        "SELECT id, expected_quantity, counted_quantity, version, COALESCE(sync_version, 0)
         FROM inventory_count_lines
         WHERE tenant_id = ?1 AND session_id = ?2",
    )?;
    let lines: Vec<SubLine> = stmt
        .query_map(params![meta.tenant_id, session_id], |r| {
            Ok(SubLine {
                id: r.get(0)?,
                expected_quantity: r.get(1)?,
                counted_quantity: r.get(2)?,
                version: r.get(3)?,
                sync_version: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let counted_count = lines
        .iter()
        .filter(|l| l.counted_quantity.is_some())
        .count();
    if lines.is_empty() || counted_count != lines.len() {
        return Err(InventoryCountError::BadRequest {
            error_code: Some("INVENTORY_COUNT_INCOMPLETE"),
            message: "Every count line needs a quantity before submission".to_string(),
            details: Some(json!({
                "lineCount": lines.len(),
                "countedLineCount": counted_count,
            })),
        });
    }

    let line_ids: Vec<String> = lines.iter().map(|l| l.id.clone()).collect();
    let idents = read_count_identities(tx, meta.tenant_id, &line_ids, true)?;
    let mut disc_count = 0usize;
    let mut abs_var = 0.0_f64;

    for l in &lines {
        let counted = l.counted_quantity.unwrap();
        let disc = quantity_diff(counted, l.expected_quantity);
        let ident_diff = idents
            .get(&l.id)
            .is_some_and(|xs| xs.iter().any(|x| x.counted_quantity != x.expected_quantity));
        if disc != 0.0 || ident_diff {
            disc_count += 1;
        }
        abs_var += disc.abs();
        let upd = tx.execute(
            "UPDATE inventory_count_lines
             SET discrepancy = ?1, version = ?2, sync_status = 'pending', sync_version = ?3, updated_at = ?4
             WHERE id = ?5 AND tenant_id = ?6 AND version = ?7",
            params![
                disc,
                l.version + 1,
                l.sync_version + 1,
                now,
                l.id,
                meta.tenant_id,
                l.version,
            ],
        )?;
        if upd != 1 {
            return Err(count_version_err("line", &l.id));
        }
        let lsync = json!({
            "id": l.id,
            "sessionId": session_id,
            "expectedQuantity": l.expected_quantity,
            "countedQuantity": counted,
            "discrepancy": disc,
            "version": l.version + 1,
        });
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id: meta.tenant_id,
                entity_type: "inventory_count_lines",
                entity_id: &l.id,
                operation: "update",
                data: &lsync,
                operation_id: Some(meta.operation_id),
                idempotency_key: Some(meta.idempotency_guard.idempotency_key),
                device_id: meta.device_id,
            },
        )?;
    }

    let s_upd = tx.execute(
        "UPDATE inventory_count_sessions
         SET status = 'submitted', submitted_by = ?1, submitted_at = ?2,
             version = ?3, sync_status = 'pending', sync_version = ?4, updated_at = ?2
         WHERE id = ?5 AND tenant_id = ?6 AND status = 'counting' AND version = ?7",
        params![
            meta.actor_id,
            now,
            session.version + 1,
            session.sync_version + 1,
            session_id,
            meta.tenant_id,
            expected_version,
        ],
    )?;
    if s_upd != 1 {
        return Err(count_version_err("session", session_id));
    }

    let before_snap = json!({ "status": "counting" });
    let after_snap = json!({ "status": "submitted" });
    let meta_snap = json!({
        "siteId": session.site_id,
        "discrepancyLineCount": disc_count,
        "absoluteVariance": abs_var,
    });
    write_audit_log_in_tx(
        tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "inventory.count.submit",
            resource_type: "inventory_count_session",
            resource_id: session_id,
            before: Some(&before_snap),
            after: Some(&after_snap),
            metadata: Some(&meta_snap),
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let ssync = json!({
        "id": session_id,
        "status": "submitted",
        "submittedBy": meta.actor_id,
        "submittedAt": now,
        "version": session.version + 1,
    });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "inventory_count_sessions",
            entity_id: session_id,
            operation: "update",
            data: &ssync,
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.idempotency_guard.idempotency_key),
            device_id: meta.device_id,
        },
    )?;

    finish_count_command(tx, meta, session_id)
}

pub fn approve_count_session_tx(
    tx: &Transaction<'_>,
    anchor: Option<&AuditAnchorKey>,
    meta: &CountCommandMeta<'_>,
    session_id: &str,
    expected_version: i64,
) -> Result<CountSessionDetailDto, InventoryCountError> {
    let now_utc = Utc::now();
    let clock = resolve_tenant_business_clock(tx, meta.tenant_id, now_utc)?;
    assert_tenant_business_clock_current(tx, meta.tenant_id, &clock, now_utc)?;
    let now = clock.now_iso.clone();

    let session = get_session_row(tx, meta.tenant_id, session_id)?;
    if session.status != "submitted" {
        return Err(count_status_err(&session.status, "submitted"));
    }
    if session.version != expected_version {
        return Err(count_version_err("session", &session.id));
    }

    struct ApproveLine {
        id: String,
        product_id: String,
        unit_id: String,
        tracking_mode: String,
        expected_quantity: f64,
        expected_balance_version: i64,
        counted_quantity: Option<f64>,
        unit_cost_snapshot: f64,
        expected_valuation_version: Option<i64>,
        expected_valuation_quantity: Option<f64>,
        expected_inventory_value_cents: Option<i64>,
        expected_cogs_value_cents: Option<i64>,
        cogs_unit_cost_snapshot: Option<f64>,
        product_name: String,
        product_is_active: bool,
        tracks_lots: bool,
        tracks_serials: bool,
        catalog_type: String,
        tracks_stock: bool,
    }
    let mut stmt = tx.prepare(
        "SELECT l.id, l.product_id, l.unit_id, l.tracking_mode,
                l.expected_quantity, l.expected_balance_version, l.counted_quantity,
                l.unit_cost_snapshot, l.expected_valuation_version, l.expected_valuation_quantity,
                l.expected_inventory_value_cents, l.expected_cogs_value_cents, l.cogs_unit_cost_snapshot,
                p.name, COALESCE(p.is_active, 1), COALESCE(p.tracks_lots, 0),
                COALESCE(p.tracks_serials, 0), COALESCE(p.catalog_type, 'standard'),
                COALESCE(p.tracks_stock, 1)
         FROM inventory_count_lines l
         INNER JOIN products p ON l.product_id = p.id AND p.tenant_id = ?1
         WHERE l.tenant_id = ?1 AND l.session_id = ?2",
    )?;
    let lines: Vec<ApproveLine> = stmt
        .query_map(params![meta.tenant_id, session_id], |r| {
            Ok(ApproveLine {
                id: r.get(0)?,
                product_id: r.get(1)?,
                unit_id: r.get(2)?,
                tracking_mode: r.get(3)?,
                expected_quantity: r.get(4)?,
                expected_balance_version: r.get(5)?,
                counted_quantity: r.get(6)?,
                unit_cost_snapshot: r.get(7)?,
                expected_valuation_version: r.get(8)?,
                expected_valuation_quantity: r.get(9)?,
                expected_inventory_value_cents: r.get(10)?,
                expected_cogs_value_cents: r.get(11)?,
                cogs_unit_cost_snapshot: r.get(12)?,
                product_name: r.get(13)?,
                product_is_active: r.get::<_, i64>(14)? != 0,
                tracks_lots: r.get::<_, i64>(15)? != 0,
                tracks_serials: r.get::<_, i64>(16)? != 0,
                catalog_type: r.get(17)?,
                tracks_stock: r.get::<_, i64>(18)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    if lines.is_empty() || lines.iter().any(|l| l.counted_quantity.is_none()) {
        return Err(InventoryCountError::BadRequest {
            error_code: Some("INVENTORY_COUNT_INCOMPLETE"),
            message: "Submitted count is missing a counted quantity".to_string(),
            details: None,
        });
    }

    // Validate tracking policy, identities, base unit, balances, and aggregate valuation.
    for l in &lines {
        let cur_mode = count_tracking_mode(l.tracks_lots, l.tracks_serials)?;
        if cur_mode != l.tracking_mode || l.catalog_type == "variant_parent" || !l.tracks_stock {
            return Err(InventoryCountError::Conflict {
                error_code: "INVENTORY_COUNT_IDENTITY_TRACKING_REQUIRED",
                message: "Product tracking policy changed after this count started".to_string(),
                details: Some(json!({ "productId": l.product_id, "productName": l.product_name })),
            });
        }
        if l.tracking_mode != "aggregate" {
            assert_count_identities_unchanged(
                tx,
                meta.tenant_id,
                &l.id,
                &l.tracking_mode,
                &session.site_id,
                &l.product_id,
                l.counted_quantity.unwrap(),
            )?;
        }

        let mut bu_stmt = tx.prepare(
            "SELECT uxp.unit_id, uxp.equivalence, COALESCE(u.is_active, 1)
             FROM unit_x_product uxp
             INNER JOIN units u ON uxp.unit_id = u.id AND u.tenant_id = ?1
             WHERE uxp.product_id = ?2 AND uxp.is_base = 1",
        )?;
        let bu_rows: Vec<(String, f64, bool)> = bu_stmt
            .query_map(params![meta.tenant_id, l.product_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(bu_stmt);
        if !l.product_is_active
            || bu_rows.len() != 1
            || bu_rows[0].0 != l.unit_id
            || (bu_rows[0].1 - 1.0).abs() > EPSILON
            || !bu_rows[0].2
        {
            return Err(InventoryCountError::Conflict {
                error_code: "INVENTORY_COUNT_CATALOG_CHANGED",
                message: "Product or base-unit policy changed after this count started".to_string(),
                details: Some(json!({ "productId": l.product_id, "productName": l.product_name })),
            });
        }

        let bal: Option<(f64, i64)> = tx
            .query_row(
                "SELECT on_hand, COALESCE(version, 0) FROM inventory_balances
                 WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                params![meta.tenant_id, session.site_id, l.product_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (cur_qty, cur_ver) = bal.unwrap_or((0.0, 0));
        if cur_qty != l.expected_quantity || cur_ver != l.expected_balance_version {
            return Err(InventoryCountError::Conflict {
                error_code: "INVENTORY_COUNT_BALANCE_CHANGED",
                message: "Site stock changed after the count snapshot was created".to_string(),
                details: Some(json!({
                    "productId": l.product_id,
                    "expectedQuantity": l.expected_quantity,
                    "currentQuantity": cur_qty,
                    "expectedBalanceVersion": l.expected_balance_version,
                    "currentBalanceVersion": cur_ver,
                })),
            });
        }
    }

    for l in &lines {
        if l.tracking_mode != "aggregate" {
            continue;
        }
        let current = read_product_valuation(tx, meta.tenant_id, &l.product_id)?;
        let ok = current.as_ref().is_some_and(|c| {
            l.expected_valuation_version == Some(c.version)
                && l.expected_valuation_quantity == Some(c.quantity)
                && l.expected_inventory_value_cents == Some(c.inventory_value_cents as i64)
                && l.expected_cogs_value_cents == Some(c.cogs_value_cents as i64)
                && l.unit_cost_snapshot == c.initial_cost
                && l.cogs_unit_cost_snapshot == Some(c.cost)
        });
        if !ok {
            return Err(InventoryCountError::Conflict {
                error_code: "INVENTORY_COUNT_VALUE_CHANGED",
                message: "The count has a changed or unverified global value basis; reject it and start a fresh count".to_string(),
                details: None,
            });
        }
    }

    let mut adjusted_line_count = 0usize;
    let mut signed_variance = 0.0_f64;

    for l in &lines {
        let counted_qty = round_quantity(l.counted_quantity.unwrap(), 3);
        let disc = quantity_diff(counted_qty, l.expected_quantity);
        signed_variance += disc;

        let mut value_delta_cents: Option<(i64, i64)> = if l.tracking_mode != "aggregate" {
            let delta_c = apply_count_identities_in_tx(
                tx,
                meta,
                &l.id,
                &l.tracking_mode,
                &session.site_id,
                &l.product_id,
                session_id,
                &now,
                &clock.business_date,
                &clock.country_code,
            )?;
            Some((delta_c, delta_c))
        } else {
            None
        };

        let entry_id = nanoid_21();
        tx.execute(
            "INSERT INTO initial_inventory
             (id, tenant_id, product_id, unit_id, site_id, mode, quantity, unit_equivalence,
              normalized_quantity, cost, previous_stock, new_stock, notes, created_by,
              sync_status, sync_version, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'physical', ?6, 1, ?6, ?7, ?8, ?6, ?9, ?10, 'pending', 1, ?11)",
            params![
                entry_id,
                meta.tenant_id,
                l.product_id,
                l.unit_id,
                session.site_id,
                counted_qty,
                l.unit_cost_snapshot,
                l.expected_quantity,
                session.notes,
                meta.actor_id,
                now,
            ],
        )?;
        let entry_sync = json!({
            "id": entry_id,
            "productId": l.product_id,
            "siteId": session.site_id,
            "mode": "physical",
            "quantity": counted_qty,
            "previousStock": l.expected_quantity,
            "newStock": counted_qty,
            "countSessionId": session_id,
        });
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id: meta.tenant_id,
                entity_type: "initial_inventory",
                entity_id: &entry_id,
                operation: "create",
                data: &entry_sync,
                operation_id: Some(meta.operation_id),
                idempotency_key: Some(meta.idempotency_guard.idempotency_key),
                device_id: meta.device_id,
            },
        )?;

        if disc == 0.0 && value_delta_cents.is_none_or(|(iv, cv)| iv == 0 && cv == 0) {
            continue;
        }
        adjusted_line_count += 1;
        let applied = apply_inventory_balance_delta_full_in_tx(
            tx,
            meta.tenant_id,
            &session.site_id,
            &l.product_id,
            disc,
            l.expected_quantity,
            None,
            l.tracking_mode == "lots",
            l.tracking_mode == "serials",
            &now,
        )?;
        if let (Some(iv), Some(cv)) = (
            applied.inventory_value_delta_cents,
            applied.cogs_value_delta_cents,
        ) && l.tracking_mode == "aggregate"
        {
            value_delta_cents = Some((iv, cv));
        }

        let mov_id = nanoid_21();
        let (iv_c, cv_c) = match value_delta_cents {
            Some((a, b)) => (Some(a), Some(b)),
            None => (None, None),
        };
        tx.execute(
            "INSERT INTO inventory_movements
             (id, tenant_id, product_id, site_id, type, quantity, previous_stock, new_stock,
              reference, inventory_value_delta_cents, cogs_value_delta_cents, notes, created_by,
              sync_status, sync_version, created_at)
             VALUES (?1, ?2, ?3, ?4, 'adjustment', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13)",
            params![
                mov_id,
                meta.tenant_id,
                l.product_id,
                session.site_id,
                disc.abs(),
                l.expected_quantity,
                counted_qty,
                format!("inventory-count:{session_id}"),
                iv_c,
                cv_c,
                session.notes,
                meta.actor_id,
                now,
            ],
        )?;
        let mov_sync = json!({
            "id": mov_id,
            "productId": l.product_id,
            "siteId": session.site_id,
            "type": "adjustment",
            "quantity": disc.abs(),
            "previousStock": l.expected_quantity,
            "newStock": counted_qty,
            "countSessionId": session_id,
            "inventoryValueDeltaCents": iv_c,
            "cogsValueDeltaCents": cv_c,
        });
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id: meta.tenant_id,
                entity_type: "inventory_movements",
                entity_id: &mov_id,
                operation: "create",
                data: &mov_sync,
                operation_id: Some(meta.operation_id),
                idempotency_key: Some(meta.idempotency_guard.idempotency_key),
                device_id: meta.device_id,
            },
        )?;
    }

    let s_upd = tx.execute(
        "UPDATE inventory_count_sessions
         SET status = 'approved', approved_by = ?1, approved_at = ?2,
             version = ?3, sync_status = 'pending', sync_version = ?4, updated_at = ?2
         WHERE id = ?5 AND tenant_id = ?6 AND status = 'submitted' AND version = ?7",
        params![
            meta.actor_id,
            now,
            session.version + 1,
            session.sync_version + 1,
            session_id,
            meta.tenant_id,
            expected_version,
        ],
    )?;
    if s_upd != 1 {
        return Err(count_version_err("session", session_id));
    }

    let before_snap = json!({ "status": "submitted" });
    let after_snap = json!({ "status": "approved" });
    let meta_snap = json!({
        "siteId": session.site_id,
        "lineCount": lines.len(),
        "adjustedLineCount": adjusted_line_count,
        "signedVariance": signed_variance,
    });
    write_audit_log_in_tx(
        tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "inventory.count.approve",
            resource_type: "inventory_count_session",
            resource_id: session_id,
            before: Some(&before_snap),
            after: Some(&after_snap),
            metadata: Some(&meta_snap),
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let ssync = json!({
        "id": session_id,
        "status": "approved",
        "approvedBy": meta.actor_id,
        "approvedAt": now,
        "version": session.version + 1,
    });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "inventory_count_sessions",
            entity_id: session_id,
            operation: "update",
            data: &ssync,
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.idempotency_guard.idempotency_key),
            device_id: meta.device_id,
        },
    )?;

    finish_count_command(tx, meta, session_id)
}

fn assert_count_identities_unchanged(
    tx: &Transaction<'_>,
    tenant_id: &str,
    line_id: &str,
    mode: &str,
    site_id: &str,
    product_id: &str,
    counted_quantity: f64,
) -> Result<(), InventoryCountError> {
    struct StoredIdent {
        kind: String,
        source_id: String,
        code: String,
        expected_quantity: f64,
        expected_status: String,
        expected_custody_version: i64,
        expected_value_cents: Option<i64>,
        unit_cost: f64,
        expires_at: Option<String>,
        stock_status_before_missing: Option<String>,
        counted_quantity: Option<f64>,
    }
    let mut stmt = tx.prepare(
        "SELECT kind, source_id, code, expected_quantity, expected_status,
                expected_custody_version, expected_value_cents, unit_cost,
                expires_at, stock_status_before_missing, counted_quantity
         FROM inventory_count_identities
         WHERE tenant_id = ?1 AND line_id = ?2
         ORDER BY source_id ASC",
    )?;
    let rows: Vec<StoredIdent> = stmt
        .query_map(params![tenant_id, line_id], |r| {
            Ok(StoredIdent {
                kind: r.get(0)?,
                source_id: r.get(1)?,
                code: r.get(2)?,
                expected_quantity: r.get(3)?,
                expected_status: r.get(4)?,
                expected_custody_version: r.get(5)?,
                expected_value_cents: r.get(6)?,
                unit_cost: r.get(7)?,
                expires_at: r.get(8)?,
                stock_status_before_missing: r.get(9)?,
                counted_quantity: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let current = load_count_sources(tx, tenant_id, site_id, product_id, mode)?;
    if rows.len() != current.len() {
        return Err(InventoryCountError::Conflict {
            error_code: "INVENTORY_COUNT_IDENTITY_CHANGED",
            message:
                "Physical custody changed after the count started; reject and start a fresh count"
                    .to_string(),
            details: None,
        });
    }
    let mut sum_counted = 0.0_f64;
    for (row, src) in rows.iter().zip(current.iter()) {
        if row.kind != mode
            || row.counted_quantity.is_none()
            || row.source_id != src.source_id
            || row.code != src.code
            || row.expected_quantity != src.expected_quantity
            || row.expected_status != src.expected_status
            || row.expected_custody_version != src.expected_custody_version
            || (row.expected_value_cents.is_some()
                && row.expected_value_cents != Some(src.expected_value_cents))
            || row.unit_cost != src.unit_cost
            || row.expires_at != src.expires_at
            || row.stock_status_before_missing != src.stock_status_before_missing
        {
            return Err(InventoryCountError::Conflict {
                error_code: "INVENTORY_COUNT_IDENTITY_CHANGED",
                message: "Physical custody changed after the count started; reject and start a fresh count".to_string(),
                details: None,
            });
        }
        sum_counted += row.counted_quantity.unwrap_or(0.0);
    }
    if (round_quantity(sum_counted, 3) - counted_quantity).abs() > EPSILON {
        return Err(InventoryCountError::BadRequest {
            error_code: Some("INVENTORY_COUNT_IDENTITY_INVALID"),
            message:
                "Count each known identity once at this site; unknown stock requires a receipt"
                    .to_string(),
            details: None,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_count_identities_in_tx(
    tx: &Transaction<'_>,
    meta: &CountCommandMeta<'_>,
    line_id: &str,
    mode: &str,
    site_id: &str,
    product_id: &str,
    session_id: &str,
    now: &str,
    business_date: &str,
    country_code: &str,
) -> Result<i64, InventoryCountError> {
    struct ApplyIdent {
        id: String,
        source_id: String,
        expected_quantity: f64,
        expected_custody_version: i64,
        unit_cost: f64,
        counted_quantity: Option<f64>,
        sync_version: i64,
    }
    struct PendingFneCountMovement {
        lot_id: String,
        lot_number: String,
        quantity_delta: f64,
    }
    let mut stmt = tx.prepare(
        "SELECT id, source_id, expected_quantity, expected_custody_version, unit_cost,
                counted_quantity, COALESCE(sync_version, 0)
         FROM inventory_count_identities
         WHERE tenant_id = ?1 AND line_id = ?2
         ORDER BY source_id ASC",
    )?;
    let rows: Vec<ApplyIdent> = stmt
        .query_map(params![meta.tenant_id, line_id], |r| {
            Ok(ApplyIdent {
                id: r.get(0)?,
                source_id: r.get(1)?,
                expected_quantity: r.get(2)?,
                expected_custody_version: r.get(3)?,
                unit_cost: r.get(4)?,
                counted_quantity: r.get(5)?,
                sync_version: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let mut total_delta_cents: i64 = 0;
    let mut fne_movements: Vec<PendingFneCountMovement> = Vec::new();
    for row in rows {
        let Some(counted) = row.counted_quantity else {
            return Err(InventoryCountError::BadRequest {
                error_code: Some("INVENTORY_COUNT_IDENTITY_INVALID"),
                message:
                    "Count each known identity once at this site; unknown stock requires a receipt"
                        .to_string(),
                details: None,
            });
        };
        if (counted - row.expected_quantity).abs() <= EPSILON {
            continue;
        }
        let (val_before_c, val_delta_c) = if mode == "lots" {
            struct CurLotRow {
                lot_number: String,
                on_hand: f64,
                unit_cost: f64,
                carrying_value_cents: Option<i64>,
                valuation_quantity: Option<f64>,
                status: String,
                sync_version: i64,
            }
            let cur: Option<CurLotRow> = tx
                .query_row(
                    "SELECT lot_number, on_hand, unit_cost, carrying_value_cents,
                            valuation_quantity, status, COALESCE(sync_version, 0)
                     FROM inventory_lots
                     WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3 AND product_id = ?4 LIMIT 1",
                    params![row.source_id, meta.tenant_id, site_id, product_id],
                    |r| {
                        Ok(CurLotRow {
                            lot_number: r.get(0)?,
                            on_hand: r.get(1)?,
                            unit_cost: r.get(2)?,
                            carrying_value_cents: r.get(3)?,
                            valuation_quantity: r.get(4)?,
                            status: r.get(5)?,
                            sync_version: r.get(6)?,
                        })
                    },
                )
                .optional()?;
            let Some(CurLotRow {
                lot_number,
                on_hand,
                unit_cost: ucost,
                carrying_value_cents: carry_c,
                valuation_quantity: val_q,
                status: cur_status,
                sync_version: lsync,
            }) = cur
            else {
                return Err(InventoryCountError::Conflict {
                    error_code: "INVENTORY_COUNT_IDENTITY_CHANGED",
                    message: "Physical custody changed after the count started; reject and start a fresh count".to_string(),
                    details: None,
                });
            };
            let before_c = count_lot_value_cents(on_hand, ucost, carry_c, val_q)?;
            let delta_c = if counted < on_hand {
                let consumed = allocate_inventory_value_cents(
                    before_c as i128,
                    on_hand,
                    round_quantity(on_hand - counted, 12),
                )
                .ok_or_else(|| InventoryCountError::Conflict {
                    error_code: "INVENTORY_VALUE_OVERFLOW",
                    message: "Inventory value is out of supported range".to_string(),
                    details: None,
                })?;
                -(consumed as i64)
            } else {
                legacy_inventory_cents(round_quantity(counted - on_hand, 12), row.unit_cost)?
            };
            let next_c = checked_add_inventory_cents(before_c, delta_c)?;
            let next_status = if (cur_status == "depleted"
                || (cur_status == "active" && on_hand == 0.0))
                && counted > 0.0
            {
                "quarantined"
            } else if cur_status == "active" && counted == 0.0 {
                "depleted"
            } else {
                cur_status.as_str()
            };
            let chg = tx.execute(
                "UPDATE inventory_lots
                 SET on_hand = ?1, carrying_value_cents = ?2, valuation_quantity = ?1,
                     status = ?3, sync_status = 'pending', sync_version = ?4, updated_at = ?5
                 WHERE id = ?6 AND tenant_id = ?7 AND site_id = ?8
                   AND product_id = ?9 AND custody_version = ?10",
                params![
                    counted,
                    next_c,
                    next_status,
                    lsync + 1,
                    now,
                    row.source_id,
                    meta.tenant_id,
                    site_id,
                    product_id,
                    row.expected_custody_version,
                ],
            )?;
            if chg != 1 {
                return Err(InventoryCountError::Conflict {
                    error_code: "INVENTORY_COUNT_IDENTITY_CHANGED",
                    message: "Physical custody changed after the count started; reject and start a fresh count".to_string(),
                    details: None,
                });
            }
            let qty_delta = round_quantity(counted - on_hand, 12);
            if qty_delta != 0.0 {
                fne_movements.push(PendingFneCountMovement {
                    lot_id: row.source_id.clone(),
                    lot_number,
                    quantity_delta: qty_delta,
                });
            }
            if next_status == "quarantined" && next_status != cur_status {
                let ev_id = nanoid_21();
                let ev_reason =
                    "Rediscovered depleted stock requires inspection after a physical count";
                tx.execute(
                    "INSERT INTO inventory_lot_events
                     (id, tenant_id, site_id, product_id, lot_id, event_type, previous_status,
                      next_status, quantity_snapshot, reason, reference_type, reference_id,
                      actor_id, occurred_at, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'quarantine', ?6, 'quarantined', ?7,
                             ?8, 'inventory_count', ?9, ?10, ?11, ?11)",
                    params![
                        ev_id,
                        meta.tenant_id,
                        site_id,
                        product_id,
                        row.source_id,
                        cur_status,
                        counted,
                        ev_reason,
                        session_id,
                        meta.actor_id,
                        now,
                    ],
                )?;
                let ev_sync = json!({
                    "id": ev_id,
                    "tenantId": meta.tenant_id,
                    "siteId": site_id,
                    "productId": product_id,
                    "lotId": row.source_id,
                    "eventType": "quarantine",
                    "previousStatus": cur_status,
                    "nextStatus": "quarantined",
                    "quantitySnapshot": counted,
                    "reason": ev_reason,
                    "referenceType": "inventory_count",
                    "referenceId": session_id,
                    "actorId": meta.actor_id,
                    "occurredAt": now,
                });
                enqueue_sync_in_tx(
                    tx,
                    &EnqueueSyncArgs {
                        tenant_id: meta.tenant_id,
                        entity_type: "inventory_lot_events",
                        entity_id: &ev_id,
                        operation: "create",
                        data: &ev_sync,
                        operation_id: Some(meta.operation_id),
                        idempotency_key: Some(meta.idempotency_guard.idempotency_key),
                        device_id: meta.device_id,
                    },
                )?;
            }
            let lot_sync = row_payload_in_tx(tx, "inventory_lots", meta.tenant_id, &row.source_id)?;
            enqueue_sync_in_tx(
                tx,
                &EnqueueSyncArgs {
                    tenant_id: meta.tenant_id,
                    entity_type: "inventory_lots",
                    entity_id: &row.source_id,
                    operation: "update",
                    data: &lot_sync,
                    operation_id: Some(meta.operation_id),
                    idempotency_key: Some(meta.idempotency_guard.idempotency_key),
                    device_id: meta.device_id,
                },
            )?;
            (before_c, delta_c)
        } else {
            let cur: Option<(String, Option<String>, f64, i64)> = tx
                .query_row(
                    "SELECT status, stock_status_before_missing, unit_cost, COALESCE(sync_version, 0)
                     FROM product_serials
                     WHERE id = ?1 AND tenant_id = ?2 AND current_site_id = ?3 AND product_id = ?4 LIMIT 1",
                    params![row.source_id, meta.tenant_id, site_id, product_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((cur_status, before_missing, ucost, ssync)) = cur else {
                return Err(InventoryCountError::Conflict {
                    error_code: "INVENTORY_COUNT_IDENTITY_CHANGED",
                    message: "Physical custody changed after the count started; reject and start a fresh count".to_string(),
                    details: None,
                });
            };
            let before_c = legacy_inventory_cents(row.expected_quantity, ucost)?;
            let delta_c = if counted < row.expected_quantity {
                let consumed = allocate_inventory_value_cents(
                    before_c as i128,
                    row.expected_quantity,
                    round_quantity(row.expected_quantity - counted, 12),
                )
                .ok_or_else(|| InventoryCountError::Conflict {
                    error_code: "INVENTORY_VALUE_OVERFLOW",
                    message: "Inventory value is out of supported range".to_string(),
                    details: None,
                })?;
                -(consumed as i64)
            } else {
                legacy_inventory_cents(
                    round_quantity(counted - row.expected_quantity, 12),
                    row.unit_cost,
                )?
            };
            let (next_status, next_before_missing): (&str, Option<&str>) = if counted == 0.0 {
                if cur_status != "in_stock" && cur_status != "returned" {
                    return Err(InventoryCountError::Conflict {
                        error_code: "INVENTORY_COUNT_IDENTITY_CHANGED",
                        message: "Physical custody changed after the count started; reject and start a fresh count".to_string(),
                        details: None,
                    });
                }
                ("missing", Some(cur_status.as_str()))
            } else {
                let Some(ref rec) = before_missing else {
                    return Err(InventoryCountError::Conflict {
                        error_code: "INVENTORY_COUNT_IDENTITY_CHANGED",
                        message: "Physical custody changed after the count started; reject and start a fresh count".to_string(),
                        details: None,
                    });
                };
                if cur_status != "missing" {
                    return Err(InventoryCountError::Conflict {
                        error_code: "INVENTORY_COUNT_IDENTITY_CHANGED",
                        message: "Physical custody changed after the count started; reject and start a fresh count".to_string(),
                        details: None,
                    });
                }
                (rec.as_str(), None)
            };
            let chg = tx.execute(
                "UPDATE product_serials
                 SET status = ?1, stock_status_before_missing = ?2,
                     sync_status = 'pending', sync_version = ?3, updated_at = ?4
                 WHERE id = ?5 AND tenant_id = ?6 AND current_site_id = ?7
                   AND product_id = ?8 AND custody_version = ?9",
                params![
                    next_status,
                    next_before_missing,
                    ssync + 1,
                    now,
                    row.source_id,
                    meta.tenant_id,
                    site_id,
                    product_id,
                    row.expected_custody_version,
                ],
            )?;
            if chg != 1 {
                return Err(InventoryCountError::Conflict {
                    error_code: "INVENTORY_COUNT_IDENTITY_CHANGED",
                    message: "Physical custody changed after the count started; reject and start a fresh count".to_string(),
                    details: None,
                });
            }
            let ser_sync =
                row_payload_in_tx(tx, "product_serials", meta.tenant_id, &row.source_id)?;
            enqueue_sync_in_tx(
                tx,
                &EnqueueSyncArgs {
                    tenant_id: meta.tenant_id,
                    entity_type: "product_serials",
                    entity_id: &row.source_id,
                    operation: "update",
                    data: &ser_sync,
                    operation_id: Some(meta.operation_id),
                    idempotency_key: Some(meta.idempotency_guard.idempotency_key),
                    device_id: meta.device_id,
                },
            )?;
            (before_c, delta_c)
        };

        total_delta_cents = checked_add_inventory_cents(total_delta_cents, val_delta_c)?;
        let next_sync_version = row.sync_version + 1;
        tx.execute(
            "UPDATE inventory_count_identities
             SET applied_value_before_cents = ?1, applied_value_delta_cents = ?2,
                 sync_status = 'pending', sync_version = ?3, updated_at = ?4
             WHERE tenant_id = ?5 AND line_id = ?6 AND id = ?7",
            params![
                val_before_c,
                val_delta_c,
                next_sync_version,
                now,
                meta.tenant_id,
                line_id,
                row.id,
            ],
        )?;
        let id_sync = row_payload_in_tx(tx, "inventory_count_identities", meta.tenant_id, &row.id)?;
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id: meta.tenant_id,
                entity_type: "inventory_count_identities",
                entity_id: &row.id,
                operation: "update",
                data: &id_sync,
                operation_id: Some(meta.operation_id),
                idempotency_key: Some(meta.idempotency_guard.idempotency_key),
                device_id: meta.device_id,
            },
        )?;
    }

    if !fne_movements.is_empty() {
        let classification: Option<String> = tx
            .query_row(
                "SELECT classification FROM pharmacy_product_profiles
                 WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
                params![meta.tenant_id, product_id],
                |r| r.get(0),
            )
            .optional()?;
        if classification.as_deref() == Some("controlled") {
            let fne_auth = find_effective_fne_authorization(
                tx,
                meta.tenant_id,
                Some(site_id),
                &country_code.to_ascii_uppercase(),
                business_date,
            )?;
            let auth_id = fne_auth.as_ref().map(|a| a.id.as_str());
            let ledger_rows: Vec<FneLedgerMovement<'_>> = fne_movements
                .iter()
                .map(|m| FneLedgerMovement {
                    lot_id: Some(m.lot_id.as_str()),
                    lot_number: Some(m.lot_number.as_str()),
                    movement_type: "count_adjustment",
                    quantity_delta: m.quantity_delta,
                    fne_authorization_id: auth_id,
                    sale_id: None,
                    evidence_id: None,
                    retained_formula_digest: None,
                    notes: Some(session_id),
                })
                .collect();
            append_fne_ledger_entries_in_tx(
                tx,
                &FneLedgerScope {
                    tenant_id: meta.tenant_id,
                    site_id,
                    product_id,
                    business_date,
                    actor_id: meta.actor_id,
                    occurred_at: now,
                },
                &ledger_rows,
            )?;
        }
    }

    Ok(total_delta_cents)
}

pub fn reject_count_session_tx(
    tx: &Transaction<'_>,
    anchor: Option<&AuditAnchorKey>,
    meta: &CountCommandMeta<'_>,
    session_id: &str,
    expected_version: i64,
    reason: &str,
) -> Result<CountSessionDetailDto, InventoryCountError> {
    let now = now_iso_utc();
    let session = get_session_row(tx, meta.tenant_id, session_id)?;
    if session.status != "submitted" {
        return Err(count_status_err(&session.status, "submitted"));
    }
    if session.version != expected_version {
        return Err(count_version_err("session", &session.id));
    }

    let s_upd = tx.execute(
        "UPDATE inventory_count_sessions
         SET status = 'rejected', rejection_reason = ?1, rejected_by = ?2, rejected_at = ?3,
             version = ?4, sync_status = 'pending', sync_version = ?5, updated_at = ?3
         WHERE id = ?6 AND tenant_id = ?7 AND status = 'submitted' AND version = ?8",
        params![
            reason,
            meta.actor_id,
            now,
            session.version + 1,
            session.sync_version + 1,
            session_id,
            meta.tenant_id,
            expected_version,
        ],
    )?;
    if s_upd != 1 {
        return Err(count_version_err("session", session_id));
    }

    let before_snap = json!({ "status": "submitted" });
    let after_snap = json!({ "status": "rejected" });
    let meta_snap = json!({ "siteId": session.site_id, "reason": reason });
    write_audit_log_in_tx(
        tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "inventory.count.reject",
            resource_type: "inventory_count_session",
            resource_id: session_id,
            before: Some(&before_snap),
            after: Some(&after_snap),
            metadata: Some(&meta_snap),
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let ssync = json!({
        "id": session_id,
        "status": "rejected",
        "rejectionReason": reason,
        "rejectedBy": meta.actor_id,
        "rejectedAt": now,
        "version": session.version + 1,
    });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "inventory_count_sessions",
            entity_id: session_id,
            operation: "update",
            data: &ssync,
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.idempotency_guard.idempotency_key),
            device_id: meta.device_id,
        },
    )?;

    finish_count_command(tx, meta, session_id)
}
