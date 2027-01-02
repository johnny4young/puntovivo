//! Inter-site inventory transfers (`transfers.*`):
//! - Reads: `destinations`, `list`, `getById`
//! - Writes (aggregate, lot-tracked, and serialized):
//!   `create` (immediate + deferred `in_transit`),
//!   `receive` (exact + discrepancy shortages),
//!   `void` (both `in_transit` and `completed`)

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::customer_ledger::try_round_money_to_safe_cents;
use crate::idempotency::{CommandIdentity, IdempotencyLookup, complete_command_in_tx};
use crate::inventory_lots::{
    ExactLotAllocation, InventoryLotsError, ReceiveInventoryLotParams,
    consume_exact_inventory_lots_in_tx, enqueue_inventory_lot_snapshots_in_tx, is_lot_expired_at,
    receive_inventory_lot_in_tx, restore_exact_inventory_lot_in_tx,
};
use crate::inventory_write::{
    InventoryWriteError, ValueDeltaCents, apply_product_value_delta,
    assert_aggregate_stock_mutation_allowed, from_cents_f64, legacy_inventory_value_cents,
    plan_product_value_delta, read_product_valuation, round_quantity, settle_debited_balance,
    to_cents_i128,
};
use crate::locale::{
    BusinessClockError, assert_tenant_business_clock_current, resolve_tenant_business_clock,
};
use crate::pharmacy::PharmacyError;
use crate::purchasing_write::{
    ControlledFneMovement, SerialSyncRow, apply_recall_custody_overlays_in_tx,
    assert_catalog_stock_mutation_allowed, is_whole_positive_count, pharmacy_lot_event_meta,
    record_controlled_stock_movements_in_fne_ledger_in_tx, resolve_transfer_lot_custody_in_tx,
    serial_row_to_sync_json,
};
use crate::sales_create::allocate_inventory_value_cents;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21};

const QUANTITY_EPSILON: f64 = 1e-6;
const STOCK_EPSILON: f64 = 1e-9;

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

impl From<BusinessClockError> for TransferError {
    fn from(err: BusinessClockError) -> Self {
        match err {
            BusinessClockError::InvalidTimezone => Self::PreconditionFailed {
                error_code: "TENANT_TIMEZONE_INVALID",
                message: "Tenant business timezone is unsupported".to_string(),
            },
            BusinessClockError::StaleLocale | BusinessClockError::StaleBusinessDate => {
                Self::Conflict {
                    error_code: Some("STALE_VERSION"),
                    message: "Tenant business clock changed before transaction acquired"
                        .to_string(),
                    details: None,
                }
            }
            BusinessClockError::Db(e) => Self::Db(e),
        }
    }
}

impl From<InventoryLotsError> for TransferError {
    fn from(err: InventoryLotsError) -> Self {
        match err {
            InventoryLotsError::NotFound {
                error_code,
                message,
                details,
            } => Self::NotFound {
                error_code: Some(error_code),
                message,
                details,
            },
            InventoryLotsError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code: Some(error_code),
                message,
                details,
            },
            InventoryLotsError::Forbidden {
                error_code,
                message,
            } => Self::BadRequest {
                error_code: Some(error_code),
                message,
                details: None,
            },
            InventoryLotsError::Conflict {
                error_code,
                message,
                details,
            } => Self::Conflict {
                error_code: Some(error_code),
                message,
                details,
            },
            InventoryLotsError::PreconditionFailed {
                error_code,
                message,
            } => Self::PreconditionFailed {
                error_code,
                message,
            },
            InventoryLotsError::Db(e) => Self::Db(e),
        }
    }
}

