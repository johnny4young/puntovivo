//! Serialized inventory receipt, listing, and warranty lookup mirroring
//! `packages/server/src/trpc/routers/productSerials.ts` and
//! `packages/server/src/services/product-serials.ts`.

use std::collections::HashSet;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use serde::Serialize;
use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::inventory::get_product_stock;
use crate::inventory_write::{
    InventoryWriteError, apply_inventory_balance_delta_opts_in_tx, to_cents_i128,
};
use crate::money::round_money;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, is_active_tenant_site, nanoid_21, now_iso_utc};

pub fn normalize_serial_number(raw: &str) -> String {
    raw.trim().nfkc().collect::<String>().to_uppercase()
}

#[derive(Debug)]
pub enum ProductSerialError {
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
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Db(DbError),
}

impl From<DbError> for ProductSerialError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for ProductSerialError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

impl From<InventoryWriteError> for ProductSerialError {
    fn from(value: InventoryWriteError) -> Self {
        match value {
            InventoryWriteError::NotFound(msg) => Self::NotFound {
                error_code: None,
                message: msg,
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
                error_code,
                message,
                details: None,
            },
            InventoryWriteError::ValueInvalid(msg) => Self::BadRequest {
                error_code: Some("INVENTORY_VALUE_OUT_OF_RANGE"),
                message: msg,
                details: None,
            },
            InventoryWriteError::Db(e) => Self::Db(e),
        }
    }
}

/// Row shape returned by `productSerials.receive` (matches `receiveProductSerialUnits`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceivedProductSerialDto {
    pub id: String,
    pub tenant_id: String,
    pub current_site_id: String,
    pub product_id: String,
    pub source_purchase_item_id: Option<String>,
    pub serial_number: String,
    pub status: String,
    pub sale_item_id: Option<String>,
    pub unit_cost: f64,
    pub warranty_expires_at: Option<String>,
    pub received_at: String,
    pub sold_at: Option<String>,
    pub returned_at: Option<String>,
    pub notes: Option<String>,
    pub sync_status: String,
    pub sync_version: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// Row shape returned by `productSerials.list` (matches Drizzle `select().from(productSerials)`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductSerialUnitDto {
    pub id: String,
    pub tenant_id: String,
    pub current_site_id: String,
    pub product_id: String,
    pub source_purchase_item_id: Option<String>,
    pub serial_number: String,
    pub status: String,
    pub custody_version: i64,
    pub stock_status_before_missing: Option<String>,
    pub sale_item_id: Option<String>,
    pub unit_cost: Option<f64>,
    pub warranty_expires_at: Option<String>,
    pub received_at: String,
    pub sold_at: Option<String>,
    pub returned_at: Option<String>,
    pub notes: Option<String>,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductSerialSaleHistoryDto {
    pub sale_item_serial_id: String,
    pub sale_item_id: String,
    pub sale_id: String,
    pub sale_number: String,
    pub sale_status: String,
    pub payment_status: String,
    pub customer_id: Option<String>,
    pub customer_name: Option<String>,
    pub sold_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductSerialLookupItemDto {
    pub id: String,
    pub serial_number: String,
    pub status: String,
    pub current_site_id: String,
    pub received_at: String,
    pub sold_at: Option<String>,
    pub returned_at: Option<String>,
    pub warranty_expires_at: Option<String>,
    pub product_id: String,
    pub product_name: String,
    pub product_sku: Option<String>,
    pub sale_id: Option<String>,
    pub sale_number: Option<String>,
    pub customer_id: Option<String>,
    pub customer_name: Option<String>,
    pub current_site_name: String,
    pub history: Vec<ProductSerialSaleHistoryDto>,
}

pub struct ReceiveProductSerialsArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub product_id: &'a str,
    pub actor_id: &'a str,
    pub device_id: Option<&'a str>,
    pub serial_numbers: &'a [String],
    pub unit_cost: f64,
    pub warranty_expires_at: Option<&'a str>,
    pub notes: Option<&'a str>,
}

