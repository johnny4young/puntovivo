//! Transactional purchasing and purchase-order mutations:
//! - `orders.{create,submitDraft,void}`
//! - `purchases.create` (aggregate retail fast path)
//! - `purchases.createFromOrder` (aggregate full/partial receipt fast path)
//!
//! Lot-tracked and serialized receipts delegate cleanly to upstream Fastify
//! before reserving the idempotency key so lot/serial custody stays single-sourced.

use std::collections::{HashMap, HashSet};

use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::dashboard::parse_supported_timezone;
use crate::idempotency::{CommandIdentity, IdempotencyLookup, complete_command_in_tx};
use crate::inventory::ensure_inventory_balances_for_site_in_tx;
use crate::inventory_write::{
    InventoryWriteError, ValueDeltaCents, apply_inventory_balance_delta_in_tx,
    assert_aggregate_stock_mutation_allowed, ensure_primary_inventory_balance_snapshot,
    get_product_stock_total_in_tx, get_site_on_hand_in_tx, plan_receipt_reversal_cents,
    prepare_product_receipt_in_tx, read_product_valuation,
    resolve_write_site_id_or_reject_multi_site, round_quantity, sync_catalog_cost_from_pools_in_tx,
    to_cents_i128,
};
use crate::locale::resolve_tenant_locale;
use crate::money::round_money;
use crate::provider_payables::find_linked_payable_invoice_id;
use crate::purchasing::{
    OrderDetailRecord, PurchaseDetailRecord, get_order_record, get_purchase_record,
};
use crate::sales_create::allocate_inventory_value_cents;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

const QUANTITY_EPSILON: f64 = 1e-6;

#[derive(Debug)]
pub enum PurchasingWriteError {
    NotFound(String),
    BadRequest {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    Forbidden {
        error_code: Option<&'static str>,
        message: String,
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

impl From<DbError> for PurchasingWriteError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for PurchasingWriteError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

impl From<InventoryWriteError> for PurchasingWriteError {
    fn from(err: InventoryWriteError) -> Self {
        match err {
            InventoryWriteError::NotFound(m) => Self::NotFound(m),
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
            } => Self::Forbidden {
                error_code: Some(error_code),
                message,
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

// ============================================================================
// Shared sequential, site, and provider helpers
// ============================================================================

struct SequentialContext {
    id: String,
    site_id: String,
    site_name: String,
}

fn validate_active_provider(
    conn: &Connection,
    tenant_id: &str,
    provider_id: &str,
) -> Result<(), PurchasingWriteError> {
    let active: Option<Option<i64>> = conn
        .query_row(
            "SELECT is_active FROM providers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![provider_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    match active {
        Some(Some(0)) | None => Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Selected provider was not found or is inactive".to_string(),
            details: None,
        }),
        Some(_) => Ok(()),
    }
}

struct SequentialSpec<'a> {
    doc_type: &'a str,
    missing_code: &'static str,
    missing_site_msg: &'a str,
    missing_org_msg: &'a str,
}

fn resolve_document_sequential(
    conn: &Connection,
    tenant_id: &str,
    spec: &SequentialSpec<'_>,
    preferred_site_id: Option<&str>,
    paired_site_id: Option<&str>,
) -> Result<SequentialContext, PurchasingWriteError> {
    if let Some(sid) = preferred_site_id {
        let row = conn
            .query_row(
                "SELECT seq.id, seq.site_id, s.name
                 FROM sequentials seq
                 INNER JOIN sites s ON seq.site_id = s.id
                 WHERE seq.tenant_id = ?1
                   AND seq.document_type = ?2
                   AND s.tenant_id = ?1
                   AND s.is_active = 1
                   AND seq.site_id = ?3
                 LIMIT 1",
                params![tenant_id, spec.doc_type, sid],
                |r| {
                    Ok(SequentialContext {
                        id: r.get(0)?,
                        site_id: r.get(1)?,
                        site_name: r.get(2)?,
                    })
                },
            )
            .optional()?;
        return row.ok_or_else(|| PurchasingWriteError::BadRequest {
            error_code: Some(spec.missing_code),
            message: spec.missing_site_msg.to_string(),
            details: Some(json!({ "siteId": sid })),
        });
    }

    let fallback_site =
        resolve_write_site_id_or_reject_multi_site(conn, tenant_id, None, paired_site_id)?;

    let row = match fallback_site {
        Some(ref fsid) => conn
            .query_row(
                "SELECT seq.id, seq.site_id, s.name
                 FROM sequentials seq
                 INNER JOIN sites s ON seq.site_id = s.id
                 WHERE seq.tenant_id = ?1
                   AND seq.document_type = ?2
                   AND s.tenant_id = ?1
                   AND s.is_active = 1
                   AND seq.site_id = ?3
                 ORDER BY s.name ASC
                 LIMIT 1",
                params![tenant_id, spec.doc_type, fsid],
                |r| {
                    Ok(SequentialContext {
                        id: r.get(0)?,
                        site_id: r.get(1)?,
                        site_name: r.get(2)?,
                    })
                },
            )
            .optional()?,
        None => conn
            .query_row(
                "SELECT seq.id, seq.site_id, s.name
                 FROM sequentials seq
                 INNER JOIN sites s ON seq.site_id = s.id
                 WHERE seq.tenant_id = ?1
                   AND seq.document_type = ?2
                   AND s.tenant_id = ?1
                   AND s.is_active = 1
                 ORDER BY s.name ASC
                 LIMIT 1",
                params![tenant_id, spec.doc_type],
                |r| {
                    Ok(SequentialContext {
                        id: r.get(0)?,
                        site_id: r.get(1)?,
                        site_name: r.get(2)?,
                    })
                },
            )
            .optional()?,
    };

    row.ok_or_else(|| PurchasingWriteError::BadRequest {
        error_code: Some(spec.missing_code),
        message: spec.missing_org_msg.to_string(),
        details: None,
    })
}

fn allocate_next_sequential_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    sequential_id: &str,
    updated_at: &str,
) -> Result<String, PurchasingWriteError> {
    let current: Option<(String, i64)> = tx
        .query_row(
            "SELECT prefix, current_value FROM sequentials WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![sequential_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((prefix, current_value)) = current else {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("DOCUMENT_SEQUENTIAL_CHANGED"),
            message: "The selected document sequential is no longer available".to_string(),
            details: Some(json!({ "sequentialId": sequential_id })),
        });
    };

    let next_val = current_value + 1;
    let changed = tx.execute(
        "UPDATE sequentials
         SET current_value = ?1, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND current_value = ?5",
        params![
            next_val,
            updated_at,
            sequential_id,
            tenant_id,
            current_value
        ],
    )?;
    if changed != 1 {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("DOCUMENT_SEQUENTIAL_CHANGED"),
            message: "The document sequential changed while its number was being allocated"
                .to_string(),
            details: Some(json!({
                "sequentialId": sequential_id,
                "expectedValue": current_value,
            })),
        });
    }

    Ok(format!("{prefix}{next_val:06}"))
}

pub fn build_voided_order_notes(existing_notes: Option<&str>, reason: Option<&str>) -> String {
    let prefix = match existing_notes {
        Some(n) if !n.is_empty() => format!("{n} | "),
        _ => String::new(),
    };
    match reason {
        Some(r) if !r.is_empty() => format!("{prefix}Voided: {r}"),
        _ => format!("{prefix}Voided"),
    }
}

fn check_tenant_business_timezone(
    conn: &Connection,
    tenant_id: &str,
) -> Result<(), PurchasingWriteError> {
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    if parse_supported_timezone(&locale.timezone).is_none() {
        return Err(PurchasingWriteError::PreconditionFailed {
            error_code: "TENANT_TIMEZONE_INVALID",
            message: "Tenant business timezone is unsupported".to_string(),
        });
    }
    Ok(())
}

// ============================================================================
// orders.create
// ============================================================================

#[derive(Debug, Clone)]
pub struct CreateOrderItemInput {
    pub product_id: String,
    pub unit_id: String,
    pub quantity: f64,
    pub cost_per_unit: f64,
}

#[derive(Debug, Clone)]
pub struct CreateOrderArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub request_site_id: Option<&'a str>,
    pub paired_site_id: Option<&'a str>,
    pub provider_id: &'a str,
    pub status: &'a str,
    pub notes: Option<&'a str>,
    pub items: &'a [CreateOrderItemInput],
}