impl From<PharmacyError> for TransferError {
    fn from(err: PharmacyError) -> Self {
        match err {
            PharmacyError::NotFound {
                error_code,
                message,
                details,
            } => Self::NotFound {
                error_code: Some(error_code),
                message,
                details,
            },
            PharmacyError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code: Some(error_code),
                message,
                details,
            },
            PharmacyError::Forbidden {
                error_code,
                message,
                ..
            } => Self::BadRequest {
                error_code: Some(error_code),
                message,
                details: None,
            },
            PharmacyError::Conflict {
                error_code,
                message,
                details,
            } => Self::Conflict {
                error_code: Some(error_code),
                message,
                details,
            },
            PharmacyError::PreconditionFailed {
                error_code,
                message,
                ..
            } => Self::PreconditionFailed {
                error_code,
                message,
            },
            PharmacyError::Db(e) => Self::Db(e),
        }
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

fn assert_service_stock_mutation_allowed(
    tracks_stock: bool,
    delta: f64,
) -> Result<(), TransferError> {
    if delta.abs() <= STOCK_EPSILON || tracks_stock {
        return Ok(());
    }
    Err(TransferError::BadRequest {
        error_code: Some("PRODUCT_SERVICE_STOCK_NOT_TRACKED"),
        message: "A service item does not manage inventory and cannot receive stock".to_string(),
        details: None,
    })
}

fn assert_lot_tracking_matches_provenance(
    tracks_lots: bool,
    has_lot_provenance: bool,
    reference_id: &str,
) -> Result<(), TransferError> {
    if tracks_lots == has_lot_provenance {
        return Ok(());
    }
    Err(TransferError::Conflict {
        error_code: Some("LOT_STOCK_INCONSISTENT"),
        message: "Frozen lot provenance does not match the current product tracking mode"
            .to_string(),
        details: Some(json!({
            "referenceId": reference_id,
            "tracksLots": tracks_lots,
            "hasLotProvenance": has_lot_provenance,
        })),
    })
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
// Paired-site endpoint check
// ============================================================================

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

    let item_ids: Vec<String> = items
        .iter()
        .filter_map(|v| v.get("id").and_then(Value::as_str).map(ToString::to_string))
        .collect();

    let (lots, serial_transfers) = if item_ids.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        let ph = (0..item_ids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut p: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
        for id in &item_ids {
            p.push(SqlValue::Text(id.clone()));
        }

        let mut lot_stmt = tx.prepare(&format!(
            "SELECT id, tenant_id, transfer_order_item_id, source_lot_id, destination_lot_id,
                    lot_number_snapshot, expires_at_snapshot, source_status_snapshot,
                    quantity, received_quantity, unit_cost, shipped_value_cents, received_value_cents,
                    destination_previous_value_cents, destination_previous_valuation_quantity,
                    destination_resulting_value_cents, destination_resulting_valuation_version,
                    destination_lot_was_created, destination_previous_on_hand,
                    destination_previous_unit_cost, destination_previous_status,
                    destination_resulting_on_hand, destination_resulting_unit_cost,
                    destination_resulting_status, created_at, updated_at
             FROM transfer_order_item_lots
             WHERE tenant_id = ?1 AND transfer_order_item_id IN ({ph})
             ORDER BY created_at ASC, id ASC"
        ))?;
        let lots: Vec<Value> = lot_stmt
            .query_map(params_from_iter(p.iter()), |r| {
                let was_created: Option<i64> = r.get(17)?;
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "tenantId": r.get::<_, String>(1)?,
                    "transferOrderItemId": r.get::<_, String>(2)?,
                    "sourceLotId": r.get::<_, String>(3)?,
                    "destinationLotId": r.get::<_, Option<String>>(4)?,
                    "lotNumberSnapshot": r.get::<_, String>(5)?,
                    "expiresAtSnapshot": r.get::<_, Option<String>>(6)?,
                    "sourceStatusSnapshot": r.get::<_, String>(7)?,
                    "quantity": r.get::<_, f64>(8)?,
                    "receivedQuantity": r.get::<_, Option<f64>>(9)?,
                    "unitCost": r.get::<_, f64>(10)?,
                    "shippedValueCents": r.get::<_, Option<i64>>(11)?,
                    "receivedValueCents": r.get::<_, Option<i64>>(12)?,
                    "destinationPreviousValueCents": r.get::<_, Option<i64>>(13)?,
                    "destinationPreviousValuationQuantity": r.get::<_, Option<f64>>(14)?,
                    "destinationResultingValueCents": r.get::<_, Option<i64>>(15)?,
                    "destinationResultingValuationVersion": r.get::<_, Option<i64>>(16)?,
                    "destinationLotWasCreated": was_created.map(|v| v != 0),
                    "destinationPreviousOnHand": r.get::<_, Option<f64>>(18)?,
                    "destinationPreviousUnitCost": r.get::<_, Option<f64>>(19)?,
                    "destinationPreviousStatus": r.get::<_, Option<String>>(20)?,
                    "destinationResultingOnHand": r.get::<_, Option<f64>>(21)?,
                    "destinationResultingUnitCost": r.get::<_, Option<f64>>(22)?,
                    "destinationResultingStatus": r.get::<_, Option<String>>(23)?,
                    "createdAt": r.get::<_, String>(24)?,
                    "updatedAt": r.get::<_, String>(25)?,
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(lot_stmt);

        let mut ser_stmt = tx.prepare(&format!(
            "SELECT id, tenant_id, transfer_order_item_id, product_serial_id,
                    serial_number, created_at
             FROM product_serial_transfers
             WHERE tenant_id = ?1 AND transfer_order_item_id IN ({ph})
             ORDER BY created_at ASC, id ASC"
        ))?;
        let serial_transfers: Vec<Value> = ser_stmt
            .query_map(params_from_iter(p.iter()), |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "tenantId": r.get::<_, String>(1)?,
                    "transferOrderItemId": r.get::<_, String>(2)?,
                    "productSerialId": r.get::<_, String>(3)?,
                    "serialNumber": r.get::<_, String>(4)?,
                    "createdAt": r.get::<_, String>(5)?,
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(ser_stmt);

        (lots, serial_transfers)
    };

    let mut agg = header;
    if let Some(obj) = agg.as_object_mut() {
        obj.insert("items".to_string(), Value::Array(items));
        obj.insert("lots".to_string(), Value::Array(lots));
        obj.insert(
            "serialTransfers".to_string(),
            Value::Array(serial_transfers),
        );
    }
    Ok(agg)
}

// ============================================================================
// Transfer lot & serial custody helpers
// ============================================================================

#[derive(Debug, Clone)]
pub struct CreateTransferLotAllocationInput {
    pub lot_id: String,
    pub quantity: f64,
}

#[derive(Debug, Clone)]
pub struct ReceiveTransferLotAllocationInput {
    pub transfer_item_lot_id: String,
    pub received_quantity: f64,
}

#[allow(clippy::too_many_arguments)]
fn ship_transfer_item_lots_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    from_site_id: &str,
    to_site_id: &str,
    transfer_order_item_id: &str,
    product_id: &str,
    quantity: f64,
    allocations: &[CreateTransferLotAllocationInput],
    deferred: bool,
    now: &str,
    business_date: &str,
    actor_id: &str,
    device_id: &str,
    operation_id: &str,
    idempotency_key: &str,
) -> Result<(Vec<TransferDetailLot>, i128, Vec<String>), TransferError> {
    let allocated = allocations
        .iter()
        .fold(0.0_f64, |sum, a| round_quantity(sum + a.quantity, 12));
    if (allocated - quantity).abs() > QUANTITY_EPSILON {
        return Err(TransferError::BadRequest {
            error_code: Some("LOT_ALLOCATION_QUANTITY_MISMATCH"),
            message: "Transfer lot quantities must equal the transfer line quantity".to_string(),
            details: Some(json!({ "allocated": allocated, "required": quantity })),
        });
    }

    let exact_allocs: Vec<ExactLotAllocation> = allocations
        .iter()
        .map(|a| ExactLotAllocation {
            lot_id: a.lot_id.clone(),
            quantity: a.quantity,
        })
        .collect();
    let consumed = consume_exact_inventory_lots_in_tx(
        tx,
        tenant_id,
        from_site_id,
        product_id,
        &exact_allocs,
        now,
        Some(business_date),
    )?;

    let meta = pharmacy_lot_event_meta(
        tenant_id,
        actor_id,
        device_id,
        operation_id,
        idempotency_key,
    );

    let mut shipped_lots = Vec::with_capacity(consumed.len());
    let mut mutated_lot_ids = Vec::new();
    let mut total_shipped_cents: i128 = 0;

    for source in consumed {
        let id = nanoid_21();
        let source_cents =
            to_cents_i128(source.total_cost).ok_or_else(|| TransferError::Conflict {
                error_code: Some("LOT_COST_INVALID"),
                message: "Shipped lot value exceeds exact cent range".to_string(),
                details: None,
            })?;
        let source_cents_i64 =
            i64::try_from(source_cents).map_err(|_| TransferError::Conflict {
                error_code: Some("LOT_COST_INVALID"),
                message: "Shipped lot value overflow".to_string(),
                details: None,
            })?;
        total_shipped_cents += source_cents;

        let mut destination_lot_id: Option<String> = None;
        let mut destination_snapshot = None;
        if !deferred {
            let custody = resolve_transfer_lot_custody_in_tx(tx, tenant_id, &source.lot_id)?;
            let mut snap = receive_inventory_lot_in_tx(
                tx,
                &ReceiveInventoryLotParams {
                    tenant_id,
                    site_id: to_site_id,
                    product_id,
                    lot_number: &source.lot_number,
                    expires_at: source.expires_at.as_deref(),
                    quantity: source.quantity,
                    unit_cost: source.unit_cost,
                    total_cost: Some(source.total_cost),
                    notes: Some(transfer_order_item_id),
                    incoming_status: Some(&custody.incoming_status),
                    require_exact_expiry: true,
                    now,
                    business_date: Some(business_date),
                },
            )?;
            if !custody.recall_overlays.is_empty() {
                snap.status = apply_recall_custody_overlays_in_tx(
                    tx,
                    &meta,
                    &snap.lot_id,
                    &custody.recall_overlays,
                    actor_id,
                    now,
                )?;
            }
            destination_lot_id = Some(snap.lot_id.clone());
            destination_snapshot = Some(snap);
        }

        let received_qty = if deferred {
            None
        } else {
            Some(source.quantity)
        };
        let received_cents = if deferred {
            None
        } else {
            Some(source_cents_i64)
        };

        tx.execute(
            "INSERT INTO transfer_order_item_lots (
                id, tenant_id, transfer_order_item_id, source_lot_id, destination_lot_id,
                lot_number_snapshot, expires_at_snapshot, source_status_snapshot,
                quantity, received_quantity, unit_cost, shipped_value_cents, received_value_cents,
                destination_lot_was_created, destination_previous_on_hand,
                destination_previous_unit_cost, destination_previous_status,
                destination_previous_value_cents, destination_previous_valuation_quantity,
                destination_resulting_value_cents, destination_resulting_valuation_version,
                destination_resulting_on_hand, destination_resulting_unit_cost,
                destination_resulting_status, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8,
                ?9, ?10, ?11, ?12, ?13,
                ?14, ?15,
                ?16, ?17,
                ?18, ?19,
                ?20, ?21,
                ?22, ?23,
                ?24, ?25, ?25
             )",
            params![
                id,
                tenant_id,
                transfer_order_item_id,
                source.lot_id,
                destination_lot_id,
                source.lot_number,
                source.expires_at,
                source.source_status,
                source.quantity,
                received_qty,
                source.unit_cost,
                source_cents_i64,
                received_cents,
                destination_snapshot
                    .as_ref()
                    .map(|s| if s.created { 1_i64 } else { 0_i64 }),
                destination_snapshot
                    .as_ref()
                    .and_then(|s| s.previous_on_hand),
                destination_snapshot
                    .as_ref()
                    .and_then(|s| s.previous_unit_cost),
                destination_snapshot
                    .as_ref()
                    .and_then(|s| s.previous_status.as_deref()),
                destination_snapshot
                    .as_ref()
                    .and_then(|s| s.previous_value_cents),
                destination_snapshot
                    .as_ref()
                    .and_then(|s| s.previous_valuation_quantity),
                destination_snapshot.as_ref().map(|s| s.value_cents),
                destination_snapshot.as_ref().map(|s| s.valuation_version),
                destination_snapshot.as_ref().map(|s| s.on_hand),
                destination_snapshot.as_ref().map(|s| s.unit_cost),
                destination_snapshot.as_ref().map(|s| s.status.as_str()),
                now,
            ],
        )?;

        mutated_lot_ids.push(source.lot_id.clone());
        if let Some(ref dlid) = destination_lot_id {
            mutated_lot_ids.push(dlid.clone());
        }

        shipped_lots.push(TransferDetailLot {
            id,
            source_lot_id: source.lot_id,
            destination_lot_id,
            lot_number: source.lot_number,
            expires_at: source.expires_at,
            status: source.source_status,
            quantity: source.quantity,
            received_quantity: received_qty,
            unit_cost: source.unit_cost,
        });
    }

    let out_movements: Vec<ControlledFneMovement> = shipped_lots
        .iter()
        .map(|l| ControlledFneMovement {
            lot_id: Some(l.source_lot_id.clone()),
            lot_number: Some(l.lot_number.clone()),
            movement_type: "transfer_out",
            quantity_delta: -l.quantity,
            notes: Some(transfer_order_item_id.to_string()),
        })
        .collect();
    record_controlled_stock_movements_in_fne_ledger_in_tx(
        tx,
        tenant_id,
        from_site_id,
        product_id,
        business_date,
        actor_id,
        now,
        &out_movements,
    )?;

    if !deferred {
        let in_movements: Vec<ControlledFneMovement> = shipped_lots
            .iter()
            .map(|l| ControlledFneMovement {
                lot_id: l.destination_lot_id.clone(),
                lot_number: Some(l.lot_number.clone()),
                movement_type: "transfer_in",
                quantity_delta: l.quantity,
                notes: Some(transfer_order_item_id.to_string()),
            })
            .collect();
        record_controlled_stock_movements_in_fne_ledger_in_tx(
            tx,
            tenant_id,
            to_site_id,
            product_id,
            business_date,
            actor_id,
            now,
            &in_movements,
        )?;
    }

    let _ = from_cents_f64(total_shipped_cents)?;
    Ok((shipped_lots, total_shipped_cents, mutated_lot_ids))
}

struct StoredTransferLotRow {
    id: String,
    source_lot_id: String,
    destination_lot_id: Option<String>,
    lot_number_snapshot: String,
    expires_at_snapshot: Option<String>,
    source_status_snapshot: String,
    quantity: f64,
    received_quantity: Option<f64>,
    unit_cost: f64,
    shipped_value_cents: Option<i64>,
    received_value_cents: Option<i64>,
    destination_previous_value_cents: Option<i64>,
    destination_previous_valuation_quantity: Option<f64>,
    destination_resulting_value_cents: Option<i64>,
    destination_resulting_valuation_version: Option<i64>,
    destination_lot_was_created: Option<bool>,
    destination_previous_on_hand: Option<f64>,
    destination_previous_unit_cost: Option<f64>,
    destination_previous_status: Option<String>,
    destination_resulting_on_hand: Option<f64>,
    destination_resulting_unit_cost: Option<f64>,
    destination_resulting_status: Option<String>,
}

fn load_transfer_item_lot_rows(
    tx: &Transaction<'_>,
    tenant_id: &str,
    transfer_order_item_id: &str,
) -> Result<Vec<StoredTransferLotRow>, DbError> {
    let mut stmt = tx.prepare(
        "SELECT id, source_lot_id, destination_lot_id, lot_number_snapshot,
                expires_at_snapshot, source_status_snapshot, quantity, received_quantity,
                unit_cost, shipped_value_cents, received_value_cents,
                destination_previous_value_cents, destination_previous_valuation_quantity,
                destination_resulting_value_cents, destination_resulting_valuation_version,
                destination_lot_was_created, destination_previous_on_hand,
                destination_previous_unit_cost, destination_previous_status,
                destination_resulting_on_hand, destination_resulting_unit_cost,
                destination_resulting_status
         FROM transfer_order_item_lots
         WHERE tenant_id = ?1 AND transfer_order_item_id = ?2",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, transfer_order_item_id], |r| {
            let was_created: Option<i64> = r.get(15)?;
            Ok(StoredTransferLotRow {
                id: r.get(0)?,
                source_lot_id: r.get(1)?,
                destination_lot_id: r.get(2)?,
                lot_number_snapshot: r.get(3)?,
                expires_at_snapshot: r.get(4)?,
                source_status_snapshot: r.get(5)?,
                quantity: r.get(6)?,
                received_quantity: r.get(7)?,
                unit_cost: r.get(8)?,
                shipped_value_cents: r.get(9)?,
                received_value_cents: r.get(10)?,
                destination_previous_value_cents: r.get(11)?,
                destination_previous_valuation_quantity: r.get(12)?,
                destination_resulting_value_cents: r.get(13)?,
                destination_resulting_valuation_version: r.get(14)?,
                destination_lot_was_created: was_created.map(|v| v != 0),
                destination_previous_on_hand: r.get(16)?,
                destination_previous_unit_cost: r.get(17)?,
                destination_previous_status: r.get(18)?,
                destination_resulting_on_hand: r.get(19)?,
                destination_resulting_unit_cost: r.get(20)?,
                destination_resulting_status: r.get(21)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[allow(clippy::too_many_arguments)]
fn receive_transfer_item_lots_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    to_site_id: &str,
    transfer_order_item_id: &str,
    product_id: &str,
    requested: Option<&[ReceiveTransferLotAllocationInput]>,
    now: &str,
    business_date: &str,
    actor_id: &str,
    device_id: &str,
    operation_id: &str,
    idempotency_key: &str,
) -> Result<(f64, i128, Vec<String>), TransferError> {
    let rows = load_transfer_item_lot_rows(tx, tenant_id, transfer_order_item_id)?;
    if rows.is_empty() {
        return Err(TransferError::Conflict {
            error_code: Some("LOT_STOCK_INCONSISTENT"),
            message: "The transfer line has no frozen lot provenance".to_string(),
            details: Some(json!({ "transferOrderItemId": transfer_order_item_id })),
        });
    }

    let effective_requested: Vec<ReceiveTransferLotAllocationInput> = match requested {
        Some(list) => list.to_vec(),
        None => rows
            .iter()
            .map(|r| ReceiveTransferLotAllocationInput {
                transfer_item_lot_id: r.id.clone(),
                received_quantity: r.quantity,
            })
            .collect(),
    };

    let unique_req_ids: HashSet<&str> = effective_requested
        .iter()
        .map(|r| r.transfer_item_lot_id.as_str())
        .collect();
    if unique_req_ids.len() != effective_requested.len() || unique_req_ids.len() != rows.len() {
        return Err(TransferError::BadRequest {
            error_code: Some("TRANSFER_RECEIVE_LINE_MISMATCH"),
            message: "Every shipped lot must appear exactly once in the receipt".to_string(),
            details: None,
        });
    }
    let req_by_id: HashMap<&str, f64> = effective_requested
        .iter()
        .map(|r| (r.transfer_item_lot_id.as_str(), r.received_quantity))
        .collect();

    let meta = pharmacy_lot_event_meta(
        tenant_id,
        actor_id,
        device_id,
        operation_id,
        idempotency_key,
    );

    let mut received_quantity = 0.0_f64;
    let mut total_cents: i128 = 0;
    let mut dest_lot_ids: Vec<String> = Vec::new();
    let mut seen_dest_lot_ids: HashSet<String> = HashSet::new();
    let mut fne_movements: Vec<ControlledFneMovement> = Vec::new();

    for row in &rows {
        let Some(&req_qty) = req_by_id.get(row.id.as_str()) else {
            return Err(TransferError::BadRequest {
                error_code: Some("TRANSFER_RECEIVE_LINE_MISMATCH"),
                message: "Receipt references do not match the shipped lot identities".to_string(),
                details: None,
            });
        };
        if !req_qty.is_finite() || req_qty < 0.0 || req_qty - row.quantity > QUANTITY_EPSILON {
            return Err(TransferError::BadRequest {
                error_code: Some("TRANSFER_RECEIVED_EXCEEDS_SHIPPED"),
                message: "Received lot quantity cannot exceed its shipped quantity".to_string(),
                details: Some(json!({
                    "transferItemLotId": row.id,
                    "shipped": row.quantity,
                    "received": req_qty,
                })),
            });
        }
        let normalized_received = if req_qty <= QUANTITY_EPSILON {
            0.0
        } else if (req_qty - row.quantity).abs() <= QUANTITY_EPSILON {
            row.quantity
        } else {
            round_quantity(req_qty, 12)
        };

        let received_value_cents: i128 =
            match row.shipped_value_cents {
                None => legacy_inventory_value_cents(normalized_received, row.unit_cost).map_err(
                    |_| TransferError::Conflict {
                        error_code: Some("LOT_COST_INVALID"),
                        message: "Legacy transfer lot cost exceeds exact cent range".to_string(),
                        details: None,
                    },
                )?,
                Some(sc) => {
                    if sc < 0 {
                        return Err(TransferError::Conflict {
                            error_code: Some("LOT_COST_INVALID"),
                            message: "Negative shipped transfer lot value".to_string(),
                            details: None,
                        });
                    }
                    if normalized_received <= 0.0 {
                        0
                    } else {
                        allocate_inventory_value_cents(
                            i128::from(sc),
                            row.quantity,
                            normalized_received,
                        )
                        .ok_or_else(|| TransferError::Conflict {
                            error_code: Some("LOT_COST_INVALID"),
                            message: "Transfer lot receipt value allocation failed".to_string(),
                            details: None,
                        })?
                    }
                }
            };
        let received_value =
            from_cents_f64(received_value_cents).map_err(|_| TransferError::Conflict {
                error_code: Some("LOT_COST_INVALID"),
                message: "Transfer lot receipt value exceeds exact cent range".to_string(),
                details: None,
            })?;
        let received_value_cents_i64 =
            i64::try_from(received_value_cents).map_err(|_| TransferError::Conflict {
                error_code: Some("LOT_COST_INVALID"),
                message: "Transfer lot receipt value overflow".to_string(),
                details: None,
            })?;

        let mut destination_lot_id: Option<String> = None;
        let mut destination_snapshot = None;
        if normalized_received > QUANTITY_EPSILON {
            let custody = resolve_transfer_lot_custody_in_tx(tx, tenant_id, &row.source_lot_id)?;
            let mut snap = receive_inventory_lot_in_tx(
                tx,
                &ReceiveInventoryLotParams {
                    tenant_id,
                    site_id: to_site_id,
                    product_id,
                    lot_number: &row.lot_number_snapshot,
                    expires_at: row.expires_at_snapshot.as_deref(),
                    quantity: normalized_received,
                    unit_cost: row.unit_cost,
                    total_cost: Some(received_value),
                    notes: Some(transfer_order_item_id),
                    incoming_status: Some(&custody.incoming_status),
                    require_exact_expiry: true,
                    now,
                    business_date: Some(business_date),
                },
            )?;
            if !custody.recall_overlays.is_empty() {
                snap.status = apply_recall_custody_overlays_in_tx(
                    tx,
                    &meta,
                    &snap.lot_id,
                    &custody.recall_overlays,
                    actor_id,
                    now,
                )?;
            }
            if seen_dest_lot_ids.insert(snap.lot_id.clone()) {
                dest_lot_ids.push(snap.lot_id.clone());
            }
            destination_lot_id = Some(snap.lot_id.clone());
            destination_snapshot = Some(snap);
            fne_movements.push(ControlledFneMovement {
                lot_id: destination_lot_id.clone(),
                lot_number: Some(row.lot_number_snapshot.clone()),
                movement_type: "transfer_in",
                quantity_delta: normalized_received,
                notes: Some(transfer_order_item_id.to_string()),
            });
        }

        tx.execute(
            "UPDATE transfer_order_item_lots
             SET destination_lot_id = ?1,
                 received_quantity = ?2,
                 received_value_cents = ?3,
                 destination_lot_was_created = ?4,
                 destination_previous_on_hand = ?5,
                 destination_previous_unit_cost = ?6,
                 destination_previous_status = ?7,
                 destination_previous_value_cents = ?8,
                 destination_previous_valuation_quantity = ?9,
                 destination_resulting_value_cents = ?10,
                 destination_resulting_valuation_version = ?11,
                 destination_resulting_on_hand = ?12,
                 destination_resulting_unit_cost = ?13,
                 destination_resulting_status = ?14,
                 updated_at = ?15
             WHERE id = ?16 AND tenant_id = ?17",
            params![
                destination_lot_id,
                normalized_received,
                received_value_cents_i64,
                destination_snapshot
                    .as_ref()
                    .map(|s| if s.created { 1_i64 } else { 0_i64 }),
                destination_snapshot
                    .as_ref()
                    .and_then(|s| s.previous_on_hand),
                destination_snapshot
                    .as_ref()
                    .and_then(|s| s.previous_unit_cost),
                destination_snapshot
                    .as_ref()
                    .and_then(|s| s.previous_status.as_deref()),
                destination_snapshot
                    .as_ref()
                    .and_then(|s| s.previous_value_cents),
                destination_snapshot
                    .as_ref()
                    .and_then(|s| s.previous_valuation_quantity),
                destination_snapshot.as_ref().map(|s| s.value_cents),
                destination_snapshot.as_ref().map(|s| s.valuation_version),
                destination_snapshot.as_ref().map(|s| s.on_hand),
                destination_snapshot.as_ref().map(|s| s.unit_cost),
                destination_snapshot.as_ref().map(|s| s.status.as_str()),
                now,
                row.id,
                tenant_id,
            ],
        )?;

        received_quantity = round_quantity(received_quantity + normalized_received, 12);
        total_cents += received_value_cents;
    }

    record_controlled_stock_movements_in_fne_ledger_in_tx(
        tx,
        tenant_id,
        to_site_id,
        product_id,
        business_date,
        actor_id,
        now,
        &fne_movements,
    )?;

    let _ = from_cents_f64(total_cents)?;
    Ok((received_quantity, total_cents, dest_lot_ids))
}

fn returning_lot_value_cents(
    row: &StoredTransferLotRow,
    was_in_transit: bool,
) -> Result<Option<i128>, TransferError> {
    let lot_cost_err = |msg: &str| TransferError::Conflict {
        error_code: Some("LOT_COST_INVALID"),
        message: msg.to_string(),
        details: None,
    };
    let cents_opt = if was_in_transit {
        row.shipped_value_cents
    } else {
        row.received_value_cents
    };
    let Some(cents_i64) = cents_opt else {
        if !was_in_transit && row.shipped_value_cents.is_some() {
            return Err(lot_cost_err("Missing transfer receipt value"));
        }
        return Ok(None);
    };
    if cents_i64 < 0 {
        return Err(lot_cost_err("Negative transfer value"));
    }
    let cents = i128::from(cents_i64);
    let _ = from_cents_f64(cents).map_err(|_| lot_cost_err("Invalid transfer value cents"))?;

    if !was_in_transit {
        let received_qty = row.received_quantity.unwrap_or(0.0);
        if let Some(shipped_c) = row.shipped_value_cents {
            if shipped_c < 0 {
                return Err(lot_cost_err(
                    "Transfer receipt value does not match the frozen shipment",
                ));
            }
            let expected = if received_qty <= 0.0 {
                0
            } else {
                allocate_inventory_value_cents(i128::from(shipped_c), row.quantity, received_qty)
                    .ok_or_else(|| {
                        lot_cost_err("Transfer receipt value does not match the frozen shipment")
                    })?
            };
            if expected != cents {
                return Err(lot_cost_err(
                    "Transfer receipt value does not match the frozen shipment",
                ));
            }
        }
        if received_qty > 0.0 {
            let (Some(res_val_c), Some(_res_val_ver)) = (
                row.destination_resulting_value_cents,
                row.destination_resulting_valuation_version,
            ) else {
                return Err(lot_cost_err("Incomplete transfer destination value basis"));
            };
            if row.destination_previous_value_cents.is_some()
                != row.destination_previous_valuation_quantity.is_some()
            {
                return Err(lot_cost_err("Incomplete transfer destination value basis"));
            }
            if let Some(prev_val_qty) = row.destination_previous_valuation_quantity
                && Some(prev_val_qty) != row.destination_previous_on_hand
            {
                return Err(lot_cost_err("Incomplete transfer destination value basis"));
            }
            let previous_cents: i128 = match row.destination_previous_value_cents {
                Some(pc) => i128::from(pc),
                None => legacy_inventory_value_cents(
                    row.destination_previous_on_hand.unwrap_or(0.0),
                    row.destination_previous_unit_cost.unwrap_or(row.unit_cost),
                )
                .map_err(|_| lot_cost_err("Invalid legacy transfer destination value"))?,
            };
            if previous_cents < 0 || previous_cents + cents != i128::from(res_val_c) {
                return Err(lot_cost_err("Transfer destination values do not reconcile"));
            }
        }
    }

    Ok(Some(cents))
}

fn reverse_destination_lot_receipt_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    row: &StoredTransferLotRow,
    now: &str,
    business_date: &str,
) -> Result<String, TransferError> {
    let (
        Some(dest_lot_id),
        Some(res_on_hand),
        Some(res_unit_cost),
        Some(lot_was_created),
        Some(res_status),
    ) = (
        row.destination_lot_id.as_deref(),
        row.destination_resulting_on_hand,
        row.destination_resulting_unit_cost,
        row.destination_lot_was_created,
        row.destination_resulting_status.as_deref(),
    )
    else {
        return Err(TransferError::Conflict {
            error_code: Some("LOT_STOCK_INCONSISTENT"),
            message: "Transfer destination lot provenance is incomplete".to_string(),
            details: Some(json!({ "transferItemLotId": row.id })),
        });
    };

    struct DestLotRow {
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
    let lot = tx
        .query_row(
            "SELECT lot_number, expires_at, on_hand, unit_cost, carrying_value_cents,
                    valuation_quantity, valuation_version, status, sync_version
             FROM inventory_lots
             WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3 AND product_id = ?4
             LIMIT 1",
            params![dest_lot_id, tenant_id, site_id, product_id],
            |r| {
                Ok(DestLotRow {
                    lot_number: r.get(0)?,
                    expires_at: r.get(1)?,
                    on_hand: r.get(2)?,
                    unit_cost: r.get(3)?,
                    carrying_value_cents: r.get(4)?,
                    valuation_quantity: r.get(5)?,
                    valuation_version: r.get(6)?,
                    status: r.get(7)?,
                    sync_version: r.get(8)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| TransferError::Conflict {
            error_code: Some("TRANSFER_VOID_INSUFFICIENT_STOCK"),
            message: "Destination lot no longer exists and cannot be reversed exactly".to_string(),
            details: Some(json!({ "lotId": dest_lot_id })),
        })?;

    let restored_on_hand = row.destination_previous_on_hand.unwrap_or(0.0);
    if !res_on_hand.is_finite()
        || res_on_hand < 0.0
        || !restored_on_hand.is_finite()
        || restored_on_hand < 0.0
        || !lot.on_hand.is_finite()
        || lot.on_hand < 0.0
    {
        return Err(TransferError::Conflict {
            error_code: Some("LOT_STOCK_INCONSISTENT"),
            message: "Transfer destination lot quantities are outside the supported range"
                .to_string(),
            details: Some(json!({ "lotId": dest_lot_id })),
        });
    }

    let current_unit_cost = try_round_money_to_safe_cents(lot.unit_cost);
    let resulting_unit_cost = try_round_money_to_safe_cents(res_unit_cost);
    let restored_unit_cost =
        try_round_money_to_safe_cents(row.destination_previous_unit_cost.unwrap_or(row.unit_cost));
    let (Some(cur_uc), Some(res_uc), Some(rest_uc)) =
        (current_unit_cost, resulting_unit_cost, restored_unit_cost)
    else {
        return Err(TransferError::Conflict {
            error_code: Some("LOT_COST_INVALID"),
            message: "Transfer destination lot costs are outside the exact supported cent range"
                .to_string(),
            details: Some(json!({ "lotId": dest_lot_id })),
        });
    };
    if cur_uc < 0.0 || res_uc < 0.0 || rest_uc < 0.0 {
        return Err(TransferError::Conflict {
            error_code: Some("LOT_COST_INVALID"),
            message: "Transfer destination lot costs are outside the exact supported cent range"
                .to_string(),
            details: Some(json!({ "lotId": dest_lot_id })),
        });
    }

    let value_mismatch = match row.destination_resulting_value_cents {
        Some(expected_c) => {
            lot.carrying_value_cents != Some(expected_c)
                || lot.valuation_quantity != Some(lot.on_hand)
                || Some(lot.valuation_version) != row.destination_resulting_valuation_version
        }
        None => lot.carrying_value_cents.is_some(),
    };
    if value_mismatch
        || lot.lot_number != row.lot_number_snapshot
        || lot.expires_at != row.expires_at_snapshot
        || (lot.on_hand - res_on_hand).abs() > QUANTITY_EPSILON
        || (cur_uc - res_uc).abs() > QUANTITY_EPSILON
    {
        return Err(TransferError::Conflict {
            error_code: Some("TRANSFER_VOID_INSUFFICIENT_STOCK"),
            message: "Destination lot changed after the transfer and cannot be reversed exactly"
                .to_string(),
            details: Some(json!({ "lotId": dest_lot_id })),
        });
    }

    let is_expired = is_lot_expired_at(lot.expires_at.as_deref(), now, Some(business_date));
    let transferred_status = match lot.status.as_str() {
        "quarantined" | "expired" | "recalled" => lot.status.as_str(),
        _ if is_expired => "expired",
        _ => "active",
    };
    let status_changed = lot.status != res_status;
    let restored_status = if status_changed {
        if matches!(transferred_status, "quarantined" | "expired" | "recalled") {
            transferred_status
        } else if restored_on_hand <= QUANTITY_EPSILON {
            "depleted"
        } else {
            "active"
        }
    } else if matches!(
        row.destination_previous_status.as_deref(),
        Some("quarantined" | "expired" | "recalled")
    ) {
        row.destination_previous_status.as_deref().unwrap()
    } else if lot_was_created
        && matches!(transferred_status, "quarantined" | "expired" | "recalled")
    {
        transferred_status
    } else if is_expired {
        "expired"
    } else if restored_on_hand <= QUANTITY_EPSILON {
        "depleted"
    } else {
        "active"
    };

    let next_carrying_cents = if lot_was_created && row.destination_resulting_value_cents.is_some()
    {
        Some(0_i64)
    } else {
        row.destination_previous_value_cents
    };
    let next_val_qty = if lot_was_created && row.destination_resulting_value_cents.is_some() {
        Some(0.0_f64)
    } else {
        row.destination_previous_valuation_quantity
    };
    let next_sv = lot.sync_version.unwrap_or(0) + 1;

    let mut p: Vec<SqlValue> = vec![
        SqlValue::Real(restored_on_hand),
        match next_carrying_cents {
            Some(c) => SqlValue::Integer(c),
            None => SqlValue::Null,
        },
        match next_val_qty {
            Some(q) => SqlValue::Real(q),
            None => SqlValue::Null,
        },
        SqlValue::Real(rest_uc),
        SqlValue::Text(restored_status.to_string()),
        SqlValue::Integer(next_sv),
        SqlValue::Text(now.to_string()),
        SqlValue::Text(dest_lot_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Real(lot.on_hand),
        SqlValue::Real(lot.unit_cost),
        SqlValue::Integer(lot.valuation_version),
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
                 unit_cost = ?4,
                 status = ?5,
                 sync_status = 'pending',
                 sync_version = ?6,
                 updated_at = ?7
             WHERE id = ?8
               AND tenant_id = ?9
               AND on_hand = ?10
               AND unit_cost = ?11
               AND valuation_version = ?12
               AND status = ?13
               AND {carrying_pred}
               AND {sv_pred}
               AND {exp_pred}"
        ),
        params_from_iter(p.iter()),
    )?;
    if changed != 1 {
        return Err(TransferError::Conflict {
            error_code: Some("LOT_STALE_STOCK"),
            message: "Destination lot changed while the transfer was being reversed".to_string(),
            details: Some(json!({ "lotId": dest_lot_id })),
        });
    }
    Ok(transferred_status.to_string())
}

#[allow(clippy::too_many_arguments)]
fn void_transfer_item_lots_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    from_site_id: &str,
    to_site_id: &str,
    transfer_order_item_id: &str,
    product_id: &str,
    was_in_transit: bool,
    now: &str,
    business_date: &str,
    actor_id: &str,
) -> Result<Vec<String>, TransferError> {
    let rows = load_transfer_item_lot_rows(tx, tenant_id, transfer_order_item_id)?;
    if rows.is_empty() {
        return Err(TransferError::Conflict {
            error_code: Some("LOT_STOCK_INCONSISTENT"),
            message: "The transfer line has no lot provenance to reverse".to_string(),
            details: None,
        });
    }

    let mut returning_values: HashMap<&str, Option<i128>> = HashMap::with_capacity(rows.len());
    for row in &rows {
        returning_values.insert(
            row.id.as_str(),
            returning_lot_value_cents(row, was_in_transit)?,
        );
    }

    let source_ph = (0..rows.len())
        .map(|i| format!("?{}", i + 4))
        .collect::<Vec<_>>()
        .join(", ");
    let mut sp: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(from_site_id.to_string()),
        SqlValue::Text(product_id.to_string()),
    ];
    for row in &rows {
        sp.push(SqlValue::Text(row.source_lot_id.clone()));
    }
    let source_lot_by_id: HashMap<String, (String, Option<String>)> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT id, lot_number, expires_at
             FROM inventory_lots
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 AND id IN ({source_ph})"
        ))?;
        stmt.query_map(params_from_iter(sp.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?),
            ))
        })?
        .collect::<Result<HashMap<_, _>, _>>()?
    };