pub fn receive_product_serials_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    args: &ReceiveProductSerialsArgs<'_>,
) -> Result<Vec<ReceivedProductSerialDto>, ProductSerialError> {
    if !is_active_tenant_site(tx, args.tenant_id, args.site_id)? {
        return Err(ProductSerialError::NotFound {
            error_code: Some("AUTHORITY_SITE_NOT_FOUND"),
            message: "Pairing site was not found for this tenant".to_string(),
            details: Some(json!({ "siteId": args.site_id })),
        });
    }

    let prod: Option<(bool, bool, String)> = tx
        .query_row(
            "SELECT COALESCE(tracks_lots, 0), COALESCE(tracks_serials, 0), COALESCE(catalog_type, 'standard')
             FROM products
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![args.product_id, args.tenant_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? != 0,
                    r.get::<_, i64>(1)? != 0,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((tracks_lots, tracks_serials, catalog_type)) = prod else {
        return Err(ProductSerialError::NotFound {
            error_code: Some("PRODUCT_SERIAL_PRODUCT_NOT_FOUND"),
            message: "Product not found for this tenant".to_string(),
            details: None,
        });
    };

    if catalog_type == "variant_parent" {
        return Err(ProductSerialError::BadRequest {
            error_code: Some("PRODUCT_VARIANT_PARENT_NOT_SELLABLE"),
            message: "A variant matrix parent cannot hold stock".to_string(),
            details: None,
        });
    }
    if !tracks_serials {
        return Err(ProductSerialError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_TRACKING_REQUIRED"),
            message: "Serial tracking must be enabled before receiving serial units".to_string(),
            details: None,
        });
    }
    if tracks_lots {
        return Err(ProductSerialError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_TRACKING_CONFLICT"),
            message: "Lot tracking and serial tracking cannot be enabled together".to_string(),
            details: None,
        });
    }

    let mut seen = HashSet::with_capacity(args.serial_numbers.len());
    let mut normalized = Vec::with_capacity(args.serial_numbers.len());
    for raw in args.serial_numbers {
        let s = normalize_serial_number(raw);
        if s.is_empty() || !seen.insert(s.clone()) {
            return Err(ProductSerialError::BadRequest {
                error_code: Some("PRODUCT_SERIAL_DUPLICATE"),
                message: "Serial numbers must be non-empty and unique within a receipt".to_string(),
                details: None,
            });
        }
        normalized.push(s);
    }

    let placeholders = std::iter::repeat_n("?", normalized.len())
        .collect::<Vec<_>>()
        .join(", ");
    let mut dup_vals = Vec::with_capacity(normalized.len() + 2);
    dup_vals.push(SqlValue::Text(args.tenant_id.to_string()));
    dup_vals.push(SqlValue::Text(args.product_id.to_string()));
    for s in &normalized {
        dup_vals.push(SqlValue::Text(s.clone()));
    }
    let existing: Vec<String> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT serial_number FROM product_serials
             WHERE tenant_id = ? AND product_id = ? AND serial_number IN ({placeholders})"
        ))?;
        stmt.query_map(params_from_iter(dup_vals.iter()), |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    if !existing.is_empty() {
        return Err(ProductSerialError::Conflict {
            error_code: "PRODUCT_SERIAL_DUPLICATE",
            message: "One or more serial numbers already exist for this product".to_string(),
            details: Some(json!({ "serialNumbers": existing })),
        });
    }

    let now = now_iso_utc();
    let unit_cost_rounded = round_money(args.unit_cost);
    let unit_cost_cents =
        to_cents_i128(unit_cost_rounded).ok_or_else(|| ProductSerialError::BadRequest {
            error_code: Some("INVENTORY_VALUE_OUT_OF_RANGE"),
            message: "Unit cost exceeds exact cent range".to_string(),
            details: None,
        })?;
    let previous_stock =
        get_product_stock(tx, args.tenant_id, None, args.product_id)?.map_or(0.0, |p| p.stock);

    let mut rows = Vec::with_capacity(normalized.len());
    for serial_number in normalized {
        let id = nanoid_21();
        let row = ReceivedProductSerialDto {
            id: id.clone(),
            tenant_id: args.tenant_id.to_string(),
            current_site_id: args.site_id.to_string(),
            product_id: args.product_id.to_string(),
            source_purchase_item_id: None,
            serial_number,
            status: "in_stock".to_string(),
            sale_item_id: None,
            unit_cost: unit_cost_rounded,
            warranty_expires_at: args.warranty_expires_at.map(ToString::to_string),
            received_at: now.clone(),
            sold_at: None,
            returned_at: None,
            notes: args.notes.map(ToString::to_string),
            sync_status: "pending".to_string(),
            sync_version: 1,
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        tx.execute(
            "INSERT INTO product_serials (
                id, tenant_id, current_site_id, product_id, source_purchase_item_id,
                serial_number, status, sale_item_id, unit_cost, warranty_expires_at,
                received_at, sold_at, returned_at, notes, sync_status, sync_version,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, 'in_stock', NULL, ?6, ?7, ?8, NULL, NULL, ?9, 'pending', 1, ?8, ?8)",
            params![
                row.id,
                row.tenant_id,
                row.current_site_id,
                row.product_id,
                row.serial_number,
                row.unit_cost,
                row.warranty_expires_at,
                row.created_at,
                row.notes,
            ],
        )?;
        let sync_val = serde_json::to_value(&row).unwrap_or_else(|_| json!({}));
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "product_serials",
                entity_id: &id,
                operation: "create",
                data: &sync_val,
                device_id: args.device_id,
                idempotency_key: None,
                operation_id: None,
            },
        )?;
        rows.push(row);
    }

    let count = rows.len() as i64;
    apply_inventory_balance_delta_opts_in_tx(
        tx,
        args.tenant_id,
        args.site_id,
        args.product_id,
        count as f64,
        0.0,
        None,
        true,
        &now,
    )?;

    let received_cents_i128 = unit_cost_cents
        .checked_mul(i128::from(count))
        .filter(|c| c.abs() <= 9_007_199_254_740_991)
        .ok_or_else(|| ProductSerialError::BadRequest {
            error_code: Some("INVENTORY_VALUE_OUT_OF_RANGE"),
            message: "Received inventory value exceeds exact cent range".to_string(),
            details: None,
        })?;
    let received_cents = received_cents_i128 as i64;

    let movement_id = nanoid_21();
    let movement_notes = args
        .notes
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("Serial receipt · {count} units"));
    let first_serial_id = rows[0].id.as_str();
    tx.execute(
        "INSERT INTO inventory_movements (
            id, tenant_id, product_id, site_id, type,
            inventory_value_delta_cents, cogs_value_delta_cents,
            quantity, previous_stock, new_stock, reference, notes,
            created_by, sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, 'purchase', ?5, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'pending', 1, ?12)",
        params![
            movement_id,
            args.tenant_id,
            args.product_id,
            args.site_id,
            received_cents,
            count as f64,
            previous_stock,
            previous_stock + (count as f64),
            first_serial_id,
            movement_notes,
            args.actor_id,
            now,
        ],
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "inventory_movements",
            entity_id: &movement_id,
            operation: "create",
            data: &json!({
                "inventoryValueDeltaCents": received_cents,
                "cogsValueDeltaCents": received_cents,
                "id": movement_id,
                "productId": args.product_id,
                "quantity": count,
            }),
            device_id: args.device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let after_audit = json!({
        "siteId": args.site_id,
        "count": count,
        "unitCost": args.unit_cost,
    });
    let meta = json!({ "movementId": movement_id });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.actor_id,
            action: "inventory.serial.receive",
            resource_type: "product",
            resource_id: args.product_id,
            before: None,
            after: Some(&after_audit),
            metadata: Some(&meta),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(rows)
}

