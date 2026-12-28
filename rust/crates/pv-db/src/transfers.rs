//! Inter-site inventory transfers (`transfers.*`):
//! - Reads: `destinations`, `list`, `getById`
//! - Writes (aggregate fast path): `create` (immediate + deferred `in_transit`),
//!   `receive` (exact + discrepancy shortages), `void` (both `in_transit` and `completed`)
//!
//! Lot-tracked and serialized transfers delegate cleanly to Fastify before
//! reserving idempotency so lot/serial custody stays single-sourced.

use std::collections::{HashMap, HashSet};

use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::dashboard::parse_supported_timezone;
use crate::idempotency::{IdempotencyLookup, complete_idempotency_key};
use crate::inventory_write::{
    InventoryWriteError, ValueDeltaCents, apply_product_value_delta,
    assert_aggregate_stock_mutation_allowed, plan_product_value_delta, read_product_valuation,
    round_quantity,
};
use crate::locale::resolve_tenant_locale;
use crate::sales_create::allocate_inventory_value_cents;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

const QUANTITY_EPSILON: f64 = 1e-6;

#[derive(Debug)]
pub enum TransferError {
    NotFound {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    BadRequest {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    Conflict {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    PreconditionFailed {
        error_code: &'static str,
        message: String,
    },
    Db(DbError),
}

impl From<DbError> for TransferError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for TransferError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

impl From<InventoryWriteError> for TransferError {
    fn from(err: InventoryWriteError) -> Self {
        match err {
            InventoryWriteError::NotFound(m) => Self::NotFound {
                error_code: None,
                message: m,
                details: None,
            },
            InventoryWriteError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code,
                message,
                details,
            },
            InventoryWriteError::Forbidden {
                error_code,
                message,
            } => Self::BadRequest {
                error_code: Some(error_code),
                message,
                details: None,
            },
            InventoryWriteError::Conflict {
                error_code,
                message,
            } => Self::Conflict {
                error_code: Some(error_code),
                message,
                details: None,
            },
            InventoryWriteError::ValueInvalid(m) => Self::Conflict {
                error_code: Some("INVENTORY_VALUE_INVALID"),
                message: m,
                details: None,
            },
            InventoryWriteError::Db(e) => Self::Db(e),
        }
    }
}

fn settle_debited_balance(available: f64, requested: f64) -> f64 {
    let rem = available - requested;
    if rem.abs() <= QUANTITY_EPSILON {
        0.0
    } else {
        rem
    }
}

fn check_tenant_business_timezone(conn: &Connection, tenant_id: &str) -> Result<(), TransferError> {
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    if parse_supported_timezone(&locale.timezone).is_none() {
        return Err(TransferError::PreconditionFailed {
            error_code: "TENANT_TIMEZONE_INVALID",
            message: "Tenant business timezone is unsupported".to_string(),
        });
    }
    Ok(())
}

fn require_finite_qty(
    value: f64,
    details: Option<Value>,
    bad_request: bool,
) -> Result<f64, TransferError> {
    if !value.is_finite() {
        if bad_request {
            return Err(TransferError::BadRequest {
                error_code: Some("INVENTORY_QUANTITY_OUT_OF_RANGE"),
                message: "Transfer inventory quantity must remain finite".to_string(),
                details,
            });
        }
        return Err(TransferError::Conflict {
            error_code: Some("INVENTORY_QUANTITY_OUT_OF_RANGE"),
            message: "Transfer inventory quantity must remain finite".to_string(),
            details,
        });
    }
    Ok(value)
}

fn seed_missing_balance_row_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    now: &str,
) -> Result<(), DbError> {
    tx.execute(
        "INSERT INTO inventory_balances (
            id, tenant_id, site_id, product_id, on_hand, reserved,
            sync_status, sync_version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, 0, 0, 'pending', 0, ?5, ?5)
         ON CONFLICT(tenant_id, site_id, product_id) DO NOTHING",
        params![nanoid_21(), tenant_id, site_id, product_id, now],
    )?;
    Ok(())
}

fn decode_transfer_value_cents(
    inv_cents: Option<i64>,
    cogs_cents: Option<i64>,
) -> Result<Option<ValueDeltaCents>, TransferError> {
    match (inv_cents, cogs_cents) {
        (None, None) => Ok(None),
        (Some(inv), Some(cogs)) if inv >= 0 && cogs >= 0 => Ok(Some(ValueDeltaCents {
            inventory_cents: i128::from(inv),
            cogs_cents: i128::from(cogs),
        })),
        _ => Err(TransferError::Conflict {
            error_code: Some("INVENTORY_VALUE_INVALID"),
            message: "Incomplete transfer carrying value".to_string(),
            details: None,
        }),
    }
}

fn received_transfer_value_cents(
    shipped_val: Option<ValueDeltaCents>,
    shipped_qty: f64,
    received_qty: f64,
) -> Result<Option<ValueDeltaCents>, TransferError> {
    let Some(val) = shipped_val else {
        return Ok(None);
    };
    if received_qty <= 0.0 {
        return Ok(Some(ValueDeltaCents {
            inventory_cents: 0,
            cogs_cents: 0,
        }));
    }
    let inv = allocate_inventory_value_cents(val.inventory_cents, shipped_qty, received_qty)
        .ok_or_else(|| TransferError::Conflict {
            error_code: Some("INVENTORY_VALUE_INVALID"),
            message: "Transfer receipt inventory value allocation failed".to_string(),
            details: None,
        })?;
    let cogs = allocate_inventory_value_cents(val.cogs_cents, shipped_qty, received_qty)
        .ok_or_else(|| TransferError::Conflict {
            error_code: Some("INVENTORY_VALUE_INVALID"),
            message: "Transfer receipt COGS value allocation failed".to_string(),
            details: None,
        })?;
    Ok(Some(ValueDeltaCents {
        inventory_cents: inv,
        cogs_cents: cogs,
    }))
}

fn signed_movement_cents(
    val: Option<ValueDeltaCents>,
    sign: i64,
) -> Result<(Option<i64>, Option<i64>), TransferError> {
    let Some(v) = val else {
        return Ok((None, None));
    };
    let inv = i64::try_from(v.inventory_cents)
        .ok()
        .and_then(|c| c.checked_mul(sign))
        .ok_or_else(|| TransferError::Conflict {
            error_code: Some("INVENTORY_VALUE_INVALID"),
            message: "Transfer movement inventory value overflow".to_string(),
            details: None,
        })?;
    let cogs = i64::try_from(v.cogs_cents)
        .ok()
        .and_then(|c| c.checked_mul(sign))
        .ok_or_else(|| TransferError::Conflict {
            error_code: Some("INVENTORY_VALUE_INVALID"),
            message: "Transfer movement COGS value overflow".to_string(),
            details: None,
        })?;
    Ok((Some(inv), Some(cogs)))
}

// ============================================================================
// Eligibility & paired-site endpoint checks
// ============================================================================