    let mut changed_lot_ids: Vec<String> = Vec::new();
    let mut seen_lot_ids: HashSet<String> = HashSet::new();
    let mut returning_status_by_row: HashMap<&str, String> = HashMap::new();
    let mut destination_reversals: Vec<ControlledFneMovement> = Vec::new();
    let mut source_restorations: Vec<ControlledFneMovement> = Vec::new();

    if !was_in_transit {
        for row in &rows {
            let rqty = row.received_quantity.unwrap_or(0.0);
            if rqty <= 0.0 {
                continue;
            }
            let transferred_status = reverse_destination_lot_receipt_in_tx(
                tx,
                tenant_id,
                to_site_id,
                product_id,
                row,
                now,
                business_date,
            )?;
            returning_status_by_row.insert(row.id.as_str(), transferred_status);
            if let Some(ref dlid) = row.destination_lot_id {
                if seen_lot_ids.insert(dlid.clone()) {
                    changed_lot_ids.push(dlid.clone());
                }
                destination_reversals.push(ControlledFneMovement {
                    lot_id: Some(dlid.clone()),
                    lot_number: Some(row.lot_number_snapshot.clone()),
                    movement_type: "transfer_out",
                    quantity_delta: -rqty,
                    notes: Some(transfer_order_item_id.to_string()),
                });
            }
        }
    }