pub fn create_order_tx(
    conn: &mut Connection,
    args: &CreateOrderArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<OrderDetailRecord, PurchasingWriteError> {
    validate_active_provider(conn, args.tenant_id, args.provider_id)?;
    let seq_ctx = resolve_document_sequential(
        conn,
        args.tenant_id,
        &SequentialSpec {
            doc_type: "order",
            missing_code: "ORDER_SEQUENTIAL_MISSING",
            missing_site_msg: "No active order sequential is configured for the selected site",
            missing_org_msg: "No active order sequential is configured for the current organization",
        },
        args.request_site_id,
        args.paired_site_id,
    )?;

    struct ResolvedOrderRow {
        id: String,
        product_id: String,
        quantity: f64,
        unit_id: String,
        unit_equivalence: f64,
        cost_per_unit: f64,
        base_unit_cost: f64,
        total: f64,
    }

    let mut subtotal = 0.0_f64;
    let mut rows = Vec::with_capacity(args.items.len());

    for item in args.items {
        let prod: Option<(String, bool, bool)> = conn
            .query_row(
                "SELECT name, coalesce(is_active, 1), tracks_stock
                 FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![item.product_id, args.tenant_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, i64>(2)? != 0,
                    ))
                },
            )
            .optional()?;
        let Some((prod_name, is_active, tracks_stock)) = prod else {
            return Err(PurchasingWriteError::NotFound(format!(
                "Product {} was not found or is inactive",
                item.product_id
            )));
        };
        if !is_active {
            return Err(PurchasingWriteError::NotFound(format!(
                "Product {} was not found or is inactive",
                item.product_id
            )));
        }
        if !tracks_stock {
            return Err(PurchasingWriteError::BadRequest {
                error_code: Some("PRODUCT_SERVICE_STOCK_NOT_TRACKED"),
                message: "A service item does not manage inventory and cannot receive stock"
                    .to_string(),
                details: None,
            });
        }

        let unit_row: Option<(f64, bool)> = conn
            .query_row(
                "SELECT uxp.equivalence, coalesce(u.is_active, 1)
                 FROM unit_x_product uxp
                 INNER JOIN units u ON uxp.unit_id = u.id AND u.tenant_id = ?3
                 WHERE uxp.product_id = ?1 AND uxp.unit_id = ?2
                 LIMIT 1",
                params![item.product_id, item.unit_id, args.tenant_id],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
            )
            .optional()?;
        let Some((equivalence, unit_active)) = unit_row else {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!("Unit selection is invalid for product \"{prod_name}\""),
                details: None,
            });
        };
        if !unit_active || !equivalence.is_finite() || equivalence <= 0.0 {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!("Unit selection is invalid for product \"{prod_name}\""),
                details: None,
            });
        }

        let cost_per_unit = round_money(item.cost_per_unit);
        let base_unit_cost = round_money(cost_per_unit / equivalence);
        let total = round_money(cost_per_unit * item.quantity);
        subtotal = round_money(subtotal + total);

        rows.push(ResolvedOrderRow {
            id: nanoid_21(),
            product_id: item.product_id.clone(),
            quantity: item.quantity,
            unit_id: item.unit_id.clone(),
            unit_equivalence: equivalence,
            cost_per_unit,
            base_unit_cost,
            total,
        });
    }

    let now = now_iso_utc();
    let order_id = nanoid_21();
    let total = subtotal;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let order_number = allocate_next_sequential_in_tx(&tx, args.tenant_id, &seq_ctx.id, &now)?;

    tx.execute(
        "INSERT INTO orders (
            id, tenant_id, order_number, provider_id, site_id, status,
            subtotal, total, notes, created_by, sync_status, sync_version,
            created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending', 1, ?11, ?11)",
        params![
            order_id,
            args.tenant_id,
            order_number,
            args.provider_id,
            seq_ctx.site_id,
            args.status,
            subtotal,
            total,
            args.notes,
            args.user_id,
            now,
        ],
    )?;

    for row in &rows {
        tx.execute(
            "INSERT INTO order_items (
                id, order_id, product_id, quantity, unit_id,
                unit_equivalence, cost_per_unit, base_unit_cost, total
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                row.id,
                order_id,
                row.product_id,
                row.quantity,
                row.unit_id,
                row.unit_equivalence,
                row.cost_per_unit,
                row.base_unit_cost,
                row.total,
            ],
        )?;
    }

    let after_val = json!({
        "status": args.status,
        "orderNumber": order_number,
        "total": total,
        "lineCount": rows.len(),
    });
    let meta_val = json!({
        "providerId": args.provider_id,
        "siteId": seq_ctx.site_id,
        "siteName": seq_ctx.site_name,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "order.create",
            resource_type: "order",
            resource_id: &order_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    for row in &rows {
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "order_items",
                entity_id: &row.id,
                operation: "create",
                data: &json!({
                    "id": row.id,
                    "orderId": order_id,
                    "productId": row.product_id,
                    "quantity": row.quantity,
                    "unitId": row.unit_id,
                    "unitEquivalence": row.unit_equivalence,
                    "costPerUnit": row.cost_per_unit,
                    "baseUnitCost": row.base_unit_cost,
                    "total": row.total,
                }),
                device_id: Some(args.device_id),
                idempotency_key: Some(args.idempotency_key),
                operation_id: Some(args.operation_id),
            },
        )?;
    }
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "orders",
            entity_id: &order_id,
            operation: "create",
            data: &json!({
                "id": order_id,
                "orderNumber": order_number,
                "providerId": args.provider_id,
                "siteId": seq_ctx.site_id,
                "status": args.status,
                "total": total,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    let result = get_order_record(&tx, args.tenant_id, &order_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Order not found".to_string()))?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "orders.create",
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
// orders.submitDraft & orders.void
// ============================================================================

#[derive(Debug, Clone)]
pub struct OrderTransitionArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub user_role: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub paired_site_id: Option<&'a str>,
    pub order_id: &'a str,
    pub reason: Option<&'a str>,
}

struct OrderHeadRow {
    order_number: String,
    provider_id: String,
    site_id: String,
    status: String,
    total: f64,
    notes: Option<String>,
    sync_version: Option<i64>,
    updated_at: String,
}

fn read_order_head(
    conn: &Connection,
    tenant_id: &str,
    order_id: &str,
) -> Result<Option<OrderHeadRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT order_number, provider_id, site_id, status, total, notes, sync_version, updated_at
             FROM orders WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![order_id, tenant_id],
            |r| {
                Ok(OrderHeadRow {
                    order_number: r.get(0)?,
                    provider_id: r.get(1)?,
                    site_id: r.get(2)?,
                    status: r.get(3)?,
                    total: r.get(4)?,
                    notes: r.get(5)?,
                    sync_version: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            },
        )
        .optional()?)
}

pub fn submit_order_draft_tx(
    conn: &mut Connection,
    args: &OrderTransitionArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<OrderDetailRecord, PurchasingWriteError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = read_order_head(&tx, args.tenant_id, args.order_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Order not found".to_string()))?;

    if let Some(psid) = args.paired_site_id
        && current.site_id != psid
    {
        return Err(PurchasingWriteError::Forbidden {
            error_code: Some("DEVICE_PAIRED_SITE_MISMATCH"),
            message:
                "This terminal is paired to a different site and cannot operate on the requested site"
                    .to_string(),
        });
    }
    if current.status != "draft" {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("ORDER_DRAFT_INVALID_STATUS"),
            message: "Only a purchase-order draft can be submitted".to_string(),
            details: Some(json!({ "status": current.status })),
        });
    }

    let next_sync_version = current.sync_version.unwrap_or(0) + 1;
    let changed = match current.sync_version {
        Some(sv) => tx.execute(
            "UPDATE orders
             SET status = 'submitted', updated_at = ?1, sync_status = 'pending', sync_version = ?2
             WHERE id = ?3 AND tenant_id = ?4 AND status = 'draft' AND sync_version = ?5 AND updated_at = ?6",
            params![now, next_sync_version, args.order_id, args.tenant_id, sv, current.updated_at],
        )?,
        None => tx.execute(
            "UPDATE orders
             SET status = 'submitted', updated_at = ?1, sync_status = 'pending', sync_version = ?2
             WHERE id = ?3 AND tenant_id = ?4 AND status = 'draft' AND sync_version IS NULL AND updated_at = ?5",
            params![now, next_sync_version, args.order_id, args.tenant_id, current.updated_at],
        )?,
    };
    if changed != 1 {
        return Err(PurchasingWriteError::Conflict {
            error_code: None,
            message: "Order changed while it was being submitted".to_string(),
            details: None,
        });
    }

    let before_val = json!({
        "status": "draft",
        "orderNumber": current.order_number,
        "total": current.total,
    });
    let after_val = json!({ "status": "submitted" });
    let meta_val = json!({
        "providerId": current.provider_id,
        "siteId": current.site_id,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "order.submit",
            resource_type: "order",
            resource_id: args.order_id,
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
            entity_type: "orders",
            entity_id: args.order_id,
            operation: "update",
            data: &json!({ "id": args.order_id, "status": "submitted" }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    let result = get_order_record(&tx, args.tenant_id, args.order_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Order not found".to_string()))?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "orders.submitDraft",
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

pub fn void_order_tx(
    conn: &mut Connection,
    args: &OrderTransitionArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<OrderDetailRecord, PurchasingWriteError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = read_order_head(&tx, args.tenant_id, args.order_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Order not found".to_string()))?;

    if let Some(psid) = args.paired_site_id
        && current.site_id != psid
    {
        return Err(PurchasingWriteError::Forbidden {
            error_code: Some("DEVICE_PAIRED_SITE_MISMATCH"),
            message:
                "This terminal is paired to a different site and cannot operate on the requested site"
                    .to_string(),
        });
    }
    if current.status == "voided" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Order is already voided".to_string(),
            details: None,
        });
    }
    if matches!(current.status.as_str(), "received" | "partial_received") {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Orders with received stock cannot be voided".to_string(),
            details: None,
        });
    }
    if args.user_role != "admin" && current.status != "draft" {
        return Err(PurchasingWriteError::Forbidden {
            error_code: None,
            message: "Only administrators can void a submitted purchase order".to_string(),
        });
    }

    let next_notes = build_voided_order_notes(current.notes.as_deref(), args.reason);
    let next_sync_version = current.sync_version.unwrap_or(0) + 1;
    let changed = match current.sync_version {
        Some(sv) => tx.execute(
            "UPDATE orders
             SET status = 'voided', notes = ?1, updated_at = ?2, sync_status = 'pending', sync_version = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND status = ?6 AND sync_version = ?7 AND updated_at = ?8",
            params![
                next_notes,
                now,
                next_sync_version,
                args.order_id,
                args.tenant_id,
                current.status,
                sv,
                current.updated_at
            ],
        )?,
        None => tx.execute(
            "UPDATE orders
             SET status = 'voided', notes = ?1, updated_at = ?2, sync_status = 'pending', sync_version = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND status = ?6 AND sync_version IS NULL AND updated_at = ?7",
            params![
                next_notes,
                now,
                next_sync_version,
                args.order_id,
                args.tenant_id,
                current.status,
                current.updated_at
            ],
        )?,
    };
    if changed != 1 {
        return Err(PurchasingWriteError::Conflict {
            error_code: None,
            message: "Order changed while it was being voided".to_string(),
            details: None,
        });
    }

    let before_val = json!({
        "status": current.status,
        "orderNumber": current.order_number,
        "total": current.total,
    });
    let after_val = json!({ "status": "voided" });
    let mut meta = Map::new();
    meta.insert("siteId".into(), json!(current.site_id));
    if let Some(r) = args.reason
        && !r.is_empty()
    {
        meta.insert("reason".into(), json!(r));
    }
    let meta_val = Value::Object(meta);
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "order.void",
            resource_type: "order",
            resource_id: args.order_id,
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
            entity_type: "orders",
            entity_id: args.order_id,
            operation: "update",
            data: &json!({
                "id": args.order_id,
                "status": "voided",
                "reason": args.reason,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    let result = get_order_record(&tx, args.tenant_id, args.order_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Order not found".to_string()))?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "orders.void",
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
// Fast-path eligibility checks for purchases.create & purchases.createFromOrder
// ============================================================================

/// Returns `true` when all referenced products are standard aggregate items
/// (not lot-tracked and not serial-tracked). Lot/serial receipts fall back to
/// Fastify before idempotency reservation so lot/serial custody stays single-sourced.
pub fn are_products_aggregate_only(
    conn: &Connection,
    tenant_id: &str,
    product_ids: &[String],
) -> Result<bool, DbError> {
    if product_ids.is_empty() {
        return Ok(true);
    }
    let unique: Vec<&String> = product_ids
        .iter()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let placeholders: String = (0..unique.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut sql_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    for pid in unique {
        sql_params.push(SqlValue::Text(pid.clone()));
    }
    let non_aggregate: Option<i64> = conn
        .query_row(
            &format!(
                "SELECT 1 FROM products
                 WHERE tenant_id = ?1 AND id IN ({placeholders})
                   AND (tracks_lots = 1 OR tracks_serials = 1)
                 LIMIT 1"
            ),
            params_from_iter(sql_params.iter()),
            |r| r.get(0),
        )
        .optional()?;
    Ok(non_aggregate.is_none())
}

pub fn is_order_aggregate_only(
    conn: &Connection,
    tenant_id: &str,
    order_id: &str,
) -> Result<bool, DbError> {
    let non_aggregate: Option<i64> = conn
        .query_row(
            "SELECT 1
             FROM order_items oi
             INNER JOIN products p ON p.id = oi.product_id AND p.tenant_id = ?1
             WHERE oi.order_id = ?2
               AND (p.tracks_lots = 1 OR p.tracks_serials = 1)
             LIMIT 1",
            params![tenant_id, order_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(non_aggregate.is_none())
}

// ============================================================================
// purchases.create (aggregate fast path)
// ============================================================================

#[derive(Debug, Clone)]
pub struct CreatePurchaseItemInput {
    pub product_id: String,
    pub unit_id: String,
    pub quantity: f64,
    pub cost_per_unit: f64,
}

#[derive(Debug, Clone)]
pub struct CreatePurchaseArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub request_site_id: Option<&'a str>,
    pub paired_site_id: Option<&'a str>,
    pub provider_id: &'a str,
    pub notes: Option<&'a str>,
    pub document_type: Option<&'a str>,
    pub document_number: Option<&'a str>,
    pub items: &'a [CreatePurchaseItemInput],
}

#[allow(clippy::too_many_arguments)]
fn apply_aggregate_purchase_line_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    user_id: &str,
    site_id: &str,
    purchase_id: &str,
    purchase_item_id: &str,
    source_order_item_id: Option<&str>,
    product_id: &str,
    unit_id: &str,
    quantity: f64,
    unit_equivalence: f64,
    normalized_quantity: f64,
    cost_per_unit: f64,
    base_unit_cost: f64,
    line_total: f64,
    revalue_source: &str,
    movement_notes: &str,
    operation_id: &str,
    now: &str,
    product_stock_state: &mut HashMap<String, f64>,
    site_balance_state: &mut HashMap<String, f64>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<(), PurchasingWriteError> {
    let receipt_value_cents =
        to_cents_i128(line_total).ok_or_else(|| PurchasingWriteError::Conflict {
            error_code: Some("INVENTORY_VALUE_INVALID"),
            message: "Invalid inventory value".to_string(),
            details: None,
        })?;
    let receipt_cents_i64 =
        i64::try_from(receipt_value_cents).map_err(|_| PurchasingWriteError::Conflict {
            error_code: Some("INVENTORY_VALUE_INVALID"),
            message: "Inventory value cents overflow".to_string(),
            details: None,
        })?;

    tx.execute(
        "INSERT INTO purchase_items (
            id, purchase_id, product_id, source_order_item_id,
            quantity, unit_id, unit_equivalence, cost_per_unit,
            base_unit_cost, total, inventory_value_cents, cogs_value_cents
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
        params![
            purchase_item_id,
            purchase_id,
            product_id,
            source_order_item_id,
            quantity,
            unit_id,
            unit_equivalence,
            cost_per_unit,
            base_unit_cost,
            line_total,
            receipt_cents_i64,
        ],
    )?;

    let previous_stock = match product_stock_state.get(product_id) {
        Some(&v) => v,
        None => get_product_stock_total_in_tx(tx, tenant_id, product_id)?,
    };
    let new_stock = round_quantity(previous_stock + normalized_quantity, 12);
    let previous_site_balance = match site_balance_state.get(product_id) {
        Some(&v) => v,
        None => get_site_on_hand_in_tx(tx, tenant_id, site_id, product_id)?,
    };
    let new_site_balance = round_quantity(previous_site_balance + normalized_quantity, 12);
    product_stock_state.insert(product_id.to_string(), new_stock);
    site_balance_state.insert(product_id.to_string(), new_site_balance);

    ensure_primary_inventory_balance_snapshot(tx, tenant_id, product_id, now)?;
    let valuation_before = read_product_valuation(tx, tenant_id, product_id)?;

    tx.execute(
        "UPDATE products
         SET cost = ?1,
             initial_cost = ?1,
             version = version + CASE WHEN cost IS NOT ?1 OR initial_cost IS NOT ?1 THEN 1 ELSE 0 END,
             sync_status = 'pending',
             sync_version = coalesce(sync_version, 0) + 1,
             updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4",
        params![base_unit_cost, now, product_id, tenant_id],
    )?;

    prepare_product_receipt_in_tx(
        tx,
        valuation_before.as_ref(),
        normalized_quantity,
        receipt_value_cents,
        base_unit_cost,
        base_unit_cost,
        user_id,
        revalue_source,
        purchase_id,
        Some(operation_id),
        anchor_key,
    )?;

    apply_inventory_balance_delta_in_tx(
        tx,
        tenant_id,
        site_id,
        product_id,
        normalized_quantity,
        previous_site_balance,
        Some(ValueDeltaCents {
            inventory_cents: receipt_value_cents,
            cogs_cents: receipt_value_cents,
        }),
        now,
    )?;

    sync_catalog_cost_from_pools_in_tx(tx, tenant_id, product_id, now)?;

    tx.execute(
        "INSERT INTO inventory_movements (
            id, tenant_id, product_id, site_id,
            inventory_value_delta_cents, cogs_value_delta_cents,
            type, quantity, previous_stock, new_stock,
            reference, notes, created_by, sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, 'purchase', ?6, ?7, ?8, ?9, ?10, ?11, 'pending', 1, ?12)",
        params![
            nanoid_21(),
            tenant_id,
            product_id,
            site_id,
            receipt_cents_i64,
            normalized_quantity,
            previous_stock,
            new_stock,
            purchase_id,
            movement_notes,
            user_id,
            now,
        ],
    )?;

    Ok(())
}

pub fn create_aggregate_purchase_tx(
    conn: &mut Connection,
    args: &CreatePurchaseArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<PurchaseDetailRecord, PurchasingWriteError> {
    validate_active_provider(conn, args.tenant_id, args.provider_id)?;
    check_tenant_business_timezone(conn, args.tenant_id)?;

    let seq_ctx = resolve_document_sequential(
        conn,
        args.tenant_id,
        &SequentialSpec {
            doc_type: "purchase",
            missing_code: "PURCHASE_SEQUENTIAL_MISSING",
            missing_site_msg: "No active purchase sequential is configured for the selected site",
            missing_org_msg: "No active purchase sequential is configured for the current organization",
        },
        args.request_site_id,
        args.paired_site_id,
    )?;

    let site_id = args.request_site_id.unwrap_or(&seq_ctx.site_id).to_string();
    let site_row: Option<(String, bool)> = conn
        .query_row(
            "SELECT name, coalesce(is_active, 1) FROM sites WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![args.tenant_id, site_id],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
        )
        .optional()?;
    let Some((site_name, site_active)) = site_row else {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Selected purchase site was not found or is inactive".to_string(),
            details: None,
        });
    };
    if !site_active {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Selected purchase site was not found or is inactive".to_string(),
            details: None,
        });
    }

    let now = now_iso_utc();
    let purchase_id = nanoid_21();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    struct ResolvedLine {
        id: String,
        product_id: String,
        unit_id: String,
        quantity: f64,
        unit_equivalence: f64,
        normalized_quantity: f64,
        cost_per_unit: f64,
        base_unit_cost: f64,
        total: f64,
    }

    let mut subtotal = 0.0_f64;
    let mut base_units_received = 0.0_f64;
    let mut lines = Vec::with_capacity(args.items.len());

    for item in args.items {
        let prod: Option<(String, bool, bool, bool, bool, String)> = tx
            .query_row(
                "SELECT name, coalesce(is_active, 1), tracks_stock, tracks_lots, tracks_serials, catalog_type
                 FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![item.product_id, args.tenant_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, i64>(2)? != 0,
                        r.get::<_, i64>(3)? != 0,
                        r.get::<_, i64>(4)? != 0,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((prod_name, is_active, tracks_stock, tracks_lots, tracks_serials, catalog_type)) =
            prod
        else {
            return Err(PurchasingWriteError::NotFound(format!(
                "Product {} was not found or is inactive",
                item.product_id
            )));
        };
        if !is_active {
            return Err(PurchasingWriteError::NotFound(format!(
                "Product {} was not found or is inactive",
                item.product_id
            )));
        }
        if !tracks_stock {
            return Err(PurchasingWriteError::BadRequest {
                error_code: Some("PRODUCT_SERVICE_STOCK_NOT_TRACKED"),
                message: "A service item does not manage inventory and cannot receive stock"
                    .to_string(),
                details: None,
            });
        }

        let unit_row: Option<(f64, bool)> = tx
            .query_row(
                "SELECT uxp.equivalence, coalesce(u.is_active, 1)
                 FROM unit_x_product uxp
                 INNER JOIN units u ON uxp.unit_id = u.id AND u.tenant_id = ?1
                 WHERE uxp.product_id = ?2 AND uxp.unit_id = ?3
                 LIMIT 1",
                params![args.tenant_id, item.product_id, item.unit_id],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
            )
            .optional()?;
        let Some((equivalence, unit_active)) = unit_row else {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!("Unit selection is invalid for product \"{prod_name}\""),
                details: None,
            });
        };
        if !unit_active {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!("Unit selection is invalid for product \"{prod_name}\""),
                details: None,
            });
        }

        let normalized_qty = item.quantity * equivalence;
        if !normalized_qty.is_finite() || normalized_qty <= 0.0 {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: "The selected quantity must resolve to a positive stock quantity"
                    .to_string(),
                details: None,
            });
        }

        assert_aggregate_stock_mutation_allowed(
            &catalog_type,
            tracks_stock,
            tracks_lots,
            tracks_serials,
            normalized_qty,
        )?;

        let cost_per_unit = round_money(item.cost_per_unit);
        let base_unit_cost = round_money(cost_per_unit / equivalence);
        let line_total = round_money(cost_per_unit * item.quantity);
        subtotal = round_money(subtotal + line_total);
        base_units_received = round_quantity(base_units_received + normalized_qty, 12);

        lines.push(ResolvedLine {
            id: nanoid_21(),
            product_id: item.product_id.clone(),
            unit_id: item.unit_id.clone(),
            quantity: item.quantity,
            unit_equivalence: equivalence,
            normalized_quantity: normalized_qty,
            cost_per_unit,
            base_unit_cost,
            total: line_total,
        });
    }

    let purchase_number = allocate_next_sequential_in_tx(&tx, args.tenant_id, &seq_ctx.id, &now)?;
    let total = subtotal;

    tx.execute(
        "INSERT INTO purchases (
            id, tenant_id, purchase_number, provider_id, order_id, site_id,
            status, subtotal, total, notes, document_type, document_number,
            created_by, sync_status, sync_version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, 'completed', ?6, ?7, ?8, ?9, ?10, ?11, 'pending', 1, ?12, ?12)",
        params![
            purchase_id,
            args.tenant_id,
            purchase_number,
            args.provider_id,
            site_id,
            subtotal,
            total,
            args.notes,
            args.document_type,
            args.document_number,
            args.user_id,
            now,
        ],
    )?;

    let mut product_stock_state: HashMap<String, f64> = HashMap::new();
    let mut site_balance_state: HashMap<String, f64> = HashMap::new();
    let movement_notes = format!("Purchase {purchase_number} · {site_name}");

    for line in &lines {
        apply_aggregate_purchase_line_in_tx(
            &tx,
            args.tenant_id,
            args.user_id,
            &site_id,
            &purchase_id,
            &line.id,
            None,
            &line.product_id,
            &line.unit_id,
            line.quantity,
            line.unit_equivalence,
            line.normalized_quantity,
            line.cost_per_unit,
            line.base_unit_cost,
            line.total,
            "purchase",
            &movement_notes,
            args.operation_id,
            &now,
            &mut product_stock_state,
            &mut site_balance_state,
            anchor_key,
        )?;
    }

    let after_val = json!({
        "status": "completed",
        "purchaseNumber": purchase_number,
        "total": total,
        "lineCount": lines.len(),
        "baseUnitsReceived": base_units_received,
    });
    let meta_val = json!({
        "providerId": args.provider_id,
        "siteId": site_id,
        "siteName": site_name,
        "source": "direct",
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "purchase.receive",
            resource_type: "purchase",
            resource_id: &purchase_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    if args.document_type.is_some() || args.document_number.is_some() {
        let doc_after = json!({
            "documentType": args.document_type,
            "documentNumber": args.document_number,
        });
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                id: None,
                tenant_id: args.tenant_id,
                actor_id: args.user_id,
                action: "purchase.document_updated",
                resource_type: "purchase",
                resource_id: &purchase_id,
                before: None,
                after: Some(&doc_after),
                metadata: None,
                operation_id: Some(args.operation_id),
                created_at: None,
            },
        )?;
    }

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "purchases",
            entity_id: &purchase_id,
            operation: "create",
            data: &json!({
                "id": purchase_id,
                "purchaseNumber": purchase_number,
                "providerId": args.provider_id,
                "total": total,
                "siteId": site_id,
                "documentType": args.document_type,
                "documentNumber": args.document_number,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    let result = get_purchase_record(&tx, args.tenant_id, &purchase_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Purchase not found".to_string()))?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "purchases.create",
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
// purchases.createFromOrder (aggregate fast path)
// ============================================================================

#[derive(Debug, Clone)]
pub struct ReceiveOrderLineInput {
    pub order_item_id: String,
    pub quantity: f64,
}

#[derive(Debug, Clone)]
pub struct CreatePurchaseFromOrderArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub paired_site_id: Option<&'a str>,
    pub order_id: &'a str,
    pub items: Option<&'a [ReceiveOrderLineInput]>,
    pub notes: Option<&'a str>,
    pub document_type: Option<&'a str>,
    pub document_number: Option<&'a str>,
}

pub fn create_aggregate_purchase_from_order_tx(
    conn: &mut Connection,
    args: &CreatePurchaseFromOrderArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<PurchaseDetailRecord, PurchasingWriteError> {
    struct OrderPreflight {
        provider_id: String,
        site_id: String,
        site_name: String,
        order_number: String,
        notes: Option<String>,
        status: String,
        sync_version: Option<i64>,
    }
    let order = conn
        .query_row(
            "SELECT o.provider_id, o.site_id, s.name, o.order_number, o.notes, o.status, o.sync_version
             FROM orders o
             INNER JOIN providers pr ON o.provider_id = pr.id AND pr.tenant_id = ?2
             INNER JOIN sites s ON o.site_id = s.id AND s.tenant_id = ?2
             WHERE o.id = ?1 AND o.tenant_id = ?2
             LIMIT 1",
            params![args.order_id, args.tenant_id],
            |r| {
                Ok(OrderPreflight {
                    provider_id: r.get(0)?,
                    site_id: r.get(1)?,
                    site_name: r.get(2)?,
                    order_number: r.get(3)?,
                    notes: r.get(4)?,
                    status: r.get(5)?,
                    sync_version: r.get(6)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| PurchasingWriteError::NotFound("Order not found".to_string()))?;

    if let Some(psid) = args.paired_site_id
        && order.site_id != psid
    {
        return Err(PurchasingWriteError::Forbidden {
            error_code: Some("DEVICE_PAIRED_SITE_MISMATCH"),
            message:
                "This terminal is paired to a different site and cannot operate on the requested site"
                    .to_string(),
        });
    }
    if order.status == "draft" {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("ORDER_DRAFT_INVALID_STATUS"),
            message: "A purchase-order draft must be submitted before stock can be received"
                .to_string(),
            details: Some(json!({ "status": order.status })),
        });
    }
    if order.status == "voided" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Voided orders cannot be received".to_string(),
            details: None,
        });
    }
    if order.status == "received" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Order has already been fully received".to_string(),
            details: None,
        });
    }

    check_tenant_business_timezone(conn, args.tenant_id)?;
    let seq_ctx = resolve_document_sequential(
        conn,
        args.tenant_id,
        &SequentialSpec {
            doc_type: "purchase",
            missing_code: "PURCHASE_SEQUENTIAL_MISSING",
            missing_site_msg: "No active purchase sequential is configured for the selected site",
            missing_org_msg: "No active purchase sequential is configured for the current organization",
        },
        Some(&order.site_id),
        args.paired_site_id,
    )?;

    let now = now_iso_utc();
    let purchase_id = nanoid_21();
    let next_order_sync_version = order.sync_version.unwrap_or(0) + 1;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let tx_order: Option<(String, Option<i64>)> = tx
        .query_row(
            "SELECT status, sync_version FROM orders WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.order_id, args.tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((tx_status, tx_sv)) = tx_order else {
        return Err(PurchasingWriteError::Conflict {
            error_code: None,
            message: "Order changed while this receipt was waiting for the inventory writer"
                .to_string(),
            details: None,
        });
    };
    if tx_status != order.status || tx_sv != order.sync_version {
        return Err(PurchasingWriteError::Conflict {
            error_code: None,
            message: "Order changed while this receipt was waiting for the inventory writer"
                .to_string(),
            details: None,
        });
    }

    struct OrderLineRow {
        id: String,
        product_id: String,
        product_name: String,
        tracks_stock: bool,
        tracks_lots: bool,
        tracks_serials: bool,
        catalog_type: String,
        quantity: f64,
        unit_id: String,
        unit_equivalence: f64,
        cost_per_unit: f64,
        base_unit_cost: f64,
    }
    let mut oi_stmt = tx.prepare(
        "SELECT
            oi.id, oi.product_id, p.name, p.tracks_stock, p.tracks_lots,
            p.tracks_serials, p.catalog_type, oi.quantity, oi.unit_id,
            oi.unit_equivalence, oi.cost_per_unit, oi.base_unit_cost
         FROM order_items oi
         INNER JOIN products p ON oi.product_id = p.id AND p.tenant_id = ?1
         INNER JOIN orders o ON oi.order_id = o.id AND o.tenant_id = ?1
         WHERE oi.order_id = ?2 AND o.id = ?2",
    )?;
    let order_lines: Vec<OrderLineRow> = oi_stmt
        .query_map(params![args.tenant_id, args.order_id], |r| {
            Ok(OrderLineRow {
                id: r.get(0)?,
                product_id: r.get(1)?,
                product_name: r.get(2)?,
                tracks_stock: r.get::<_, i64>(3)? != 0,
                tracks_lots: r.get::<_, i64>(4)? != 0,
                tracks_serials: r.get::<_, i64>(5)? != 0,
                catalog_type: r.get(6)?,
                quantity: r.get(7)?,
                unit_id: r.get(8)?,
                unit_equivalence: r.get(9)?,
                cost_per_unit: r.get(10)?,
                base_unit_cost: r.get(11)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(oi_stmt);

    if order_lines.is_empty() {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Order cannot be received because it has no line items".to_string(),
            details: None,
        });
    }

    let mut rq_stmt = tx.prepare(
        "SELECT pi.source_order_item_id, coalesce(sum(pi.quantity), 0)
         FROM purchase_items pi
         INNER JOIN purchases p ON pi.purchase_id = p.id
         WHERE p.tenant_id = ?1
           AND p.order_id = ?2
           AND p.status IN ('completed', 'partial_returned', 'returned')
         GROUP BY pi.source_order_item_id",
    )?;
    let mut received_map: HashMap<String, f64> = HashMap::new();
    for row in rq_stmt.query_map(params![args.tenant_id, args.order_id], |r| {
        Ok((r.get::<_, Option<String>>(0)?, r.get::<_, f64>(1)?))
    })? {
        let (soid_opt, qty) = row?;
        if let Some(soid) = soid_opt {
            received_map.insert(soid, round_quantity(qty, 12));
        }
    }
    drop(rq_stmt);

    let line_by_id: HashMap<&str, &OrderLineRow> =
        order_lines.iter().map(|l| (l.id.as_str(), l)).collect();

    let requested: Vec<ReceiveOrderLineInput> = match args.items {
        Some(items) if !items.is_empty() => items.to_vec(),
        _ => order_lines
            .iter()
            .filter_map(|l| {
                let rem = l.quantity - received_map.get(&l.id).copied().unwrap_or(0.0);
                if rem > 0.0 {
                    Some(ReceiveOrderLineInput {
                        order_item_id: l.id.clone(),
                        quantity: rem,
                    })
                } else {
                    None
                }
            })
            .collect(),
    };
    if requested.is_empty() {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Order has no remaining quantities available to receive".to_string(),
            details: None,
        });
    }

    struct ResolvedReceiptLine {
        id: String,
        source_order_item_id: String,
        product_id: String,
        unit_id: String,
        quantity: f64,
        unit_equivalence: f64,
        normalized_quantity: f64,
        cost_per_unit: f64,
        base_unit_cost: f64,
        total: f64,
    }

    let mut seen_ids = HashSet::new();
    let mut subtotal = 0.0_f64;
    let mut base_units_received = 0.0_f64;
    let mut resolved = Vec::with_capacity(requested.len());

    for req in &requested {
        if !seen_ids.insert(req.order_item_id.as_str()) {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: "Duplicate order lines cannot be received in the same request".to_string(),
                details: None,
            });
        }
        let Some(&line) = line_by_id.get(req.order_item_id.as_str()) else {
            return Err(PurchasingWriteError::NotFound(format!(
                "Order line {} was not found",
                req.order_item_id
            )));
        };
        let already = received_map.get(&line.id).copied().unwrap_or(0.0);
        let remaining = round_quantity(line.quantity - already, 12);
        if remaining <= QUANTITY_EPSILON {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Order line \"{}\" is already fully received",
                    line.product_name
                ),
                details: None,
            });
        }
        if req.quantity - remaining > QUANTITY_EPSILON {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Cannot receive {} units for \"{}\" because only {} remain pending",
                    req.quantity, line.product_name, remaining
                ),
                details: None,
            });
        }
        let normalized_qty = req.quantity * line.unit_equivalence;
        if !normalized_qty.is_finite() || normalized_qty <= 0.0 {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: "The selected quantity must resolve to a positive stock quantity"
                    .to_string(),
                details: None,
            });
        }

        assert_aggregate_stock_mutation_allowed(
            &line.catalog_type,
            line.tracks_stock,
            line.tracks_lots,
            line.tracks_serials,
            normalized_qty,
        )?;

        let cost_per_unit = round_money(line.cost_per_unit);
        let base_unit_cost = round_money(line.base_unit_cost);
        let line_total = round_money(req.quantity * cost_per_unit);
        subtotal = round_money(subtotal + line_total);
        base_units_received = round_quantity(base_units_received + normalized_qty, 12);

        resolved.push(ResolvedReceiptLine {
            id: nanoid_21(),
            source_order_item_id: line.id.clone(),
            product_id: line.product_id.clone(),
            unit_id: line.unit_id.clone(),
            quantity: req.quantity,
            unit_equivalence: line.unit_equivalence,
            normalized_quantity: normalized_qty,
            cost_per_unit,
            base_unit_cost,
            total: line_total,
        });
        received_map.insert(line.id.clone(), round_quantity(already + req.quantity, 12));
    }

    let fully_received_count = order_lines
        .iter()
        .filter(|l| {
            let rec = received_map.get(&l.id).copied().unwrap_or(0.0);
            rec + QUANTITY_EPSILON >= l.quantity
        })
        .count();
    let next_order_status = if fully_received_count == order_lines.len() {
        "received"
    } else {
        "partial_received"
    };

    let claimed = match order.sync_version {
        Some(sv) => tx.execute(
            "UPDATE orders
             SET status = ?1, updated_at = ?2, sync_status = 'pending', sync_version = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND status = ?6 AND sync_version = ?7",
            params![
                next_order_status,
                now,
                next_order_sync_version,
                args.order_id,
                args.tenant_id,
                order.status,
                sv
            ],
        )?,
        None => tx.execute(
            "UPDATE orders
             SET status = ?1, updated_at = ?2, sync_status = 'pending', sync_version = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND status = ?6 AND sync_version IS NULL",
            params![
                next_order_status,
                now,
                next_order_sync_version,
                args.order_id,
                args.tenant_id,
                order.status
            ],
        )?,
    };
    if claimed != 1 {
        return Err(PurchasingWriteError::Conflict {
            error_code: None,
            message: "Order changed while this receipt was being recorded".to_string(),
            details: None,
        });
    }

    let purchase_number = allocate_next_sequential_in_tx(&tx, args.tenant_id, &seq_ctx.id, &now)?;
    let total = subtotal;
    let mut notes_parts = Vec::new();
    if let Some(ref on) = order.notes
        && !on.is_empty()
    {
        notes_parts.push(on.as_str());
    }
    if let Some(in_n) = args.notes
        && !in_n.is_empty()
    {
        notes_parts.push(in_n);
    }
    let received_label = format!("Received from order {}", order.order_number);
    notes_parts.push(&received_label);
    let combined_notes = notes_parts.join(" | ");

    tx.execute(
        "INSERT INTO purchases (
            id, tenant_id, purchase_number, provider_id, order_id, site_id,
            status, subtotal, total, notes, document_type, document_number,
            created_by, sync_status, sync_version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'completed', ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13, ?13)",
        params![
            purchase_id,
            args.tenant_id,
            purchase_number,
            order.provider_id,
            args.order_id,
            order.site_id,
            subtotal,
            total,
            combined_notes,
            args.document_type,
            args.document_number,
            args.user_id,
            now,
        ],
    )?;

    let mut product_stock_state: HashMap<String, f64> = HashMap::new();
    let mut site_balance_state: HashMap<String, f64> = HashMap::new();
    let movement_notes = format!(
        "Purchase {purchase_number} · received from order {}",
        order.order_number
    );

    for line in &resolved {
        apply_aggregate_purchase_line_in_tx(
            &tx,
            args.tenant_id,
            args.user_id,
            &order.site_id,
            &purchase_id,
            &line.id,
            Some(&line.source_order_item_id),
            &line.product_id,
            &line.unit_id,
            line.quantity,
            line.unit_equivalence,
            line.normalized_quantity,
            line.cost_per_unit,
            line.base_unit_cost,
            line.total,
            "order_receipt",
            &movement_notes,
            args.operation_id,
            &now,
            &mut product_stock_state,
            &mut site_balance_state,
            anchor_key,
        )?;
    }

    let after_val = json!({
        "status": "completed",
        "purchaseNumber": purchase_number,
        "total": total,
        "lineCount": resolved.len(),
        "baseUnitsReceived": base_units_received,
    });
    let meta_val = json!({
        "providerId": order.provider_id,
        "siteId": order.site_id,
        "siteName": order.site_name,
        "source": "order",
        "orderId": args.order_id,
        "orderNumber": order.order_number,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "purchase.receive",
            resource_type: "purchase",
            resource_id: &purchase_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    if args.document_type.is_some() || args.document_number.is_some() {
        let doc_after = json!({
            "documentType": args.document_type,
            "documentNumber": args.document_number,
        });
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                id: None,
                tenant_id: args.tenant_id,
                actor_id: args.user_id,
                action: "purchase.document_updated",
                resource_type: "purchase",
                resource_id: &purchase_id,
                before: None,
                after: Some(&doc_after),
                metadata: None,
                operation_id: Some(args.operation_id),
                created_at: None,
            },
        )?;
    }

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "purchases",
            entity_id: &purchase_id,
            operation: "create",
            data: &json!({
                "id": purchase_id,
                "purchaseNumber": purchase_number,
                "providerId": order.provider_id,
                "orderId": args.order_id,
                "total": total,
                "siteId": order.site_id,
                "documentType": args.document_type,
                "documentNumber": args.document_number,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "orders",
            entity_id: args.order_id,
            operation: "update",
            data: &json!({
                "id": args.order_id,
                "status": next_order_status,
                "receivedPurchaseId": purchase_id,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    let result = get_purchase_record(&tx, args.tenant_id, &purchase_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Purchase not found".to_string()))?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "purchases.createFromOrder",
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
// Purchase reversal helpers: returnPurchase & void (aggregate fast path)
// ============================================================================

/// Returns `true` when all lines of a purchase are aggregate-only (not lot-tracked,
/// not serial-tracked, and without historical lot provenance rows).
pub fn is_purchase_aggregate_only(
    conn: &Connection,
    tenant_id: &str,
    purchase_id: &str,
) -> Result<bool, DbError> {
    let non_aggregate: Option<i64> = conn
        .query_row(
            "SELECT 1
             FROM purchase_items pi
             INNER JOIN products p ON p.id = pi.product_id AND p.tenant_id = ?1
             WHERE pi.purchase_id = ?2
               AND (p.tracks_lots = 1 OR p.tracks_serials = 1)
             LIMIT 1",
            params![tenant_id, purchase_id],
            |r| r.get(0),
        )
        .optional()?;
    if non_aggregate.is_some() {
        return Ok(false);
    }
    let has_lot_provenance: Option<i64> = conn
        .query_row(
            "SELECT 1
             FROM purchase_item_lots pil
             INNER JOIN purchase_items pi ON pil.purchase_item_id = pi.id
             WHERE pil.tenant_id = ?1 AND pi.purchase_id = ?2
             LIMIT 1",
            params![tenant_id, purchase_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(has_lot_provenance.is_none())
}

pub fn build_returned_purchase_notes(
    existing_notes: Option<&str>,
    reason: Option<&str>,
) -> Option<String> {
    let Some(r) = reason.filter(|s| !s.is_empty()) else {
        return existing_notes.map(ToString::to_string);
    };
    let prefix = match existing_notes {
        Some(n) if !n.is_empty() => format!("{n} | "),
        _ => String::new(),
    };
    Some(format!("{prefix}Returned: {r}"))
}

fn settle_debited_balance(available: f64, requested: f64) -> f64 {
    let remainder = available - requested;
    if remainder.abs() <= QUANTITY_EPSILON {
        0.0
    } else {
        remainder
    }
}

/// Cumulative frozen receipt slice matching `frozenReceiptSlice` in `values.ts`.
fn frozen_receipt_slice_cents(
    inventory_value_cents: Option<i64>,
    cogs_value_cents: Option<i64>,
    line_quantity: f64,
    returned_before: f64,
    quantity: f64,
) -> Result<Option<ValueDeltaCents>, PurchasingWriteError> {
    let (Some(inv_c), Some(cogs_c)) = (inventory_value_cents, cogs_value_cents) else {
        return Ok(None);
    };
    if line_quantity <= 0.0 {
        return Ok(None);
    }
    let before = returned_before.min(line_quantity);
    let after = (before + quantity).min(line_quantity);
    let share = |total_cents: i128| -> Result<i128, PurchasingWriteError> {
        let consumed = |up_to: f64| -> Result<i128, PurchasingWriteError> {
            if up_to <= 0.0 {
                Ok(0)
            } else {
                allocate_inventory_value_cents(total_cents, line_quantity, up_to).ok_or_else(|| {
                    PurchasingWriteError::Conflict {
                        error_code: Some("INVENTORY_VALUE_INVALID"),
                        message: "Invalid receipt slice allocation".to_string(),
                        details: None,
                    }
                })
            }
        };
        Ok(consumed(after)? - consumed(before)?)
    };
    Ok(Some(ValueDeltaCents {
        inventory_cents: share(i128::from(inv_c))?,
        cogs_cents: share(i128::from(cogs_c))?,
    }))
}

fn freeze_outbound_purchase_value(
    delta: (Option<i64>, Option<i64>),
) -> Result<(i64, i64), PurchasingWriteError> {
    let (Some(inv), Some(cogs)) = delta else {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("INVENTORY_VALUE_INVALID"),
            message: "Purchase stock mutation has no value evidence".to_string(),
            details: None,
        });
    };
    let inv_pos = -inv;
    let cogs_pos = -cogs;
    if inv_pos < 0 || cogs_pos < 0 {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("INVENTORY_VALUE_INVALID"),
            message: "Purchase value evidence has the wrong direction".to_string(),
            details: None,
        });
    }
    Ok((inv_pos, cogs_pos))
}

#[derive(Debug, Clone)]
pub struct ReturnPurchaseLineInput {
    pub purchase_item_id: String,
    pub quantity: f64,
}

#[derive(Debug, Clone)]
pub struct ReturnPurchaseArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub purchase_id: &'a str,
    pub items: &'a [ReturnPurchaseLineInput],
    pub reason: Option<&'a str>,
}

pub fn return_aggregate_purchase_tx(
    conn: &mut Connection,
    args: &ReturnPurchaseArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<PurchaseDetailRecord, PurchasingWriteError> {
    let preflight_status: Option<String> = conn
        .query_row(
            "SELECT status FROM purchases WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.purchase_id, args.tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(st) = preflight_status else {
        return Err(PurchasingWriteError::NotFound(
            "Purchase not found".to_string(),
        ));
    };
    validate_returnable_purchase_status(&st)?;
    check_tenant_business_timezone(conn, args.tenant_id)?;

    let now = now_iso_utc();
    let purchase_return_id = nanoid_21();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !is_purchase_aggregate_only(&tx, args.tenant_id, args.purchase_id)? {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("PURCHASE_PROVENANCE_CHANGED"),
            message: "Purchase lot/serial provenance changed concurrently; retry".to_string(),
            details: None,
        });
    }

    struct PurchaseHead {
        purchase_number: String,
        site_id: String,
        status: String,
        total: f64,
        notes: Option<String>,
        sync_version: Option<i64>,
        updated_at: String,
    }
    let current = tx
        .query_row(
            "SELECT purchase_number, site_id, status, total, notes, sync_version, updated_at
             FROM purchases WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.purchase_id, args.tenant_id],
            |r| {
                Ok(PurchaseHead {
                    purchase_number: r.get(0)?,
                    site_id: r.get(1)?,
                    status: r.get(2)?,
                    total: r.get(3)?,
                    notes: r.get(4)?,
                    sync_version: r.get(5)?,
                    updated_at: r.get(6)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| PurchasingWriteError::NotFound("Purchase not found".to_string()))?;
    validate_returnable_purchase_status(&current.status)?;

    let mut seen_input_ids = HashSet::new();
    for item in args.items {
        if !seen_input_ids.insert(item.purchase_item_id.as_str()) {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: "Duplicate purchase lines cannot be returned in the same request"
                    .to_string(),
                details: None,
            });
        }
    }

    struct PurchaseLineRow {
        id: String,
        product_id: String,
        product_name: String,
        tracks_stock: bool,
        tracks_lots: bool,
        tracks_serials: bool,
        catalog_type: String,
        quantity: f64,
        unit_id: String,
        unit_equivalence: f64,
        cost_per_unit: f64,
        base_unit_cost: f64,
        inventory_value_cents: Option<i64>,
        cogs_value_cents: Option<i64>,
    }
    let mut pi_stmt = tx.prepare(
        "SELECT
            pi.id, pi.product_id, p.name, p.tracks_stock, p.tracks_lots, p.tracks_serials,
            p.catalog_type, pi.quantity, pi.unit_id, pi.unit_equivalence,
            pi.cost_per_unit, pi.base_unit_cost, pi.inventory_value_cents, pi.cogs_value_cents
         FROM purchase_items pi
         INNER JOIN products p ON pi.product_id = p.id AND p.tenant_id = ?1
         INNER JOIN purchases pu ON pi.purchase_id = pu.id
         WHERE pu.tenant_id = ?1 AND pi.purchase_id = ?2",
    )?;
    let purchase_lines: Vec<PurchaseLineRow> = pi_stmt
        .query_map(params![args.tenant_id, args.purchase_id], |r| {
            Ok(PurchaseLineRow {
                id: r.get(0)?,
                product_id: r.get(1)?,
                product_name: r.get(2)?,
                tracks_stock: r.get::<_, i64>(3)? != 0,
                tracks_lots: r.get::<_, i64>(4)? != 0,
                tracks_serials: r.get::<_, i64>(5)? != 0,
                catalog_type: r.get(6)?,
                quantity: r.get(7)?,
                unit_id: r.get(8)?,
                unit_equivalence: r.get(9)?,
                cost_per_unit: r.get(10)?,
                base_unit_cost: r.get(11)?,
                inventory_value_cents: r.get(12)?,
                cogs_value_cents: r.get(13)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(pi_stmt);

    if purchase_lines.is_empty() {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Cannot return a purchase without line items".to_string(),
            details: None,
        });
    }

    let mut ret_stmt = tx.prepare(
        "SELECT pri.purchase_item_id, coalesce(sum(pri.quantity), 0)
         FROM purchase_return_items pri
         INNER JOIN purchase_returns pr ON pri.purchase_return_id = pr.id
         WHERE pr.tenant_id = ?1 AND pr.purchase_id = ?2
         GROUP BY pri.purchase_item_id",
    )?;
    let mut returned_qty_map: HashMap<String, f64> = HashMap::new();
    for row in ret_stmt.query_map(params![args.tenant_id, args.purchase_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
    })? {
        let (pi_id, qty) = row?;
        returned_qty_map.insert(pi_id, round_quantity(qty, 12));
    }
    drop(ret_stmt);

    let line_by_id: HashMap<&str, &PurchaseLineRow> =
        purchase_lines.iter().map(|l| (l.id.as_str(), l)).collect();

    struct ResolvedReturnRow {
        id: String,
        purchase_item_id: String,
        product_id: String,
        product_name: String,
        quantity: f64,
        unit_id: String,
        unit_equivalence: f64,
        cost_per_unit: f64,
        base_unit_cost: f64,
        total: f64,
        normalized_quantity: f64,
        frozen_value: Option<ValueDeltaCents>,
    }

    let mut resolved_rows = Vec::with_capacity(args.items.len());
    let mut return_amount = 0.0_f64;

    for input_item in args.items {
        let Some(&line) = line_by_id.get(input_item.purchase_item_id.as_str()) else {
            return Err(PurchasingWriteError::NotFound(format!(
                "Purchase line {} was not found",
                input_item.purchase_item_id
            )));
        };
        let already_returned = returned_qty_map.get(&line.id).copied().unwrap_or(0.0);
        let remaining = round_quantity(line.quantity - already_returned, 12);
        if remaining <= QUANTITY_EPSILON {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Purchase line \"{}\" has already been fully returned",
                    line.product_name
                ),
                details: None,
            });
        }
        if input_item.quantity - remaining > QUANTITY_EPSILON {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Cannot return {} units for \"{}\" because only {} remain available to return",
                    input_item.quantity, line.product_name, remaining
                ),
                details: None,
            });
        }
        let normalized_qty = input_item.quantity * line.unit_equivalence;
        if !normalized_qty.is_finite() || normalized_qty <= 0.0 {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: "The selected quantity must resolve to a positive stock quantity"
                    .to_string(),
                details: None,
            });
        }
        assert_aggregate_stock_mutation_allowed(
            &line.catalog_type,
            line.tracks_stock,
            line.tracks_lots,
            line.tracks_serials,
            -normalized_qty,
        )?;

        let cost_per_unit = round_money(line.cost_per_unit);
        let base_unit_cost = round_money(line.base_unit_cost);
        let total = round_money(input_item.quantity * cost_per_unit);
        let frozen_value = frozen_receipt_slice_cents(
            line.inventory_value_cents,
            line.cogs_value_cents,
            line.quantity,
            already_returned,
            input_item.quantity,
        )?;
        return_amount = round_money(return_amount + total);
        returned_qty_map.insert(
            line.id.clone(),
            round_quantity(already_returned + input_item.quantity, 12),
        );

        resolved_rows.push(ResolvedReturnRow {
            id: nanoid_21(),
            purchase_item_id: line.id.clone(),
            product_id: line.product_id.clone(),
            product_name: line.product_name.clone(),
            quantity: input_item.quantity,
            unit_id: line.unit_id.clone(),
            unit_equivalence: line.unit_equivalence,
            cost_per_unit,
            base_unit_cost,
            total,
            normalized_quantity: normalized_qty,
            frozen_value,
        });
    }

    let fully_returned_items = purchase_lines
        .iter()
        .filter(|l| {
            let ret = returned_qty_map.get(&l.id).copied().unwrap_or(0.0);
            (ret - l.quantity).abs() <= QUANTITY_EPSILON
        })
        .count();
    let next_status = if fully_returned_items == purchase_lines.len() {
        "returned"
    } else {
        "partial_returned"
    };

    ensure_inventory_balances_for_site_in_tx(&tx, args.tenant_id, &current.site_id)?;
    let mut tenant_stock_state: HashMap<String, f64> = HashMap::new();
    let mut site_balance_state: HashMap<String, f64> = HashMap::new();

    tx.execute(
        "INSERT INTO purchase_returns (
            id, tenant_id, purchase_id, return_amount, reason,
            created_by, sync_status, sync_version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', 1, ?7, ?7)",
        params![
            purchase_return_id,
            args.tenant_id,
            args.purchase_id,
            return_amount,
            args.reason,
            args.user_id,
            now,
        ],
    )?;

    let mut returned_values: HashMap<String, (i64, i64)> = HashMap::new();
    for item in &resolved_rows {
        let previous_stock = match tenant_stock_state.get(&item.product_id) {
            Some(&v) => v,
            None => get_product_stock_total_in_tx(&tx, args.tenant_id, &item.product_id)?,
        };
        let current_site_balance = match site_balance_state.get(&item.product_id) {
            Some(&v) => v,
            None => {
                get_site_on_hand_in_tx(&tx, args.tenant_id, &current.site_id, &item.product_id)?
            }
        };

        if current_site_balance + QUANTITY_EPSILON < item.normalized_quantity {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Cannot return purchase items because the purchase site only has {current_site_balance} units available"
                ),
                details: None,
            });
        }
        if previous_stock + QUANTITY_EPSILON < item.normalized_quantity {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Cannot return purchase items because product \"{}\" only has {previous_stock} units in stock",
                    item.product_name
                ),
                details: None,
            });
        }

        let new_stock = round_quantity(previous_stock - item.normalized_quantity, 12);
        let new_site_balance = round_quantity(
            settle_debited_balance(current_site_balance, item.normalized_quantity),
            12,
        );
        tenant_stock_state.insert(item.product_id.clone(), new_stock);
        site_balance_state.insert(item.product_id.clone(), new_site_balance);

        tx.execute(
            "INSERT INTO purchase_return_items (
                id, purchase_return_id, purchase_item_id, product_id,
                quantity, unit_id, unit_equivalence, cost_per_unit,
                base_unit_cost, total
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                item.id,
                purchase_return_id,
                item.purchase_item_id,
                item.product_id,
                item.quantity,
                item.unit_id,
                item.unit_equivalence,
                item.cost_per_unit,
                item.base_unit_cost,
                item.total,
            ],
        )?;

        let debit = round_quantity(current_site_balance - new_site_balance, 12);
        let explicit_val = match item.frozen_value {
            Some(frozen) => read_product_valuation(&tx, args.tenant_id, &item.product_id)?
                .map(|val| plan_receipt_reversal_cents(&val, debit, frozen)),
            None => None,
        };
        let applied_delta = apply_inventory_balance_delta_in_tx(
            &tx,
            args.tenant_id,
            &current.site_id,
            &item.product_id,
            new_site_balance - current_site_balance,
            current_site_balance,
            explicit_val,
            &now,
        )?;
        sync_catalog_cost_from_pools_in_tx(&tx, args.tenant_id, &item.product_id, &now)?;

        let (inv_cents, cogs_cents) = freeze_outbound_purchase_value(applied_delta)?;
        returned_values.insert(item.id.clone(), (inv_cents, cogs_cents));

        tx.execute(
            "UPDATE purchase_return_items
             SET inventory_value_cents = ?1, cogs_value_cents = ?2
             WHERE id = ?3 AND purchase_return_id = ?4",
            params![inv_cents, cogs_cents, item.id, purchase_return_id],
        )?;

        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type,
                inventory_value_delta_cents, cogs_value_delta_cents,
                quantity, previous_stock, new_stock, reference, notes,
                created_by, sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'return', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13)",
            params![
                nanoid_21(),
                args.tenant_id,
                item.product_id,
                current.site_id,
                -inv_cents,
                -cogs_cents,
                -item.normalized_quantity,
                previous_stock,
                new_stock,
                purchase_return_id,
                format!("Returned purchase {}", current.purchase_number),
                args.user_id,
                now,
            ],
        )?;
    }

    let next_notes = build_returned_purchase_notes(current.notes.as_deref(), args.reason);
    let next_sync_version = current.sync_version.unwrap_or(0) + 1;
    let changed = match current.sync_version {
        Some(sv) => tx.execute(
            "UPDATE purchases
             SET status = ?1, notes = ?2, updated_at = ?3, sync_status = 'pending', sync_version = ?4
             WHERE id = ?5 AND tenant_id = ?6 AND status = ?7 AND sync_version = ?8 AND updated_at = ?9",
            params![
                next_status,
                next_notes,
                now,
                next_sync_version,
                args.purchase_id,
                args.tenant_id,
                current.status,
                sv,
                current.updated_at,
            ],
        )?,
        None => tx.execute(
            "UPDATE purchases
             SET status = ?1, notes = ?2, updated_at = ?3, sync_status = 'pending', sync_version = ?4
             WHERE id = ?5 AND tenant_id = ?6 AND status = ?7 AND sync_version IS NULL AND updated_at = ?8",
            params![
                next_status,
                next_notes,
                now,
                next_sync_version,
                args.purchase_id,
                args.tenant_id,
                current.status,
                current.updated_at,
            ],
        )?,
    };
    if changed != 1 {
        return Err(PurchasingWriteError::Conflict {
            error_code: None,
            message: "The purchase changed while its return was being recorded".to_string(),
            details: None,
        });
    }

    let before_val = json!({
        "status": current.status,
        "purchaseNumber": current.purchase_number,
        "total": current.total,
    });
    let after_val = json!({
        "status": next_status,
        "returnId": purchase_return_id,
        "returnAmount": return_amount,
    });
    let mut meta = Map::new();
    meta.insert("siteId".into(), json!(current.site_id));
    meta.insert("lineCount".into(), json!(resolved_rows.len()));
    if let Some(r) = args.reason.filter(|s| !s.is_empty()) {
        meta.insert("reason".into(), json!(r));
    }
    let meta_val = Value::Object(meta);
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "purchase.return",
            resource_type: "purchase",
            resource_id: args.purchase_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    for item in &resolved_rows {
        let (inv_c, cogs_c) = returned_values[&item.id];
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "purchase_return_items",
                entity_id: &item.id,
                operation: "create",
                data: &json!({
                    "id": item.id,
                    "purchaseReturnId": purchase_return_id,
                    "purchaseItemId": item.purchase_item_id,
                    "productId": item.product_id,
                    "quantity": item.quantity,
                    "unitId": item.unit_id,
                    "total": item.total,
                    "lots": [],
                    "inventoryValueCents": inv_c,
                    "cogsValueCents": cogs_c,
                }),
                device_id: Some(args.device_id),
                idempotency_key: Some(args.idempotency_key),
                operation_id: Some(args.operation_id),
            },
        )?;
    }
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "purchase_returns",
            entity_id: &purchase_return_id,
            operation: "create",
            data: &json!({
                "id": purchase_return_id,
                "purchaseId": args.purchase_id,
                "returnAmount": return_amount,
                "reason": args.reason,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "purchases",
            entity_id: args.purchase_id,
            operation: "update",
            data: &json!({
                "id": args.purchase_id,
                "status": next_status,
                "reason": args.reason,
                "returnId": purchase_return_id,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    let result = get_purchase_record(&tx, args.tenant_id, args.purchase_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Purchase not found".to_string()))?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "purchases.returnPurchase",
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

fn validate_returnable_purchase_status(status: &str) -> Result<(), PurchasingWriteError> {
    if status == "voided" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Voided purchases cannot be returned".to_string(),
            details: None,
        });
    }
    if status == "returned" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Purchase has already been fully returned".to_string(),
            details: None,
        });
    }
    if status != "completed" && status != "partial_returned" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Only completed purchases can be returned".to_string(),
            details: None,
        });
    }
    Ok(())
}

