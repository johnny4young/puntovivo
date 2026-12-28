//! Wave 5 inventory reads and transactional stock mutations:
//! - `inventory.listEntries`
//! - `inventory.adjustStock`
//! - `inventory.createMovement`
//! - `inventory.recordEntry`
//!
//! Mirrors `packages/server/src/application/inventory/{adjustInventoryStock,createInventoryMovement,recordInventoryEntry}.ts`,
//! `services/inventory-balances/apply-delta.ts`, `services/product-valuation.ts`,
//! and `services/rebase-product-valuation.ts`.

use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::idempotency::{IdempotencyLookup, complete_idempotency_key};
use crate::money::round_money;
use crate::sales_create::allocate_inventory_value_cents;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::wave4::InventoryMovementDetail;
use crate::{DbError, nanoid_21, now_iso_utc};

const QUANTITY_EPSILON: f64 = 1e-6;
const STOCK_EPSILON: f64 = 1e-9;

/// Exact match of JS `roundQuantity(value, decimalPlaces)` (`Math.round(v * factor) / factor`).
pub fn round_quantity(value: f64, decimal_places: i32) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let factor = 10_f64.powi(decimal_places);
    let rounded = (value * factor + 0.5).floor() / factor;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn is_zero_stock(value: f64) -> bool {
    value.abs() <= STOCK_EPSILON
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

fn from_cents_f64(cents: i128) -> Result<f64, InventoryWriteError> {
    if cents.abs() > 9_007_199_254_740_991 {
        return Err(InventoryWriteError::ValueInvalid(
            "Inventory value exceeds the exact cent range".to_string(),
        ));
    }
    let result = round_money(cents as f64 / 100.0);
    if to_cents_i128(result) != Some(cents) {
        return Err(InventoryWriteError::ValueInvalid(
            "Inventory cents cannot round-trip exactly".to_string(),
        ));
    }
    Ok(result)
}

fn legacy_inventory_value_cents(
    quantity: f64,
    unit_cost: f64,
) -> Result<i128, InventoryWriteError> {
    if !quantity.is_finite() || !unit_cost.is_finite() || unit_cost < 0.0 {
        return Err(InventoryWriteError::ValueInvalid(
            "Invalid legacy inventory basis".to_string(),
        ));
    }
    let rounded = round_money(quantity * unit_cost);
    to_cents_i128(rounded).ok_or_else(|| {
        InventoryWriteError::ValueInvalid(
            "Inventory value exceeds the exact cent range".to_string(),
        )
    })
}

// ============================================================================
// Errors
// ============================================================================

#[derive(Debug)]
pub enum InventoryWriteError {
    NotFound(String),
    BadRequest {
        error_code: Option<&'static str>,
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
    },
    ValueInvalid(String),
    Db(DbError),
}

impl From<DbError> for InventoryWriteError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for InventoryWriteError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

// ============================================================================
// inventory.listEntries
// ============================================================================

#[derive(Debug, Clone)]
pub struct ListEntriesInput {
    pub page: i64,
    pub per_page: i64,
    pub product_id: Option<String>,
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitialInventoryEntryItem {
    pub id: String,
    pub tenant_id: String,
    pub product_id: String,
    pub unit_id: String,
    pub site_id: Option<String>,
    pub mode: String,
    pub quantity: f64,
    pub unit_equivalence: f64,
    pub normalized_quantity: f64,
    pub cost: f64,
    pub previous_stock: f64,
    pub new_stock: f64,
    pub notes: Option<String>,
    pub created_by: String,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
    pub product_name: String,
    pub product_sku: String,
    pub unit_name: String,
    pub unit_abbreviation: String,
    pub site_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListEntriesResponse {
    pub items: Vec<InitialInventoryEntryItem>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

fn append_entries_where(
    tenant_id: &str,
    paired_site_id: Option<&str>,
    input: &ListEntriesInput,
    params_out: &mut Vec<SqlValue>,
) -> String {
    params_out.push(SqlValue::Text(tenant_id.to_string()));
    let mut clauses = vec![format!("ii.tenant_id = ?{}", params_out.len())];
    if let Some(site_id) = paired_site_id {
        params_out.push(SqlValue::Text(site_id.to_string()));
        clauses.push(format!("ii.site_id = ?{}", params_out.len()));
    }
    if let Some(ref pid) = input.product_id {
        params_out.push(SqlValue::Text(pid.clone()));
        clauses.push(format!("ii.product_id = ?{}", params_out.len()));
    }
    if let Some(ref mode) = input.mode {
        params_out.push(SqlValue::Text(mode.clone()));
        clauses.push(format!("ii.mode = ?{}", params_out.len()));
    }
    clauses.join(" AND ")
}

fn map_initial_entry_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<InitialInventoryEntryItem> {
    Ok(InitialInventoryEntryItem {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        product_id: r.get(2)?,
        unit_id: r.get(3)?,
        site_id: r.get(4)?,
        mode: r.get(5)?,
        quantity: r.get(6)?,
        unit_equivalence: r.get(7)?,
        normalized_quantity: r.get(8)?,
        cost: r.get(9)?,
        previous_stock: r.get(10)?,
        new_stock: r.get(11)?,
        notes: r.get(12)?,
        created_by: r.get(13)?,
        sync_status: r.get(14)?,
        sync_version: r.get(15)?,
        created_at: r.get(16)?,
        product_name: r.get(17)?,
        product_sku: r.get(18)?,
        unit_name: r.get(19)?,
        unit_abbreviation: r.get(20)?,
        site_name: r.get(21)?,
    })
}

pub fn list_inventory_entries(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    input: &ListEntriesInput,
) -> Result<ListEntriesResponse, DbError> {
    let offset = (input.page - 1) * input.per_page;

    let mut item_params = Vec::new();
    let where_items = append_entries_where(tenant_id, paired_site_id, input, &mut item_params);
    item_params.push(SqlValue::Integer(input.per_page));
    let lim_idx = item_params.len();
    item_params.push(SqlValue::Integer(offset));
    let off_idx = item_params.len();

    let mut stmt = conn.prepare(&format!(
        "SELECT
            ii.id, ii.tenant_id, ii.product_id, ii.unit_id, ii.site_id, ii.mode,
            ii.quantity, ii.unit_equivalence, ii.normalized_quantity, ii.cost,
            ii.previous_stock, ii.new_stock, ii.notes, ii.created_by,
            ii.sync_status, ii.sync_version, ii.created_at,
            p.name, p.sku, u.name, u.abbreviation, s.name
         FROM initial_inventory ii
         INNER JOIN products p ON ii.product_id = p.id
         INNER JOIN units u ON ii.unit_id = u.id
         LEFT JOIN sites s ON ii.site_id = s.id
         WHERE {where_items}
         ORDER BY ii.created_at DESC
         LIMIT ?{lim_idx} OFFSET ?{off_idx}"
    ))?;
    let items = stmt
        .query_map(params_from_iter(item_params.iter()), map_initial_entry_row)?
        .collect::<Result<Vec<_>, _>>()?;

    let mut count_params = Vec::new();
    let where_count = append_entries_where(tenant_id, paired_site_id, input, &mut count_params);
    let total_items: i64 = conn.query_row(
        &format!("SELECT count(*) FROM initial_inventory ii WHERE {where_count}"),
        params_from_iter(count_params.iter()),
        |r| r.get(0),
    )?;
    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(ListEntriesResponse {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

// ============================================================================
// Shared transactional helpers: stock, site, valuation, product row JSON
// ============================================================================

fn get_product_stock_total_in_tx(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
) -> Result<f64, DbError> {
    let total: Option<f64> = conn
        .query_row(
            "SELECT total FROM product_stock_totals WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
            params![tenant_id, product_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(total.unwrap_or(0.0))
}

fn get_site_on_hand_in_tx(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
) -> Result<f64, DbError> {
    let on_hand: Option<f64> = conn
        .query_row(
            "SELECT on_hand FROM inventory_balances
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
            params![tenant_id, site_id, product_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(on_hand.unwrap_or(0.0))
}

fn get_primary_site_id(conn: &Connection, tenant_id: &str) -> Result<Option<String>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id FROM sites WHERE tenant_id = ?1 AND is_active = 1
             ORDER BY created_at ASC, id ASC LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?)
}

fn resolve_write_site_id_or_reject_multi_site(
    conn: &Connection,
    tenant_id: &str,
    preferred_site_id: Option<&str>,
    paired_site_id: Option<&str>,
) -> Result<Option<String>, InventoryWriteError> {
    if let Some(psid) = paired_site_id {
        if let Some(pref) = preferred_site_id
            && pref != psid
        {
            return Err(InventoryWriteError::Forbidden {
                error_code: "DEVICE_PAIRED_SITE_MISMATCH",
                message: "This terminal is paired to a different site and cannot operate on the requested site".to_string(),
            });
        }
        return Ok(Some(psid.to_string()));
    }
    if let Some(pref) = preferred_site_id {
        return Ok(Some(pref.to_string()));
    }
    let mut stmt = conn.prepare(
        "SELECT id FROM sites WHERE tenant_id = ?1 AND is_active = 1 ORDER BY name ASC LIMIT 2",
    )?;
    let active_sites: Vec<String> = stmt
        .query_map(params![tenant_id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if active_sites.len() > 1 {
        return Err(InventoryWriteError::BadRequest {
            error_code: Some("SITE_HEADER_REQUIRED"),
            message: "An explicit active x-site-id header is required for multi-site tenants"
                .to_string(),
            details: None,
        });
    }
    Ok(active_sites.into_iter().next())
}

fn assert_active_site_in_tenant(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    not_found_msg: &str,
) -> Result<(), InventoryWriteError> {
    let row: Option<i64> = conn
        .query_row(
            "SELECT is_active FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![site_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    match row {
        Some(active) if active != 0 => Ok(()),
        _ => Err(InventoryWriteError::BadRequest {
            error_code: None,
            message: not_found_msg.to_string(),
            details: None,
        }),
    }
}

fn assert_aggregate_stock_mutation_allowed(
    catalog_type: &str,
    tracks_stock: bool,
    tracks_lots: bool,
    tracks_serials: bool,
    delta: f64,
) -> Result<(), InventoryWriteError> {
    if is_zero_stock(delta) {
        return Ok(());
    }
    if catalog_type == "variant_parent" {
        return Err(InventoryWriteError::BadRequest {
            error_code: Some("PRODUCT_VARIANT_PARENT_NOT_SELLABLE"),
            message: "A variant matrix parent cannot hold stock".to_string(),
            details: None,
        });
    }
    if !tracks_stock {
        return Err(InventoryWriteError::BadRequest {
            error_code: Some("PRODUCT_SERVICE_STOCK_NOT_TRACKED"),
            message: "A service item does not manage inventory and cannot receive stock"
                .to_string(),
            details: None,
        });
    }
    if tracks_lots {
        return Err(InventoryWriteError::BadRequest {
            error_code: Some("PRODUCT_LOT_TRACKING_STOCK_MANAGED"),
            message: "Lot-tracked stock must be changed through lot-aware inventory operations"
                .to_string(),
            details: None,
        });
    }
    if tracks_serials {
        return Err(InventoryWriteError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_TRACKING_STOCK_MANAGED"),
            message: "Serialized stock must be changed through serial-aware inventory operations"
                .to_string(),
            details: None,
        });
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct ProductValuationState {
    tenant_id: String,
    product_id: String,
    quantity: f64,
    inventory_value_cents: i128,
    cogs_value_cents: i128,
    initial_cost: f64,
    cost: f64,
    version: i64,
    stored_inventory_cents: Option<i64>,
    stored_cogs_cents: Option<i64>,
    stored_quantity: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
struct ValueDeltaCents {
    inventory_cents: i128,
    cogs_cents: i128,
}

fn stale_valuation_err() -> InventoryWriteError {
    InventoryWriteError::Conflict {
        error_code: "INVENTORY_VALUE_CHANGED",
        message: "Inventory valuation changed or lacks an exact quantity basis".to_string(),
    }
}

fn read_product_valuation(
    tx: &Transaction<'_>,
    tenant_id: &str,
    product_id: &str,
) -> Result<Option<ProductValuationState>, InventoryWriteError> {
    struct RowData {
        initial_cost: f64,
        cost: f64,
        tracks_lots: bool,
        tracks_serials: bool,
        inventory_value_cents: Option<i64>,
        cogs_value_cents: Option<i64>,
        valuation_quantity: Option<f64>,
        valuation_version: i64,
    }
    let row = tx
        .query_row(
            "SELECT initial_cost, cost, tracks_lots, tracks_serials,
                    inventory_value_cents, cogs_value_cents, valuation_quantity, valuation_version
             FROM products WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, product_id],
            |r| {
                Ok(RowData {
                    initial_cost: r.get(0)?,
                    cost: r.get(1)?,
                    tracks_lots: r.get::<_, i64>(2)? != 0,
                    tracks_serials: r.get::<_, i64>(3)? != 0,
                    inventory_value_cents: r.get(4)?,
                    cogs_value_cents: r.get(5)?,
                    valuation_quantity: r.get(6)?,
                    valuation_version: r.get(7)?,
                })
            },
        )
        .optional()?;

    let Some(row) = row else {
        return Ok(None);
    };
    if row.tracks_lots || row.tracks_serials {
        return Ok(None);
    }

    let quantity = round_quantity(
        get_product_stock_total_in_tx(tx, tenant_id, product_id)?,
        12,
    );
    if !quantity.is_finite() {
        return Err(InventoryWriteError::Conflict {
            error_code: "INVENTORY_QUANTITY_OUT_OF_RANGE",
            message: "Global physical stock exceeds the supported quantity range".to_string(),
        });
    }

    let adopted = row.inventory_value_cents.is_some()
        || row.cogs_value_cents.is_some()
        || row.valuation_quantity.is_some();
    if adopted
        && (row.inventory_value_cents.is_none()
            || row.cogs_value_cents.is_none()
            || row.valuation_quantity != Some(quantity))
    {
        return Err(stale_valuation_err());
    }

    let inv_cents = match row.inventory_value_cents {
        Some(c) => i128::from(c),
        None => legacy_inventory_value_cents(quantity, row.initial_cost)?,
    };
    let cogs_cents = match row.cogs_value_cents {
        Some(c) => i128::from(c),
        None => legacy_inventory_value_cents(quantity, row.cost)?,
    };

    Ok(Some(ProductValuationState {
        tenant_id: tenant_id.to_string(),
        product_id: product_id.to_string(),
        quantity,
        inventory_value_cents: inv_cents,
        cogs_value_cents: cogs_cents,
        initial_cost: row.initial_cost,
        cost: row.cost,
        version: row.valuation_version,
        stored_inventory_cents: row.inventory_value_cents,
        stored_cogs_cents: row.cogs_value_cents,
        stored_quantity: row.valuation_quantity,
    }))
}

fn debit_value_cents(
    pool_cents: i128,
    quantity: f64,
    debit: f64,
    unit_cost: f64,
) -> Result<i128, InventoryWriteError> {
    if quantity <= 0.0 {
        return legacy_inventory_value_cents(debit, unit_cost);
    }
    if debit <= quantity {
        return allocate_inventory_value_cents(pool_cents, quantity, debit).ok_or_else(|| {
            InventoryWriteError::ValueInvalid("Inventory value allocation failed".to_string())
        });
    }
    let excess = round_quantity(debit - quantity, 12);
    let excess_cents = legacy_inventory_value_cents(excess, unit_cost)?;
    Ok(pool_cents + excess_cents)
}

fn plan_product_value_delta(
    state: &ProductValuationState,
    delta: f64,
) -> Result<ValueDeltaCents, InventoryWriteError> {
    if delta < 0.0 {
        let debit = -delta;
        Ok(ValueDeltaCents {
            inventory_cents: -debit_value_cents(
                state.inventory_value_cents,
                state.quantity,
                debit,
                state.initial_cost,
            )?,
            cogs_cents: -debit_value_cents(
                state.cogs_value_cents,
                state.quantity,
                debit,
                state.cost,
            )?,
        })
    } else {
        Ok(ValueDeltaCents {
            inventory_cents: legacy_inventory_value_cents(delta, state.initial_cost)?,
            cogs_cents: legacy_inventory_value_cents(delta, state.cost)?,
        })
    }
}

fn apply_product_value_delta(
    tx: &Transaction<'_>,
    before: &ProductValuationState,
    quantity_delta: f64,
    values: ValueDeltaCents,
) -> Result<ValueDeltaCents, InventoryWriteError> {
    let quantity = round_quantity(before.quantity + quantity_delta, 12);
    let current_total = round_quantity(
        get_product_stock_total_in_tx(tx, &before.tenant_id, &before.product_id)?,
        12,
    );
    if current_total != quantity {
        return Err(stale_valuation_err());
    }
    let next_inv = before.inventory_value_cents + values.inventory_cents;
    let next_cogs = before.cogs_value_cents + values.cogs_cents;
    // Validate exact cent round-trip
    let _ = from_cents_f64(next_inv)?;
    let _ = from_cents_f64(next_cogs)?;
    if quantity == 0.0 && (next_inv != 0 || next_cogs != 0) {
        return Err(stale_valuation_err());
    }

    let next_inv_i64 = i64::try_from(next_inv).map_err(|_| {
        InventoryWriteError::ValueInvalid("Inventory cents overflow i64".to_string())
    })?;
    let next_cogs_i64 = i64::try_from(next_cogs)
        .map_err(|_| InventoryWriteError::ValueInvalid("COGS cents overflow i64".to_string()))?;

    let mut sql_params: Vec<SqlValue> = vec![
        SqlValue::Integer(next_inv_i64),
        SqlValue::Integer(next_cogs_i64),
        SqlValue::Real(quantity),
        SqlValue::Integer(before.version + 1),
        SqlValue::Text(before.tenant_id.clone()),
        SqlValue::Text(before.product_id.clone()),
        SqlValue::Integer(before.version),
    ];

    let inv_pred = match before.stored_inventory_cents {
        Some(v) => {
            sql_params.push(SqlValue::Integer(v));
            format!("inventory_value_cents = ?{}", sql_params.len())
        }
        None => "inventory_value_cents IS NULL".to_string(),
    };
    let cogs_pred = match before.stored_cogs_cents {
        Some(v) => {
            sql_params.push(SqlValue::Integer(v));
            format!("cogs_value_cents = ?{}", sql_params.len())
        }
        None => "cogs_value_cents IS NULL".to_string(),
    };
    let qty_pred = match before.stored_quantity {
        Some(v) => {
            sql_params.push(SqlValue::Real(v));
            format!("valuation_quantity = ?{}", sql_params.len())
        }
        None => "valuation_quantity IS NULL".to_string(),
    };

    let changed = tx.execute(
        &format!(
            "UPDATE products
             SET inventory_value_cents = ?1,
                 cogs_value_cents = ?2,
                 valuation_quantity = ?3,
                 valuation_version = ?4
             WHERE tenant_id = ?5
               AND id = ?6
               AND valuation_version = ?7
               AND {inv_pred}
               AND {cogs_pred}
               AND {qty_pred}"
        ),
        params_from_iter(sql_params.iter()),
    )?;
    if changed != 1 {
        return Err(stale_valuation_err());
    }
    Ok(values)
}

#[allow(clippy::too_many_arguments)]
fn prepare_product_receipt_in_tx(
    tx: &Transaction<'_>,
    before: Option<&ProductValuationState>,
    receipt_quantity: f64,
    receipt_value_cents: i128,
    inventory_basis: f64,
    cogs_basis: f64,
    actor_id: &str,
    reference_id: &str,
    operation_id: Option<&str>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<(), InventoryWriteError> {
    let Some(before) = before else {
        return Ok(());
    };
    if before.quantity >= 0.0 || receipt_quantity <= 0.0 {
        if before.stored_inventory_cents.is_none() {
            apply_product_value_delta(
                tx,
                before,
                0.0,
                ValueDeltaCents {
                    inventory_cents: 0,
                    cogs_cents: 0,
                },
            )?;
        }
        return Ok(());
    }

    let shortfall = -before.quantity;
    let covered = shortfall <= receipt_quantity;
    let uncovered = round_quantity(shortfall - receipt_quantity, 12);

    let target_for_basis = |basis: f64| -> Result<i128, InventoryWriteError> {
        if covered {
            let alloc =
                allocate_inventory_value_cents(receipt_value_cents, receipt_quantity, shortfall)
                    .ok_or_else(|| {
                        InventoryWriteError::ValueInvalid(
                            "Receipt shortfall allocation failed".to_string(),
                        )
                    })?;
            Ok(-alloc)
        } else {
            let extra = legacy_inventory_value_cents(uncovered, basis)?;
            Ok(-(receipt_value_cents + extra))
        }
    };

    let target_inv = target_for_basis(inventory_basis)?;
    let target_cogs = target_for_basis(cogs_basis)?;
    let delta = ValueDeltaCents {
        inventory_cents: target_inv - before.inventory_value_cents,
        cogs_cents: target_cogs - before.cogs_value_cents,
    };

    apply_product_value_delta(tx, before, 0.0, delta)?;
    if delta.inventory_cents == 0 && delta.cogs_cents == 0 {
        return Ok(());
    }

    let before_val = json!({
        "quantity": before.quantity,
        "initialCost": before.initial_cost,
        "cost": before.cost,
        "inventoryValueCents": before.inventory_value_cents as i64,
        "cogsValueCents": before.cogs_value_cents as i64,
    });
    let after_val = json!({
        "quantity": before.quantity,
        "initialCost": before.initial_cost,
        "cost": before.cost,
        "inventoryValueCents": target_inv as i64,
        "cogsValueCents": target_cogs as i64,
    });
    let meta_val = json!({
        "source": "inventory_entry",
        "referenceId": reference_id,
        "inventoryDeltaCents": delta.inventory_cents as i64,
        "cogsDeltaCents": delta.cogs_cents as i64,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: &before.tenant_id,
            actor_id,
            action: "inventory.revalue",
            resource_type: "product",
            resource_id: &before.product_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id,
            created_at: None,
        },
    )?;

    Ok(())
}

fn sync_catalog_cost_from_pools_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    product_id: &str,
    now: &str,
) -> Result<(), InventoryWriteError> {
    struct PoolCostRow {
        cur_cost: f64,
        cur_initial_cost: f64,
        inv_cents: Option<i64>,
        cogs_cents: Option<i64>,
        quantity: Option<f64>,
    }
    let row = tx
        .query_row(
            "SELECT cost, initial_cost, inventory_value_cents, cogs_value_cents, valuation_quantity
             FROM products WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, product_id],
            |r| {
                Ok(PoolCostRow {
                    cur_cost: r.get(0)?,
                    cur_initial_cost: r.get(1)?,
                    inv_cents: r.get(2)?,
                    cogs_cents: r.get(3)?,
                    quantity: r.get(4)?,
                })
            },
        )
        .optional()?;
    let Some(PoolCostRow {
        cur_cost,
        cur_initial_cost,
        inv_cents: Some(inv_cents),
        cogs_cents: Some(cogs_cents),
        quantity: Some(quantity),
    }) = row
    else {
        return Ok(());
    };
    if quantity <= 0.0 {
        return Ok(());
    }
    let cost = round_money(from_cents_f64(i128::from(cogs_cents))? / quantity);
    let initial_cost = round_money(from_cents_f64(i128::from(inv_cents))? / quantity);
    if cost == cur_cost && initial_cost == cur_initial_cost {
        return Ok(());
    }
    tx.execute(
        "UPDATE products
         SET cost = ?1,
             initial_cost = ?2,
             version = version + 1,
             sync_status = 'pending',
             sync_version = coalesce(sync_version, 0) + 1,
             updated_at = ?3
         WHERE tenant_id = ?4 AND id = ?5",
        params![cost, initial_cost, now, tenant_id, product_id],
    )?;
    Ok(())
}

fn ensure_primary_inventory_balance_snapshot(
    tx: &Transaction<'_>,
    tenant_id: &str,
    product_id: &str,
    now: &str,
) -> Result<(), DbError> {
    let Some(primary_site_id) = get_primary_site_id(tx, tenant_id)? else {
        return Ok(());
    };
    tx.execute(
        "INSERT INTO inventory_balances
            (id, tenant_id, site_id, product_id, on_hand, reserved, version, sync_status, sync_version, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, 0, 0, 0, 'pending', 0, ?5, ?5)
         ON CONFLICT(tenant_id, site_id, product_id) DO NOTHING",
        params![nanoid_21(), tenant_id, primary_site_id, product_id, now],
    )?;
    Ok(())
}

/// Mirrors `applyInventoryBalanceDelta` from `services/inventory-balances/apply-delta.ts`.
/// Returns `(inventory_value_delta_cents, cogs_value_delta_cents)` for movement freezing.
#[allow(clippy::too_many_arguments)]
fn apply_inventory_balance_delta_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    delta: f64,
    initial_on_hand_if_missing: f64,
    explicit_value_delta: Option<ValueDeltaCents>,
    now: &str,
) -> Result<(Option<i64>, Option<i64>), InventoryWriteError> {
    if !delta.is_finite() {
        return Err(InventoryWriteError::BadRequest {
            error_code: Some("INVENTORY_QUANTITY_OUT_OF_RANGE"),
            message: "Inventory delta must be finite".to_string(),
            details: None,
        });
    }
    if delta == 0.0 {
        return Ok((Some(0), Some(0)));
    }

    let prod_flags: Option<(String, bool, bool, bool)> = tx
        .query_row(
            "SELECT catalog_type, tracks_stock, tracks_lots, tracks_serials
             FROM products WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, product_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, i64>(1)? != 0,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, i64>(3)? != 0,
                ))
            },
        )
        .optional()?;
    if let Some((catalog_type, tracks_stock, tracks_lots, tracks_serials)) = prod_flags {
        assert_aggregate_stock_mutation_allowed(
            &catalog_type,
            tracks_stock,
            tracks_lots,
            tracks_serials,
            delta,
        )?;
    }

    if !initial_on_hand_if_missing.is_finite() {
        return Err(InventoryWriteError::Conflict {
            error_code: "INVENTORY_QUANTITY_OUT_OF_RANGE",
            message: "Inventory opening balance must be finite".to_string(),
        });
    }
    if !round_quantity(initial_on_hand_if_missing + delta, 12).is_finite() {
        return Err(InventoryWriteError::BadRequest {
            error_code: Some("INVENTORY_QUANTITY_OUT_OF_RANGE"),
            message: "Inventory operation would produce a non-finite opening balance".to_string(),
            details: None,
        });
    }

    tx.execute(
        "INSERT INTO inventory_balances
            (id, tenant_id, site_id, product_id, on_hand, reserved, version, sync_status, sync_version, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 'pending', 0, ?6, ?6)
         ON CONFLICT(tenant_id, site_id, product_id) DO NOTHING",
        params![
            nanoid_21(),
            tenant_id,
            site_id,
            product_id,
            initial_on_hand_if_missing,
            now
        ],
    )?;

    let existing_on_hand: Option<f64> = tx
        .query_row(
            "SELECT on_hand FROM inventory_balances
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
            params![tenant_id, site_id, product_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(ex) = existing_on_hand
        && !ex.is_finite()
    {
        return Err(InventoryWriteError::Conflict {
            error_code: "INVENTORY_QUANTITY_OUT_OF_RANGE",
            message: "Stored inventory balance must be finite".to_string(),
        });
    }

    let previous_on_hand = existing_on_hand.unwrap_or(initial_on_hand_if_missing);
    let raw_next = previous_on_hand + delta;
    let next_on_hand = round_quantity(
        if raw_next.abs() <= QUANTITY_EPSILON {
            0.0
        } else {
            raw_next
        },
        12,
    );
    let effective_delta = round_quantity(next_on_hand - previous_on_hand, 12);
    if !next_on_hand.is_finite() {
        return Err(InventoryWriteError::BadRequest {
            error_code: Some("INVENTORY_QUANTITY_OUT_OF_RANGE"),
            message: "Inventory operation would produce a non-finite balance".to_string(),
            details: None,
        });
    }

    let valuation_before = read_product_valuation(tx, tenant_id, product_id)?;
    tx.execute(
        "UPDATE inventory_balances
         SET on_hand = ?1,
             sync_status = 'pending',
             version = version + 1,
             updated_at = ?2
         WHERE tenant_id = ?3 AND site_id = ?4 AND product_id = ?5",
        params![next_on_hand, now, tenant_id, site_id, product_id],
    )?;

    match valuation_before {
        Some(before) => {
            let val_delta = match explicit_value_delta {
                Some(v) => v,
                None => plan_product_value_delta(&before, effective_delta)?,
            };
            let applied = apply_product_value_delta(tx, &before, effective_delta, val_delta)?;
            Ok((
                Some(applied.inventory_cents as i64),
                Some(applied.cogs_cents as i64),
            ))
        }
        None => Ok((None, None)),
    }
}

/// Reads the full Drizzle `products` row as JSON (camelCase keys matching `db.select().from(products)`),
/// optionally attaching `stock` for `adjustStock` responses.
fn read_raw_product_json(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
    include_derived_stock: bool,
) -> Result<Option<Value>, DbError> {
    let row = conn
        .query_row(
            "SELECT
                id, tenant_id, name, sku, description, category_id,
                price, price2, price3, cost,
                margin_percent1, margin_percent2, margin_percent3,
                margin_amount1, margin_amount2, margin_amount3,
                tax_rate, tax_kind, vat_rate_id, provider_id, location_id,
                initial_cost, inventory_value_cents, cogs_value_cents,
                valuation_quantity, valuation_version, currency_code,
                min_stock, sell_by_fraction, fraction_step, fraction_minimum,
                tracks_stock, tracks_lots, tracks_serials,
                is_returnable_container, returnable_deposit_amount,
                catalog_type, variant_parent_id, variant_axes, variant_values,
                variant_signature, is_active, barcode, image_url,
                embedding, embedding_model, embedded_at,
                version, sync_status, sync_version, created_at, updated_at
             FROM products
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![product_id, tenant_id],
            |r| {
                let mut m = Map::new();
                m.insert("id".into(), json!(r.get::<_, String>(0)?));
                m.insert("tenantId".into(), json!(r.get::<_, String>(1)?));
                m.insert("name".into(), json!(r.get::<_, String>(2)?));
                m.insert("sku".into(), json!(r.get::<_, String>(3)?));
                m.insert("description".into(), json!(r.get::<_, Option<String>>(4)?));
                m.insert("categoryId".into(), json!(r.get::<_, Option<String>>(5)?));
                m.insert("price".into(), json!(r.get::<_, f64>(6)?));
                m.insert("price2".into(), json!(r.get::<_, f64>(7)?));
                m.insert("price3".into(), json!(r.get::<_, f64>(8)?));
                m.insert("cost".into(), json!(r.get::<_, f64>(9)?));
                m.insert("marginPercent1".into(), json!(r.get::<_, f64>(10)?));
                m.insert("marginPercent2".into(), json!(r.get::<_, f64>(11)?));
                m.insert("marginPercent3".into(), json!(r.get::<_, f64>(12)?));
                m.insert("marginAmount1".into(), json!(r.get::<_, f64>(13)?));
                m.insert("marginAmount2".into(), json!(r.get::<_, f64>(14)?));
                m.insert("marginAmount3".into(), json!(r.get::<_, f64>(15)?));
                m.insert("taxRate".into(), json!(r.get::<_, f64>(16)?));
                m.insert("taxKind".into(), json!(r.get::<_, String>(17)?));
                m.insert("vatRateId".into(), json!(r.get::<_, Option<String>>(18)?));
                m.insert("providerId".into(), json!(r.get::<_, Option<String>>(19)?));
                m.insert("locationId".into(), json!(r.get::<_, Option<String>>(20)?));
                m.insert("initialCost".into(), json!(r.get::<_, f64>(21)?));
                m.insert(
                    "inventoryValueCents".into(),
                    json!(r.get::<_, Option<i64>>(22)?),
                );
                m.insert("cogsValueCents".into(), json!(r.get::<_, Option<i64>>(23)?));
                m.insert(
                    "valuationQuantity".into(),
                    json!(r.get::<_, Option<f64>>(24)?),
                );
                m.insert("valuationVersion".into(), json!(r.get::<_, i64>(25)?));
                m.insert("currencyCode".into(), json!(r.get::<_, String>(26)?));
                m.insert("minStock".into(), json!(r.get::<_, f64>(27)?));
                m.insert("sellByFraction".into(), json!(r.get::<_, i64>(28)? != 0));
                m.insert("fractionStep".into(), json!(r.get::<_, Option<f64>>(29)?));
                m.insert(
                    "fractionMinimum".into(),
                    json!(r.get::<_, Option<f64>>(30)?),
                );
                m.insert("tracksStock".into(), json!(r.get::<_, i64>(31)? != 0));
                m.insert("tracksLots".into(), json!(r.get::<_, i64>(32)? != 0));
                m.insert("tracksSerials".into(), json!(r.get::<_, i64>(33)? != 0));
                m.insert(
                    "isReturnableContainer".into(),
                    json!(r.get::<_, i64>(34)? != 0),
                );
                m.insert(
                    "returnableDepositAmount".into(),
                    json!(r.get::<_, f64>(35)?),
                );
                m.insert("catalogType".into(), json!(r.get::<_, String>(36)?));
                m.insert(
                    "variantParentId".into(),
                    json!(r.get::<_, Option<String>>(37)?),
                );
                let axes: Option<String> = r.get(38)?;
                m.insert(
                    "variantAxes".into(),
                    axes.and_then(|s| serde_json::from_str::<Value>(&s).ok())
                        .unwrap_or(Value::Null),
                );
                let vals: Option<String> = r.get(39)?;
                m.insert(
                    "variantValues".into(),
                    vals.and_then(|s| serde_json::from_str::<Value>(&s).ok())
                        .unwrap_or(Value::Null),
                );
                m.insert(
                    "variantSignature".into(),
                    json!(r.get::<_, Option<String>>(40)?),
                );
                m.insert(
                    "isActive".into(),
                    json!(r.get::<_, Option<i64>>(41)?.map(|v| v != 0)),
                );
                m.insert("barcode".into(), json!(r.get::<_, Option<String>>(42)?));
                m.insert("imageUrl".into(), json!(r.get::<_, Option<String>>(43)?));
                m.insert("embedding".into(), json!(r.get::<_, Option<String>>(44)?));
                m.insert("embeddingBlob".into(), Value::Null);
                m.insert(
                    "embeddingModel".into(),
                    json!(r.get::<_, Option<String>>(45)?),
                );
                m.insert("embeddedAt".into(), json!(r.get::<_, Option<String>>(46)?));
                m.insert("version".into(), json!(r.get::<_, i64>(47)?));
                m.insert("syncStatus".into(), json!(r.get::<_, Option<String>>(48)?));
                m.insert("syncVersion".into(), json!(r.get::<_, Option<i64>>(49)?));
                m.insert("createdAt".into(), json!(r.get::<_, String>(50)?));
                m.insert("updatedAt".into(), json!(r.get::<_, String>(51)?));
                Ok(m)
            },
        )
        .optional()?;

    match row {
        Some(mut m) => {
            if include_derived_stock {
                let stock = get_product_stock_total_in_tx(conn, tenant_id, product_id)?;
                m.insert("stock".into(), json!(stock));
            }
            Ok(Some(Value::Object(m)))
        }
        None => Ok(None),
    }
}

// ============================================================================
// inventory.adjustStock
// ============================================================================

#[derive(Debug, Clone)]
pub struct AdjustStockArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub request_site_id: Option<&'a str>,
    pub paired_site_id: Option<&'a str>,
    pub product_id: &'a str,
    pub new_stock: f64,
    pub notes: &'a str,
    pub input_site_id: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct AdjustStockOutcome {
    pub response: Value,
    pub movement_id: String,
    pub site_id: String,
    pub previous_stock: f64,
    pub new_stock: f64,
    pub delta: f64,
}

pub fn adjust_inventory_stock_tx(
    conn: &mut Connection,
    args: &AdjustStockArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<AdjustStockOutcome, InventoryWriteError> {
    // Fast preflight matching `getProductForInventory`
    let active_check: Option<Option<i64>> = conn
        .query_row(
            "SELECT is_active FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.product_id, args.tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if active_check.is_none() || active_check == Some(Some(0)) {
        return Err(InventoryWriteError::NotFound(
            "Product not found or inactive".to_string(),
        ));
    }

    let now = now_iso_utc();
    let movement_id = nanoid_21();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let product: Option<(bool, bool, bool, String)> = tx
        .query_row(
            "SELECT tracks_lots, tracks_serials, tracks_stock, catalog_type
             FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.product_id, args.tenant_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? != 0,
                    r.get::<_, i64>(1)? != 0,
                    r.get::<_, i64>(2)? != 0,
                    r.get(3)?,
                ))
            },
        )
        .optional()?;
    let Some((tracks_lots, tracks_serials, tracks_stock, catalog_type)) = product else {
        return Err(InventoryWriteError::NotFound(
            "Product not found".to_string(),
        ));
    };

    let previous_stock = get_product_stock_total_in_tx(&tx, args.tenant_id, args.product_id)?;
    let shown_stock = match args.paired_site_id {
        Some(psid) => get_site_on_hand_in_tx(&tx, args.tenant_id, psid, args.product_id)?,
        None => previous_stock,
    };
    let delta = round_quantity(args.new_stock - shown_stock, 3);
    let new_stock = round_quantity(previous_stock + delta, 3);
    let quantity = delta.abs();

    assert_aggregate_stock_mutation_allowed(
        &catalog_type,
        tracks_stock,
        tracks_lots,
        tracks_serials,
        delta,
    )?;

    let primary_site_id = get_primary_site_id(&tx, args.tenant_id)?;
    let preferred_site = args.input_site_id.or(args.request_site_id);
    let Some(resolved_site_id) = resolve_write_site_id_or_reject_multi_site(
        &tx,
        args.tenant_id,
        preferred_site,
        args.paired_site_id,
    )?
    else {
        return Err(InventoryWriteError::BadRequest {
            error_code: None,
            message: "An active site is required to adjust inventory".to_string(),
            details: None,
        });
    };
    assert_active_site_in_tenant(
        &tx,
        args.tenant_id,
        &resolved_site_id,
        "Selected adjustment site was not found or is inactive",
    )?;

    if primary_site_id
        .as_deref()
        .is_some_and(|p| p != resolved_site_id)
        && delta != 0.0
    {
        ensure_primary_inventory_balance_snapshot(&tx, args.tenant_id, args.product_id, &now)?;
    }

    let target_on_hand =
        get_site_on_hand_in_tx(&tx, args.tenant_id, &resolved_site_id, args.product_id)?;
    if delta < 0.0 && target_on_hand < delta.abs() {
        return Err(InventoryWriteError::BadRequest {
            error_code: Some("INVENTORY_ADJUSTMENT_SITE_STOCK_INSUFFICIENT"),
            message: "The selected site cannot absorb this tenant-wide stock reduction".to_string(),
            details: Some(json!({
                "siteId": resolved_site_id,
                "available": target_on_hand,
                "requestedReduction": delta.abs(),
            })),
        });
    }

    let (inv_delta_cents, cogs_delta_cents) = apply_inventory_balance_delta_in_tx(
        &tx,
        args.tenant_id,
        &resolved_site_id,
        args.product_id,
        delta,
        0.0,
        None,
        &now,
    )?;

    tx.execute(
        "INSERT INTO inventory_movements (
            id, tenant_id, product_id, site_id,
            inventory_value_delta_cents, cogs_value_delta_cents,
            type, quantity, previous_stock, new_stock,
            reference, notes, created_by, sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'adjustment', ?7, ?8, ?9, 'manual-adjustment', ?10, ?11, 'pending', 1, ?12)",
        params![
            movement_id,
            args.tenant_id,
            args.product_id,
            resolved_site_id,
            inv_delta_cents,
            cogs_delta_cents,
            quantity,
            previous_stock,
            new_stock,
            args.notes,
            args.user_id,
            now,
        ],
    )?;

    if delta != 0.0 {
        let mut meta = Map::new();
        meta.insert("delta".into(), json!(delta));
        meta.insert("siteId".into(), json!(resolved_site_id));
        if !args.notes.is_empty() {
            meta.insert("notes".into(), json!(args.notes));
        }
        meta.insert("movementId".into(), json!(movement_id));
        let before_val = json!({ "stock": previous_stock });
        let after_val = json!({ "stock": new_stock });
        let meta_val = Value::Object(meta);
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                id: None,
                tenant_id: args.tenant_id,
                actor_id: args.user_id,
                action: "inventory.adjust_stock",
                resource_type: "product",
                resource_id: args.product_id,
                before: Some(&before_val),
                after: Some(&after_val),
                metadata: Some(&meta_val),
                operation_id: Some(args.operation_id),
                created_at: None,
            },
        )?;
    }

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "inventory_movements",
            entity_id: &movement_id,
            operation: "create",
            data: &json!({
                "inventoryValueDeltaCents": inv_delta_cents,
                "cogsValueDeltaCents": cogs_delta_cents,
                "id": movement_id,
                "productId": args.product_id,
                "newStock": new_stock,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    tx.commit()?;

    let product_json = read_raw_product_json(conn, args.tenant_id, args.product_id, true)?
        .ok_or_else(|| InventoryWriteError::NotFound("Product not found".to_string()))?;

    Ok(AdjustStockOutcome {
        response: json!({
            "product": product_json,
            "movementId": movement_id,
        }),
        movement_id,
        site_id: resolved_site_id,
        previous_stock,
        new_stock,
        delta,
    })
}

// ============================================================================
// inventory.createMovement
// ============================================================================

#[derive(Debug, Clone)]
pub struct CreateMovementArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub request_site_id: Option<&'a str>,
    pub paired_site_id: Option<&'a str>,
    pub product_id: &'a str,
    pub movement_type: &'a str,
    pub quantity: f64,
    pub reference: Option<&'a str>,
    pub notes: Option<&'a str>,
}

pub fn create_inventory_movement_tx(
    conn: &mut Connection,
    args: &CreateMovementArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<InventoryMovementDetail, InventoryWriteError> {
    if args.movement_type != "adjustment" {
        return Err(InventoryWriteError::BadRequest {
            error_code: Some("INVENTORY_MANUAL_MOVEMENT_TYPE_RESERVED"),
            message: "Manual inventory movements may only use the adjustment type".to_string(),
            details: Some(json!({ "requestedType": args.movement_type })),
        });
    }

    let now = now_iso_utc();
    let movement_id = nanoid_21();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let product: Option<(bool, bool, bool, bool, String)> = tx
        .query_row(
            "SELECT tracks_lots, tracks_serials, tracks_stock, coalesce(is_active, 1), catalog_type
             FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.product_id, args.tenant_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? != 0,
                    r.get::<_, i64>(1)? != 0,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, i64>(3)? != 0,
                    r.get(4)?,
                ))
            },
        )
        .optional()?;
    let Some((tracks_lots, tracks_serials, tracks_stock, is_active, catalog_type)) = product else {
        return Err(InventoryWriteError::NotFound(
            "Product not found".to_string(),
        ));
    };

    assert_aggregate_stock_mutation_allowed(
        &catalog_type,
        tracks_stock,
        tracks_lots,
        tracks_serials,
        args.quantity,
    )?;

    if !is_active {
        return Err(InventoryWriteError::NotFound(
            "Product not found or inactive".to_string(),
        ));
    }

    let Some(movement_site_id) = resolve_write_site_id_or_reject_multi_site(
        &tx,
        args.tenant_id,
        args.request_site_id,
        args.paired_site_id,
    )?
    else {
        return Err(InventoryWriteError::BadRequest {
            error_code: None,
            message: "An active site is required to create an inventory movement".to_string(),
            details: None,
        });
    };
    assert_active_site_in_tenant(
        &tx,
        args.tenant_id,
        &movement_site_id,
        "Selected inventory site was not found or is inactive",
    )?;

    let previous_stock = get_product_stock_total_in_tx(&tx, args.tenant_id, args.product_id)?;
    let (inv_delta_cents, cogs_delta_cents) = apply_inventory_balance_delta_in_tx(
        &tx,
        args.tenant_id,
        &movement_site_id,
        args.product_id,
        args.quantity,
        0.0,
        None,
        &now,
    )?;
    let new_stock = get_product_stock_total_in_tx(&tx, args.tenant_id, args.product_id)?;

    tx.execute(
        "INSERT INTO inventory_movements (
            id, tenant_id, product_id, site_id,
            inventory_value_delta_cents, cogs_value_delta_cents,
            type, quantity, previous_stock, new_stock,
            reference, notes, created_by, sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'pending', 1, ?14)",
        params![
            movement_id,
            args.tenant_id,
            args.product_id,
            movement_site_id,
            inv_delta_cents,
            cogs_delta_cents,
            args.movement_type,
            args.quantity,
            previous_stock,
            new_stock,
            args.reference,
            args.notes,
            args.user_id,
            now,
        ],
    )?;

    let mut meta = Map::new();
    meta.insert("movementId".into(), json!(movement_id));
    meta.insert("siteId".into(), json!(movement_site_id));
    meta.insert("quantity".into(), json!(args.quantity));
    if let Some(r) = args.reference
        && !r.is_empty()
    {
        meta.insert("reference".into(), json!(r));
    }
    if let Some(n) = args.notes
        && !n.is_empty()
    {
        meta.insert("notes".into(), json!(n));
    }
    let before_val = json!({ "stock": previous_stock });
    let after_val = json!({ "stock": new_stock });
    let meta_val = Value::Object(meta);
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "inventory.adjust_stock",
            resource_type: "product",
            resource_id: args.product_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "inventory_movements",
            entity_id: &movement_id,
            operation: "create",
            data: &json!({
                "inventoryValueDeltaCents": inv_delta_cents,
                "cogsValueDeltaCents": cogs_delta_cents,
                "id": movement_id,
                "productId": args.product_id,
                "newStock": new_stock,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    let created = InventoryMovementDetail {
        id: movement_id,
        tenant_id: args.tenant_id.to_string(),
        product_id: args.product_id.to_string(),
        site_id: Some(movement_site_id),
        movement_type: args.movement_type.to_string(),
        quantity: args.quantity,
        previous_stock,
        new_stock,
        inventory_value_delta_cents: inv_delta_cents,
        cogs_value_delta_cents: cogs_delta_cents,
        reference: args.reference.map(ToString::to_string),
        notes: args.notes.map(ToString::to_string),
        created_by: args.user_id.to_string(),
        sync_status: Some("pending".to_string()),
        sync_version: Some(1),
        created_at: now,
    };

    // Complete idempotency reservation inside the same transaction so a crash
    // or busy retry after commit replays the cached row instead of double-applying.
    let result_val = serde_json::to_value(&created).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "inventory.createMovement",
    };
    complete_idempotency_key(
        &tx,
        &lookup,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(created)
}

// ============================================================================
// inventory.recordEntry
// ============================================================================

#[derive(Debug, Clone)]
pub struct RecordEntryArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: Option<&'a str>,
    pub operation_id: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
    pub request_site_id: Option<&'a str>,
    pub paired_site_id: Option<&'a str>,
    pub product_id: &'a str,
    pub unit_id: &'a str,
    pub mode: &'a str,
    pub quantity: f64,
    pub cost: f64,
    pub notes: Option<&'a str>,
}

pub fn record_inventory_entry_tx(
    conn: &mut Connection,
    args: &RecordEntryArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<InitialInventoryEntryItem, InventoryWriteError> {
    let cost = round_money(args.cost);
    let now = now_iso_utc();
    let entry_id = nanoid_21();
    let movement_id = nanoid_21();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let product: Option<(f64, bool, bool, bool, String, Option<i64>)> = tx
        .query_row(
            "SELECT cost, tracks_lots, tracks_serials, tracks_stock, catalog_type, sync_version
             FROM products
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1
             LIMIT 1",
            params![args.product_id, args.tenant_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, i64>(1)? != 0,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, i64>(3)? != 0,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((
        product_cost,
        tracks_lots,
        tracks_serials,
        tracks_stock,
        catalog_type,
        product_sync_version,
    )) = product
    else {
        return Err(InventoryWriteError::NotFound(
            "Product not found or inactive".to_string(),
        ));
    };

    let unit_row: Option<(f64, bool)> = tx
        .query_row(
            "SELECT uxp.equivalence, coalesce(u.is_active, 1)
             FROM unit_x_product uxp
             INNER JOIN units u ON uxp.unit_id = u.id
             WHERE uxp.product_id = ?1 AND uxp.unit_id = ?2
             LIMIT 1",
            params![args.product_id, args.unit_id],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
        )
        .optional()?;
    let Some((equivalence, unit_active)) = unit_row else {
        return Err(InventoryWriteError::BadRequest {
            error_code: None,
            message: "Selected product unit was not found or is inactive".to_string(),
            details: None,
        });
    };
    if !unit_active {
        return Err(InventoryWriteError::BadRequest {
            error_code: None,
            message: "Selected product unit was not found or is inactive".to_string(),
            details: None,
        });
    }

    let normalized_quantity = args.quantity * equivalence;
    if !normalized_quantity.is_finite() || normalized_quantity <= 0.0 {
        return Err(InventoryWriteError::BadRequest {
            error_code: None,
            message: "The normalized quantity must be greater than zero".to_string(),
            details: None,
        });
    }

    let Some(entry_site_id) = resolve_write_site_id_or_reject_multi_site(
        &tx,
        args.tenant_id,
        args.request_site_id,
        args.paired_site_id,
    )?
    else {
        return Err(InventoryWriteError::BadRequest {
            error_code: None,
            message: "An active site is required to record inventory".to_string(),
            details: None,
        });
    };
    assert_active_site_in_tenant(
        &tx,
        args.tenant_id,
        &entry_site_id,
        "Selected inventory site was not found or is inactive",
    )?;

    let previous_stock = get_product_stock_total_in_tx(&tx, args.tenant_id, args.product_id)?;
    let current_site_stock =
        get_site_on_hand_in_tx(&tx, args.tenant_id, &entry_site_id, args.product_id)?;
    let stock_delta = if args.mode == "initial" {
        normalized_quantity
    } else {
        normalized_quantity - current_site_stock
    };

    assert_aggregate_stock_mutation_allowed(
        &catalog_type,
        tracks_stock,
        tracks_lots,
        tracks_serials,
        stock_delta,
    )?;

    let valuation_before = read_product_valuation(&tx, args.tenant_id, args.product_id)?;

    tx.execute(
        "UPDATE products
         SET initial_cost = ?1,
             version = version + 1,
             sync_status = 'pending',
             sync_version = ?2,
             updated_at = ?3
         WHERE id = ?4 AND tenant_id = ?5",
        params![
            cost,
            product_sync_version.unwrap_or(0) + 1,
            now,
            args.product_id,
            args.tenant_id
        ],
    )?;

    let receipt_value_cents = if stock_delta > 0.0 {
        legacy_inventory_value_cents(stock_delta, cost)?
    } else {
        0
    };

    prepare_product_receipt_in_tx(
        &tx,
        valuation_before.as_ref(),
        stock_delta,
        receipt_value_cents,
        cost,
        product_cost,
        args.user_id,
        &entry_id,
        args.operation_id,
        anchor_key,
    )?;

    let explicit_val = if stock_delta > 0.0 {
        Some(ValueDeltaCents {
            inventory_cents: receipt_value_cents,
            cogs_cents: receipt_value_cents,
        })
    } else {
        None
    };

    let (inv_delta_cents, cogs_delta_cents) = apply_inventory_balance_delta_in_tx(
        &tx,
        args.tenant_id,
        &entry_site_id,
        args.product_id,
        stock_delta,
        current_site_stock,
        explicit_val,
        &now,
    )?;

    sync_catalog_cost_from_pools_in_tx(&tx, args.tenant_id, args.product_id, &now)?;
    let new_stock = get_product_stock_total_in_tx(&tx, args.tenant_id, args.product_id)?;

    tx.execute(
        "INSERT INTO initial_inventory (
            id, tenant_id, product_id, unit_id, site_id, mode,
            quantity, unit_equivalence, normalized_quantity, cost,
            previous_stock, new_stock, notes, created_by,
            sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 'pending', 1, ?15)",
        params![
            entry_id,
            args.tenant_id,
            args.product_id,
            args.unit_id,
            entry_site_id,
            args.mode,
            args.quantity,
            equivalence,
            normalized_quantity,
            cost,
            previous_stock,
            new_stock,
            args.notes,
            args.user_id,
            now,
        ],
    )?;

    let movement_notes = args.notes.unwrap_or(if args.mode == "initial" {
        "Initial inventory entry"
    } else {
        "Physical inventory count"
    });
    tx.execute(
        "INSERT INTO inventory_movements (
            id, tenant_id, product_id, site_id,
            inventory_value_delta_cents, cogs_value_delta_cents,
            type, quantity, previous_stock, new_stock,
            reference, notes, created_by, sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'adjustment', ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13)",
        params![
            movement_id,
            args.tenant_id,
            args.product_id,
            entry_site_id,
            inv_delta_cents,
            cogs_delta_cents,
            stock_delta.abs(),
            previous_stock,
            new_stock,
            entry_id,
            movement_notes,
            args.user_id,
            now,
        ],
    )?;

    let before_val = json!({ "stock": previous_stock });
    let after_val = json!({ "stock": new_stock });
    let meta_val = json!({
        "source": "inventory_entry",
        "mode": args.mode,
        "entryId": entry_id,
        "movementId": movement_id,
        "siteId": entry_site_id,
        "delta": stock_delta,
        "inventoryValueDeltaCents": inv_delta_cents,
        "cogsValueDeltaCents": cogs_delta_cents,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "inventory.adjust_stock",
            resource_type: "product",
            resource_id: args.product_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: args.operation_id,
            created_at: None,
        },
    )?;

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "initial_inventory",
            entity_id: &entry_id,
            operation: "create",
            data: &json!({
                "id": entry_id,
                "productId": args.product_id,
                "unitId": args.unit_id,
                "mode": args.mode,
                "normalizedQuantity": normalized_quantity,
                "newStock": new_stock,
            }),
            device_id: args.device_id,
            idempotency_key: args.idempotency_key,
            operation_id: args.operation_id,
        },
    )?;

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "inventory_movements",
            entity_id: &movement_id,
            operation: "create",
            data: &json!({
                "id": movement_id,
                "productId": args.product_id,
                "siteId": entry_site_id,
                "previousStock": previous_stock,
                "newStock": new_stock,
                "inventoryValueDeltaCents": inv_delta_cents,
                "cogsValueDeltaCents": cogs_delta_cents,
            }),
            device_id: args.device_id,
            idempotency_key: args.idempotency_key,
            operation_id: args.operation_id,
        },
    )?;

    if let Some(prod_snapshot) = read_raw_product_json(&tx, args.tenant_id, args.product_id, false)?
    {
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "products",
                entity_id: args.product_id,
                operation: "update",
                data: &prod_snapshot,
                device_id: args.device_id,
                idempotency_key: args.idempotency_key,
                operation_id: args.operation_id,
            },
        )?;
    }

    tx.commit()?;

    let created = conn.query_row(
        "SELECT
            ii.id, ii.tenant_id, ii.product_id, ii.unit_id, ii.site_id, ii.mode,
            ii.quantity, ii.unit_equivalence, ii.normalized_quantity, ii.cost,
            ii.previous_stock, ii.new_stock, ii.notes, ii.created_by,
            ii.sync_status, ii.sync_version, ii.created_at,
            p.name, p.sku, u.name, u.abbreviation, s.name
         FROM initial_inventory ii
         INNER JOIN products p ON ii.product_id = p.id
         INNER JOIN units u ON ii.unit_id = u.id
         LEFT JOIN sites s ON ii.site_id = s.id
         WHERE ii.id = ?1 AND ii.tenant_id = ?2
         LIMIT 1",
        params![entry_id, args.tenant_id],
        map_initial_entry_row,
    )?;

    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_quantity_matches_js_math_round() {
        assert_eq!(round_quantity(1.2345, 3), 1.235);
        assert_eq!(round_quantity(-0.0001, 3), 0.0);
        assert!(!round_quantity(-0.0001, 3).is_sign_negative());
        assert_eq!(round_quantity(2.5 - 0.75, 3), 1.75);
    }

    #[test]
    fn aggregate_mutation_guard_blocks_non_aggregate_products() {
        assert!(
            assert_aggregate_stock_mutation_allowed("standard", true, false, false, 5.0).is_ok()
        );
        assert!(
            assert_aggregate_stock_mutation_allowed("variant_parent", true, false, false, 0.0)
                .is_ok()
        );
        assert!(matches!(
            assert_aggregate_stock_mutation_allowed("variant_parent", true, false, false, 1.0),
            Err(InventoryWriteError::BadRequest {
                error_code: Some("PRODUCT_VARIANT_PARENT_NOT_SELLABLE"),
                ..
            })
        ));
        assert!(matches!(
            assert_aggregate_stock_mutation_allowed("standard", false, false, false, 1.0),
            Err(InventoryWriteError::BadRequest {
                error_code: Some("PRODUCT_SERVICE_STOCK_NOT_TRACKED"),
                ..
            })
        ));
        assert!(matches!(
            assert_aggregate_stock_mutation_allowed("standard", true, true, false, 1.0),
            Err(InventoryWriteError::BadRequest {
                error_code: Some("PRODUCT_LOT_TRACKING_STOCK_MANAGED"),
                ..
            })
        ));
        assert!(matches!(
            assert_aggregate_stock_mutation_allowed("standard", true, false, true, -1.0),
            Err(InventoryWriteError::BadRequest {
                error_code: Some("PRODUCT_SERIAL_TRACKING_STOCK_MANAGED"),
                ..
            })
        ));
    }
}