    for row in &rows {
        let returning_qty = if was_in_transit {
            row.quantity
        } else {
            row.received_quantity.unwrap_or(row.quantity)
        };
        if returning_qty <= 0.0 {
            continue;
        }
        let Some((src_lot_number, src_expires_at)) = source_lot_by_id.get(&row.source_lot_id)
        else {
            return Err(TransferError::Conflict {
                error_code: Some("LOT_STOCK_INCONSISTENT"),
                message: "Transfer source lot identity changed and cannot be restored exactly"
                    .to_string(),
                details: Some(json!({
                    "lotId": row.source_lot_id,
                    "transferItemLotId": row.id,
                })),
            });
        };
        if src_lot_number != &row.lot_number_snapshot || src_expires_at != &row.expires_at_snapshot
        {
            return Err(TransferError::Conflict {
                error_code: Some("LOT_STOCK_INCONSISTENT"),
                message: "Transfer source lot identity changed and cannot be restored exactly"
                    .to_string(),
                details: Some(json!({
                    "lotId": row.source_lot_id,
                    "transferItemLotId": row.id,
                })),
            });
        }
        let total_cost = match returning_values.get(row.id.as_str()).copied().flatten() {
            Some(c) => Some(from_cents_f64(c)?),
            None => None,
        };
        let incoming_status = if was_in_transit {
            row.source_status_snapshot.as_str()
        } else {
            returning_status_by_row
                .get(row.id.as_str())
                .map(String::as_str)
                .unwrap_or(row.source_status_snapshot.as_str())
        };
        restore_exact_inventory_lot_in_tx(
            tx,
            tenant_id,
            from_site_id,
            product_id,
            &row.source_lot_id,
            returning_qty,
            Some(row.unit_cost),
            total_cost,
            Some(incoming_status),
            now,
            Some(business_date),
        )?;
        if seen_lot_ids.insert(row.source_lot_id.clone()) {
            changed_lot_ids.push(row.source_lot_id.clone());
        }
        source_restorations.push(ControlledFneMovement {
            lot_id: Some(row.source_lot_id.clone()),
            lot_number: Some(row.lot_number_snapshot.clone()),
            movement_type: "transfer_in",
            quantity_delta: returning_qty,
            notes: Some(transfer_order_item_id.to_string()),
        });
    }