pub fn list_product_serials(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    sellable_only: bool,
    include_cost: bool,
) -> Result<Vec<ProductSerialUnitDto>, ProductSerialError> {
    if !is_active_tenant_site(conn, tenant_id, site_id)? {
        return Err(ProductSerialError::NotFound {
            error_code: Some("AUTHORITY_SITE_NOT_FOUND"),
            message: "Pairing site was not found for this tenant".to_string(),
            details: Some(json!({ "siteId": site_id })),
        });
    }

    let status_clause = if sellable_only {
        " AND status IN ('in_stock', 'returned')"
    } else {
        ""
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT id, tenant_id, current_site_id, product_id, source_purchase_item_id,
                serial_number, status, custody_version, stock_status_before_missing,
                sale_item_id, unit_cost, warranty_expires_at, received_at, sold_at,
                returned_at, notes, sync_status, sync_version, created_at, updated_at
         FROM product_serials
         WHERE tenant_id = ?1 AND current_site_id = ?2 AND product_id = ?3{status_clause}
         ORDER BY serial_number ASC"
    ))?;
    let rows = stmt
        .query_map(params![tenant_id, site_id, product_id], |r| {
            let raw_cost: f64 = r.get(10)?;
            Ok(ProductSerialUnitDto {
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
                unit_cost: include_cost.then_some(raw_cost),
                warranty_expires_at: r.get(11)?,
                received_at: r.get(12)?,
                sold_at: r.get(13)?,
                returned_at: r.get(14)?,
                notes: r.get(15)?,
                sync_status: r.get(16)?,
                sync_version: r.get(17)?,
                created_at: r.get(18)?,
                updated_at: r.get(19)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn has_tracked_serial_products(conn: &Connection, tenant_id: &str) -> Result<bool, DbError> {
    Ok(conn
        .prepare_cached(
            "SELECT 1 FROM products WHERE tenant_id = ?1 AND tracks_serials = 1 LIMIT 1",
        )?
        .exists(params![tenant_id])?)
}

pub fn lookup_product_serial(
    conn: &Connection,
    tenant_id: &str,
    serial_number: &str,
) -> Result<Vec<ProductSerialLookupItemDto>, DbError> {
    let normalized = normalize_serial_number(serial_number);
    let mut stmt = conn.prepare_cached(
        "SELECT ps.id, ps.serial_number, ps.status, ps.current_site_id,
                ps.received_at, ps.sold_at, ps.returned_at, ps.warranty_expires_at,
                p.id, p.name, p.sku,
                s.id, s.sale_number,
                c.id, c.name,
                st.name
         FROM product_serials ps
         INNER JOIN products p ON ps.product_id = p.id
         INNER JOIN sites st ON ps.current_site_id = st.id
         LEFT JOIN sale_items si ON ps.sale_item_id = si.id
         LEFT JOIN sales s ON si.sale_id = s.id
         LEFT JOIN customers c ON s.customer_id = c.id
         WHERE ps.tenant_id = ?1 AND ps.serial_number = ?2",
    )?;
    let mut rows: Vec<ProductSerialLookupItemDto> = stmt
        .query_map(params![tenant_id, normalized], |r| {
            Ok(ProductSerialLookupItemDto {
                id: r.get(0)?,
                serial_number: r.get(1)?,
                status: r.get(2)?,
                current_site_id: r.get(3)?,
                received_at: r.get(4)?,
                sold_at: r.get(5)?,
                returned_at: r.get(6)?,
                warranty_expires_at: r.get(7)?,
                product_id: r.get(8)?,
                product_name: r.get(9)?,
                product_sku: r.get(10)?,
                sale_id: r.get(11)?,
                sale_number: r.get(12)?,
                customer_id: r.get(13)?,
                customer_name: r.get(14)?,
                current_site_name: r.get(15)?,
                history: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut hist_stmt = conn.prepare_cached(
        "SELECT sis.id, sis.sale_item_id, s.id, s.sale_number, s.status, s.payment_status,
                c.id, c.name, s.created_at
         FROM sale_item_serials sis
         INNER JOIN sale_items si ON sis.sale_item_id = si.id
         INNER JOIN sales s ON si.sale_id = s.id
         LEFT JOIN customers c ON s.customer_id = c.id
         WHERE sis.tenant_id = ?1 AND sis.product_serial_id = ?2
         ORDER BY s.created_at ASC",
    )?;

    for item in &mut rows {
        item.history = hist_stmt
            .query_map(params![tenant_id, item.id], |r| {
                Ok(ProductSerialSaleHistoryDto {
                    sale_item_serial_id: r.get(0)?,
                    sale_item_id: r.get(1)?,
                    sale_id: r.get(2)?,
                    sale_number: r.get(3)?,
                    sale_status: r.get(4)?,
                    payment_status: r.get(5)?,
                    customer_id: r.get(6)?,
                    customer_name: r.get(7)?,
                    sold_at: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
    }

    Ok(rows)
}