/// Returns `true` when all lines of a transfer are aggregate-only (not lot-tracked,
/// not serial-tracked, and without lot provenance rows).
pub fn is_transfer_aggregate_only(
    conn: &Connection,
    tenant_id: &str,
    transfer_id: &str,
) -> Result<bool, DbError> {
    let non_aggregate: Option<i64> = conn
        .query_row(
            "SELECT 1
             FROM transfer_order_items toi
             INNER JOIN products p ON p.id = toi.product_id AND p.tenant_id = ?1
             WHERE toi.transfer_order_id = ?2
               AND (p.tracks_lots = 1 OR p.tracks_serials = 1)
             LIMIT 1",
            params![tenant_id, transfer_id],
            |r| r.get(0),
        )
        .optional()?;
    if non_aggregate.is_some() {
        return Ok(false);
    }
    let has_lot_prov: Option<i64> = conn
        .query_row(
            "SELECT 1
             FROM transfer_order_item_lots toil
             INNER JOIN transfer_order_items toi ON toil.transfer_order_item_id = toi.id
             WHERE toil.tenant_id = ?1 AND toi.transfer_order_id = ?2
             LIMIT 1",
            params![tenant_id, transfer_id],
            |r| r.get(0),
        )
        .optional()?;
    if has_lot_prov.is_some() {
        return Ok(false);
    }
    let has_serial_table: Option<String> = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'product_serial_transfers' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if has_serial_table.is_some() {
        let has_serial_prov: Option<i64> = conn
            .query_row(
                "SELECT 1
                 FROM product_serial_transfers
                 WHERE tenant_id = ?1 AND transfer_order_id = ?2
                 LIMIT 1",
                params![tenant_id, transfer_id],
                |r| r.get(0),
            )
            .optional()?;
        if has_serial_prov.is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn get_transfer_endpoint_site_id(
    conn: &Connection,
    tenant_id: &str,
    transfer_id: &str,
    is_destination: bool,
) -> Result<Option<String>, DbError> {
    let col = if is_destination {
        "to_site_id"
    } else {
        "from_site_id"
    };
    Ok(conn
        .query_row(
            &format!("SELECT {col} FROM transfer_orders WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"),
            params![transfer_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?)
}

// ============================================================================
// Read queries: destinations, list, getById, sync aggregate
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferDestinationSite {
    pub id: String,
    pub name: String,
}

pub fn list_transfer_destinations(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Vec<TransferDestinationSite>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, name FROM sites
         WHERE tenant_id = ?1 AND is_active = 1
         ORDER BY name ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id], |r| {
            Ok(TransferDestinationSite {
                id: r.get(0)?,
                name: r.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferHistoryEntry {
    pub id: String,
    pub status: String,
    pub from_site_id: String,
    pub from_site_name: String,
    pub to_site_id: String,
    pub to_site_name: String,
    pub notes: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub received_at: Option<String>,
    pub received_by: Option<String>,
    pub discrepancy_notes: Option<String>,
    pub item_count: usize,
    pub total_quantity: f64,
    pub total_received_quantity: Option<f64>,
    pub has_discrepancy: bool,
}

pub fn list_recent_transfers(
    conn: &Connection,
    tenant_id: &str,
    limit: Option<i64>,
    paired_site_id: Option<&str>,
) -> Result<Vec<TransferHistoryEntry>, DbError> {
    let clamped = limit.unwrap_or(50).clamp(1, 200);

    struct RawHeader {
        id: String,
        status: String,
        from_site_id: String,
        to_site_id: String,
        notes: Option<String>,
        created_by: String,
        created_at: String,
        received_at: Option<String>,
        received_by: Option<String>,
        discrepancy_notes: Option<String>,
    }

    let mut sql_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    let site_clause = if let Some(sid) = paired_site_id {
        sql_params.push(SqlValue::Text(sid.to_string()));
        let idx = sql_params.len();
        format!("AND (from_site_id = ?{idx} OR to_site_id = ?{idx})")
    } else {
        String::new()
    };
    sql_params.push(SqlValue::Integer(clamped));
    let lim_idx = sql_params.len();

    let mut stmt = conn.prepare(&format!(
        "SELECT id, status, from_site_id, to_site_id, notes, created_by,
                created_at, received_at, received_by, discrepancy_notes
         FROM transfer_orders
         WHERE tenant_id = ?1 {site_clause}
         ORDER BY created_at DESC
         LIMIT ?{lim_idx}"
    ))?;
    let rows: Vec<RawHeader> = stmt
        .query_map(params_from_iter(sql_params.iter()), |r| {
            Ok(RawHeader {
                id: r.get(0)?,
                status: r.get(1)?,
                from_site_id: r.get(2)?,
                to_site_id: r.get(3)?,
                notes: r.get(4)?,
                created_by: r.get(5)?,
                created_at: r.get(6)?,
                received_at: r.get(7)?,
                received_by: r.get(8)?,
                discrepancy_notes: r.get(9)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    if rows.is_empty() {
        return Ok(Vec::new());
    }

    let site_ids: Vec<String> = rows
        .iter()
        .flat_map(|r| [r.from_site_id.clone(), r.to_site_id.clone()])
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let site_ph: String = (0..site_ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut s_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    for id in &site_ids {
        s_params.push(SqlValue::Text(id.clone()));
    }
    let mut s_stmt = conn.prepare(&format!(
        "SELECT id, name FROM sites WHERE tenant_id = ?1 AND id IN ({site_ph})"
    ))?;
    let mut site_map: HashMap<String, String> = HashMap::new();
    for row in s_stmt.query_map(params_from_iter(s_params.iter()), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (id, name) = row?;
        site_map.insert(id, name);
    }
    drop(s_stmt);

    let order_ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
    let ord_ph: String = (0..order_ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut i_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    for id in &order_ids {
        i_params.push(SqlValue::Text(id.clone()));
    }
    let mut i_stmt = conn.prepare(&format!(
        "SELECT toi.transfer_order_id, toi.quantity, toi.received_quantity
         FROM transfer_order_items toi
         INNER JOIN transfer_orders o ON toi.transfer_order_id = o.id AND o.tenant_id = ?1
         WHERE toi.transfer_order_id IN ({ord_ph})"
    ))?;
    let mut items_by_order: HashMap<String, Vec<(f64, Option<f64>)>> = HashMap::new();
    for row in i_stmt.query_map(params_from_iter(i_params.iter()), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, f64>(1)?,
            r.get::<_, Option<f64>>(2)?,
        ))
    })? {
        let (oid, qty, rqty) = row?;
        items_by_order.entry(oid).or_default().push((qty, rqty));
    }
    drop(i_stmt);

    Ok(rows
        .into_iter()
        .map(|row| {
            let items = items_by_order.get(&row.id);
            let item_count = items.map(Vec::len).unwrap_or(0);
            let mut total_qty = 0.0_f64;
            let mut total_recv = 0.0_f64;
            let mut has_discrepancy = false;
            if let Some(list) = items {
                for &(qty, rqty) in list {
                    total_qty = round_quantity(total_qty + qty, 12);
                    total_recv = round_quantity(total_recv + rqty.unwrap_or(qty), 12);
                    if let Some(rq) = rqty
                        && (rq - qty).abs() > QUANTITY_EPSILON
                    {
                        has_discrepancy = true;
                    }
                }
            }
            let total_received_quantity = if row.status == "in_transit" {
                None
            } else {
                Some(total_recv)
            };
            let from_site_name = site_map.get(&row.from_site_id).cloned().unwrap_or_default();
            let to_site_name = site_map.get(&row.to_site_id).cloned().unwrap_or_default();
            TransferHistoryEntry {
                id: row.id,
                status: row.status,
                from_site_id: row.from_site_id,
                from_site_name,
                to_site_id: row.to_site_id,
                to_site_name,
                notes: row.notes,
                created_by: row.created_by,
                created_at: row.created_at,
                received_at: row.received_at,
                received_by: row.received_by,
                discrepancy_notes: row.discrepancy_notes,
                item_count,
                total_quantity: total_qty,
                total_received_quantity,
                has_discrepancy,
            }
        })
        .collect())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferDetailSerial {
    pub id: String,
    pub serial_number: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferDetailLot {
    pub id: String,
    pub source_lot_id: String,
    pub destination_lot_id: Option<String>,
    pub lot_number: String,
    pub expires_at: Option<String>,
    pub status: String,
    pub quantity: f64,
    pub received_quantity: Option<f64>,
    pub unit_cost: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferDetailLine {
    pub id: String,
    pub product_id: String,
    pub product_name: String,
    pub product_sku: String,
    pub quantity: f64,
    pub received_quantity: Option<f64>,
    pub tracks_lots: bool,
    pub tracks_serials: bool,
    pub serials: Vec<TransferDetailSerial>,
    pub lots: Vec<TransferDetailLot>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferDetail {
    pub id: String,
    pub status: String,
    pub from_site_id: String,
    pub from_site_name: String,
    pub to_site_id: String,
    pub to_site_name: String,
    pub notes: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub received_at: Option<String>,
    pub received_by: Option<String>,
    pub discrepancy_notes: Option<String>,
    pub updated_at: String,
    pub items: Vec<TransferDetailLine>,
    pub has_discrepancy: bool,
}

pub fn get_inventory_transfer_by_id(
    conn: &Connection,
    tenant_id: &str,
    transfer_id: &str,
) -> Result<Option<TransferDetail>, DbError> {
    struct Header {
        id: String,
        status: String,
        from_site_id: String,
        to_site_id: String,
        notes: Option<String>,
        created_by: String,
        created_at: String,
        received_at: Option<String>,
        received_by: Option<String>,
        discrepancy_notes: Option<String>,
        updated_at: String,
    }
    let transfer = conn
        .query_row(
            "SELECT id, status, from_site_id, to_site_id, notes, created_by,
                    created_at, received_at, received_by, discrepancy_notes, updated_at
             FROM transfer_orders WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![transfer_id, tenant_id],
            |r| {
                Ok(Header {
                    id: r.get(0)?,
                    status: r.get(1)?,
                    from_site_id: r.get(2)?,
                    to_site_id: r.get(3)?,
                    notes: r.get(4)?,
                    created_by: r.get(5)?,
                    created_at: r.get(6)?,
                    received_at: r.get(7)?,
                    received_by: r.get(8)?,
                    discrepancy_notes: r.get(9)?,
                    updated_at: r.get(10)?,
                })
            },
        )
        .optional()?;
    let Some(transfer) = transfer else {
        return Ok(None);
    };

    let mut item_stmt = conn.prepare(
        "SELECT toi.id, toi.product_id, toi.quantity, toi.received_quantity,
                p.name, p.sku, p.tracks_lots, p.tracks_serials
         FROM transfer_order_items toi
         INNER JOIN transfer_orders o ON toi.transfer_order_id = o.id AND o.tenant_id = ?1
         INNER JOIN products p ON toi.product_id = p.id AND p.tenant_id = ?1
         WHERE toi.transfer_order_id = ?2",
    )?;
    let mut items: Vec<TransferDetailLine> = item_stmt
        .query_map(params![tenant_id, transfer.id], |r| {
            Ok(TransferDetailLine {
                id: r.get(0)?,
                product_id: r.get(1)?,
                quantity: r.get(2)?,
                received_quantity: r.get(3)?,
                product_name: r.get(4)?,
                product_sku: r.get(5)?,
                tracks_lots: r.get::<_, i64>(6)? != 0,
                tracks_serials: r.get::<_, i64>(7)? != 0,
                serials: Vec::new(),
                lots: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(item_stmt);

    if !items.is_empty() {
        let item_ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
        let ph: String = (0..item_ids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut s_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
        for id in &item_ids {
            s_params.push(SqlValue::Text(id.clone()));
        }

        let mut ser_stmt = conn.prepare(&format!(
            "SELECT transfer_order_item_id, product_serial_id, serial_number
             FROM product_serial_transfers
             WHERE tenant_id = ?1 AND transfer_order_item_id IN ({ph})
             ORDER BY serial_number ASC"
        ))?;
        let mut serials_by_item: HashMap<String, Vec<TransferDetailSerial>> = HashMap::new();
        for row in ser_stmt.query_map(params_from_iter(s_params.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                TransferDetailSerial {
                    id: r.get(1)?,
                    serial_number: r.get(2)?,
                },
            ))
        })? {
            let (iid, ser) = row?;
            serials_by_item.entry(iid).or_default().push(ser);
        }
        drop(ser_stmt);

        let mut lot_stmt = conn.prepare(&format!(
            "SELECT id, transfer_order_item_id, source_lot_id, destination_lot_id,
                    lot_number_snapshot, expires_at_snapshot, source_status_snapshot,
                    quantity, received_quantity, unit_cost
             FROM transfer_order_item_lots
             WHERE tenant_id = ?1 AND transfer_order_item_id IN ({ph})
             ORDER BY lot_number_snapshot ASC"
        ))?;
        let mut lots_by_item: HashMap<String, Vec<TransferDetailLot>> = HashMap::new();
        for row in lot_stmt.query_map(params_from_iter(s_params.iter()), |r| {
            Ok((
                r.get::<_, String>(1)?,
                TransferDetailLot {
                    id: r.get(0)?,
                    source_lot_id: r.get(2)?,
                    destination_lot_id: r.get(3)?,
                    lot_number: r.get(4)?,
                    expires_at: r.get(5)?,
                    status: r.get(6)?,
                    quantity: r.get(7)?,
                    received_quantity: r.get(8)?,
                    unit_cost: r.get(9)?,
                },
            ))
        })? {
            let (iid, lot) = row?;
            lots_by_item.entry(iid).or_default().push(lot);
        }
        drop(lot_stmt);

        for item in &mut items {
            if let Some(s) = serials_by_item.remove(&item.id) {
                item.serials = s;
            }
            if let Some(l) = lots_by_item.remove(&item.id) {
                item.lots = l;
            }
        }
    }

    let has_discrepancy = items.iter().any(|item| {
        item.received_quantity
            .is_some_and(|rq| (rq - item.quantity).abs() > QUANTITY_EPSILON)
    });

    let mut site_stmt =
        conn.prepare("SELECT id, name FROM sites WHERE tenant_id = ?1 AND id IN (?2, ?3)")?;
    let mut site_map: HashMap<String, String> = HashMap::new();
    for row in site_stmt.query_map(
        params![tenant_id, transfer.from_site_id, transfer.to_site_id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )? {
        let (id, name) = row?;
        site_map.insert(id, name);
    }
    drop(site_stmt);

    let from_site_name = site_map
        .get(&transfer.from_site_id)
        .cloned()
        .unwrap_or_default();
    let to_site_name = site_map
        .get(&transfer.to_site_id)
        .cloned()
        .unwrap_or_default();

    Ok(Some(TransferDetail {
        id: transfer.id,
        status: transfer.status,
        from_site_id: transfer.from_site_id,
        from_site_name,
        to_site_id: transfer.to_site_id,
        to_site_name,
        notes: transfer.notes,
        created_by: transfer.created_by,
        created_at: transfer.created_at,
        received_at: transfer.received_at,
        received_by: transfer.received_by,
        discrepancy_notes: transfer.discrepancy_notes,
        updated_at: transfer.updated_at,
        items,
        has_discrepancy,
    }))
}

fn build_transfer_sync_aggregate(
    tx: &Transaction<'_>,
    tenant_id: &str,
    transfer_id: &str,
) -> Result<Value, DbError> {
    let header = tx.query_row(
        "SELECT id, tenant_id, from_site_id, to_site_id, status, notes, created_by,
                received_at, received_by, discrepancy_notes, sync_status, sync_version,
                created_at, updated_at
         FROM transfer_orders WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
        params![tenant_id, transfer_id],
        |r| {
            Ok(json!({
                "aggregateVersion": 1,
                "id": r.get::<_, String>(0)?,
                "tenantId": r.get::<_, String>(1)?,
                "fromSiteId": r.get::<_, String>(2)?,
                "toSiteId": r.get::<_, String>(3)?,
                "status": r.get::<_, String>(4)?,
                "notes": r.get::<_, Option<String>>(5)?,
                "createdBy": r.get::<_, String>(6)?,
                "receivedAt": r.get::<_, Option<String>>(7)?,
                "receivedBy": r.get::<_, Option<String>>(8)?,
                "discrepancyNotes": r.get::<_, Option<String>>(9)?,
                "syncStatus": r.get::<_, Option<String>>(10)?,
                "syncVersion": r.get::<_, Option<i64>>(11)?,
                "createdAt": r.get::<_, String>(12)?,
                "updatedAt": r.get::<_, String>(13)?,
            }))
        },
    )?;

    let mut item_stmt = tx.prepare(
        "SELECT id, transfer_order_id, product_id, quantity, received_quantity,
                destination_resulting_balance_version, shipped_inventory_value_cents,
                shipped_cogs_value_cents, received_inventory_value_cents,
                received_cogs_value_cents, resulting_valuation_version, created_at
         FROM transfer_order_items
         WHERE transfer_order_id = ?1
         ORDER BY created_at ASC, id ASC",
    )?;
    let items: Vec<Value> = item_stmt
        .query_map(params![transfer_id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "transferOrderId": r.get::<_, String>(1)?,
                "productId": r.get::<_, String>(2)?,
                "quantity": r.get::<_, f64>(3)?,
                "receivedQuantity": r.get::<_, Option<f64>>(4)?,
                "destinationResultingBalanceVersion": r.get::<_, Option<i64>>(5)?,
                "shippedInventoryValueCents": r.get::<_, Option<i64>>(6)?,
                "shippedCogsValueCents": r.get::<_, Option<i64>>(7)?,
                "receivedInventoryValueCents": r.get::<_, Option<i64>>(8)?,
                "receivedCogsValueCents": r.get::<_, Option<i64>>(9)?,
                "resultingValuationVersion": r.get::<_, Option<i64>>(10)?,
                "createdAt": r.get::<_, String>(11)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(item_stmt);

    let mut agg = header;
    if let Some(obj) = agg.as_object_mut() {
        obj.insert("items".to_string(), Value::Array(items));
        obj.insert("lots".to_string(), Value::Array(Vec::new()));
        obj.insert("serialTransfers".to_string(), Value::Array(Vec::new()));
    }
    Ok(agg)
}

// ============================================================================
// transfers.create (aggregate fast path: immediate + deferred in_transit)
// ============================================================================

#[derive(Debug, Clone)]
pub struct CreateTransferItemInput {
    pub product_id: String,
    pub quantity: f64,
}

#[derive(Debug, Clone)]
pub struct CreateTransferArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub from_site_id: &'a str,
    pub to_site_id: &'a str,
    pub items: &'a [CreateTransferItemInput],
    pub notes: Option<&'a str>,
    pub defer: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedTransferItem {
    pub id: String,
    pub product_id: String,
    pub product_name: String,
    pub product_sku: String,
    pub quantity: f64,
    pub lots: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedTransfer {
    pub id: String,
    pub status: &'static str,
    pub from_site_id: String,
    pub to_site_id: String,
    pub notes: Option<String>,
    pub created_at: String,
    pub created_by: String,
    pub items: Vec<CreatedTransferItem>,
}

pub fn create_aggregate_transfer_tx(
    conn: &mut Connection,
    args: &CreateTransferArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<CreatedTransfer, TransferError> {
    if args.from_site_id == args.to_site_id {
        return Err(TransferError::BadRequest {
            error_code: Some("TRANSFER_SITES_IDENTICAL"),
            message: "Origin and destination sites must be different".to_string(),
            details: Some(json!({ "fromSiteId": args.from_site_id })),
        });
    }
    if args.items.is_empty() {
        return Err(TransferError::BadRequest {
            error_code: Some("TRANSFER_ITEMS_REQUIRED"),
            message: "A transfer must include at least one product line".to_string(),
            details: None,
        });
    }
    for item in args.items {
        if !item.quantity.is_finite() || item.quantity <= 0.0 {
            return Err(TransferError::BadRequest {
                error_code: Some("TRANSFER_QUANTITY_INVALID"),
                message: "Transfer quantity must be greater than zero".to_string(),
                details: Some(json!({ "productId": item.product_id, "quantity": item.quantity })),
            });
        }
    }
    check_tenant_business_timezone(conn, args.tenant_id)?;

    let now = now_iso_utc();
    let transfer_id = nanoid_21();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let mut site_names: HashMap<String, String> = HashMap::new();
    for sid in [args.from_site_id, args.to_site_id] {
        let row: Option<(String, bool)> = tx
            .query_row(
                "SELECT name, coalesce(is_active, 1) FROM sites WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
                params![args.tenant_id, sid],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
            )
            .optional()?;
        let Some((name, active)) = row else {
            return Err(TransferError::NotFound {
                error_code: Some("TRANSFER_SITE_NOT_FOUND"),
                message: "Transfer site was not found or is inactive".to_string(),
                details: Some(json!({ "siteId": sid })),
            });
        };
        if !active {
            return Err(TransferError::NotFound {
                error_code: Some("TRANSFER_SITE_NOT_FOUND"),
                message: "Transfer site was not found or is inactive".to_string(),
                details: Some(json!({ "siteId": sid })),
            });
        }
        site_names.insert(sid.to_string(), name);
    }
    let from_site_name = site_names[args.from_site_id].clone();
    let to_site_name = site_names[args.to_site_id].clone();

    // Collapse duplicate product lines while preserving insertion order.
    let mut collapsed_order: Vec<String> = Vec::new();
    let mut collapsed_qty: HashMap<String, f64> = HashMap::new();
    for item in args.items {
        if let Some(existing) = collapsed_qty.get_mut(&item.product_id) {
            *existing = require_finite_qty(
                round_quantity(*existing + item.quantity, 12),
                Some(json!({ "productId": item.product_id })),
                true,
            )?;
        } else {
            collapsed_order.push(item.product_id.clone());
            collapsed_qty.insert(
                item.product_id.clone(),
                require_finite_qty(
                    round_quantity(item.quantity, 12),
                    Some(json!({ "productId": item.product_id })),
                    true,
                )?,
            );
        }
    }

    struct ProdInfo {
        name: String,
        sku: String,
        tracks_stock: bool,
        tracks_lots: bool,
        tracks_serials: bool,
        catalog_type: String,
    }
    let mut prod_map: HashMap<String, ProdInfo> = HashMap::new();
    for pid in &collapsed_order {
        let row: Option<ProdInfo> = tx
            .query_row(
                "SELECT name, sku, tracks_stock, tracks_lots, tracks_serials, catalog_type
                 FROM products WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1",
                params![args.tenant_id, pid],
                |r| {
                    Ok(ProdInfo {
                        name: r.get(0)?,
                        sku: r.get(1)?,
                        tracks_stock: r.get::<_, i64>(2)? != 0,
                        tracks_lots: r.get::<_, i64>(3)? != 0,
                        tracks_serials: r.get::<_, i64>(4)? != 0,
                        catalog_type: r.get(5)?,
                    })
                },
            )
            .optional()?;
        let Some(info) = row else {
            return Err(TransferError::NotFound {
                error_code: Some("TRANSFER_PRODUCT_NOT_FOUND"),
                message: "Transfer product was not found or is inactive".to_string(),
                details: Some(json!({ "productId": pid })),
            });
        };
        prod_map.insert(pid.clone(), info);
    }

    let created_status = if args.defer {
        "in_transit"
    } else {
        "completed"
    };
    tx.execute(
        "INSERT INTO transfer_orders (
            id, tenant_id, from_site_id, to_site_id, status, notes,
            created_by, sync_status, sync_version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', 0, ?8, ?8)",
        params![
            transfer_id,
            args.tenant_id,
            args.from_site_id,
            args.to_site_id,
            created_status,
            args.notes,
            args.user_id,
            now,
        ],
    )?;

    let mut persisted_items = Vec::with_capacity(collapsed_order.len());
    let mut movement_ids = Vec::new();
    let mut total_quantity = 0.0_f64;

    for pid in &collapsed_order {
        let quantity = collapsed_qty[pid];
        let prod = &prod_map[pid];
        assert_aggregate_stock_mutation_allowed(
            &prod.catalog_type,
            prod.tracks_stock,
            prod.tracks_lots,
            prod.tracks_serials,
            -quantity,
        )?;

        seed_missing_balance_row_in_tx(&tx, args.tenant_id, args.from_site_id, pid, &now)?;
        seed_missing_balance_row_in_tx(&tx, args.tenant_id, args.to_site_id, pid, &now)?;

        let from_on_hand_opt: Option<f64> = tx
            .query_row(
                "SELECT on_hand FROM inventory_balances
                 WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                params![args.tenant_id, args.from_site_id, pid],
                |r| r.get(0),
            )
            .optional()?;
        let from_on_hand = match from_on_hand_opt {
            Some(v) => require_finite_qty(
                v,
                Some(json!({ "productId": pid, "siteId": args.from_site_id })),
                false,
            )?,
            None => 0.0,
        };
        if from_on_hand_opt.is_none() || from_on_hand + QUANTITY_EPSILON < quantity {
            return Err(TransferError::BadRequest {
                error_code: Some("TRANSFER_INSUFFICIENT_STOCK"),
                message: "Insufficient stock at origin site for transfer".to_string(),
                details: Some(json!({
                    "productId": pid,
                    "siteId": args.from_site_id,
                    "available": from_on_hand,
                    "requested": quantity,
                })),
            });
        }

        let valuation_before = read_product_valuation(&tx, args.tenant_id, pid)?;
        let debit = match valuation_before.as_ref() {
            Some(v) => Some(plan_product_value_delta(v, -quantity)?),
            None => None,
        };
        let shipped_value = debit.map(|d| ValueDeltaCents {
            inventory_cents: -d.inventory_cents,
            cogs_cents: -d.cogs_cents,
        });

        let next_from_on_hand = require_finite_qty(
            round_quantity(settle_debited_balance(from_on_hand, quantity), 12),
            Some(json!({ "productId": pid, "siteId": args.from_site_id })),
            false,
        )?;
        tx.execute(
            "UPDATE inventory_balances
             SET on_hand = ?1, sync_status = 'pending', version = version + 1, updated_at = ?2
             WHERE tenant_id = ?3 AND site_id = ?4 AND product_id = ?5",
            params![
                next_from_on_hand,
                now,
                args.tenant_id,
                args.from_site_id,
                pid
            ],
        )?;

        let mut existing_to_on_hand = 0.0_f64;
        let mut next_to_on_hand = 0.0_f64;
        let mut dest_resulting_version: Option<i64> = None;
        if !args.defer {
            let to_row: Option<(f64, i64)> = tx
                .query_row(
                    "SELECT on_hand, version FROM inventory_balances
                     WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                    params![args.tenant_id, args.to_site_id, pid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            existing_to_on_hand = require_finite_qty(
                to_row.map(|(oh, _)| oh).unwrap_or(0.0),
                Some(json!({ "productId": pid, "siteId": args.to_site_id })),
                false,
            )?;
            dest_resulting_version = Some(to_row.map(|(_, v)| v).unwrap_or(0) + 1);
            next_to_on_hand = require_finite_qty(
                round_quantity(existing_to_on_hand + quantity, 12),
                Some(json!({ "productId": pid, "siteId": args.to_site_id })),
                false,
            )?;
            tx.execute(
                "UPDATE inventory_balances
                 SET on_hand = ?1, sync_status = 'pending', version = version + 1, updated_at = ?2
                 WHERE tenant_id = ?3 AND site_id = ?4 AND product_id = ?5",
                params![next_to_on_hand, now, args.tenant_id, args.to_site_id, pid],
            )?;
        }

        let resulting_val_version: Option<i64> = if let Some(ref val_before) = valuation_before {
            let (q_delta, v_delta) = if args.defer {
                (
                    -quantity,
                    debit.expect("debit computed when valuation exists"),
                )
            } else {
                (
                    0.0,
                    ValueDeltaCents {
                        inventory_cents: 0,
                        cogs_cents: 0,
                    },
                )
            };
            apply_product_value_delta(&tx, val_before, q_delta, v_delta)?;
            if !args.defer {
                Some(val_before.version + 1)
            } else {
                None
            }
        } else {
            None
        };

        let (ship_inv_c, ship_cogs_c) = signed_movement_cents(shipped_value, 1)?;
        let (recv_inv_c, recv_cogs_c) = if !args.defer {
            (ship_inv_c, ship_cogs_c)
        } else {
            (None, None)
        };

        let item_id = nanoid_21();
        tx.execute(
            "INSERT INTO transfer_order_items (
                id, transfer_order_id, product_id, quantity,
                destination_resulting_balance_version,
                shipped_inventory_value_cents, shipped_cogs_value_cents,
                received_inventory_value_cents, received_cogs_value_cents,
                resulting_valuation_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                item_id,
                transfer_id,
                pid,
                quantity,
                dest_resulting_version,
                ship_inv_c,
                ship_cogs_c,
                recv_inv_c,
                recv_cogs_c,
                resulting_val_version,
                now,
            ],
        )?;

        let (orig_mov_inv, orig_mov_cogs) = signed_movement_cents(shipped_value, -1)?;
        let origin_movement_id = nanoid_21();
        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type, quantity,
                inventory_value_delta_cents, cogs_value_delta_cents,
                previous_stock, new_stock, reference, notes,
                created_by, sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'transfer', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13)",
            params![
                origin_movement_id,
                args.tenant_id,
                pid,
                args.from_site_id,
                -quantity,
                orig_mov_inv,
                orig_mov_cogs,
                from_on_hand,
                next_from_on_hand,
                transfer_id,
                to_site_name,
                args.user_id,
                now,
            ],
        )?;
        movement_ids.push(origin_movement_id);

        if !args.defer {
            let dest_movement_id = nanoid_21();
            tx.execute(
                "INSERT INTO inventory_movements (
                    id, tenant_id, product_id, site_id, type, quantity,
                    inventory_value_delta_cents, cogs_value_delta_cents,
                    previous_stock, new_stock, reference, notes,
                    created_by, sync_status, sync_version, created_at
                 ) VALUES (?1, ?2, ?3, ?4, 'transfer', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13)",
                params![
                    dest_movement_id,
                    args.tenant_id,
                    pid,
                    args.to_site_id,
                    quantity,
                    ship_inv_c,
                    ship_cogs_c,
                    existing_to_on_hand,
                    next_to_on_hand,
                    transfer_id,
                    from_site_name,
                    args.user_id,
                    now,
                ],
            )?;
            movement_ids.push(dest_movement_id);
        }

        total_quantity =
            require_finite_qty(round_quantity(total_quantity + quantity, 6), None, true)?;
        persisted_items.push(CreatedTransferItem {
            id: item_id,
            product_id: pid.clone(),
            product_name: prod.name.clone(),
            product_sku: prod.sku.clone(),
            quantity,
            lots: Vec::new(),
        });
    }

    let after_val = json!({
        "status": created_status,
        "lineCount": persisted_items.len(),
        "totalQuantity": total_quantity,
    });
    let meta_val = json!({
        "fromSiteId": args.from_site_id,
        "fromSiteName": from_site_name,
        "toSiteId": args.to_site_id,
        "toSiteName": to_site_name,
        "mode": if args.defer { "deferred" } else { "immediate" },
        "notes": args.notes,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "transfer.create",
            resource_type: "transfer_order",
            resource_id: &transfer_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    let sync_agg = build_transfer_sync_aggregate(&tx, args.tenant_id, &transfer_id)?;
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "transfer_orders",
            entity_id: &transfer_id,
            operation: "create",
            data: &sync_agg,
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;
    for mid in &movement_ids {
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "inventory_movements",
                entity_id: mid,
                operation: "create",
                data: &json!({ "id": mid, "transferId": transfer_id }),
                device_id: Some(args.device_id),
                idempotency_key: Some(args.idempotency_key),
                operation_id: Some(args.operation_id),
            },
        )?;
    }

    let result = CreatedTransfer {
        id: transfer_id,
        status: created_status,
        from_site_id: args.from_site_id.to_string(),
        to_site_id: args.to_site_id.to_string(),
        notes: args.notes.map(ToString::to_string),
        created_at: now,
        created_by: args.user_id.to_string(),
        items: persisted_items,
    };
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "transfers.create",
    };
    complete_idempotency_key(
        &tx,
        &lookup,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

// ============================================================================
// transfers.receive (aggregate fast path: exact & discrepancy shortage receipt)
// ============================================================================

#[derive(Debug, Clone)]
pub struct ReceiveTransferLineInput {
    pub item_id: String,
    pub received_quantity: f64,
}

#[derive(Debug, Clone)]
pub struct ReceiveTransferArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub transfer_id: &'a str,
    pub lines: Option<&'a [ReceiveTransferLineInput]>,
    pub discrepancy_notes: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferItemQty {
    pub product_id: String,
    pub quantity: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceivedTransfer {
    pub id: String,
    pub status: &'static str,
    pub from_site_id: String,
    pub to_site_id: String,
    pub received_at: String,
    pub received_by: String,
    pub received_items: Vec<TransferItemQty>,
    pub has_discrepancy: bool,
    pub discrepancy_notes: Option<String>,
}

pub fn receive_aggregate_transfer_tx(
    conn: &mut Connection,
    args: &ReceiveTransferArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<ReceivedTransfer, TransferError> {
    check_tenant_business_timezone(conn, args.tenant_id)?;
    let now = now_iso_utc();
    let normalized_discrepancy_notes: Option<String> = args
        .discrepancy_notes
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !is_transfer_aggregate_only(&tx, args.tenant_id, args.transfer_id)? {
        return Err(TransferError::Conflict {
            error_code: Some("TRANSFER_PROVENANCE_CHANGED"),
            message: "Transfer lot/serial provenance changed concurrently; retry".to_string(),
            details: None,
        });
    }
    let transfer: Option<(String, String, String, Option<i64>)> = tx
        .query_row(
            "SELECT status, from_site_id, to_site_id, sync_version
             FROM transfer_orders WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.transfer_id, args.tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((status, from_site_id, to_site_id, sync_version)) = transfer else {
        return Err(TransferError::NotFound {
            error_code: Some("TRANSFER_NOT_FOUND"),
            message: "Transfer not found".to_string(),
            details: Some(json!({ "transferId": args.transfer_id })),
        });
    };
    if status != "in_transit" {
        return Err(TransferError::BadRequest {
            error_code: Some("TRANSFER_NOT_IN_TRANSIT"),
            message: "Only transfers currently in transit can be received".to_string(),
            details: Some(json!({ "transferId": args.transfer_id, "status": status })),
        });
    }

    struct LineRow {
        id: String,
        product_id: String,
        quantity: f64,
        shipped_inv_cents: Option<i64>,
        shipped_cogs_cents: Option<i64>,
        tracks_stock: bool,
        tracks_lots: bool,
        tracks_serials: bool,
        catalog_type: String,
    }
    let mut stmt = tx.prepare(
        "SELECT toi.id, toi.product_id, toi.quantity,
                toi.shipped_inventory_value_cents, toi.shipped_cogs_value_cents,
                p.tracks_stock, p.tracks_lots, p.tracks_serials, p.catalog_type
         FROM transfer_order_items toi
         INNER JOIN products p ON toi.product_id = p.id AND p.tenant_id = ?1
         WHERE toi.transfer_order_id = ?2",
    )?;
    let items: Vec<LineRow> = stmt
        .query_map(params![args.tenant_id, args.transfer_id], |r| {
            Ok(LineRow {
                id: r.get(0)?,
                product_id: r.get(1)?,
                quantity: r.get(2)?,
                shipped_inv_cents: r.get(3)?,
                shipped_cogs_cents: r.get(4)?,
                tracks_stock: r.get::<_, i64>(5)? != 0,
                tracks_lots: r.get::<_, i64>(6)? != 0,
                tracks_serials: r.get::<_, i64>(7)? != 0,
                catalog_type: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let shipped_by_id: HashMap<&str, f64> =
        items.iter().map(|i| (i.id.as_str(), i.quantity)).collect();
    let mut received_by_id: HashMap<String, f64> = HashMap::new();
    if let Some(lines) = args.lines
        && !lines.is_empty()
    {
        for line in lines {
            let Some(&shipped) = shipped_by_id.get(line.item_id.as_str()) else {
                return Err(TransferError::BadRequest {
                    error_code: Some("TRANSFER_RECEIVE_LINE_MISMATCH"),
                    message:
                        "Receive payload references a line that does not belong to this transfer"
                            .to_string(),
                    details: Some(json!({ "itemId": line.item_id })),
                });
            };
            if received_by_id.contains_key(&line.item_id) {
                return Err(TransferError::BadRequest {
                    error_code: Some("TRANSFER_RECEIVE_LINE_MISMATCH"),
                    message: "Receive payload contains duplicate line entries".to_string(),
                    details: Some(json!({ "itemId": line.item_id })),
                });
            }
            let rqty = require_finite_qty(
                line.received_quantity,
                Some(json!({ "itemId": line.item_id, "received": line.received_quantity })),
                true,
            )?;
            if rqty < 0.0 {
                return Err(TransferError::BadRequest {
                    error_code: Some("INVENTORY_QUANTITY_OUT_OF_RANGE"),
                    message: "Received quantity must be non-negative".to_string(),
                    details: Some(json!({ "itemId": line.item_id, "received": rqty })),
                });
            }
            if rqty - shipped > QUANTITY_EPSILON {
                return Err(TransferError::BadRequest {
                    error_code: Some("TRANSFER_RECEIVED_EXCEEDS_SHIPPED"),
                    message: "Received quantity cannot exceed the shipped quantity".to_string(),
                    details: Some(json!({
                        "itemId": line.item_id,
                        "shipped": shipped,
                        "received": rqty,
                    })),
                });
            }
            let snapped = if rqty <= QUANTITY_EPSILON {
                0.0
            } else if (rqty - shipped).abs() <= QUANTITY_EPSILON {
                shipped
            } else {
                round_quantity(rqty, 12)
            };
            received_by_id.insert(line.item_id.clone(), snapped);
        }
    }
    for item in &items {
        received_by_id
            .entry(item.id.clone())
            .or_insert(item.quantity);
    }

    let mut site_stmt =
        tx.prepare("SELECT id, name FROM sites WHERE tenant_id = ?1 AND id IN (?2, ?3)")?;
    let mut site_names: HashMap<String, String> = HashMap::new();
    for row in site_stmt.query_map(params![args.tenant_id, from_site_id, to_site_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (id, name) = row?;
        site_names.insert(id, name);
    }
    drop(site_stmt);

    let mut received_items = Vec::with_capacity(items.len());
    let mut movement_ids = Vec::new();
    let mut has_discrepancy = false;
    let mut total_shipped = 0.0_f64;
    let mut total_received = 0.0_f64;

    for item in &items {
        let received_qty = received_by_id
            .get(&item.id)
            .copied()
            .unwrap_or(item.quantity);
        let shipped_val =
            decode_transfer_value_cents(item.shipped_inv_cents, item.shipped_cogs_cents)?;
        let mut received_val =
            received_transfer_value_cents(shipped_val, item.quantity, received_qty)?;
        total_shipped = require_finite_qty(
            round_quantity(total_shipped + item.quantity, 12),
            Some(json!({ "transferId": args.transfer_id, "itemId": item.id })),
            false,
        )?;
        assert_aggregate_stock_mutation_allowed(
            &item.catalog_type,
            item.tracks_stock,
            item.tracks_lots,
            item.tracks_serials,
            received_qty,
        )?;
        total_received = require_finite_qty(
            round_quantity(total_received + received_qty, 12),
            Some(json!({ "transferId": args.transfer_id, "itemId": item.id })),
            false,
        )?;
        if (received_qty - item.quantity).abs() > QUANTITY_EPSILON {
            has_discrepancy = true;
        }

        seed_missing_balance_row_in_tx(&tx, args.tenant_id, &to_site_id, &item.product_id, &now)?;

        let mut dest_resulting_version: Option<i64> = None;
        let mut resulting_val_version: Option<i64> = None;

        if received_qty > 0.0 {
            let dest_row: Option<(f64, i64)> = tx
                .query_row(
                    "SELECT on_hand, version FROM inventory_balances
                     WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                    params![args.tenant_id, to_site_id, item.product_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let prev_dest = require_finite_qty(
                dest_row.map(|(oh, _)| oh).unwrap_or(0.0),
                Some(json!({ "productId": item.product_id, "siteId": to_site_id })),
                false,
            )?;
            dest_resulting_version = Some(dest_row.map(|(_, v)| v).unwrap_or(0) + 1);
            let next_dest = require_finite_qty(
                round_quantity(prev_dest + received_qty, 12),
                Some(json!({ "productId": item.product_id, "siteId": to_site_id })),
                false,
            )?;

            let val_before = read_product_valuation(&tx, args.tenant_id, &item.product_id)?;
            if received_val.is_none()
                && let Some(ref vb) = val_before
            {
                received_val = Some(plan_product_value_delta(vb, received_qty)?);
            }

            tx.execute(
                "UPDATE inventory_balances
                 SET on_hand = ?1, sync_status = 'pending', version = version + 1, updated_at = ?2
                 WHERE tenant_id = ?3 AND site_id = ?4 AND product_id = ?5",
                params![next_dest, now, args.tenant_id, to_site_id, item.product_id],
            )?;

            let (mov_inv, mov_cogs) = signed_movement_cents(received_val, 1)?;
            let movement_id = nanoid_21();
            tx.execute(
                "INSERT INTO inventory_movements (
                    id, tenant_id, product_id, site_id, type, quantity,
                    inventory_value_delta_cents, cogs_value_delta_cents,
                    previous_stock, new_stock, reference, notes,
                    created_by, sync_status, sync_version, created_at
                 ) VALUES (?1, ?2, ?3, ?4, 'transfer', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13)",
                params![
                    movement_id,
                    args.tenant_id,
                    item.product_id,
                    to_site_id,
                    received_qty,
                    mov_inv,
                    mov_cogs,
                    prev_dest,
                    next_dest,
                    args.transfer_id,
                    from_site_id,
                    args.user_id,
                    now,
                ],
            )?;
            movement_ids.push(movement_id);

            if let Some(ref vb) = val_before {
                let rv = received_val.expect("received_val set when valuation exists");
                apply_product_value_delta(&tx, vb, received_qty, rv)?;
                resulting_val_version = Some(vb.version + 1);
            }
        }

        let (recv_inv_c, recv_cogs_c) = signed_movement_cents(received_val, 1)?;
        tx.execute(
            "UPDATE transfer_order_items
             SET received_quantity = ?1,
                 destination_resulting_balance_version = ?2,
                 received_inventory_value_cents = ?3,
                 received_cogs_value_cents = ?4,
                 resulting_valuation_version = ?5
             WHERE id = ?6 AND transfer_order_id = ?7",
            params![
                received_qty,
                dest_resulting_version,
                recv_inv_c,
                recv_cogs_c,
                resulting_val_version,
                item.id,
                args.transfer_id,
            ],
        )?;

        received_items.push(TransferItemQty {
            product_id: item.product_id.clone(),
            quantity: received_qty,
        });
    }

    let persisted_discrepancy_notes = if has_discrepancy {
        normalized_discrepancy_notes
    } else {
        None
    };

    let changed = tx.execute(
        "UPDATE transfer_orders
         SET status = 'completed',
             received_at = ?1,
             received_by = ?2,
             discrepancy_notes = ?3,
             sync_status = 'pending',
             sync_version = ?4,
             updated_at = ?1
         WHERE id = ?5 AND tenant_id = ?6 AND status = 'in_transit'",
        params![
            now,
            args.user_id,
            persisted_discrepancy_notes,
            sync_version.unwrap_or(0) + 1,
            args.transfer_id,
            args.tenant_id,
        ],
    )?;
    if changed != 1 {
        return Err(TransferError::Conflict {
            error_code: Some("TRANSFER_NOT_IN_TRANSIT"),
            message: "Transfer state changed while its receipt was being recorded".to_string(),
            details: None,
        });
    }

    let from_site_name = site_names
        .get(&from_site_id)
        .cloned()
        .unwrap_or_else(|| from_site_id.clone());
    let to_site_name = site_names
        .get(&to_site_id)
        .cloned()
        .unwrap_or_else(|| to_site_id.clone());
    let audited_shipped = round_quantity(total_shipped, 6);
    let audited_received = round_quantity(total_received, 6);
    let shortage_qty = round_quantity(audited_shipped - audited_received, 6);

    let before_val = json!({
        "status": "in_transit",
        "totalQuantityShipped": audited_shipped,
    });
    let after_val = json!({
        "status": "completed",
        "totalQuantityReceived": audited_received,
        "hasDiscrepancy": has_discrepancy,
    });
    let meta_val = json!({
        "fromSiteId": from_site_id,
        "fromSiteName": from_site_name,
        "toSiteId": to_site_id,
        "toSiteName": to_site_name,
        "shortageQuantity": shortage_qty,
        "discrepancyNotes": persisted_discrepancy_notes,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "transfer.receive",
            resource_type: "transfer_order",
            resource_id: args.transfer_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    let sync_agg = build_transfer_sync_aggregate(&tx, args.tenant_id, args.transfer_id)?;
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "transfer_orders",
            entity_id: args.transfer_id,
            operation: "update",
            data: &sync_agg,
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;
    for mid in &movement_ids {
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "inventory_movements",
                entity_id: mid,
                operation: "create",
                data: &json!({ "id": mid, "transferId": args.transfer_id }),
                device_id: Some(args.device_id),
                idempotency_key: Some(args.idempotency_key),
                operation_id: Some(args.operation_id),
            },
        )?;
    }

    let result = ReceivedTransfer {
        id: args.transfer_id.to_string(),
        status: "completed",
        from_site_id,
        to_site_id,
        received_at: now,
        received_by: args.user_id.to_string(),
        received_items,
        has_discrepancy,
        discrepancy_notes: persisted_discrepancy_notes,
    };
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "transfers.receive",
    };
    complete_idempotency_key(
        &tx,
        &lookup,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

// ============================================================================
// transfers.void (aggregate fast path: reverses in_transit or completed)
// ============================================================================

#[derive(Debug, Clone)]
pub struct VoidTransferArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub transfer_id: &'a str,
    pub reason: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoidedTransfer {
    pub id: String,
    pub status: &'static str,
    pub from_site_id: String,
    pub to_site_id: String,
    pub voided_at: String,
    pub voided_by: String,
    pub reversed_items: Vec<TransferItemQty>,
}

pub fn merge_voided_transfer_notes(
    existing_notes: Option<&str>,
    reason: Option<&str>,
) -> Option<String> {
    let trimmed = reason.map(str::trim).filter(|s| !s.is_empty());
    match (existing_notes, trimmed) {
        (Some(n), Some(r)) if !n.is_empty() => Some(format!("{n}\n[VOID] {r}")),
        (_, Some(r)) => Some(format!("[VOID] {r}")),
        (other, None) => other.map(ToString::to_string),
    }
}

pub fn void_aggregate_transfer_tx(
    conn: &mut Connection,
    args: &VoidTransferArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<VoidedTransfer, TransferError> {
    check_tenant_business_timezone(conn, args.tenant_id)?;
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !is_transfer_aggregate_only(&tx, args.tenant_id, args.transfer_id)? {
        return Err(TransferError::Conflict {
            error_code: Some("TRANSFER_PROVENANCE_CHANGED"),
            message: "Transfer lot/serial provenance changed concurrently; retry".to_string(),
            details: None,
        });
    }

    struct Head {
        status: String,
        from_site_id: String,
        to_site_id: String,
        notes: Option<String>,
        sync_version: Option<i64>,
    }
    let transfer = tx
        .query_row(
            "SELECT status, from_site_id, to_site_id, notes, sync_version
             FROM transfer_orders WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.transfer_id, args.tenant_id],
            |r| {
                Ok(Head {
                    status: r.get(0)?,
                    from_site_id: r.get(1)?,
                    to_site_id: r.get(2)?,
                    notes: r.get(3)?,
                    sync_version: r.get(4)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| TransferError::NotFound {
            error_code: Some("TRANSFER_NOT_FOUND"),
            message: "Transfer not found".to_string(),
            details: Some(json!({ "transferId": args.transfer_id })),
        })?;

    if transfer.status == "void" {
        return Err(TransferError::BadRequest {
            error_code: Some("TRANSFER_ALREADY_VOID"),
            message: "Transfer is already void".to_string(),
            details: Some(json!({ "transferId": args.transfer_id })),
        });
    }

    struct VoidLine {
        id: String,
        product_id: String,
        quantity: f64,
        destination_debit: f64,
        shipped_inv_cents: Option<i64>,
        shipped_cogs_cents: Option<i64>,
        received_inv_cents: Option<i64>,
        received_cogs_cents: Option<i64>,
        resulting_val_version: Option<i64>,
        tracks_stock: bool,
        tracks_lots: bool,
        tracks_serials: bool,
        catalog_type: String,
    }
    let mut stmt = tx.prepare(
        "SELECT toi.id, toi.product_id, toi.quantity, toi.received_quantity,
                toi.shipped_inventory_value_cents, toi.shipped_cogs_value_cents,
                toi.received_inventory_value_cents, toi.received_cogs_value_cents,
                toi.resulting_valuation_version,
                p.tracks_stock, p.tracks_lots, p.tracks_serials, p.catalog_type
         FROM transfer_order_items toi
         INNER JOIN products p ON toi.product_id = p.id AND p.tenant_id = ?1
         WHERE toi.transfer_order_id = ?2",
    )?;
    let raw_lines: Vec<VoidLine> = stmt
        .query_map(params![args.tenant_id, args.transfer_id], |r| {
            let qty: f64 = r.get(2)?;
            let rqty: Option<f64> = r.get(3)?;
            Ok(VoidLine {
                id: r.get(0)?,
                product_id: r.get(1)?,
                quantity: qty,
                destination_debit: rqty.unwrap_or(qty),
                shipped_inv_cents: r.get(4)?,
                shipped_cogs_cents: r.get(5)?,
                received_inv_cents: r.get(6)?,
                received_cogs_cents: r.get(7)?,
                resulting_val_version: r.get(8)?,
                tracks_stock: r.get::<_, i64>(9)? != 0,
                tracks_lots: r.get::<_, i64>(10)? != 0,
                tracks_serials: r.get::<_, i64>(11)? != 0,
                catalog_type: r.get(12)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    for item in &raw_lines {
        require_finite_qty(
            item.quantity,
            Some(json!({ "transferId": args.transfer_id, "itemId": item.id })),
            false,
        )?;
        require_finite_qty(
            item.destination_debit,
            Some(json!({ "transferId": args.transfer_id, "itemId": item.id })),
            false,
        )?;
    }

    let was_in_transit = transfer.status == "in_transit";
    let mut validated_dest_on_hand: HashMap<String, f64> = HashMap::new();
    if !was_in_transit {
        for item in &raw_lines {
            if item.destination_debit <= 0.0 {
                validated_dest_on_hand.insert(item.product_id.clone(), 0.0);
                continue;
            }
            let dest_oh_opt: Option<f64> = tx
                .query_row(
                    "SELECT on_hand FROM inventory_balances
                     WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                    params![args.tenant_id, transfer.to_site_id, item.product_id],
                    |r| r.get(0),
                )
                .optional()?;
            let available = require_finite_qty(
                dest_oh_opt.unwrap_or(0.0),
                Some(json!({ "productId": item.product_id, "siteId": transfer.to_site_id })),
                false,
            )?;
            if dest_oh_opt.is_none() || available + QUANTITY_EPSILON < item.destination_debit {
                return Err(TransferError::BadRequest {
                    error_code: Some("TRANSFER_VOID_INSUFFICIENT_STOCK"),
                    message: "Destination site does not have enough stock to reverse the transfer"
                        .to_string(),
                    details: Some(json!({
                        "transferId": args.transfer_id,
                        "productId": item.product_id,
                        "destinationSiteId": transfer.to_site_id,
                        "available": available,
                        "required": item.destination_debit,
                    })),
                });
            }
            validated_dest_on_hand.insert(item.product_id.clone(), available);
        }
    }

    let mut reversed_items = Vec::with_capacity(raw_lines.len());
    let mut movement_ids = Vec::new();
    let mov_notes = transfer.notes.as_deref().unwrap_or(args.transfer_id);

    for item in &raw_lines {
        let origin_credit = if was_in_transit {
            item.quantity
        } else {
            item.destination_debit
        };
        let orig_oh_opt: Option<f64> = tx
            .query_row(
                "SELECT on_hand FROM inventory_balances
                 WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                params![args.tenant_id, transfer.from_site_id, item.product_id],
                |r| r.get(0),
            )
            .optional()?;
        let prev_origin = require_finite_qty(
            orig_oh_opt.unwrap_or(0.0),
            Some(json!({ "productId": item.product_id, "siteId": transfer.from_site_id })),
            false,
        )?;
        let next_origin = require_finite_qty(
            round_quantity(prev_origin + origin_credit, 12),
            Some(json!({ "productId": item.product_id, "siteId": transfer.from_site_id })),
            false,
        )?;

        let val_before = read_product_valuation(&tx, args.tenant_id, &item.product_id)?;
        if !was_in_transit
            && (item.shipped_inv_cents.is_some() || item.shipped_cogs_cents.is_some())
            && (item.received_inv_cents.is_none() || item.received_cogs_cents.is_none())
        {
            return Err(TransferError::Conflict {
                error_code: Some("INVENTORY_VALUE_INVALID"),
                message: "Exact transfer receipt value is missing".to_string(),
                details: None,
            });
        }
        let mut returning_val = if was_in_transit {
            decode_transfer_value_cents(item.shipped_inv_cents, item.shipped_cogs_cents)?
        } else {
            decode_transfer_value_cents(item.received_inv_cents, item.received_cogs_cents)?
        };
        if !was_in_transit
            && origin_credit > 0.0
            && let Some(ref vb) = val_before
            && let Some(expected_ver) = item.resulting_val_version
            && vb.version != expected_ver
        {
            return Err(TransferError::Conflict {
                error_code: Some("INVENTORY_VALUE_CHANGED"),
                message: "Product valuation changed after the transfer receipt".to_string(),
                details: None,
            });
        }
        if returning_val.is_none()
            && let Some(ref vb) = val_before
        {
            returning_val = Some(plan_product_value_delta(vb, origin_credit)?);
        }

        if origin_credit > 0.0 {
            assert_aggregate_stock_mutation_allowed(
                &item.catalog_type,
                item.tracks_stock,
                item.tracks_lots,
                item.tracks_serials,
                origin_credit,
            )?;
        }

        if !was_in_transit && item.destination_debit > 0.0 {
            let dest_oh = validated_dest_on_hand[&item.product_id];
            let next_dest = require_finite_qty(
                round_quantity(settle_debited_balance(dest_oh, item.destination_debit), 12),
                Some(json!({ "productId": item.product_id, "siteId": transfer.to_site_id })),
                false,
            )?;
            tx.execute(
                "UPDATE inventory_balances
                 SET on_hand = ?1, sync_status = 'pending', version = version + 1, updated_at = ?2
                 WHERE tenant_id = ?3 AND site_id = ?4 AND product_id = ?5",
                params![
                    next_dest,
                    now,
                    args.tenant_id,
                    transfer.to_site_id,
                    item.product_id
                ],
            )?;
            let (dest_inv, dest_cogs) = signed_movement_cents(returning_val, -1)?;
            let dest_mov_id = nanoid_21();
            tx.execute(
                "INSERT INTO inventory_movements (
                    id, tenant_id, product_id, site_id, type, quantity,
                    inventory_value_delta_cents, cogs_value_delta_cents,
                    previous_stock, new_stock, reference, notes,
                    created_by, sync_status, sync_version, created_at
                 ) VALUES (?1, ?2, ?3, ?4, 'transfer', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13)",
                params![
                    dest_mov_id,
                    args.tenant_id,
                    item.product_id,
                    transfer.to_site_id,
                    -item.destination_debit,
                    dest_inv,
                    dest_cogs,
                    dest_oh,
                    next_dest,
                    args.transfer_id,
                    mov_notes,
                    args.user_id,
                    now,
                ],
            )?;
            movement_ids.push(dest_mov_id);
        }

        if origin_credit > 0.0 {
            seed_missing_balance_row_in_tx(
                &tx,
                args.tenant_id,
                &transfer.from_site_id,
                &item.product_id,
                &now,
            )?;
            tx.execute(
                "UPDATE inventory_balances
                 SET on_hand = ?1, sync_status = 'pending', version = version + 1, updated_at = ?2
                 WHERE tenant_id = ?3 AND site_id = ?4 AND product_id = ?5",
                params![
                    next_origin,
                    now,
                    args.tenant_id,
                    transfer.from_site_id,
                    item.product_id
                ],
            )?;
            let (orig_inv, orig_cogs) = signed_movement_cents(returning_val, 1)?;
            let orig_mov_id = nanoid_21();
            tx.execute(
                "INSERT INTO inventory_movements (
                    id, tenant_id, product_id, site_id, type, quantity,
                    inventory_value_delta_cents, cogs_value_delta_cents,
                    previous_stock, new_stock, reference, notes,
                    created_by, sync_status, sync_version, created_at
                 ) VALUES (?1, ?2, ?3, ?4, 'transfer', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13)",
                params![
                    orig_mov_id,
                    args.tenant_id,
                    item.product_id,
                    transfer.from_site_id,
                    origin_credit,
                    orig_inv,
                    orig_cogs,
                    prev_origin,
                    next_origin,
                    args.transfer_id,
                    mov_notes,
                    args.user_id,
                    now,
                ],
            )?;
            movement_ids.push(orig_mov_id);

            if let Some(ref vb) = val_before {
                let (q_delta, v_delta) = if was_in_transit {
                    (origin_credit, returning_val.expect("returning_val set"))
                } else {
                    (
                        0.0,
                        ValueDeltaCents {
                            inventory_cents: 0,
                            cogs_cents: 0,
                        },
                    )
                };
                apply_product_value_delta(&tx, vb, q_delta, v_delta)?;
            }
        }

        reversed_items.push(TransferItemQty {
            product_id: item.product_id.clone(),
            quantity: origin_credit,
        });
    }

    let void_reason = args.reason.map(str::trim).filter(|s| !s.is_empty());
    let merged_notes = merge_voided_transfer_notes(transfer.notes.as_deref(), args.reason);

    let changed = tx.execute(
        "UPDATE transfer_orders
         SET status = 'void', notes = ?1, sync_status = 'pending', sync_version = ?2, updated_at = ?3
         WHERE id = ?4 AND tenant_id = ?5 AND status = ?6",
        params![
            merged_notes,
            transfer.sync_version.unwrap_or(0) + 1,
            now,
            args.transfer_id,
            args.tenant_id,
            transfer.status,
        ],
    )?;
    if changed != 1 {
        return Err(TransferError::Conflict {
            error_code: Some("TRANSFER_ALREADY_VOID"),
            message: "Transfer state changed while its void was being recorded".to_string(),
            details: None,
        });
    }

    let before_val = json!({
        "status": transfer.status,
        "fromSiteId": transfer.from_site_id,
        "toSiteId": transfer.to_site_id,
        "notes": transfer.notes,
    });
    let after_val = json!({
        "status": "void",
        "notes": merged_notes,
    });
    let meta_val = void_reason.map(|r| json!({ "reason": r }));
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "transfer.void",
            resource_type: "transfer_order",
            resource_id: args.transfer_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: meta_val.as_ref(),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    let sync_agg = build_transfer_sync_aggregate(&tx, args.tenant_id, args.transfer_id)?;
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "transfer_orders",
            entity_id: args.transfer_id,
            operation: "update",
            data: &sync_agg,
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;
    for mid in &movement_ids {
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "inventory_movements",
                entity_id: mid,
                operation: "create",
                data: &json!({ "id": mid, "transferId": args.transfer_id }),
                device_id: Some(args.device_id),
                idempotency_key: Some(args.idempotency_key),
                operation_id: Some(args.operation_id),
            },
        )?;
    }

    let result = VoidedTransfer {
        id: args.transfer_id.to_string(),
        status: "void",
        from_site_id: transfer.from_site_id,
        to_site_id: transfer.to_site_id,
        voided_at: now,
        voided_by: args.user_id.to_string(),
        reversed_items,
    };
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "transfers.void",
    };
    complete_idempotency_key(
        &tx,
        &lookup,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_voided_transfer_notes_matching_ts_format() {
        assert_eq!(merge_voided_transfer_notes(None, None), None);
        assert_eq!(
            merge_voided_transfer_notes(Some("Fragile"), None).as_deref(),
            Some("Fragile")
        );
        assert_eq!(
            merge_voided_transfer_notes(None, Some("  Cancelled  ")).as_deref(),
            Some("[VOID] Cancelled")
        );
        assert_eq!(
            merge_voided_transfer_notes(Some("Fragile"), Some("Damaged")).as_deref(),
            Some("Fragile\n[VOID] Damaged")
        );
    }
}
