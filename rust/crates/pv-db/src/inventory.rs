//! Inventory read repositories: stock levels, valuation, movements, per-site balances, and entries.

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde::Serialize;

use crate::money::round_money;
use crate::{DbError, DbPool, nanoid_21, now_iso_utc};

// ============================================================================
// Shared SQL fragments for derived stock & inventory valuation
// ============================================================================

const PRODUCT_STOCK_TOTAL_SQL: &str = "coalesce((select product_stock_totals.total from product_stock_totals where product_stock_totals.product_id = products.id and product_stock_totals.tenant_id = products.tenant_id), 0)";

pub(crate) fn product_stock_sql(
    paired_site_id: Option<&str>,
    params_out: &mut Vec<SqlValue>,
) -> String {
    match paired_site_id {
        Some(site_id) => {
            params_out.push(SqlValue::Text(site_id.to_string()));
            let idx = params_out.len();
            format!(
                "coalesce((select sum(inventory_balances.on_hand) from inventory_balances where inventory_balances.product_id = products.id and inventory_balances.tenant_id = products.tenant_id and inventory_balances.site_id = ?{idx}), 0)"
            )
        }
        None => PRODUCT_STOCK_TOTAL_SQL.to_string(),
    }
}

/// Mirrors `productInventoryValueAt(siteId)` from `services/inventory-balances/derive.ts`.
fn product_inventory_value_sql(
    paired_site_id: Option<&str>,
    params_out: &mut Vec<SqlValue>,
) -> String {
    let serial_site = match paired_site_id {
        Some(site_id) => {
            params_out.push(SqlValue::Text(site_id.to_string()));
            format!(
                " and product_serials.current_site_id = ?{}",
                params_out.len()
            )
        }
        None => String::new(),
    };
    let lot_site = match paired_site_id {
        Some(site_id) => {
            params_out.push(SqlValue::Text(site_id.to_string()));
            format!(" and inventory_lots.site_id = ?{}", params_out.len())
        }
        None => String::new(),
    };
    let stock_for_lot = product_stock_sql(paired_site_id, params_out);
    let pool = match paired_site_id {
        Some(_) => {
            let stock_check = product_stock_sql(paired_site_id, params_out);
            let stock_mul = product_stock_sql(paired_site_id, params_out);
            format!(
                "case when {PRODUCT_STOCK_TOTAL_SQL} <= 0 or {stock_check} not between 0 and {PRODUCT_STOCK_TOTAL_SQL} then null else products.inventory_value_cents / 100.0 * {stock_mul} / {PRODUCT_STOCK_TOTAL_SQL} end"
            )
        }
        None => "products.inventory_value_cents / 100.0".to_string(),
    };
    let stock_fallback = product_stock_sql(paired_site_id, params_out);

    format!(
        "case \
         when products.tracks_serials = 1 then coalesce((select sum(cast(round(product_serials.unit_cost * 100) as integer)) / 100.0 from product_serials where product_serials.tenant_id = products.tenant_id and product_serials.product_id = products.id and product_serials.status in ('in_stock', 'returned'){serial_site}), 0) \
         when products.tracks_lots = 1 then case \
           when exists (select 1 from inventory_lots where inventory_lots.tenant_id = products.tenant_id and inventory_lots.product_id = products.id and inventory_lots.carrying_value_cents is not null) \
           then coalesce((select sum(coalesce(inventory_lots.carrying_value_cents / 100.0, round(inventory_lots.on_hand * inventory_lots.unit_cost, 2))) from inventory_lots where inventory_lots.tenant_id = products.tenant_id and inventory_lots.product_id = products.id{lot_site}), 0) \
           else {stock_for_lot} * products.initial_cost end \
         else coalesce({pool}, {stock_fallback} * products.initial_cost) end"
    )
}

fn escape_literal_like(value: &str) -> String {
    let escaped = value
        .replace('!', "!!")
        .replace('%', "!%")
        .replace('_', "!_");
    format!("%{escaped}%")
}