// ============================================================================
// purchases.void (aggregate fast path, admin only)
// ============================================================================

#[derive(Debug, Clone)]
pub struct VoidPurchaseArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub purchase_id: &'a str,
    pub reason: Option<&'a str>,
}

fn validate_voidable_purchase_status(status: &str) -> Result<(), PurchasingWriteError> {
    if status == "voided" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Purchase is already voided".to_string(),
            details: None,
        });
    }
    if status != "completed" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Only completed purchases can be voided".to_string(),
            details: None,
        });
    }
    Ok(())
}

pub fn void_aggregate_purchase_tx(
    conn: &mut Connection,
    args: &VoidPurchaseArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<PurchaseDetailRecord, PurchasingWriteError> {
    let preflight_status: Option<String> = conn
        .query_row(
            "SELECT status FROM purchases WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.purchase_id, args.tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(st) = preflight_status else {
        return Err(PurchasingWriteError::NotFound(
            "Purchase not found".to_string(),
        ));
    };
    validate_voidable_purchase_status(&st)?;
    check_tenant_business_timezone(conn, args.tenant_id)?;

    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !is_purchase_aggregate_only(&tx, args.tenant_id, args.purchase_id)? {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("PURCHASE_PROVENANCE_CHANGED"),
            message: "Purchase lot/serial provenance changed concurrently; retry".to_string(),
            details: None,
        });
    }

    struct PurchaseVoidHead {
        purchase_number: String,
        order_id: Option<String>,
        site_id: String,
        status: String,
        total: f64,
        notes: Option<String>,
        sync_version: Option<i64>,
        updated_at: String,
    }
    let current = tx
        .query_row(
            "SELECT purchase_number, order_id, site_id, status, total, notes, sync_version, updated_at
             FROM purchases WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.purchase_id, args.tenant_id],
            |r| {
                Ok(PurchaseVoidHead {
                    purchase_number: r.get(0)?,
                    order_id: r.get(1)?,
                    site_id: r.get(2)?,
                    status: r.get(3)?,
                    total: r.get(4)?,
                    notes: r.get(5)?,
                    sync_version: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| PurchasingWriteError::NotFound("Purchase not found".to_string()))?;
    validate_voidable_purchase_status(&current.status)?;

    if let Some(invoice_id) = find_linked_payable_invoice_id(&tx, args.tenant_id, args.purchase_id)?
    {
        return Err(PurchasingWriteError::BadRequest {
            error_code: Some("PURCHASE_VOID_PAYABLE_LINKED"),
            message: "Cannot void a purchase linked to a supplier payable invoice".to_string(),
            details: Some(json!({
                "purchaseId": args.purchase_id,
                "invoiceId": invoice_id,
            })),
        });
    }

    struct VoidLineRow {
        product_id: String,
        quantity: f64,
        unit_equivalence: f64,
        inventory_value_cents: Option<i64>,
        cogs_value_cents: Option<i64>,
    }
    let mut pi_stmt = tx.prepare(
        "SELECT product_id, quantity, unit_equivalence, inventory_value_cents, cogs_value_cents
         FROM purchase_items WHERE purchase_id = ?1",
    )?;
    let lines: Vec<VoidLineRow> = pi_stmt
        .query_map(params![args.purchase_id], |r| {
            Ok(VoidLineRow {
                product_id: r.get(0)?,
                quantity: r.get(1)?,
                unit_equivalence: r.get(2)?,
                inventory_value_cents: r.get(3)?,
                cogs_value_cents: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(pi_stmt);

    if lines.is_empty() {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Cannot void a purchase without line items".to_string(),
            details: None,
        });
    }

    ensure_inventory_balances_for_site_in_tx(&tx, args.tenant_id, &current.site_id)?;
    let mut tenant_stock_state: HashMap<String, f64> = HashMap::new();
    let mut site_balance_state: HashMap<String, f64> = HashMap::new();

    for line in &lines {
        let normalized_qty = line.quantity * line.unit_equivalence;
        if !normalized_qty.is_finite() || normalized_qty <= 0.0 {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: "The selected quantity must resolve to a positive stock quantity"
                    .to_string(),
                details: None,
            });
        }
        let prod: Option<(String, bool, bool, bool, String)> = tx
            .query_row(
                "SELECT name, tracks_stock, tracks_lots, tracks_serials, catalog_type
                 FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![line.product_id, args.tenant_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, i64>(2)? != 0,
                        r.get::<_, i64>(3)? != 0,
                        r.get(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((prod_name, tracks_stock, tracks_lots, tracks_serials, catalog_type)) = prod
        else {
            return Err(PurchasingWriteError::NotFound(format!(
                "Product {} was not found while voiding the purchase",
                line.product_id
            )));
        };
        assert_aggregate_stock_mutation_allowed(
            &catalog_type,
            tracks_stock,
            tracks_lots,
            tracks_serials,
            -normalized_qty,
        )?;

        let previous_stock = match tenant_stock_state.get(&line.product_id) {
            Some(&v) => v,
            None => get_product_stock_total_in_tx(&tx, args.tenant_id, &line.product_id)?,
        };
        let current_site_balance = match site_balance_state.get(&line.product_id) {
            Some(&v) => v,
            None => {
                get_site_on_hand_in_tx(&tx, args.tenant_id, &current.site_id, &line.product_id)?
            }
        };

        if current_site_balance + QUANTITY_EPSILON < normalized_qty {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Cannot void purchase because the purchase site only has {current_site_balance} units in stock"
                ),
                details: None,
            });
        }
        if previous_stock + QUANTITY_EPSILON < normalized_qty {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Cannot void purchase because product \"{prod_name}\" only has {previous_stock} units in stock"
                ),
                details: None,
            });
        }

        let new_stock = round_quantity(previous_stock - normalized_qty, 12);
        let new_site_balance = round_quantity(
            settle_debited_balance(current_site_balance, normalized_qty),
            12,
        );
        tenant_stock_state.insert(line.product_id.clone(), new_stock);
        site_balance_state.insert(line.product_id.clone(), new_site_balance);

        let debit = round_quantity(current_site_balance - new_site_balance, 12);
        let frozen = frozen_receipt_slice_cents(
            line.inventory_value_cents,
            line.cogs_value_cents,
            normalized_qty,
            0.0,
            normalized_qty,
        )?;
        let explicit_val = match frozen {
            Some(f) => read_product_valuation(&tx, args.tenant_id, &line.product_id)?
                .map(|val| plan_receipt_reversal_cents(&val, debit, f)),
            None => None,
        };
        let applied_delta = apply_inventory_balance_delta_in_tx(
            &tx,
            args.tenant_id,
            &current.site_id,
            &line.product_id,
            new_site_balance - current_site_balance,
            current_site_balance,
            explicit_val,
            &now,
        )?;
        sync_catalog_cost_from_pools_in_tx(&tx, args.tenant_id, &line.product_id, &now)?;

        let (inv_cents, cogs_cents) = freeze_outbound_purchase_value(applied_delta)?;
        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type,
                inventory_value_delta_cents, cogs_value_delta_cents,
                quantity, previous_stock, new_stock, reference, notes,
                created_by, sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'return', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13)",
            params![
                nanoid_21(),
                args.tenant_id,
                line.product_id,
                current.site_id,
                -inv_cents,
                -cogs_cents,
                -normalized_qty,
                previous_stock,
                new_stock,
                args.purchase_id,
                format!("Voided purchase {}", current.purchase_number),
                args.user_id,
                now,
            ],
        )?;
    }

    let next_notes = build_voided_order_notes(current.notes.as_deref(), args.reason);
    let next_sync_version = current.sync_version.unwrap_or(0) + 1;
    let changed = match current.sync_version {
        Some(sv) => tx.execute(
            "UPDATE purchases
             SET status = 'voided', notes = ?1, updated_at = ?2, sync_status = 'pending', sync_version = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND status = ?6 AND sync_version = ?7 AND updated_at = ?8",
            params![
                next_notes,
                now,
                next_sync_version,
                args.purchase_id,
                args.tenant_id,
                current.status,
                sv,
                current.updated_at,
            ],
        )?,
        None => tx.execute(
            "UPDATE purchases
             SET status = 'voided', notes = ?1, updated_at = ?2, sync_status = 'pending', sync_version = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND status = ?6 AND sync_version IS NULL AND updated_at = ?7",
            params![
                next_notes,
                now,
                next_sync_version,
                args.purchase_id,
                args.tenant_id,
                current.status,
                current.updated_at,
            ],
        )?,
    };
    if changed != 1 {
        return Err(PurchasingWriteError::Conflict {
            error_code: None,
            message: "The purchase changed while it was being voided".to_string(),
            details: None,
        });
    }

    // Recompute linked purchase-order receipt status so voided receipts can be re-received.
    let mut reverted_order_status: Option<&'static str> = None;
    if let Some(ref linked_order_id) = current.order_id {
        let linked: Option<(String, Option<i64>)> = tx
            .query_row(
                "SELECT status, sync_version FROM orders WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![linked_order_id, args.tenant_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((ord_status, ord_sv)) = linked
            && matches!(ord_status.as_str(), "received" | "partial_received")
        {
            let mut ol_stmt =
                tx.prepare("SELECT id, quantity FROM order_items WHERE order_id = ?1")?;
            let ord_lines: Vec<(String, f64)> = ol_stmt
                .query_map(params![linked_order_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(ol_stmt);

            let mut rem_stmt = tx.prepare(
                "SELECT pi.source_order_item_id, coalesce(sum(pi.quantity), 0)
                 FROM purchase_items pi
                 INNER JOIN purchases p ON pi.purchase_id = p.id
                 WHERE p.tenant_id = ?1
                   AND p.order_id = ?2
                   AND p.status IN ('completed', 'partial_returned', 'returned')
                 GROUP BY pi.source_order_item_id",
            )?;
            let mut received_by_line: HashMap<String, f64> = HashMap::new();
            for row in rem_stmt.query_map(params![args.tenant_id, linked_order_id], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, f64>(1)?))
            })? {
                let (soid_opt, qty) = row?;
                if let Some(soid) = soid_opt {
                    received_by_line.insert(soid, round_quantity(qty, 12));
                }
            }
            drop(rem_stmt);

            let mut has_any_received = false;
            let mut fully_received_count = 0usize;
            for (line_id, line_qty) in &ord_lines {
                let rec = received_by_line.get(line_id).copied().unwrap_or(0.0);
                if rec > QUANTITY_EPSILON {
                    has_any_received = true;
                }
                if rec + QUANTITY_EPSILON >= *line_qty {
                    fully_received_count += 1;
                }
            }
            let next_order_status = if !has_any_received {
                "submitted"
            } else if !ord_lines.is_empty() && fully_received_count == ord_lines.len() {
                "received"
            } else {
                "partial_received"
            };
            if next_order_status != ord_status {
                tx.execute(
                    "UPDATE orders
                     SET status = ?1, updated_at = ?2, sync_status = 'pending', sync_version = ?3
                     WHERE id = ?4 AND tenant_id = ?5",
                    params![
                        next_order_status,
                        now,
                        ord_sv.unwrap_or(0) + 1,
                        linked_order_id,
                        args.tenant_id,
                    ],
                )?;
                reverted_order_status = Some(next_order_status);
            }
        }
    }

    let before_val = json!({
        "status": current.status,
        "total": current.total,
        "purchaseNumber": current.purchase_number,
    });
    let after_val = json!({ "status": "voided" });
    let mut meta = Map::new();
    if let Some(r) = args.reason.filter(|s| !s.is_empty()) {
        meta.insert("reason".into(), json!(r));
    }
    meta.insert("siteId".into(), json!(current.site_id));
    let meta_val = Value::Object(meta);
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "purchase.void",
            resource_type: "purchase",
            resource_id: args.purchase_id,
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
            entity_type: "purchases",
            entity_id: args.purchase_id,
            operation: "update",
            data: &json!({
                "id": args.purchase_id,
                "status": "voided",
                "reason": args.reason,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;
    if let (Some(linked_order_id), Some(rev_status)) =
        (current.order_id.as_deref(), reverted_order_status)
    {
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "orders",
                entity_id: linked_order_id,
                operation: "update",
                data: &json!({
                    "id": linked_order_id,
                    "status": rev_status,
                    "voidedPurchaseId": args.purchase_id,
                }),
                device_id: Some(args.device_id),
                idempotency_key: Some(args.idempotency_key),
                operation_id: Some(args.operation_id),
            },
        )?;
    }

    let result = get_purchase_record(&tx, args.tenant_id, args.purchase_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Purchase not found".to_string()))?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "purchases.void",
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
    fn builds_voided_order_notes_matching_ts_format() {
        assert_eq!(build_voided_order_notes(None, None), "Voided");
        assert_eq!(
            build_voided_order_notes(Some("Urgent"), None),
            "Urgent | Voided"
        );
        assert_eq!(
            build_voided_order_notes(None, Some("Cancelled by supplier")),
            "Voided: Cancelled by supplier"
        );
        assert_eq!(
            build_voided_order_notes(Some("Urgent"), Some("Duplicate")),
            "Urgent | Voided: Duplicate"
        );
    }

    #[test]
    fn builds_returned_purchase_notes_and_settles_debited_balance() {
        assert_eq!(build_returned_purchase_notes(None, None), None);
        assert_eq!(
            build_returned_purchase_notes(Some("Orig"), None).as_deref(),
            Some("Orig")
        );
        assert_eq!(
            build_returned_purchase_notes(Some("Orig"), Some("Damaged")).as_deref(),
            Some("Orig | Returned: Damaged")
        );
        assert_eq!(
            build_returned_purchase_notes(None, Some("Damaged")).as_deref(),
            Some("Returned: Damaged")
        );
        assert_eq!(settle_debited_balance(0.9999995, 1.0), 0.0);
        assert_eq!(settle_debited_balance(5.0, 2.0), 3.0);
    }
}
