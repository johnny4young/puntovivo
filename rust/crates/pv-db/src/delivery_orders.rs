//! Site-scoped delivery fulfillment queries and versioned commands mirroring
//! `packages/server/src/trpc/routers/deliveryOrders.ts` and
//! `packages/server/src/application/delivery/commands.ts`.

use std::collections::HashMap;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::idempotency::{CommandIdentity, IdempotencyLookup, complete_command_in_tx};
use crate::loyalty::resolve_tenant_currency;
use crate::modules::is_module_active_for_tenant;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, ensure_tenant_site, is_active_tenant_site, nanoid_21, now_iso_utc};

pub const DELIVERY_STATUSES: &[&str] = &[
    "accepted",
    "preparing",
    "dispatched",
    "delivered",
    "cancelled",
];

const ANONYMIZED_PLACEHOLDER: &str = "—";

pub fn delivery_transitions(status: &str) -> &'static [&'static str] {
    match status {
        "accepted" => &["preparing", "cancelled"],
        "preparing" => &["dispatched", "cancelled"],
        "dispatched" => &["delivered", "cancelled"],
        _ => &[],
    }
}

#[derive(Debug)]
pub enum DeliveryOrderError {
    NotFound {
        error_code: Option<&'static str>,
        message: String,
    },
    Forbidden {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    BadRequest {
        error_code: &'static str,
        message: String,
    },
    Conflict {
        error_code: &'static str,
        message: String,
    },
    Db(DbError),
}

impl From<DbError> for DeliveryOrderError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for DeliveryOrderError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

fn not_found() -> DeliveryOrderError {
    DeliveryOrderError::NotFound {
        error_code: Some("DELIVERY_ORDER_NOT_FOUND"),
        message: "Delivery order is not available in this site".to_string(),
    }
}

fn invalid_reference() -> DeliveryOrderError {
    DeliveryOrderError::BadRequest {
        error_code: "DELIVERY_REFERENCE_INVALID",
        message: "Delivery reference is not eligible in this site".to_string(),
    }
}

fn stale_version() -> DeliveryOrderError {
    DeliveryOrderError::Conflict {
        error_code: "STALE_VERSION",
        message: "Delivery changed; refresh before trying again".to_string(),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryOrderDto {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub customer_id: Option<String>,
    pub customer_name: String,
    pub customer_phone: Option<String>,
    pub address: String,
    pub address_notes: Option<String>,
    pub courier_name: Option<String>,
    pub status: String,
    pub source: String,
    pub currency_code: Option<String>,
    pub version: i64,
    pub cancellation_reason: Option<String>,
    pub total_amount: f64,
    pub items_snapshot: Option<String>,
    pub sale_id: Option<String>,
    pub accepted_at: String,
    pub preparing_at: Option<String>,
    pub dispatched_at: Option<String>,
    pub delivered_at: Option<String>,
    pub cancelled_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub allowed_transitions: &'static [&'static str],
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryOrderEventDto {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub delivery_order_id: String,
    pub version: i64,
    pub from_status: Option<String>,
    pub to_status: String,
    pub actor_id: String,
    pub operation_id: String,
    pub reason: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryOrderDetailDto {
    #[serde(flatten)]
    pub order: DeliveryOrderDto,
    pub events: Vec<DeliveryOrderEventDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliverySaleOptionDto {
    pub id: String,
    pub sale_number: String,
    pub total: f64,
    pub currency_code: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryCommandResultDto {
    pub id: String,
    pub status: String,
    pub version: i64,
}

fn map_delivery_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DeliveryOrderDto> {
    let status: String = r.get(9)?;
    let allowed = delivery_transitions(&status);
    Ok(DeliveryOrderDto {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        site_id: r.get(2)?,
        customer_id: r.get(3)?,
        customer_name: r.get(4)?,
        customer_phone: r.get(5)?,
        address: r.get(6)?,
        address_notes: r.get(7)?,
        courier_name: r.get(8)?,
        status,
        source: r.get(10)?,
        currency_code: r.get(11)?,
        version: r.get(12)?,
        cancellation_reason: r.get(13)?,
        total_amount: r.get(14)?,
        items_snapshot: r.get(15)?,
        sale_id: r.get(16)?,
        accepted_at: r.get(17)?,
        preparing_at: r.get(18)?,
        dispatched_at: r.get(19)?,
        delivered_at: r.get(20)?,
        cancelled_at: r.get(21)?,
        created_at: r.get(22)?,
        updated_at: r.get(23)?,
        allowed_transitions: allowed,
    })
}

const SELECT_DELIVERY_COLS: &str = "id, tenant_id, site_id, customer_id, customer_name, customer_phone, address, address_notes, courier_name, status, source, currency_code, version, cancellation_reason, total_amount, items_snapshot, sale_id, accepted_at, preparing_at, dispatched_at, delivered_at, cancelled_at, created_at, updated_at";

fn ensure_active_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), DeliveryOrderError> {
    if !ensure_tenant_site(conn, tenant_id, site_id)? {
        return Err(DeliveryOrderError::NotFound {
            error_code: None,
            message: "Site not found".to_string(),
        });
    }
    if !is_active_tenant_site(conn, tenant_id, site_id)? {
        return Err(not_found());
    }
    Ok(())
}

fn ensure_delivery_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), DeliveryOrderError> {
    ensure_active_site(tx, tenant_id, site_id)?;
    if !is_module_active_for_tenant(tx, tenant_id, "delivery")? {
        return Err(DeliveryOrderError::Forbidden {
            error_code: "MODULE_NOT_ACTIVATED",
            message: "Delivery is not active".to_string(),
            details: Some(json!({ "moduleId": "delivery" })),
        });
    }
    Ok(())
}

pub fn list_delivery_orders(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    status: Option<&str>,
    cursor: Option<(&str, &str)>,
    limit: i64,
) -> Result<Vec<DeliveryOrderDto>, DeliveryOrderError> {
    ensure_active_site(conn, tenant_id, site_id)?;
    let mut clauses = vec!["tenant_id = ?".to_string(), "site_id = ?".to_string()];
    let mut vals = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(site_id.to_string()),
    ];
    if let Some(st) = status {
        clauses.push("status = ?".to_string());
        vals.push(SqlValue::Text(st.to_string()));
    }
    if let Some((acc, cid)) = cursor {
        clauses.push("(accepted_at < ? OR (accepted_at = ? AND id < ?))".to_string());
        vals.push(SqlValue::Text(acc.to_string()));
        vals.push(SqlValue::Text(acc.to_string()));
        vals.push(SqlValue::Text(cid.to_string()));
    }
    vals.push(SqlValue::Integer(limit));
    let mut stmt = conn.prepare(&format!(
        "SELECT {SELECT_DELIVERY_COLS}
         FROM delivery_orders
         WHERE {}
         ORDER BY accepted_at DESC, id DESC
         LIMIT ?",
        clauses.join(" AND ")
    ))?;
    let rows = stmt
        .query_map(params_from_iter(vals.iter()), map_delivery_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn count_delivery_orders(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<Map<String, Value>, DeliveryOrderError> {
    ensure_active_site(conn, tenant_id, site_id)?;
    let mut stmt = conn.prepare_cached(
        "SELECT status, count(*)
         FROM delivery_orders
         WHERE tenant_id = ?1 AND site_id = ?2
         GROUP BY status",
    )?;
    let mut counts: HashMap<String, i64> = HashMap::new();
    let rows = stmt.query_map(params![tenant_id, site_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (st, cnt) = row?;
        counts.insert(st, cnt);
    }
    let mut out = Map::new();
    for &st in DELIVERY_STATUSES {
        out.insert(st.to_string(), json!(counts.get(st).copied().unwrap_or(0)));
    }
    Ok(out)
}

pub fn get_delivery_order(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    id: &str,
) -> Result<DeliveryOrderDetailDto, DeliveryOrderError> {
    ensure_active_site(conn, tenant_id, site_id)?;
    let order = conn
        .query_row(
            &format!(
                "SELECT {SELECT_DELIVERY_COLS}
                 FROM delivery_orders
                 WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3
                 LIMIT 1"
            ),
            params![id, tenant_id, site_id],
            map_delivery_row,
        )
        .optional()?
        .ok_or_else(not_found)?;

    let mut stmt = conn.prepare_cached(
        "SELECT id, tenant_id, site_id, delivery_order_id, version, from_status, to_status,
                actor_id, operation_id, reason, created_at
         FROM delivery_order_events
         WHERE delivery_order_id = ?1 AND tenant_id = ?2 AND site_id = ?3
         ORDER BY version DESC
         LIMIT 100",
    )?;
    let events = stmt
        .query_map(params![order.id, tenant_id, site_id], |r| {
            Ok(DeliveryOrderEventDto {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                delivery_order_id: r.get(3)?,
                version: r.get(4)?,
                from_status: r.get(5)?,
                to_status: r.get(6)?,
                actor_id: r.get(7)?,
                operation_id: r.get(8)?,
                reason: r.get(9)?,
                created_at: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(DeliveryOrderDetailDto { order, events })
}

pub fn list_delivery_sale_options(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    search: &str,
) -> Result<Vec<DeliverySaleOptionDto>, DeliveryOrderError> {
    ensure_active_site(conn, tenant_id, site_id)?;
    let mut vals = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(site_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
    ];
    let search_clause = if !search.is_empty() {
        let escaped = search
            .replace('!', "!!")
            .replace('%', "!%")
            .replace('_', "!_");
        vals.push(SqlValue::Text(search.to_string()));
        vals.push(SqlValue::Text(format!("%{escaped}%")));
        " AND (s.id = ? OR s.sale_number LIKE ? ESCAPE '!')"
    } else {
        ""
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT s.id, s.sale_number, s.total, s.currency_code
         FROM sales s
         INNER JOIN cash_sessions cs
           ON cs.id = s.cash_session_id AND cs.tenant_id = ? AND cs.site_id = ?
         WHERE s.tenant_id = ?
           AND s.status = 'completed'
           AND s.return_state IS NULL
           AND NOT EXISTS (
             SELECT 1 FROM delivery_orders d WHERE d.tenant_id = ? AND d.sale_id = s.id
           )
           AND NOT EXISTS (
             SELECT 1 FROM sale_returns sr WHERE sr.tenant_id = ? AND sr.sale_id = s.id
           ){search_clause}
         ORDER BY s.created_at DESC, s.id DESC
         LIMIT 25"
    ))?;
    let rows = stmt
        .query_map(params_from_iter(vals.iter()), |r| {
            Ok(DeliverySaleOptionDto {
                id: r.get(0)?,
                sale_number: r.get(1)?,
                total: r.get(2)?,
                currency_code: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn assert_external_sale_can_proceed(
    tx: &Transaction<'_>,
    tenant_id: &str,
    sale_id: &str,
) -> Result<(), DeliveryOrderError> {
    let status: Option<String> = tx
        .query_row(
            "SELECT status FROM external_orders WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
            params![tenant_id, sale_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(st) = status
        && st != "accepted"
    {
        return Err(DeliveryOrderError::Conflict {
            error_code: "EXTERNAL_ORDER_STATE_INVALID",
            message: "External order changed or conflicts with recorded evidence".to_string(),
        });
    }
    Ok(())
}

struct EligibleSale {
    id: String,
    customer_id: Option<String>,
    total: f64,
    currency_code: String,
}

fn load_eligible_sale(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    sale_id: &str,
    cashier_id: Option<&str>,
) -> Result<EligibleSale, DeliveryOrderError> {
    assert_external_sale_can_proceed(tx, tenant_id, sale_id)?;
    let mut vals = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(site_id.to_string()),
    ];
    let cashier_clause = if let Some(cid) = cashier_id {
        vals.push(SqlValue::Text(cid.to_string()));
        " AND cs.cashier_id = ? AND cs.status = 'open'"
    } else {
        ""
    };
    vals.push(SqlValue::Text(sale_id.to_string()));
    vals.push(SqlValue::Text(tenant_id.to_string()));

    struct SaleEligibilityRow {
        id: String,
        customer_id: Option<String>,
        total: f64,
        currency_code: String,
        status: String,
        return_state: Option<String>,
    }

    let row: Option<SaleEligibilityRow> = tx
        .query_row(
            &format!(
                "SELECT s.id, s.customer_id, s.total, s.currency_code, s.status, s.return_state
                 FROM sales s
                 INNER JOIN cash_sessions cs
                   ON cs.id = s.cash_session_id AND cs.tenant_id = ? AND cs.site_id = ?{cashier_clause}
                 WHERE s.id = ? AND s.tenant_id = ?
                 LIMIT 1"
            ),
            params_from_iter(vals.iter()),
            |r| {
                Ok(SaleEligibilityRow {
                    id: r.get(0)?,
                    customer_id: r.get(1)?,
                    total: r.get(2)?,
                    currency_code: r.get(3)?,
                    status: r.get(4)?,
                    return_state: r.get(5)?,
                })
            },
        )
        .optional()?;
    let Some(SaleEligibilityRow {
        id,
        customer_id,
        total,
        currency_code,
        status,
        return_state,
    }) = row
    else {
        return Err(invalid_reference());
    };
    if status != "completed" || return_state.is_some() {
        return Err(invalid_reference());
    }
    let has_return: Option<String> = tx
        .query_row(
            "SELECT id FROM sale_returns WHERE sale_id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if has_return.is_some() {
        return Err(invalid_reference());
    }
    if let Some(ref cid) = customer_id {
        let found: Option<String> = tx
            .query_row(
                "SELECT id FROM customers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![cid, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if found.is_none() {
            return Err(invalid_reference());
        }
    }
    Ok(EligibleSale {
        id,
        customer_id,
        total,
        currency_code,
    })
}

pub struct DeliveryCommandMeta<'a> {
    pub lookup: IdempotencyLookup<'a>,
    pub identity: CommandIdentity<'a>,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub operation_id: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn complete_delivery_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &DeliveryCommandMeta<'_>,
    tenant_id: &str,
    actor_id: &str,
    after: &DeliveryOrderDto,
    before: Option<&DeliveryOrderDto>,
    reason: Option<&str>,
) -> Result<DeliveryCommandResultDto, DeliveryOrderError> {
    tx.execute(
        "INSERT INTO delivery_order_events (
            id, tenant_id, site_id, delivery_order_id, version, from_status, to_status,
            actor_id, operation_id, reason, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            nanoid_21(),
            tenant_id,
            after.site_id,
            after.id,
            after.version,
            before.map(|b| b.status.as_str()),
            after.status,
            actor_id,
            cmd.operation_id,
            reason,
            after.updated_at,
        ],
    )?;

    let facts = json!({
        "id": after.id,
        "siteId": after.site_id,
        "status": after.status,
        "version": after.version,
        "source": after.source,
        "saleId": after.sale_id,
    });
    let before_snap = before.map(|b| json!({ "status": b.status, "version": b.version }));
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: if before.is_some() {
                "delivery.transition"
            } else {
                "delivery.create"
            },
            resource_type: "delivery_order",
            resource_id: &after.id,
            before: before_snap.as_ref(),
            after: Some(&facts),
            metadata: None,
            operation_id: Some(cmd.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "delivery_orders",
            entity_id: &after.id,
            operation: if before.is_some() { "update" } else { "create" },
            data: &facts,
            device_id: Some(cmd.lookup.device_id),
            idempotency_key: Some(cmd.lookup.idempotency_key),
            operation_id: Some(cmd.operation_id),
        },
    )?;

    let result = DeliveryCommandResultDto {
        id: after.id.clone(),
        status: after.status.clone(),
        version: after.version,
    };
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
    complete_command_in_tx(
        tx,
        &cmd.lookup,
        &cmd.identity,
        cmd.reservation_id,
        cmd.request_hash,
        &result_val,
    )?;
    Ok(result)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualDeliveryItem {
    pub name: String,
    pub qty: f64,
    pub unit_price: f64,
}

pub struct CreateDeliveryArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub actor_id: &'a str,
    pub customer_id: Option<&'a str>,
    pub customer_name: &'a str,
    pub customer_phone: Option<&'a str>,
    pub address: &'a str,
    pub address_notes: Option<&'a str>,
    pub courier_name: Option<&'a str>,
    pub total_amount: f64,
    pub items: &'a [ManualDeliveryItem],
}

pub fn create_delivery_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &DeliveryCommandMeta<'_>,
    args: &CreateDeliveryArgs<'_>,
) -> Result<DeliveryCommandResultDto, DeliveryOrderError> {
    ensure_delivery_in_tx(tx, args.tenant_id, args.site_id)?;
    if let Some(cid) = args.customer_id {
        let found: Option<String> = tx
            .query_row(
                "SELECT id FROM customers WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
                params![cid, args.tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if found.is_none() {
            return Err(invalid_reference());
        }
    }
    let id = nanoid_21();
    let now = now_iso_utc();
    let currency = resolve_tenant_currency(tx, args.tenant_id)?;
    let items_snapshot = serde_json::to_string(args.items).unwrap_or_else(|_| "[]".to_string());

    tx.execute(
        "INSERT INTO delivery_orders (
            id, tenant_id, site_id, customer_id, customer_name, customer_phone,
            address, address_notes, courier_name, status, source, currency_code,
            version, total_amount, items_snapshot, accepted_at, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'accepted', 'manual', ?10, 1, ?11, ?12, ?13, ?13, ?13)",
        params![
            id,
            args.tenant_id,
            args.site_id,
            args.customer_id,
            args.customer_name,
            args.customer_phone,
            args.address,
            args.address_notes,
            args.courier_name,
            currency,
            args.total_amount,
            items_snapshot,
            now,
        ],
    )?;

    let row = tx.query_row(
        &format!("SELECT {SELECT_DELIVERY_COLS} FROM delivery_orders WHERE id = ?1"),
        params![id],
        map_delivery_row,
    )?;
    complete_delivery_in_tx(
        tx,
        anchor_key,
        cmd,
        args.tenant_id,
        args.actor_id,
        &row,
        None,
        None,
    )
}

pub struct CreateDeliveryFromSaleArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub actor_id: &'a str,
    pub cashier_id: Option<&'a str>,
    pub sale_id: &'a str,
    pub customer_name: &'a str,
    pub customer_phone: Option<&'a str>,
    pub address: &'a str,
    pub address_notes: Option<&'a str>,
    pub courier_name: Option<&'a str>,
}

pub fn create_delivery_from_sale_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &DeliveryCommandMeta<'_>,
    args: &CreateDeliveryFromSaleArgs<'_>,
) -> Result<DeliveryCommandResultDto, DeliveryOrderError> {
    ensure_delivery_in_tx(tx, args.tenant_id, args.site_id)?;
    let sale = load_eligible_sale(
        tx,
        args.tenant_id,
        args.site_id,
        args.sale_id,
        args.cashier_id,
    )?;

    let linked: Option<String> = tx
        .query_row(
            "SELECT id FROM delivery_orders WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
            params![args.tenant_id, sale.id],
            |r| r.get(0),
        )
        .optional()?;
    if linked.is_some() {
        return Err(DeliveryOrderError::Conflict {
            error_code: "DELIVERY_SALE_ALREADY_LINKED",
            message: "This sale already has a delivery order".to_string(),
        });
    }

    let lines: Vec<Value> = {
        let mut stmt = tx.prepare(
            "SELECT coalesce(si.product_name_snapshot, p.name), si.quantity, si.unit_price, si.total, si.id
             FROM sale_items si
             INNER JOIN sales s ON s.id = si.sale_id AND s.tenant_id = ?1
             INNER JOIN products p ON p.id = si.product_id AND p.tenant_id = ?1
             WHERE s.id = ?2
             ORDER BY si.id ASC
             LIMIT 201",
        )?;
        stmt.query_map(params![args.tenant_id, sale.id], |r| {
            Ok(json!({
                "name": r.get::<_, String>(0)?,
                "qty": r.get::<_, f64>(1)?,
                "unitPrice": r.get::<_, f64>(2)?,
                "total": r.get::<_, f64>(3)?,
                "saleItemId": r.get::<_, String>(4)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    let expected: i64 = tx.query_row(
        "SELECT count(*) FROM sale_items si
         INNER JOIN sales s ON s.id = si.sale_id AND s.tenant_id = ?1
         WHERE s.id = ?2",
        params![args.tenant_id, sale.id],
        |r| r.get(0),
    )?;
    if lines.is_empty() || lines.len() > 200 || lines.len() as i64 != expected {
        return Err(invalid_reference());
    }

    let id = nanoid_21();
    let now = now_iso_utc();
    let courier = if args.cashier_id.is_none() {
        args.courier_name
    } else {
        None
    };
    let items_snapshot = serde_json::to_string(&lines).unwrap_or_else(|_| "[]".to_string());

    tx.execute(
        "INSERT INTO delivery_orders (
            id, tenant_id, site_id, sale_id, customer_id, customer_name, customer_phone,
            address, address_notes, courier_name, status, source, currency_code,
            version, total_amount, items_snapshot, accepted_at, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'accepted', 'sale', ?11, 1, ?12, ?13, ?14, ?14, ?14)",
        params![
            id,
            args.tenant_id,
            args.site_id,
            sale.id,
            sale.customer_id,
            args.customer_name,
            args.customer_phone,
            args.address,
            args.address_notes,
            courier,
            sale.currency_code,
            sale.total,
            items_snapshot,
            now,
        ],
    )?;

    let row = tx.query_row(
        &format!("SELECT {SELECT_DELIVERY_COLS} FROM delivery_orders WHERE id = ?1"),
        params![id],
        map_delivery_row,
    )?;
    complete_delivery_in_tx(
        tx,
        anchor_key,
        cmd,
        args.tenant_id,
        args.actor_id,
        &row,
        None,
        None,
    )
}

pub struct AdvanceDeliveryArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub actor_id: &'a str,
    pub id: &'a str,
    pub expected_version: i64,
    pub to_status: &'a str,
    pub courier_name: Option<&'a str>,
    pub reason: Option<&'a str>,
}

pub fn advance_delivery_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &DeliveryCommandMeta<'_>,
    args: &AdvanceDeliveryArgs<'_>,
) -> Result<DeliveryCommandResultDto, DeliveryOrderError> {
    ensure_delivery_in_tx(tx, args.tenant_id, args.site_id)?;
    let before = tx
        .query_row(
            &format!(
                "SELECT {SELECT_DELIVERY_COLS}
                 FROM delivery_orders
                 WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3
                 LIMIT 1"
            ),
            params![args.id, args.tenant_id, args.site_id],
            map_delivery_row,
        )
        .optional()?
        .ok_or_else(not_found)?;

    if before.version != args.expected_version {
        return Err(stale_version());
    }
    if !delivery_transitions(&before.status).contains(&args.to_status) {
        return Err(DeliveryOrderError::Conflict {
            error_code: "DELIVERY_TRANSITION_INVALID",
            message: "Delivery cannot move to this state".to_string(),
        });
    }
    if args.to_status != "cancelled"
        && let Some(ref sid) = before.sale_id
    {
        load_eligible_sale(tx, args.tenant_id, args.site_id, sid, None)?;
    }

    let next_courier = args
        .courier_name
        .map(ToString::to_string)
        .or_else(|| before.courier_name.clone());
    if args.to_status == "dispatched"
        && next_courier
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
    {
        return Err(DeliveryOrderError::BadRequest {
            error_code: "DELIVERY_COURIER_REQUIRED",
            message: "Assign a courier before dispatching".to_string(),
        });
    }

    let scrub_recipient = if delivery_transitions(args.to_status).is_empty()
        && let Some(cid) = before.customer_id.as_deref()
    {
        tx.query_row(
            "SELECT privacy_status FROM customers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![cid, args.tenant_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .as_deref()
            == Some("anonymized")
    } else {
        false
    };

    let now = now_iso_utc();
    let prep_at = if args.to_status == "preparing" {
        Some(now.as_str())
    } else {
        before.preparing_at.as_deref()
    };
    let disp_at = if args.to_status == "dispatched" {
        Some(now.as_str())
    } else {
        before.dispatched_at.as_deref()
    };
    let deliv_at = if args.to_status == "delivered" {
        Some(now.as_str())
    } else {
        before.delivered_at.as_deref()
    };
    let cancel_at = if args.to_status == "cancelled" {
        Some(now.as_str())
    } else {
        before.cancelled_at.as_deref()
    };
    let cancel_reason = if args.to_status == "cancelled" {
        args.reason
    } else {
        before.cancellation_reason.as_deref()
    };

    let (cust_name, cust_phone, addr, addr_notes) = if scrub_recipient {
        (ANONYMIZED_PLACEHOLDER, None, ANONYMIZED_PLACEHOLDER, None)
    } else {
        (
            before.customer_name.as_str(),
            before.customer_phone.as_deref(),
            before.address.as_str(),
            before.address_notes.as_deref(),
        )
    };

    let updated = tx.execute(
        "UPDATE delivery_orders
         SET status = ?1, version = ?2, courier_name = ?3, updated_at = ?4,
             preparing_at = ?5, dispatched_at = ?6, delivered_at = ?7,
             cancelled_at = ?8, cancellation_reason = ?9,
             customer_name = ?10, customer_phone = ?11, address = ?12, address_notes = ?13
         WHERE id = ?14 AND tenant_id = ?15 AND site_id = ?16 AND version = ?17",
        params![
            args.to_status,
            before.version + 1,
            next_courier,
            now,
            prep_at,
            disp_at,
            deliv_at,
            cancel_at,
            cancel_reason,
            cust_name,
            cust_phone,
            addr,
            addr_notes,
            args.id,
            args.tenant_id,
            args.site_id,
            args.expected_version,
        ],
    )?;
    if updated != 1 {
        return Err(stale_version());
    }

    let after = tx.query_row(
        &format!("SELECT {SELECT_DELIVERY_COLS} FROM delivery_orders WHERE id = ?1"),
        params![args.id],
        map_delivery_row,
    )?;
    complete_delivery_in_tx(
        tx,
        anchor_key,
        cmd,
        args.tenant_id,
        args.actor_id,
        &after,
        Some(&before),
        (args.to_status == "cancelled")
            .then_some(args.reason)
            .flatten(),
    )
}