// ============================================================================
// inventory.listStock
// ============================================================================

#[derive(Debug, Clone)]
pub struct ListStockInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub category_id: Option<String>,
    pub low_stock_only: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StockListItem {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub sku: String,
    pub category_id: Option<String>,
    pub category_name: Option<String>,
    pub stock: f64,
    pub min_stock: f64,
    pub tracks_lots: bool,
    pub tracks_serials: bool,
    pub initial_cost: f64,
    pub price: f64,
    pub is_low_stock: bool,
    pub inventory_value: f64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StockListSummary {
    pub total_units: f64,
    pub total_value: f64,
    pub low_stock_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListStockResponse {
    pub items: Vec<StockListItem>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
    pub summary: StockListSummary,
}

fn append_stock_where_clauses(
    tenant_id: &str,
    paired_site_id: Option<&str>,
    input: &ListStockInput,
    params_out: &mut Vec<SqlValue>,
) -> String {
    params_out.push(SqlValue::Text(tenant_id.to_string()));
    let t_idx = params_out.len();
    let mut clauses = vec![
        format!("products.tenant_id = ?{t_idx}"),
        "products.is_active = 1".to_string(),
        "products.tracks_stock = 1".to_string(),
    ];

    if let Some(ref search) = input.search {
        let pattern = escape_literal_like(search);
        params_out.push(SqlValue::Text(pattern.clone()));
        let n_idx = params_out.len();
        params_out.push(SqlValue::Text(pattern.clone()));
        let s_idx = params_out.len();
        params_out.push(SqlValue::Text(pattern));
        let b_idx = params_out.len();
        clauses.push(format!(
            "(products.name LIKE ?{n_idx} ESCAPE '!' OR products.sku LIKE ?{s_idx} ESCAPE '!' OR products.barcode LIKE ?{b_idx} ESCAPE '!')"
        ));
    }

    if let Some(ref category_id) = input.category_id {
        params_out.push(SqlValue::Text(category_id.clone()));
        let c_idx = params_out.len();
        clauses.push(format!("products.category_id = ?{c_idx}"));
    }

    if input.low_stock_only.unwrap_or(false) {
        let stock_cond = product_stock_sql(paired_site_id, params_out);
        clauses.push(format!("{stock_cond} <= products.min_stock"));
    }

    clauses.join(" AND ")
}

pub fn list_inventory_stock(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    input: &ListStockInput,
) -> Result<ListStockResponse, DbError> {
    let offset = (input.page - 1) * input.per_page;

    // 1. Items query
    let mut item_params: Vec<SqlValue> = Vec::new();
    let stock_sel = product_stock_sql(paired_site_id, &mut item_params);
    let low_sel = product_stock_sql(paired_site_id, &mut item_params);
    let val_expr = product_inventory_value_sql(paired_site_id, &mut item_params);
    let where_items =
        append_stock_where_clauses(tenant_id, paired_site_id, input, &mut item_params);
    item_params.push(SqlValue::Integer(input.per_page));
    let lim_idx = item_params.len();
    item_params.push(SqlValue::Integer(offset));
    let off_idx = item_params.len();

    let mut items_stmt = conn.prepare(&format!(
        "SELECT
            products.id,
            products.tenant_id,
            products.name,
            products.sku,
            products.category_id,
            categories.name,
            {stock_sel} AS stock,
            products.min_stock,
            products.tracks_lots,
            products.tracks_serials,
            products.initial_cost,
            products.price,
            ({low_sel} <= products.min_stock) AS is_low_stock,
            round({val_expr}, 2) AS inventory_value,
            products.updated_at
         FROM products
         LEFT JOIN categories ON products.category_id = categories.id
         WHERE {where_items}
         ORDER BY products.name ASC
         LIMIT ?{lim_idx} OFFSET ?{off_idx}"
    ))?;

    let items = items_stmt
        .query_map(params_from_iter(item_params.iter()), |r| {
            let inv_val: f64 = r.get(13)?;
            Ok(StockListItem {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                name: r.get(2)?,
                sku: r.get(3)?,
                category_id: r.get(4)?,
                category_name: r.get(5)?,
                stock: r.get(6)?,
                min_stock: r.get(7)?,
                tracks_lots: r.get::<_, i64>(8)? != 0,
                tracks_serials: r.get::<_, i64>(9)? != 0,
                initial_cost: r.get(10)?,
                price: r.get(11)?,
                is_low_stock: r.get::<_, i64>(12)? != 0,
                inventory_value: round_money(inv_val),
                updated_at: r.get(14)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    // 2. Count + Summary query
    let mut sum_params: Vec<SqlValue> = Vec::new();
    let stock_sum = product_stock_sql(paired_site_id, &mut sum_params);
    let val_sum = product_inventory_value_sql(paired_site_id, &mut sum_params);
    let stock_low_sum = product_stock_sql(paired_site_id, &mut sum_params);
    let where_sum = append_stock_where_clauses(tenant_id, paired_site_id, input, &mut sum_params);

    let (total_items, total_units, raw_total_value, low_stock_count): (i64, f64, f64, i64) = conn
        .query_row(
            &format!(
                "SELECT
                    count(*),
                    coalesce(sum({stock_sum}), 0),
                    coalesce(sum(round({val_sum}, 2)), 0),
                    coalesce(sum(case when {stock_low_sum} <= products.min_stock then 1 else 0 end), 0)
                 FROM products
                 WHERE {where_sum}"
            ),
            params_from_iter(sum_params.iter()),
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(ListStockResponse {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
        summary: StockListSummary {
            total_units,
            total_value: round_money(raw_total_value),
            low_stock_count,
        },
    })
}

// ============================================================================
// inventory.listMovements & inventory.getMovement
// ============================================================================

#[derive(Debug, Clone)]
pub struct ListMovementsInput {
    pub page: i64,
    pub per_page: i64,
    pub product_id: Option<String>,
    pub site_id: Option<String>,
    pub movement_type: Option<String>,
    pub from_date: Option<String>,
    pub to_date: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryMovementListItem {
    pub id: String,
    pub tenant_id: String,
    pub product_id: String,
    pub site_id: Option<String>,
    #[serde(rename = "type")]
    pub movement_type: String,
    pub quantity: f64,
    pub previous_stock: f64,
    pub new_stock: f64,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub product_name: String,
    pub product_sku: String,
    pub category_name: Option<String>,
    pub site_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListMovementsResponse {
    pub items: Vec<InventoryMovementListItem>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

fn append_movements_where_clauses(
    tenant_id: &str,
    input: &ListMovementsInput,
    params_out: &mut Vec<SqlValue>,
) -> String {
    params_out.push(SqlValue::Text(tenant_id.to_string()));
    let t_idx = params_out.len();
    let mut clauses = vec![format!("im.tenant_id = ?{t_idx}")];

    if let Some(ref product_id) = input.product_id {
        params_out.push(SqlValue::Text(product_id.clone()));
        clauses.push(format!("im.product_id = ?{}", params_out.len()));
    }
    if let Some(ref site_id) = input.site_id {
        params_out.push(SqlValue::Text(site_id.clone()));
        clauses.push(format!("im.site_id = ?{}", params_out.len()));
    }
    if let Some(ref movement_type) = input.movement_type {
        params_out.push(SqlValue::Text(movement_type.clone()));
        clauses.push(format!("im.type = ?{}", params_out.len()));
    }
    if let Some(ref from_date) = input.from_date {
        params_out.push(SqlValue::Text(from_date.clone()));
        clauses.push(format!("im.created_at >= ?{}", params_out.len()));
    }
    if let Some(ref to_date) = input.to_date {
        params_out.push(SqlValue::Text(to_date.clone()));
        clauses.push(format!("im.created_at <= ?{}", params_out.len()));
    }
    clauses.join(" AND ")
}

pub fn list_inventory_movements(
    conn: &Connection,
    tenant_id: &str,
    input: &ListMovementsInput,
) -> Result<ListMovementsResponse, DbError> {
    let offset = (input.page - 1) * input.per_page;

    let mut item_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    let where_items = append_movements_where_clauses(tenant_id, input, &mut item_params);
    item_params.push(SqlValue::Integer(input.per_page));
    let lim_idx = item_params.len();
    item_params.push(SqlValue::Integer(offset));
    let off_idx = item_params.len();

    let mut stmt = conn.prepare(&format!(
        "SELECT
            im.id,
            im.tenant_id,
            im.product_id,
            sites.id,
            im.type,
            im.quantity,
            im.previous_stock,
            im.new_stock,
            im.reference,
            im.notes,
            im.created_by,
            im.created_at,
            im.sync_status,
            im.sync_version,
            products.name,
            products.sku,
            categories.name,
            sites.name
         FROM inventory_movements im
         INNER JOIN products ON im.product_id = products.id
         LEFT JOIN categories ON products.category_id = categories.id
         LEFT JOIN sites ON im.site_id = sites.id AND sites.tenant_id = ?1
         WHERE {where_items}
         ORDER BY im.created_at DESC
         LIMIT ?{lim_idx} OFFSET ?{off_idx}"
    ))?;

    let items = stmt
        .query_map(params_from_iter(item_params.iter()), |r| {
            Ok(InventoryMovementListItem {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                product_id: r.get(2)?,
                site_id: r.get(3)?,
                movement_type: r.get(4)?,
                quantity: r.get(5)?,
                previous_stock: r.get(6)?,
                new_stock: r.get(7)?,
                reference: r.get(8)?,
                notes: r.get(9)?,
                created_by: r.get(10)?,
                created_at: r.get(11)?,
                sync_status: r.get(12)?,
                sync_version: r.get(13)?,
                product_name: r.get(14)?,
                product_sku: r.get(15)?,
                category_name: r.get(16)?,
                site_name: r.get(17)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut count_params: Vec<SqlValue> = Vec::new();
    let where_count = append_movements_where_clauses(tenant_id, input, &mut count_params);
    let total_items: i64 = conn.query_row(
        &format!("SELECT count(*) FROM inventory_movements im WHERE {where_count}"),
        params_from_iter(count_params.iter()),
        |r| r.get(0),
    )?;
    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(ListMovementsResponse {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryMovementDetail {
    pub id: String,
    pub tenant_id: String,
    pub product_id: String,
    pub site_id: Option<String>,
    #[serde(rename = "type")]
    pub movement_type: String,
    pub quantity: f64,
    pub previous_stock: f64,
    pub new_stock: f64,
    pub inventory_value_delta_cents: Option<i64>,
    pub cogs_value_delta_cents: Option<i64>,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub created_by: String,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
}

pub fn get_inventory_movement(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<InventoryMovementDetail>, DbError> {
    let mut row = conn
        .query_row(
            "SELECT
                id,
                tenant_id,
                product_id,
                site_id,
                type,
                quantity,
                previous_stock,
                new_stock,
                inventory_value_delta_cents,
                cogs_value_delta_cents,
                reference,
                notes,
                created_by,
                sync_status,
                sync_version,
                created_at
             FROM inventory_movements
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![id, tenant_id],
            |r| {
                Ok(InventoryMovementDetail {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    product_id: r.get(2)?,
                    site_id: r.get(3)?,
                    movement_type: r.get(4)?,
                    quantity: r.get(5)?,
                    previous_stock: r.get(6)?,
                    new_stock: r.get(7)?,
                    inventory_value_delta_cents: r.get(8)?,
                    cogs_value_delta_cents: r.get(9)?,
                    reference: r.get(10)?,
                    notes: r.get(11)?,
                    created_by: r.get(12)?,
                    sync_status: r.get(13)?,
                    sync_version: r.get(14)?,
                    created_at: r.get(15)?,
                })
            },
        )
        .optional()?;

    if let Some(ref mut movement) = row
        && let Some(ref sid) = movement.site_id
    {
        let owned: Option<String> = conn
            .query_row(
                "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![sid, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        movement.site_id = owned;
    }

    Ok(row)
}

// ============================================================================
// inventory.productStock
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductStockResponse {
    pub product_id: String,
    pub name: String,
    pub stock: f64,
    pub min_stock: f64,
    pub is_low_stock: bool,
}

pub fn get_product_stock(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    product_id: &str,
) -> Result<Option<ProductStockResponse>, DbError> {
    let mut sql_params: Vec<SqlValue> = Vec::new();
    let stock_sel = product_stock_sql(paired_site_id, &mut sql_params);
    sql_params.push(SqlValue::Text(product_id.to_string()));
    let p_idx = sql_params.len();
    sql_params.push(SqlValue::Text(tenant_id.to_string()));
    let t_idx = sql_params.len();

    let row = conn
        .query_row(
            &format!(
                "SELECT products.id, products.name, {stock_sel} AS stock, products.min_stock
                 FROM products
                 WHERE products.id = ?{p_idx} AND products.tenant_id = ?{t_idx}
                 LIMIT 1"
            ),
            params_from_iter(sql_params.iter()),
            |r| {
                let stock: f64 = r.get(2)?;
                let min_stock: f64 = r.get(3)?;
                Ok(ProductStockResponse {
                    product_id: r.get(0)?,
                    name: r.get(1)?,
                    stock,
                    min_stock,
                    is_low_stock: stock <= min_stock,
                })
            },
        )
        .optional()?;
    Ok(row)
}

// ============================================================================
// inventory.listBalancesBySite
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryBalanceListItem {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub product_id: String,
    pub product_name: String,
    pub product_sku: String,
    pub tracks_lots: bool,
    pub tracks_serials: bool,
    pub catalog_type: String,
    pub on_hand: f64,
    pub reserved: f64,
    pub available: f64,
    pub min_stock: f64,
    pub is_low_stock: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryBalancesSummary {
    pub total_on_hand: f64,
    pub total_reserved: f64,
    pub total_available: f64,
    pub low_stock_count: i64,
    pub products_tracked: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListBalancesBySiteResponse {
    pub items: Vec<InventoryBalanceListItem>,
    pub summary: InventoryBalancesSummary,
    pub site_id: String,
}

pub(crate) fn ensure_inventory_balances_for_site_in_tx(
    tx: &rusqlite::Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), DbError> {
    let has_missing: Option<i64> = tx
        .query_row(
            "SELECT 1
             FROM products p
             WHERE p.tenant_id = ?1
               AND p.is_active = 1
               AND p.tracks_stock = 1
               AND NOT EXISTS (
                   SELECT 1
                   FROM inventory_balances ib
                   WHERE ib.tenant_id = ?1
                     AND ib.site_id = ?2
                     AND ib.product_id = p.id
               )
             LIMIT 1",
            params![tenant_id, site_id],
            |r| r.get(0),
        )
        .optional()?;
    if has_missing.is_none() {
        return Ok(());
    }

    let now = now_iso_utc();
    let mut select_stmt = tx.prepare(
        "SELECT id FROM products WHERE tenant_id = ?1 AND is_active = 1 AND tracks_stock = 1",
    )?;
    let product_ids: Vec<String> = select_stmt
        .query_map(params![tenant_id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(select_stmt);

    if product_ids.is_empty() {
        return Ok(());
    }

    let mut insert_stmt = tx.prepare(
        "INSERT INTO inventory_balances
            (id, tenant_id, site_id, product_id, on_hand, reserved, version, sync_status, sync_version, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, 0, 0, 0, 'pending', 0, ?5, ?5)
         ON CONFLICT(tenant_id, site_id, product_id) DO NOTHING",
    )?;
    for pid in product_ids {
        let id = nanoid_21();
        insert_stmt.execute(params![id, tenant_id, site_id, pid, now])?;
    }
    Ok(())
}

pub fn ensure_inventory_balances_for_site(
    pool: &DbPool,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), DbError> {
    let has_missing: bool = pool.with_conn(|conn| {
        let row: Option<i64> = conn
            .query_row(
                "SELECT 1
                 FROM products p
                 WHERE p.tenant_id = ?1
                   AND p.is_active = 1
                   AND p.tracks_stock = 1
                   AND NOT EXISTS (
                       SELECT 1
                       FROM inventory_balances ib
                       WHERE ib.tenant_id = ?1
                         AND ib.site_id = ?2
                         AND ib.product_id = p.id
                   )
                 LIMIT 1",
                params![tenant_id, site_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok::<bool, DbError>(row.is_some())
    })?;

    if !has_missing {
        return Ok(());
    }

    pool.with_immediate_tx(|tx| ensure_inventory_balances_for_site_in_tx(tx, tenant_id, site_id))
}

pub fn list_inventory_balances_by_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<ListBalancesBySiteResponse, DbError> {
    let mut stmt = conn.prepare(
        "SELECT
            ib.id,
            ib.tenant_id,
            ib.site_id,
            ib.product_id,
            p.name,
            p.sku,
            p.tracks_lots,
            p.tracks_serials,
            p.catalog_type,
            ib.on_hand,
            ib.reserved,
            p.min_stock,
            ib.updated_at
         FROM inventory_balances ib
         INNER JOIN products p ON ib.product_id = p.id AND p.tenant_id = ?1
         WHERE ib.tenant_id = ?1
           AND ib.site_id = ?2
           AND p.is_active = 1
           AND p.tracks_stock = 1
         ORDER BY p.name ASC",
    )?;

    let items = stmt
        .query_map(params![tenant_id, site_id], |r| {
            let on_hand: f64 = r.get(9)?;
            let reserved: f64 = r.get(10)?;
            let min_stock: f64 = r.get(11)?;
            let available = (on_hand - reserved).max(0.0);
            Ok(InventoryBalanceListItem {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                product_id: r.get(3)?,
                product_name: r.get(4)?,
                product_sku: r.get(5)?,
                tracks_lots: r.get::<_, i64>(6)? != 0,
                tracks_serials: r.get::<_, i64>(7)? != 0,
                catalog_type: r.get(8)?,
                on_hand,
                reserved,
                available,
                min_stock,
                is_low_stock: on_hand <= min_stock,
                updated_at: r.get(12)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let (total_on_hand, total_reserved, low_stock_count, products_tracked): (f64, f64, i64, i64) =
        conn.query_row(
            "SELECT
                coalesce(sum(ib.on_hand), 0),
                coalesce(sum(ib.reserved), 0),
                coalesce(sum(case when ib.on_hand <= p.min_stock then 1 else 0 end), 0),
                count(*)
             FROM inventory_balances ib
             INNER JOIN products p ON ib.product_id = p.id AND p.tenant_id = ?1
             WHERE ib.tenant_id = ?1
               AND ib.site_id = ?2
               AND p.is_active = 1
               AND p.tracks_stock = 1",
            params![tenant_id, site_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;

    Ok(ListBalancesBySiteResponse {
        items,
        summary: InventoryBalancesSummary {
            total_on_hand,
            total_reserved,
            total_available: (total_on_hand - total_reserved).max(0.0),
            low_stock_count,
            products_tracked,
        },
        site_id: site_id.to_string(),
    })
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

pub(crate) fn map_initial_entry_row(
    r: &rusqlite::Row<'_>,
) -> rusqlite::Result<InitialInventoryEntryItem> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_like_escapes_wildcards_and_escape_char() {
        assert_eq!(escape_literal_like("100%_a!b"), "%100!%!_a!!b%");
    }
}