    record_controlled_stock_movements_in_fne_ledger_in_tx(
        tx,
        tenant_id,
        to_site_id,
        product_id,
        business_date,
        actor_id,
        now,
        &destination_reversals,
    )?;
    record_controlled_stock_movements_in_fne_ledger_in_tx(
        tx,
        tenant_id,
        from_site_id,
        product_id,
        business_date,
        actor_id,
        now,
        &source_restorations,
    )?;

    Ok(changed_lot_ids)
}

#[allow(clippy::too_many_arguments)]
fn assign_product_serials_to_transfer_line_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    from_site_id: &str,
    to_site_id: &str,
    product_id: &str,
    transfer_order_item_id: &str,
    serial_ids: &[String],
    quantity: f64,
    deferred: bool,
    now: &str,
    device_id: &str,
    operation_id: &str,
    idempotency_key: &str,
) -> Result<(), TransferError> {
    let Some(required_count) = is_whole_positive_count(quantity) else {
        return Err(TransferError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_QUANTITY_WHOLE_REQUIRED"),
            message: "Serialized products must be sold as whole base units".to_string(),
            details: Some(json!({ "quantity": quantity })),
        });
    };
    let unique: HashSet<&str> = serial_ids.iter().map(String::as_str).collect();
    if unique.len() != required_count || unique.len() != serial_ids.len() {
        return Err(TransferError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_SELECTION_REQUIRED"),
            message: "Select exactly one unique serial number per transferred unit".to_string(),
            details: Some(json!({
                "requiredCount": required_count,
                "selectedCount": unique.len(),
            })),
        });
    }

    let ph = (0..serial_ids.len())
        .map(|i| format!("?{}", i + 4))
        .collect::<Vec<_>>()
        .join(", ");
    let mut p: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(from_site_id.to_string()),
        SqlValue::Text(product_id.to_string()),
    ];
    for id in serial_ids {
        p.push(SqlValue::Text(id.clone()));
    }
    let rows: Vec<SerialSyncRow> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT id, tenant_id, current_site_id, product_id, source_purchase_item_id,
                    serial_number, status, custody_version, stock_status_before_missing,
                    sale_item_id, unit_cost, warranty_expires_at, received_at, sold_at,
                    returned_at, notes, sync_version, created_at
             FROM product_serials
             WHERE tenant_id = ?1
               AND current_site_id = ?2
               AND product_id = ?3
               AND id IN ({ph})
               AND status IN ('in_stock', 'returned')"
        ))?;
        stmt.query_map(params_from_iter(p.iter()), |r| {
            Ok(SerialSyncRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                current_site_id: r.get(2)?,
                product_id: r.get(3)?,
                source_purchase_item_id: r.get(4)?,
                serial_number: r.get(5)?,
                status: r.get(6)?,
                custody_version: r.get(7)?,
                stock_status_before_missing: r.get(8)?,
                sale_item_id: r.get(9)?,
                unit_cost: r.get(10)?,
                warranty_expires_at: r.get(11)?,
                received_at: r.get(12)?,
                sold_at: r.get(13)?,
                returned_at: r.get(14)?,
                notes: r.get(15)?,
                sync_version: r.get(16)?,
                created_at: r.get(17)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    if rows.len() != required_count {
        return Err(TransferError::Conflict {
            error_code: Some("PRODUCT_SERIAL_UNAVAILABLE"),
            message: "A selected serial number is unavailable at the transfer origin".to_string(),
            details: Some(json!({
                "requiredCount": required_count,
                "availableCount": rows.len(),
            })),
        });
    }

    for serial in &rows {
        let next_site = if deferred { from_site_id } else { to_site_id };
        let next_status = if deferred {
            "in_transit"
        } else {
            serial.status.as_str()
        };
        let next_sv = serial.sync_version.unwrap_or(0) + 1;
        let changed = tx.execute(
            "UPDATE product_serials
             SET current_site_id = ?1,
                 status = ?2,
                 sync_status = 'pending',
                 sync_version = ?3,
                 updated_at = ?4
             WHERE id = ?5
               AND tenant_id = ?6
               AND current_site_id = ?7
               AND status IN ('in_stock', 'returned')",
            params![
                next_site,
                next_status,
                next_sv,
                now,
                serial.id,
                tenant_id,
                from_site_id,
            ],
        )?;
        if changed != 1 {
            return Err(TransferError::Conflict {
                error_code: Some("PRODUCT_SERIAL_UNAVAILABLE"),
                message: "A serialized unit changed during transfer creation".to_string(),
                details: None,
            });
        }
        let bridge_id = nanoid_21();
        tx.execute(
            "INSERT INTO product_serial_transfers (
                id, tenant_id, transfer_order_item_id, product_serial_id,
                serial_number, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                bridge_id,
                tenant_id,
                transfer_order_item_id,
                serial.id,
                serial.serial_number,
                now,
            ],
        )?;
        let snap = serial_row_to_sync_json(serial, next_site, next_status, next_sv, now);
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "product_serials",
                entity_id: &serial.id,
                operation: "update",
                data: &snap,
                device_id: Some(device_id),
                idempotency_key: Some(idempotency_key),
                operation_id: Some(operation_id),
            },
        )?;
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "product_serial_transfers",
                entity_id: &bridge_id,
                operation: "create",
                data: &json!({
                    "id": bridge_id,
                    "tenantId": tenant_id,
                    "transferOrderItemId": transfer_order_item_id,
                    "productSerialId": serial.id,
                    "serialNumber": serial.serial_number,
                    "createdAt": now,
                }),
                device_id: Some(device_id),
                idempotency_key: Some(idempotency_key),
                operation_id: Some(operation_id),
            },
        )?;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn receive_transferred_product_serials_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    transfer_order_item_id: &str,
    product_id: &str,
    from_site_id: &str,
    to_site_id: &str,
    quantity: f64,
    now: &str,
    device_id: &str,
    operation_id: &str,
    idempotency_key: &str,
) -> Result<(), TransferError> {
    let Some(required_count) = is_whole_positive_count(quantity) else {
        return Err(TransferError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_QUANTITY_WHOLE_REQUIRED"),
            message: "Serialized products must be sold as whole base units".to_string(),
            details: Some(json!({ "quantity": quantity })),
        });
    };
    let rows: Vec<SerialSyncRow> = {
        let mut stmt = tx.prepare(
            "SELECT ps.id, ps.tenant_id, ps.current_site_id, ps.product_id,
                    ps.source_purchase_item_id, ps.serial_number, ps.status,
                    ps.custody_version, ps.stock_status_before_missing, ps.sale_item_id,
                    ps.unit_cost, ps.warranty_expires_at, ps.received_at, ps.sold_at,
                    ps.returned_at, ps.notes, ps.sync_version, ps.created_at
             FROM product_serial_transfers pst
             INNER JOIN product_serials ps ON pst.product_serial_id = ps.id AND ps.tenant_id = ?1
             WHERE pst.tenant_id = ?1
               AND pst.transfer_order_item_id = ?2
               AND ps.product_id = ?3
               AND ps.current_site_id = ?4
               AND ps.status = 'in_transit'",
        )?;
        stmt.query_map(
            params![tenant_id, transfer_order_item_id, product_id, from_site_id],
            |r| {
                Ok(SerialSyncRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    current_site_id: r.get(2)?,
                    product_id: r.get(3)?,
                    source_purchase_item_id: r.get(4)?,
                    serial_number: r.get(5)?,
                    status: r.get(6)?,
                    custody_version: r.get(7)?,
                    stock_status_before_missing: r.get(8)?,
                    sale_item_id: r.get(9)?,
                    unit_cost: r.get(10)?,
                    warranty_expires_at: r.get(11)?,
                    received_at: r.get(12)?,
                    sold_at: r.get(13)?,
                    returned_at: r.get(14)?,
                    notes: r.get(15)?,
                    sync_version: r.get(16)?,
                    created_at: r.get(17)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?
    };
    if rows.len() != required_count {
        return Err(TransferError::Conflict {
            error_code: Some("PRODUCT_SERIAL_UNAVAILABLE"),
            message: "Transferred serial identities no longer match the shipment".to_string(),
            details: Some(json!({
                "requiredCount": required_count,
                "availableCount": rows.len(),
            })),
        });
    }
    for serial in &rows {
        let next_sv = serial.sync_version.unwrap_or(0) + 1;
        let changed = tx.execute(
            "UPDATE product_serials
             SET current_site_id = ?1,
                 status = 'in_stock',
                 sync_status = 'pending',
                 sync_version = ?2,
                 updated_at = ?3
             WHERE id = ?4
               AND tenant_id = ?5
               AND current_site_id = ?6
               AND product_id = ?7
               AND status = 'in_transit'",
            params![
                to_site_id,
                next_sv,
                now,
                serial.id,
                tenant_id,
                from_site_id,
                product_id,
            ],
        )?;
        if changed != 1 {
            return Err(TransferError::Conflict {
                error_code: Some("PRODUCT_SERIAL_UNAVAILABLE"),
                message: "A serialized unit changed while receiving the transfer".to_string(),
                details: None,
            });
        }
        let snap = serial_row_to_sync_json(serial, to_site_id, "in_stock", next_sv, now);
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "product_serials",
                entity_id: &serial.id,
                operation: "update",
                data: &snap,
                device_id: Some(device_id),
                idempotency_key: Some(idempotency_key),
                operation_id: Some(operation_id),
            },
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn reverse_transferred_product_serials_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    transfer_order_item_id: &str,
    product_id: &str,
    from_site_id: &str,
    to_site_id: &str,
    quantity: f64,
    was_in_transit: bool,
    now: &str,
    device_id: &str,
    operation_id: &str,
    idempotency_key: &str,
) -> Result<(), TransferError> {
    let Some(required_count) = is_whole_positive_count(quantity) else {
        return Err(TransferError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_QUANTITY_WHOLE_REQUIRED"),
            message: "Serialized products must be sold as whole base units".to_string(),
            details: Some(json!({ "quantity": quantity })),
        });
    };
    let expected_site = if was_in_transit {
        from_site_id
    } else {
        to_site_id
    };
    let status_pred = if was_in_transit {
        "ps.status = 'in_transit'"
    } else {
        "ps.status IN ('in_stock', 'returned')"
    };
    let rows: Vec<SerialSyncRow> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT ps.id, ps.tenant_id, ps.current_site_id, ps.product_id,
                    ps.source_purchase_item_id, ps.serial_number, ps.status,
                    ps.custody_version, ps.stock_status_before_missing, ps.sale_item_id,
                    ps.unit_cost, ps.warranty_expires_at, ps.received_at, ps.sold_at,
                    ps.returned_at, ps.notes, ps.sync_version, ps.created_at
             FROM product_serial_transfers pst
             INNER JOIN product_serials ps ON pst.product_serial_id = ps.id AND ps.tenant_id = ?1
             WHERE pst.tenant_id = ?1
               AND pst.transfer_order_item_id = ?2
               AND ps.product_id = ?3
               AND ps.current_site_id = ?4
               AND {status_pred}"
        ))?;
        stmt.query_map(
            params![tenant_id, transfer_order_item_id, product_id, expected_site],
            |r| {
                Ok(SerialSyncRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    current_site_id: r.get(2)?,
                    product_id: r.get(3)?,
                    source_purchase_item_id: r.get(4)?,
                    serial_number: r.get(5)?,
                    status: r.get(6)?,
                    custody_version: r.get(7)?,
                    stock_status_before_missing: r.get(8)?,
                    sale_item_id: r.get(9)?,
                    unit_cost: r.get(10)?,
                    warranty_expires_at: r.get(11)?,
                    received_at: r.get(12)?,
                    sold_at: r.get(13)?,
                    returned_at: r.get(14)?,
                    notes: r.get(15)?,
                    sync_version: r.get(16)?,
                    created_at: r.get(17)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?
    };
    if rows.len() != required_count {
        return Err(TransferError::Conflict {
            error_code: Some("PRODUCT_SERIAL_UNAVAILABLE"),
            message: "Transferred serial identities are no longer available to reverse".to_string(),
            details: Some(json!({
                "requiredCount": required_count,
                "availableCount": rows.len(),
            })),
        });
    }
    let update_status_pred = if was_in_transit {
        "status = 'in_transit'"
    } else {
        "status IN ('in_stock', 'returned')"
    };
    for serial in &rows {
        let next_status = if was_in_transit {
            "in_stock"
        } else {
            serial.status.as_str()
        };
        let next_sv = serial.sync_version.unwrap_or(0) + 1;
        let changed = tx.execute(
            &format!(
                "UPDATE product_serials
                 SET current_site_id = ?1,
                     status = ?2,
                     sync_status = 'pending',
                     sync_version = ?3,
                     updated_at = ?4
                 WHERE id = ?5
                   AND tenant_id = ?6
                   AND product_id = ?7
                   AND current_site_id = ?8
                   AND {update_status_pred}"
            ),
            params![
                from_site_id,
                next_status,
                next_sv,
                now,
                serial.id,
                tenant_id,
                product_id,
                expected_site,
            ],
        )?;
        if changed != 1 {
            return Err(TransferError::Conflict {
                error_code: Some("PRODUCT_SERIAL_UNAVAILABLE"),
                message: "A serialized unit changed while reversing the transfer".to_string(),
                details: None,
            });
        }
        let snap = serial_row_to_sync_json(serial, from_site_id, next_status, next_sv, now);
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "product_serials",
                entity_id: &serial.id,
                operation: "update",
                data: &snap,
                device_id: Some(device_id),
                idempotency_key: Some(idempotency_key),
                operation_id: Some(operation_id),
            },
        )?;
    }
    Ok(())
}

// ============================================================================
// transfers.create (immediate + deferred in_transit)
// ============================================================================

#[derive(Debug, Clone)]
pub struct CreateTransferItemInput {
    pub product_id: String,
    pub quantity: f64,
    pub serial_ids: Vec<String>,
    pub lot_allocations: Vec<CreateTransferLotAllocationInput>,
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
    pub identity: CommandIdentity<'a>,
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
    pub lots: Vec<TransferDetailLot>,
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

pub fn create_transfer_tx(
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
    let clock = resolve_tenant_business_clock(conn, args.tenant_id, Utc::now())?;
    let now = clock.now_iso.clone();

    let transfer_id = nanoid_21();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, args.tenant_id, &clock, Utc::now())?;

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

    struct CollapsedLine {
        quantity: f64,
        serial_ids: Vec<String>,
        lot_order: Vec<String>,
        lot_qty_by_id: HashMap<String, f64>,
    }
    let mut collapsed_order: Vec<String> = Vec::new();
    let mut collapsed_map: HashMap<String, CollapsedLine> = HashMap::new();
    for item in args.items {
        let entry = collapsed_map
            .entry(item.product_id.clone())
            .or_insert_with(|| {
                collapsed_order.push(item.product_id.clone());
                CollapsedLine {
                    quantity: 0.0,
                    serial_ids: Vec::new(),
                    lot_order: Vec::new(),
                    lot_qty_by_id: HashMap::new(),
                }
            });
        entry.quantity = require_finite_qty(
            round_quantity(entry.quantity + item.quantity, 12),
            Some(json!({ "productId": item.product_id })),
            true,
        )?;
        entry.serial_ids.extend(item.serial_ids.iter().cloned());
        for alloc in &item.lot_allocations {
            let prev = match entry.lot_qty_by_id.get(&alloc.lot_id) {
                Some(&v) => v,
                None => {
                    entry.lot_order.push(alloc.lot_id.clone());
                    0.0
                }
            };
            let next_qty = require_finite_qty(
                round_quantity(prev + alloc.quantity, 12),
                Some(json!({ "productId": item.product_id, "lotId": alloc.lot_id })),
                true,
            )?;
            entry.lot_qty_by_id.insert(alloc.lot_id.clone(), next_qty);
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
    let mut mutated_lot_ids = Vec::new();
    let mut total_quantity = 0.0_f64;

    for pid in &collapsed_order {
        let collapsed = &collapsed_map[pid];
        let quantity = collapsed.quantity;
        let lot_allocations: Vec<CreateTransferLotAllocationInput> = collapsed
            .lot_order
            .iter()
            .map(|lid| CreateTransferLotAllocationInput {
                lot_id: lid.clone(),
                quantity: collapsed.lot_qty_by_id[lid],
            })
            .collect();
        let prod = &prod_map[pid];

        assert_service_stock_mutation_allowed(prod.tracks_stock, -quantity)?;
        if prod.tracks_serials {
            if !lot_allocations.is_empty() {
                return Err(TransferError::BadRequest {
                    error_code: Some("PRODUCT_LOT_TRACKING_REQUIRED"),
                    message: "Serialized transfers cannot include lot allocations".to_string(),
                    details: None,
                });
            }
            assert_catalog_stock_mutation_allowed(&prod.catalog_type, -quantity)?;
            if is_whole_positive_count(quantity).is_none() {
                return Err(TransferError::BadRequest {
                    error_code: Some("PRODUCT_SERIAL_QUANTITY_WHOLE_REQUIRED"),
                    message: "Serialized transfers require whole-unit quantities".to_string(),
                    details: None,
                });
            }
        } else if prod.tracks_lots {
            if !collapsed.serial_ids.is_empty() {
                return Err(TransferError::BadRequest {
                    error_code: Some("PRODUCT_SERIAL_TRACKING_REQUIRED"),
                    message: "Lot-tracked transfers cannot include serial identities".to_string(),
                    details: None,
                });
            }
            assert_catalog_stock_mutation_allowed(&prod.catalog_type, -quantity)?;
            if lot_allocations.is_empty() {
                return Err(TransferError::BadRequest {
                    error_code: Some("LOT_ALLOCATION_REQUIRED"),
                    message: "Lot-tracked transfers require exact source lot quantities"
                        .to_string(),
                    details: None,
                });
            }
        } else {
            if !collapsed.serial_ids.is_empty() {
                return Err(TransferError::BadRequest {
                    error_code: Some("PRODUCT_SERIAL_TRACKING_REQUIRED"),
                    message: "Serial identities can only be supplied for serialized products"
                        .to_string(),
                    details: None,
                });
            }
            if !lot_allocations.is_empty() {
                return Err(TransferError::BadRequest {
                    error_code: Some("PRODUCT_LOT_TRACKING_REQUIRED"),
                    message: "Lot allocations can only be supplied for lot-tracked products"
                        .to_string(),
                    details: None,
                });
            }
            assert_aggregate_stock_mutation_allowed(
                &prod.catalog_type,
                prod.tracks_stock,
                prod.tracks_lots,
                prod.tracks_serials,
                -quantity,
            )?;
        }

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
        let mut shipped_value = debit.map(|d| ValueDeltaCents {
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

        let item_id = nanoid_21();
        tx.execute(
            "INSERT INTO transfer_order_items (
                id, transfer_order_id, product_id, quantity,
                destination_resulting_balance_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                item_id,
                transfer_id,
                pid,
                quantity,
                dest_resulting_version,
                now,
            ],
        )?;

        let mut lots: Vec<TransferDetailLot> = Vec::new();
        if prod.tracks_lots {
            let (shipped_lots, lot_total_cents, lot_ids) = ship_transfer_item_lots_in_tx(
                &tx,
                args.tenant_id,
                args.from_site_id,
                args.to_site_id,
                &item_id,
                pid,
                quantity,
                &lot_allocations,
                args.defer,
                &now,
                &clock.business_date,
                args.user_id,
                args.device_id,
                args.operation_id,
                args.idempotency_key,
            )?;
            lots = shipped_lots;
            shipped_value = Some(ValueDeltaCents {
                inventory_cents: lot_total_cents,
                cogs_cents: lot_total_cents,
            });
            mutated_lot_ids.extend(lot_ids);
        }

        if prod.tracks_serials {
            assign_product_serials_to_transfer_line_in_tx(
                &tx,
                args.tenant_id,
                args.from_site_id,
                args.to_site_id,
                pid,
                &item_id,
                &collapsed.serial_ids,
                quantity,
                args.defer,
                &now,
                args.device_id,
                args.operation_id,
                args.idempotency_key,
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

        tx.execute(
            "UPDATE transfer_order_items
             SET shipped_inventory_value_cents = ?1,
                 shipped_cogs_value_cents = ?2,
                 received_inventory_value_cents = ?3,
                 received_cogs_value_cents = ?4,
                 resulting_valuation_version = ?5
             WHERE id = ?6 AND transfer_order_id = ?7",
            params![
                ship_inv_c,
                ship_cogs_c,
                recv_inv_c,
                recv_cogs_c,
                resulting_val_version,
                item_id,
                transfer_id,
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
            require_finite_qty(round_quantity(total_quantity + quantity, 3), None, true)?;
        persisted_items.push(CreatedTransferItem {
            id: item_id,
            product_id: pid.clone(),
            product_name: prod.name.clone(),
            product_sku: prod.sku.clone(),
            quantity,
            lots,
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

    let mut lot_evidence = Map::new();
    lot_evidence.insert("transferId".into(), json!(transfer_id));
    lot_evidence.insert(
        "phase".into(),
        json!(if args.defer { "ship" } else { "immediate" }),
    );
    enqueue_inventory_lot_snapshots_in_tx(
        &tx,
        args.tenant_id,
        args.device_id,
        args.operation_id,
        args.idempotency_key,
        &mutated_lot_ids,
        &lot_evidence,
    )?;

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
    complete_command_in_tx(
        &tx,
        &lookup,
        &args.identity,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

// ============================================================================
// transfers.receive (exact & discrepancy shortage receipt)
// ============================================================================

#[derive(Debug, Clone)]
pub struct ReceiveTransferLineInput {
    pub item_id: String,
    pub received_quantity: f64,
    pub lot_allocations: Option<Vec<ReceiveTransferLotAllocationInput>>,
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
    pub identity: CommandIdentity<'a>,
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

pub fn receive_transfer_tx(
    conn: &mut Connection,
    args: &ReceiveTransferArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<ReceivedTransfer, TransferError> {
    let clock = resolve_tenant_business_clock(conn, args.tenant_id, Utc::now())?;
    let now = clock.now_iso.clone();
    let normalized_discrepancy_notes: Option<String> = args
        .discrepancy_notes
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, args.tenant_id, &clock, Utc::now())?;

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

    let lot_provenance_item_ids: HashSet<String> = if items.is_empty() {
        HashSet::new()
    } else {
        let ph = (0..items.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut p: Vec<SqlValue> = vec![SqlValue::Text(args.tenant_id.to_string())];
        for item in &items {
            p.push(SqlValue::Text(item.id.clone()));
        }
        let mut lstmt = tx.prepare(&format!(
            "SELECT DISTINCT transfer_order_item_id FROM transfer_order_item_lots
             WHERE tenant_id = ?1 AND transfer_order_item_id IN ({ph})"
        ))?;
        lstmt
            .query_map(params_from_iter(p.iter()), |r| r.get(0))?
            .collect::<Result<HashSet<_>, _>>()?
    };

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
    let mut mutated_lot_ids = Vec::new();
    let mut has_discrepancy = false;
    let mut total_shipped = 0.0_f64;
    let mut total_received = 0.0_f64;

    for item in &items {
        let mut received_qty = received_by_id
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
        assert_service_stock_mutation_allowed(item.tracks_stock, received_qty)?;
        assert_lot_tracking_matches_provenance(
            item.tracks_lots,
            lot_provenance_item_ids.contains(&item.id),
            &item.id,
        )?;

        if item.tracks_serials {
            if received_qty != item.quantity {
                return Err(TransferError::BadRequest {
                    error_code: Some("PRODUCT_SERIAL_SELECTION_REQUIRED"),
                    message:
                        "Serialized transfers must be received by exact identity without quantity variance"
                            .to_string(),
                    details: None,
                });
            }
            receive_transferred_product_serials_in_tx(
                &tx,
                args.tenant_id,
                &item.id,
                &item.product_id,
                &from_site_id,
                &to_site_id,
                item.quantity,
                &now,
                args.device_id,
                args.operation_id,
                args.idempotency_key,
            )?;
        } else if item.tracks_lots {
            let requested_line = args
                .lines
                .and_then(|list| list.iter().find(|l| l.item_id == item.id));
            if let Some(rl) = requested_line
                && rl.lot_allocations.is_none()
            {
                return Err(TransferError::BadRequest {
                    error_code: Some("LOT_ALLOCATION_REQUIRED"),
                    message: "A lot-tracked receipt must confirm every shipped lot quantity"
                        .to_string(),
                    details: None,
                });
            }
            let (lot_received_qty, lot_total_cents, dest_lot_ids) =
                receive_transfer_item_lots_in_tx(
                    &tx,
                    args.tenant_id,
                    &to_site_id,
                    &item.id,
                    &item.product_id,
                    requested_line.and_then(|rl| rl.lot_allocations.as_deref()),
                    &now,
                    &clock.business_date,
                    args.user_id,
                    args.device_id,
                    args.operation_id,
                    args.idempotency_key,
                )?;
            if (lot_received_qty - received_qty).abs() > QUANTITY_EPSILON {
                return Err(TransferError::BadRequest {
                    error_code: Some("LOT_ALLOCATION_QUANTITY_MISMATCH"),
                    message:
                        "Received lot quantities must equal the transfer line receipt quantity"
                            .to_string(),
                    details: Some(json!({
                        "itemId": item.id,
                        "allocated": lot_received_qty,
                        "required": received_qty,
                    })),
                });
            }
            received_qty = lot_received_qty;
            received_val = Some(ValueDeltaCents {
                inventory_cents: lot_total_cents,
                cogs_cents: lot_total_cents,
            });
            mutated_lot_ids.extend(dest_lot_ids);
        } else {
            assert_aggregate_stock_mutation_allowed(
                &item.catalog_type,
                item.tracks_stock,
                item.tracks_lots,
                item.tracks_serials,
                received_qty,
            )?;
        }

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
    let audited_shipped = round_quantity(total_shipped, 3);
    let audited_received = round_quantity(total_received, 3);
    let shortage_qty = round_quantity(audited_shipped - audited_received, 3);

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

    let mut lot_evidence = Map::new();
    lot_evidence.insert("transferId".into(), json!(args.transfer_id));
    lot_evidence.insert("phase".into(), json!("receive"));
    enqueue_inventory_lot_snapshots_in_tx(
        &tx,
        args.tenant_id,
        args.device_id,
        args.operation_id,
        args.idempotency_key,
        &mutated_lot_ids,
        &lot_evidence,
    )?;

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
    complete_command_in_tx(
        &tx,
        &lookup,
        &args.identity,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

// ============================================================================
// transfers.void (reverses in_transit or completed)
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
    pub identity: CommandIdentity<'a>,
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

pub fn void_transfer_tx(
    conn: &mut Connection,
    args: &VoidTransferArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<VoidedTransfer, TransferError> {
    let clock = resolve_tenant_business_clock(conn, args.tenant_id, Utc::now())?;
    let now = clock.now_iso.clone();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, args.tenant_id, &clock, Utc::now())?;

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
        dest_resulting_balance_version: Option<i64>,
        tracks_stock: bool,
        tracks_lots: bool,
        tracks_serials: bool,
        catalog_type: String,
    }
    let mut stmt = tx.prepare(
        "SELECT toi.id, toi.product_id, toi.quantity, toi.received_quantity,
                toi.shipped_inventory_value_cents, toi.shipped_cogs_value_cents,
                toi.received_inventory_value_cents, toi.received_cogs_value_cents,
                toi.resulting_valuation_version, toi.destination_resulting_balance_version,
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
                dest_resulting_balance_version: r.get(9)?,
                tracks_stock: r.get::<_, i64>(10)? != 0,
                tracks_lots: r.get::<_, i64>(11)? != 0,
                tracks_serials: r.get::<_, i64>(12)? != 0,
                catalog_type: r.get(13)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let lot_provenance_item_ids: HashSet<String> = if raw_lines.is_empty() {
        HashSet::new()
    } else {
        let ph = (0..raw_lines.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut p: Vec<SqlValue> = vec![SqlValue::Text(args.tenant_id.to_string())];
        for item in &raw_lines {
            p.push(SqlValue::Text(item.id.clone()));
        }
        let mut lstmt = tx.prepare(&format!(
            "SELECT DISTINCT transfer_order_item_id FROM transfer_order_item_lots
             WHERE tenant_id = ?1 AND transfer_order_item_id IN ({ph})"
        ))?;
        lstmt
            .query_map(params_from_iter(p.iter()), |r| r.get(0))?
            .collect::<Result<HashSet<_>, _>>()?
    };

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
            let dest_row: Option<(f64, i64)> = tx
                .query_row(
                    "SELECT on_hand, version FROM inventory_balances
                     WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                    params![args.tenant_id, transfer.to_site_id, item.product_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let available = require_finite_qty(
                dest_row.map(|(oh, _)| oh).unwrap_or(0.0),
                Some(json!({ "productId": item.product_id, "siteId": transfer.to_site_id })),
                false,
            )?;
            let Some((_, dest_ver)) = dest_row else {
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
            };
            if available + QUANTITY_EPSILON < item.destination_debit {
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
            if lot_provenance_item_ids.contains(&item.id)
                && item.dest_resulting_balance_version != Some(dest_ver)
            {
                return Err(TransferError::Conflict {
                    error_code: Some("TRANSFER_VOID_INSUFFICIENT_STOCK"),
                    message: "Destination stock changed after the exact-lot transfer".to_string(),
                    details: Some(json!({
                        "transferId": args.transfer_id,
                        "productId": item.product_id,
                        "expectedBalanceVersion": item.dest_resulting_balance_version,
                        "currentBalanceVersion": dest_ver,
                    })),
                });
            }
            validated_dest_on_hand.insert(item.product_id.clone(), available);
        }
    }

    let mut reversed_items = Vec::with_capacity(raw_lines.len());
    let mut movement_ids = Vec::new();
    let mut mutated_lot_ids = Vec::new();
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

        assert_service_stock_mutation_allowed(
            item.tracks_stock,
            origin_credit.max(item.destination_debit),
        )?;
        assert_lot_tracking_matches_provenance(
            item.tracks_lots,
            lot_provenance_item_ids.contains(&item.id),
            &item.id,
        )?;

        if item.tracks_serials {
            if !was_in_transit && item.destination_debit != item.quantity {
                return Err(TransferError::Conflict {
                    error_code: Some("PRODUCT_SERIAL_UNAVAILABLE"),
                    message: "Serialized transfer history cannot contain a quantity discrepancy"
                        .to_string(),
                    details: None,
                });
            }
            reverse_transferred_product_serials_in_tx(
                &tx,
                args.tenant_id,
                &item.id,
                &item.product_id,
                &transfer.from_site_id,
                &transfer.to_site_id,
                item.quantity,
                was_in_transit,
                &now,
                args.device_id,
                args.operation_id,
                args.idempotency_key,
            )?;
        } else if item.tracks_lots {
            let lot_ids = void_transfer_item_lots_in_tx(
                &tx,
                args.tenant_id,
                &transfer.from_site_id,
                &transfer.to_site_id,
                &item.id,
                &item.product_id,
                was_in_transit,
                &now,
                &clock.business_date,
                args.user_id,
            )?;
            mutated_lot_ids.extend(lot_ids);
        } else if origin_credit > 0.0 {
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

    let mut lot_evidence = Map::new();
    lot_evidence.insert("transferId".into(), json!(args.transfer_id));
    lot_evidence.insert("phase".into(), json!("void"));
    enqueue_inventory_lot_snapshots_in_tx(
        &tx,
        args.tenant_id,
        args.device_id,
        args.operation_id,
        args.idempotency_key,
        &mutated_lot_ids,
        &lot_evidence,
    )?;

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
    complete_command_in_tx(
        &tx,
        &lookup,
        &args.identity,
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
