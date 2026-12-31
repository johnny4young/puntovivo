//! Sync outbox inspection, local push processing, manual queue recovery, and
//! conflict resolution mirroring `packages/server/src/trpc/routers/sync/*` and
//! `packages/server/src/services/sync/{contract,entities,operator-policy,process-outbox}.ts`.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::sync::{
    EnqueueSyncArgs, SYNC_PAYLOAD_VERSION, enqueue_sync_in_tx, is_local_only_entity_type,
    resolve_conflict_policy, resolve_default_priority, resolve_sync_outbox_status_in_tx,
};
use crate::{DbError, nanoid_21, now_iso_utc};

const LAST_SYNC_KEY_PREFIX: &str = "sync_last_sync:";
const SETTLE_BATCH_SIZE: i64 = 500;

pub const SYNC_ENTITY_TYPES: &[&str] = &[
    // High-risk: manual conflict policy
    "sales",
    "sale_items",
    "sale_payments",
    "sale_returns",
    "sale_exchanges",
    "sale_item_promotions",
    "store_credit_accounts",
    "store_credit_movements",
    "sale_item_lots",
    "sale_item_serials",
    "cash_sessions",
    "cash_movements",
    "employee_shifts",
    "delivery_orders",
    "restaurant_reservations",
    "external_orders",
    "employment_contracts",
    "employee_time_off",
    "employee_availability",
    "employee_schedule_plans",
    "employee_shift_swaps",
    "employee_shift_reconciliations",
    "scheduled_shifts",
    "manager_approval_requests",
    "fiscal_documents",
    "fiscal_document_items",
    "fiscal_numbering_resolutions",
    "fiscal_certificates",
    "inventory_movements",
    "inventory_count_sessions",
    "inventory_count_lines",
    "inventory_count_identities",
    "inventory_balances",
    "inventory_lots",
    "pharmacy_product_profiles",
    "pharmacy_professional_authorizations",
    "pharmacy_prescription_evidence",
    "pharmacy_dispensations",
    "pharmacy_recalls",
    "pharmacy_recall_lots",
    "pharmacy_lot_fractionations",
    "pharmacy_environmental_logs",
    "pharmacy_invima_catalog",
    "pharmacy_fne_authorizations",
    "pharmacy_fne_ledger",
    "pharmacy_customer_allergies",
    "inventory_lot_events",
    "inventory_transformations",
    "inventory_transformation_recipes",
    "product_serials",
    "product_serial_transfers",
    "price_suggestions",
    "promotions",
    "loyalty_accounts",
    "loyalty_movements",
    "initial_inventory",
    "transfer_orders",
    "transfer_order_items",
    "stock_adjustments",
    "audit_logs",
    "orders",
    "order_items",
    "purchases",
    "purchase_returns",
    "purchase_return_items",
    "provider_payable_invoices",
    "provider_payable_invoice_purchases",
    "provider_payable_payments",
    "provider_payable_credits",
    "provider_payable_allocations",
    // Auto-LWW: catalog + preferences + geography
    "customers",
    "products",
    "categories",
    "category_x_provider",
    "units",
    "providers",
    "vat_rates",
    "identification_types",
    "client_types",
    "commercial_activities",
    "regime_types",
    "person_types",
    "cities",
    "countries",
    "departments",
    "companies",
    "sites",
    "locations",
    "location_x_site",
    "logos",
    "sequentials",
    "users",
    "customer_catalogs",
    "receipt_templates",
    "site_peripherals",
];

const PRODUCT_OPERATOR_METADATA_FIELDS: &[&str] = &[
    "id",
    "name",
    "description",
    "sku",
    "barcode",
    "imageUrl",
    "categoryId",
    "price",
    "price2",
    "price3",
];

pub fn is_valid_sync_entity_type(entity_type: &str) -> bool {
    SYNC_ENTITY_TYPES.contains(&entity_type)
}

pub fn is_inventory_operator_blocked(entity_type: &str) -> bool {
    matches!(
        entity_type,
        "inventory_movements"
            | "inventory_balances"
            | "inventory_lots"
            | "product_serials"
            | "product_serial_transfers"
            | "initial_inventory"
            | "stock_adjustments"
            | "inventory_count_sessions"
            | "inventory_count_lines"
            | "inventory_count_identities"
            | "sales"
            | "sale_items"
            | "sale_item_lots"
            | "sale_item_serials"
            | "sale_returns"
            | "purchases"
            | "purchase_returns"
            | "purchase_return_items"
            | "orders"
            | "order_items"
            | "transfer_orders"
            | "transfer_order_items"
            | "inventory_transformations"
    )
}

pub fn is_remote_sync_apply_blocked(entity_type: &str) -> bool {
    is_inventory_operator_blocked(entity_type)
        || matches!(
            entity_type,
            "delivery_orders"
                | "restaurant_reservations"
                | "external_orders"
                | "employment_contracts"
                | "employee_time_off"
                | "employee_availability"
                | "employee_schedule_plans"
                | "employee_shift_swaps"
                | "employee_shift_reconciliations"
                | "scheduled_shifts"
                | "audit_logs"
                | "pharmacy_product_profiles"
                | "pharmacy_professional_authorizations"
                | "pharmacy_prescription_evidence"
                | "pharmacy_dispensations"
                | "pharmacy_recalls"
                | "pharmacy_recall_lots"
                | "pharmacy_lot_fractionations"
                | "pharmacy_environmental_logs"
                | "pharmacy_invima_catalog"
                | "pharmacy_fne_authorizations"
                | "pharmacy_fne_ledger"
                | "pharmacy_customer_allergies"
                | "inventory_lot_events"
                | "inventory_transformation_recipes"
        )
}

pub fn can_use_operator_sync_payload(entity_type: &str, payload: Option<&Value>) -> bool {
    if is_inventory_operator_blocked(entity_type) {
        return false;
    }
    if entity_type != "products" {
        return true;
    }
    match payload {
        None | Some(Value::Null) => true,
        Some(Value::Object(map)) => map
            .keys()
            .all(|k| PRODUCT_OPERATOR_METADATA_FIELDS.contains(&k.as_str())),
        _ => false,
    }
}

pub fn can_use_scoped_operator_sync_payload(
    tenant_id: &str,
    entity_id: &str,
    entity_type: &str,
    payload: Option<&Value>,
) -> bool {
    if !can_use_operator_sync_payload(entity_type, payload) {
        return false;
    }
    let Some(Value::Object(map)) = payload else {
        return true;
    };
    let id_ok = match map.get("id") {
        None => true,
        Some(Value::String(s)) => s == entity_id,
        _ => false,
    };
    let tenant_ok = match map.get("tenantId") {
        None => true,
        Some(Value::String(s)) => s == tenant_id,
        _ => false,
    };
    id_ok && tenant_ok
}

#[derive(Debug, Clone, Copy)]
pub struct SyncEntityConfig {
    pub table_name: &'static str,
    pub supports_sync_metadata: bool,
    pub touch_updated_at: bool,
    pub parent: Option<(&'static str, &'static str)>,
}

pub fn get_sync_entity_config(entity_type: &str) -> Option<SyncEntityConfig> {
    let cfg = |table_name, supports_sync_metadata, touch_updated_at| SyncEntityConfig {
        table_name,
        supports_sync_metadata,
        touch_updated_at,
        parent: None,
    };
    let child = |table_name, parent_table, foreign_key| SyncEntityConfig {
        table_name,
        supports_sync_metadata: false,
        touch_updated_at: false,
        parent: Some((parent_table, foreign_key)),
    };
    match entity_type {
        "category_x_provider" => Some(cfg("category_x_provider", false, false)),
        "categories" => Some(cfg("categories", false, false)),
        "cities" => Some(cfg("cities", false, false)),
        "client_types" => Some(cfg("client_types", false, false)),
        "commercial_activities" => Some(cfg("commercial_activities", false, false)),
        "companies" => Some(cfg("companies", false, false)),
        "countries" => Some(cfg("countries", false, false)),
        "customers" => Some(cfg("customers", true, true)),
        "departments" => Some(cfg("departments", false, false)),
        "identification_types" => Some(cfg("identification_types", false, false)),
        "initial_inventory" => Some(cfg("initial_inventory", true, false)),
        "inventory_movements" => Some(cfg("inventory_movements", true, false)),
        "inventory_count_sessions" => Some(cfg("inventory_count_sessions", true, true)),
        "inventory_count_identities" => Some(cfg("inventory_count_identities", true, true)),
        "inventory_count_lines" => Some(cfg("inventory_count_lines", true, true)),
        "inventory_lots" => Some(cfg("inventory_lots", true, true)),
        "inventory_transformations" => Some(cfg("inventory_transformations", true, true)),
        "inventory_transformation_recipes" => {
            Some(cfg("inventory_transformation_recipes", true, true))
        }
        "product_serials" => Some(cfg("product_serials", true, true)),
        "product_serial_transfers" => Some(cfg("product_serial_transfers", false, false)),
        "promotions" => Some(cfg("promotions", false, false)),
        "logos" => Some(cfg("logos", false, false)),
        "locations" => Some(cfg("locations", false, false)),
        "location_x_site" => Some(cfg("location_x_site", false, false)),
        "order_items" => Some(child("order_items", "orders", "order_id")),
        "orders" => Some(cfg("orders", true, true)),
        "person_types" => Some(cfg("person_types", false, false)),
        "products" => Some(cfg("products", true, true)),
        "provider_payable_allocations" => Some(cfg("provider_payable_allocations", true, false)),
        "provider_payable_credits" => Some(cfg("provider_payable_credits", true, false)),
        "provider_payable_invoices" => Some(cfg("provider_payable_invoices", true, false)),
        "provider_payable_invoice_purchases" => {
            Some(cfg("provider_payable_invoice_purchases", true, false))
        }
        "provider_payable_payments" => Some(cfg("provider_payable_payments", true, false)),
        "providers" => Some(cfg("providers", false, false)),
        "purchases" => Some(cfg("purchases", true, true)),
        "purchase_return_items" => Some(child(
            "purchase_return_items",
            "purchase_returns",
            "purchase_return_id",
        )),
        "purchase_returns" => Some(cfg("purchase_returns", true, true)),
        "regime_types" => Some(cfg("regime_types", false, false)),
        "sale_items" => Some(child("sale_items", "sales", "sale_id")),
        "sale_item_promotions" => Some(cfg("sale_item_promotions", false, false)),
        "sale_item_serials" => Some(cfg("sale_item_serials", false, false)),
        "sale_exchanges" => Some(cfg("sale_exchanges", false, false)),
        "sale_returns" => Some(cfg("sale_returns", true, true)),
        "sales" => Some(cfg("sales", true, true)),
        "sequentials" => Some(cfg("sequentials", false, false)),
        "sites" => Some(cfg("sites", false, false)),
        "store_credit_accounts" => Some(cfg("store_credit_accounts", true, true)),
        "store_credit_movements" => Some(cfg("store_credit_movements", false, false)),
        "transfer_orders" => Some(cfg("transfer_orders", true, true)),
        "units" => Some(cfg("units", false, false)),
        "users" => Some(cfg("users", false, false)),
        "vat_rates" => Some(cfg("vat_rates", false, false)),
        "sale_payments" => Some(cfg("sale_payments", true, false)),
        "sale_item_lots" => Some(cfg("sale_item_lots", false, false)),
        "cash_sessions" => Some(cfg("cash_sessions", false, false)),
        "cash_movements" => Some(cfg("cash_movements", false, false)),
        "employee_shifts" => Some(cfg("employee_shifts", false, false)),
        "manager_approval_requests" => Some(cfg("manager_approval_requests", false, false)),
        "fiscal_documents" => Some(cfg("fiscal_documents", false, false)),
        "fiscal_document_items" => Some(child(
            "fiscal_document_items",
            "fiscal_documents",
            "fiscal_document_id",
        )),
        "fiscal_numbering_resolutions" => Some(cfg("fiscal_numbering_resolutions", false, false)),
        "fiscal_certificates" => Some(cfg("fiscal_certificates", false, false)),
        "inventory_balances" => Some(cfg("inventory_balances", true, true)),
        "price_suggestions" => Some(cfg("price_suggestions", false, false)),
        "loyalty_accounts" => Some(cfg("loyalty_accounts", false, false)),
        "loyalty_movements" => Some(cfg("loyalty_movements", false, false)),
        "transfer_order_items" => Some(child(
            "transfer_order_items",
            "transfer_orders",
            "transfer_order_id",
        )),
        "audit_logs" => Some(cfg("audit_logs", false, false)),
        "receipt_templates" => Some(cfg("receipt_templates", false, false)),
        "site_peripherals" => Some(cfg("site_peripherals", false, false)),
        _ => None,
    }
}

#[derive(Debug, Error)]
pub enum SyncOpsError {
    #[error("{0}")]
    NotFound(&'static str),
    #[error("{message}")]
    NotFoundWithCode {
        error_code: &'static str,
        message: &'static str,
    },
    #[error("{0}")]
    BadRequest(String),
    #[error("{message}")]
    BadRequestWithCode {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    #[error("{message}")]
    ConflictWithCode {
        error_code: &'static str,
        message: &'static str,
    },
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for SyncOpsError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

pub fn build_sync_contract_manifest() -> Value {
    let entities: Vec<Value> = SYNC_ENTITY_TYPES
        .iter()
        .map(|&entity_type| {
            let transport_policy = if is_local_only_entity_type(entity_type) {
                "local_only"
            } else {
                "outbound"
            };
            let operator_payload_policy = if is_inventory_operator_blocked(entity_type) {
                "blocked"
            } else if entity_type == "products" {
                "product_metadata_only"
            } else {
                "existing"
            };
            json!({
                "entityType": entity_type,
                "conflictPolicy": resolve_conflict_policy(entity_type),
                "transportPolicy": transport_policy,
                "defaultPriority": resolve_default_priority(entity_type),
                "operatorPayloadPolicy": operator_payload_policy,
            })
        })
        .collect();
    json!({
        "payloadVersion": SYNC_PAYLOAD_VERSION,
        "entities": entities,
    })
}

fn find_entity_exists(
    conn: &Connection,
    cfg: SyncEntityConfig,
    tenant_id: &str,
    entity_id: &str,
) -> Result<bool, SyncOpsError> {
    let sql = match cfg.parent {
        Some((parent_table, fk)) => format!(
            "SELECT 1 FROM {table} child
             INNER JOIN {parent_table} parent ON parent.id = child.{fk}
             WHERE child.id = ?1 AND parent.tenant_id = ?2
             LIMIT 1",
            table = cfg.table_name
        ),
        None => format!(
            "SELECT 1 FROM {table} WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            table = cfg.table_name
        ),
    };
    let found: Option<i64> = conn
        .query_row(&sql, params![entity_id, tenant_id], |r| r.get(0))
        .optional()?;
    Ok(found.is_some())
}

fn mark_entity_as_synced(
    tx: &Transaction<'_>,
    cfg: SyncEntityConfig,
    tenant_id: &str,
    entity_id: &str,
    now: &str,
) -> Result<(), SyncOpsError> {
    if !cfg.supports_sync_metadata {
        return Ok(());
    }
    if cfg.touch_updated_at {
        tx.execute(
            &format!(
                "UPDATE {table}
                 SET sync_status = 'synced', sync_version = COALESCE(sync_version, 0) + 1, updated_at = ?1
                 WHERE id = ?2 AND tenant_id = ?3",
                table = cfg.table_name
            ),
            params![now, entity_id, tenant_id],
        )?;
    } else {
        tx.execute(
            &format!(
                "UPDATE {table}
                 SET sync_status = 'synced', sync_version = COALESCE(sync_version, 0) + 1
                 WHERE id = ?1 AND tenant_id = ?2",
                table = cfg.table_name
            ),
            params![entity_id, tenant_id],
        )?;
    }
    Ok(())
}

fn save_last_sync_at(
    tx: &Transaction<'_>,
    tenant_id: &str,
    value: &str,
) -> Result<(), SyncOpsError> {
    let key = format!("{LAST_SYNC_KEY_PREFIX}{tenant_id}");
    let existing: Option<Option<String>> = tx
        .query_row(
            "SELECT value FROM app_settings WHERE key = ?1 LIMIT 1",
            params![key],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(existing_raw) = existing {
        // Drizzle stores app_settings.value as JSON-encoded string (e.g. `"2026-..."`).
        let existing_str = existing_raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<String>(raw).ok())
            .or(existing_raw);
        let next_val = match existing_str {
            Some(prev) if prev.as_str() > value => prev,
            _ => value.to_string(),
        };
        let encoded =
            serde_json::to_string(&next_val).unwrap_or_else(|_| format!("\"{next_val}\""));
        tx.execute(
            "UPDATE app_settings SET value = ?1, updated_at = ?2 WHERE key = ?3",
            params![encoded, next_val, key],
        )?;
    } else {
        let encoded = serde_json::to_string(value).unwrap_or_else(|_| format!("\"{value}\""));
        tx.execute(
            "INSERT INTO app_settings (key, value, updated_at) VALUES (?1, ?2, ?3)",
            params![key, encoded, value],
        )?;
    }
    Ok(())
}

fn get_last_sync_at(conn: &Connection, tenant_id: &str) -> Result<Option<String>, SyncOpsError> {
    let key = format!("{LAST_SYNC_KEY_PREFIX}{tenant_id}");
    let raw: Option<Option<String>> = conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = ?1 LIMIT 1",
            params![key],
            |r| r.get(0),
        )
        .optional()?;
    let Some(Some(s)) = raw else {
        return Ok(None);
    };
    if let Ok(Value::String(decoded)) = serde_json::from_str::<Value>(&s) {
        return Ok(Some(decoded));
    }
    Ok(Some(s))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncOverview {
    pub pending_count: i64,
    pub retrying_count: i64,
    pub failed_count: i64,
    pub conflicts_count: i64,
    pub external_sync_enabled: bool,
    pub last_sync_at: Option<String>,
    pub oldest_pending_at: Option<String>,
    pub status: &'static str,
}

pub fn get_sync_overview(conn: &Connection, tenant_id: &str) -> Result<SyncOverview, SyncOpsError> {
    let pending_count: i64 = conn.query_row(
        "SELECT count(*) FROM sync_outbox
         WHERE tenant_id = ?1 AND status IN ('queued', 'submitting', 'retrying')",
        params![tenant_id],
        |r| r.get(0),
    )?;
    let retrying_count: i64 = conn.query_row(
        "SELECT count(*) FROM sync_outbox WHERE tenant_id = ?1 AND status = 'retrying'",
        params![tenant_id],
        |r| r.get(0),
    )?;
    let failed_count: i64 = conn.query_row(
        "SELECT count(*) FROM sync_outbox
         WHERE tenant_id = ?1 AND status IN ('retrying', 'dead_letter') AND last_error IS NOT NULL",
        params![tenant_id],
        |r| r.get(0),
    )?;
    let oldest_pending_at: Option<String> = conn.query_row(
        "SELECT min(created_at) FROM sync_outbox
         WHERE tenant_id = ?1 AND status IN ('queued', 'submitting', 'retrying')",
        params![tenant_id],
        |r| r.get(0),
    )?;
    let conflicts_count: i64 = conn.query_row(
        "SELECT count(*) FROM sync_conflicts WHERE tenant_id = ?1 AND status = 'pending'",
        params![tenant_id],
        |r| r.get(0),
    )?;
    let last_sync_at = get_last_sync_at(conn, tenant_id)?;
    let status = if conflicts_count > 0 {
        "conflict"
    } else if pending_count > 0 {
        "pending"
    } else {
        "synced"
    };
    Ok(SyncOverview {
        pending_count,
        retrying_count,
        failed_count,
        conflicts_count,
        external_sync_enabled: true,
        last_sync_at,
        oldest_pending_at,
        status,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolutionAvailability {
    pub local: bool,
    pub remote: bool,
    pub merged: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncConflictView {
    pub id: String,
    pub tenant_id: String,
    pub entity_type: String,
    pub entity_id: String,
    pub local_data: Option<Value>,
    pub remote_data: Option<Value>,
    pub status: String,
    pub resolution: Option<String>,
    pub resolved_at: Option<String>,
    pub created_at: String,
    pub local_record_exists: Option<bool>,
    pub resolution_availability: ResolutionAvailability,
}

fn parse_optional_json(raw: Option<String>) -> Option<Value> {
    raw.and_then(|s| serde_json::from_str::<Value>(&s).ok())
}

fn read_unsettled_outbox_payloads(
    conn: &Connection,
    tenant_id: &str,
    entity_type: &str,
    entity_id: &str,
) -> Result<Vec<Value>, SyncOpsError> {
    let mut stmt = conn.prepare(
        "SELECT payload FROM sync_outbox
         WHERE tenant_id = ?1 AND entity_type = ?2 AND entity_id = ?3
           AND status NOT IN ('synced', 'local_only')",
    )?;
    let raw_rows: Vec<String> = stmt
        .query_map(params![tenant_id, entity_type, entity_id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = Vec::with_capacity(raw_rows.len());
    for raw in raw_rows {
        let parsed = serde_json::from_str::<Value>(&raw).ok();
        match parsed {
            Some(v @ Value::Object(_)) => out.push(v),
            _ => {
                return Err(SyncOpsError::BadRequestWithCode {
                    error_code: "SYNC_REMOTE_APPLY_BLOCKED",
                    message: "Queued evidence cannot be safely reconciled".to_string(),
                    details: None,
                });
            }
        }
    }
    Ok(out)
}

fn compute_resolution_availability(
    conn: &Connection,
    tenant_id: &str,
    entity_type: &str,
    entity_id: &str,
    local_data: Option<&Value>,
    remote_data: Option<&Value>,
    local_record_exists: Option<bool>,
) -> Result<ResolutionAvailability, SyncOpsError> {
    let base_local_safe = can_use_operator_sync_payload(entity_type, local_data);
    let base_remote_safe = !is_remote_sync_apply_blocked(entity_type)
        && base_local_safe
        && can_use_operator_sync_payload(entity_type, remote_data);
    let scoped_local =
        can_use_scoped_operator_sync_payload(tenant_id, entity_id, entity_type, local_data);
    let scoped_remote = scoped_local
        && can_use_scoped_operator_sync_payload(tenant_id, entity_id, entity_type, remote_data);

    let avail = ResolutionAvailability {
        local: local_record_exists != Some(false) && base_local_safe && scoped_local,
        remote: base_remote_safe && scoped_remote,
        merged: local_record_exists != Some(false) && base_remote_safe && scoped_remote,
    };
    if !avail.local && !avail.remote && !avail.merged {
        return Ok(avail);
    }

    match read_unsettled_outbox_payloads(conn, tenant_id, entity_type, entity_id) {
        Ok(payloads) => {
            for payload in payloads {
                if !can_use_scoped_operator_sync_payload(
                    tenant_id,
                    entity_id,
                    entity_type,
                    Some(&payload),
                ) {
                    return Ok(ResolutionAvailability {
                        local: false,
                        remote: false,
                        merged: false,
                    });
                }
            }
            Ok(avail)
        }
        Err(SyncOpsError::BadRequestWithCode {
            error_code: "SYNC_REMOTE_APPLY_BLOCKED",
            ..
        }) => Ok(ResolutionAvailability {
            local: false,
            remote: false,
            merged: false,
        }),
        Err(other) => Err(other),
    }
}

fn load_pending_conflicts(
    conn: &Connection,
    tenant_id: &str,
    limit: i64,
) -> Result<Vec<SyncConflictView>, SyncOpsError> {
    struct RawConflict {
        id: String,
        tenant_id: String,
        entity_type: String,
        entity_id: String,
        local_data: Option<Value>,
        remote_data: Option<Value>,
        status: String,
        resolution: Option<String>,
        resolved_at: Option<String>,
        created_at: String,
    }
    let mut stmt = conn.prepare(
        "SELECT id, tenant_id, entity_type, entity_id, local_data, remote_data,
                status, resolution, resolved_at, created_at
         FROM sync_conflicts
         WHERE tenant_id = ?1 AND status = 'pending'
         ORDER BY created_at DESC
         LIMIT ?2",
    )?;
    let raw_items: Vec<RawConflict> = stmt
        .query_map(params![tenant_id, limit], |r| {
            Ok(RawConflict {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                entity_type: r.get(2)?,
                entity_id: r.get(3)?,
                local_data: parse_optional_json(r.get(4)?),
                remote_data: parse_optional_json(r.get(5)?),
                status: r.get(6)?,
                resolution: r.get(7)?,
                resolved_at: r.get(8)?,
                created_at: r.get(9)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let mut out = Vec::with_capacity(raw_items.len());
    for item in raw_items {
        let local_record_exists = match get_sync_entity_config(&item.entity_type) {
            Some(cfg) => Some(find_entity_exists(conn, cfg, tenant_id, &item.entity_id)?),
            None => None,
        };
        let resolution_availability = compute_resolution_availability(
            conn,
            tenant_id,
            &item.entity_type,
            &item.entity_id,
            item.local_data.as_ref(),
            item.remote_data.as_ref(),
            local_record_exists,
        )?;
        out.push(SyncConflictView {
            id: item.id,
            tenant_id: item.tenant_id,
            entity_type: item.entity_type,
            entity_id: item.entity_id,
            local_data: item.local_data,
            remote_data: item.remote_data,
            status: item.status,
            resolution: item.resolution,
            resolved_at: item.resolved_at,
            created_at: item.created_at,
            local_record_exists,
            resolution_availability,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PullQueueRow {
    pub id: String,
    pub tenant_id: String,
    pub entity_type: String,
    pub entity_id: String,
    pub operation: String,
    pub data: Value,
    pub local_version: i64,
    pub attempts: i64,
    pub last_error: Option<Value>,
    pub created_at: String,
}

pub fn pull_sync_snapshot(
    conn: &Connection,
    tenant_id: &str,
    queue_limit: i64,
    conflict_limit: i64,
) -> Result<Value, SyncOpsError> {
    let overview = get_sync_overview(conn, tenant_id)?;

    let mut q_stmt = conn.prepare(
        "SELECT id, tenant_id, entity_type, entity_id, operation, payload,
                payload_version, attempts, last_error, created_at
         FROM sync_outbox
         WHERE tenant_id = ?1 AND status IN ('queued', 'submitting', 'retrying')
         ORDER BY created_at ASC
         LIMIT ?2",
    )?;
    let queue: Vec<PullQueueRow> = q_stmt
        .query_map(params![tenant_id, queue_limit], |r| {
            let payload_raw: String = r.get(5)?;
            Ok(PullQueueRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                entity_type: r.get(2)?,
                entity_id: r.get(3)?,
                operation: r.get(4)?,
                data: serde_json::from_str(&payload_raw).unwrap_or_else(|_| json!({})),
                local_version: r.get(6)?,
                attempts: r.get(7)?,
                last_error: parse_optional_json(r.get(8)?),
                created_at: r.get(9)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut dl_stmt = conn.prepare(
        "SELECT id, tenant_id, entity_type, entity_id, operation, payload,
                payload_version, attempts, last_error, created_at
         FROM sync_outbox
         WHERE tenant_id = ?1 AND status = 'dead_letter'
         ORDER BY updated_at ASC, created_at ASC
         LIMIT ?2",
    )?;
    let dead_letters: Vec<PullQueueRow> = dl_stmt
        .query_map(params![tenant_id, queue_limit], |r| {
            let payload_raw: String = r.get(5)?;
            Ok(PullQueueRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                entity_type: r.get(2)?,
                entity_id: r.get(3)?,
                operation: r.get(4)?,
                data: serde_json::from_str(&payload_raw).unwrap_or_else(|_| json!({})),
                local_version: r.get(6)?,
                attempts: r.get(7)?,
                last_error: parse_optional_json(r.get(8)?),
                created_at: r.get(9)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let conflicts = load_pending_conflicts(conn, tenant_id, conflict_limit)?;

    let mut out = match serde_json::to_value(&overview).unwrap_or_else(|_| json!({})) {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    out.insert("queue".into(), json!(queue));
    out.insert("deadLetters".into(), json!(dead_letters));
    out.insert("conflicts".into(), json!(conflicts));
    Ok(Value::Object(out))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListQueueRow {
    pub id: String,
    pub tenant_id: String,
    pub status: String,
    pub entity_type: String,
    pub entity_id: String,
    pub operation: String,
    pub data: Value,
    pub local_version: i64,
    pub attempts: i64,
    pub last_error: Option<Value>,
    pub created_at: String,
}

pub fn list_sync_queue(
    conn: &Connection,
    tenant_id: &str,
    limit: i64,
) -> Result<Value, SyncOpsError> {
    let mut stmt = conn.prepare(
        "SELECT id, tenant_id, status, entity_type, entity_id, operation, payload,
                payload_version, attempts, last_error, created_at
         FROM sync_outbox
         WHERE tenant_id = ?1 AND status IN ('queued', 'submitting', 'retrying', 'dead_letter')
         ORDER BY (status = 'dead_letter') ASC, created_at ASC
         LIMIT ?2",
    )?;
    let items: Vec<ListQueueRow> = stmt
        .query_map(params![tenant_id, limit], |r| {
            let payload_raw: String = r.get(6)?;
            Ok(ListQueueRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                status: r.get(2)?,
                entity_type: r.get(3)?,
                entity_id: r.get(4)?,
                operation: r.get(5)?,
                data: serde_json::from_str(&payload_raw).unwrap_or_else(|_| json!({})),
                local_version: r.get(7)?,
                attempts: r.get(8)?,
                last_error: parse_optional_json(r.get(9)?),
                created_at: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM sync_outbox
         WHERE tenant_id = ?1 AND status IN ('queued', 'submitting', 'retrying', 'dead_letter')",
        params![tenant_id],
        |r| r.get(0),
    )?;
    Ok(json!({ "items": items, "count": count }))
}

fn assert_operator_sync_payload(
    tenant_id: &str,
    entity_id: &str,
    entity_type: &str,
    data: Option<&Value>,
) -> Result<(), SyncOpsError> {
    if !can_use_scoped_operator_sync_payload(tenant_id, entity_id, entity_type, data) {
        return Err(SyncOpsError::BadRequestWithCode {
            error_code: "SYNC_REMOTE_APPLY_BLOCKED",
            message: "This recovery requires a verified atomic domain codec".to_string(),
            details: Some(json!({ "entityType": entity_type })),
        });
    }
    Ok(())
}

pub fn add_to_sync_queue(
    conn: &mut Connection,
    tenant_id: &str,
    device_id: Option<&str>,
    entity_type: &str,
    entity_id: &str,
    operation: &str,
    data: Option<&Value>,
) -> Result<Value, SyncOpsError> {
    if entity_type == "products" {
        let cfg = get_sync_entity_config("products").expect("products sync config");
        if operation != "update" || !find_entity_exists(conn, cfg, tenant_id, entity_id)? {
            return Err(SyncOpsError::BadRequestWithCode {
                error_code: "SYNC_REMOTE_APPLY_BLOCKED",
                message:
                    "Product recovery can only requeue an existing tenant product metadata update"
                        .to_string(),
                details: None,
            });
        }
    }
    assert_operator_sync_payload(tenant_id, entity_id, entity_type, data)?;
    let fallback = json!({});
    let payload = data.unwrap_or(&fallback);
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DbError::from)?;
    let (id, _) = enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type,
            entity_id,
            operation,
            data: payload,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;
    tx.commit().map_err(DbError::from)?;
    Ok(json!({
        "id": id,
        "entityType": entity_type,
        "entityId": entity_id,
        "operation": operation,
        "createdAt": now_iso_utc(),
    }))
}

pub fn remove_from_sync_queue(
    conn: &mut Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Value, SyncOpsError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DbError::from)?;
    let row: Option<(String, String, String)> = tx
        .query_row(
            "SELECT entity_type, entity_id, payload FROM sync_outbox
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((entity_type, entity_id, payload_raw)) = row else {
        return Err(SyncOpsError::NotFound("Sync outbox item not found"));
    };
    let payload = match serde_json::from_str::<Value>(&payload_raw) {
        Ok(v @ Value::Object(_)) => v,
        _ => {
            return Err(SyncOpsError::BadRequestWithCode {
                error_code: "SYNC_REMOTE_APPLY_BLOCKED",
                message: "Queued evidence cannot be safely reconciled".to_string(),
                details: None,
            });
        }
    };
    assert_operator_sync_payload(tenant_id, &entity_id, &entity_type, Some(&payload))?;
    tx.execute(
        "DELETE FROM sync_outbox WHERE id = ?1 AND tenant_id = ?2",
        params![id, tenant_id],
    )?;
    tx.commit().map_err(DbError::from)?;
    Ok(json!({ "success": true, "id": id }))
}

pub fn list_sync_conflicts(
    conn: &Connection,
    tenant_id: &str,
    limit: i64,
) -> Result<Value, SyncOpsError> {
    let items = load_pending_conflicts(conn, tenant_id, limit)?;
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM sync_conflicts WHERE tenant_id = ?1 AND status = 'pending'",
        params![tenant_id],
        |r| r.get(0),
    )?;
    Ok(json!({ "items": items, "count": count }))
}

#[allow(clippy::too_many_arguments)]
pub fn resolve_sync_conflict(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    anchor_key: Option<&AuditAnchorKey>,
    conflict_id: &str,
    resolution: &str,
    merged_data: Option<&Value>,
) -> Result<Value, SyncOpsError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DbError::from)?;

    struct PendingConflictRow {
        entity_type: String,
        entity_id: String,
        status: String,
        local_raw: Option<String>,
        remote_raw: Option<String>,
    }

    let row: Option<PendingConflictRow> = tx
        .query_row(
            "SELECT entity_type, entity_id, status, local_data, remote_data
             FROM sync_conflicts
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![conflict_id, tenant_id],
            |r| {
                Ok(PendingConflictRow {
                    entity_type: r.get(0)?,
                    entity_id: r.get(1)?,
                    status: r.get(2)?,
                    local_raw: r.get(3)?,
                    remote_raw: r.get(4)?,
                })
            },
        )
        .optional()?;
    let Some(PendingConflictRow {
        entity_type,
        entity_id,
        status,
        local_raw,
        remote_raw,
    }) = row
    else {
        return Err(SyncOpsError::NotFound("Sync conflict not found"));
    };
    if status != "pending" {
        return Err(SyncOpsError::BadRequest(
            "Sync conflict has already been resolved".to_string(),
        ));
    }
    if is_remote_sync_apply_blocked(&entity_type) && resolution != "local_wins" {
        return Err(SyncOpsError::BadRequestWithCode {
            error_code: "SYNC_REMOTE_APPLY_BLOCKED",
            message: "This entity requires a verified atomic remote codec before apply".to_string(),
            details: Some(json!({
                "entityType": entity_type,
                "resolution": resolution,
            })),
        });
    }

    let local_data = parse_optional_json(local_raw);
    let remote_data = parse_optional_json(remote_raw);
    let next_data: Option<Value> = match resolution {
        "merged" => Some(merged_data.cloned().unwrap_or_else(|| json!({}))),
        "local_wins" => Some(local_data.clone().unwrap_or_else(|| json!({}))),
        _ => None,
    };

    if next_data.is_some() {
        let Some(cfg) = get_sync_entity_config(&entity_type) else {
            return Err(SyncOpsError::BadRequest(format!(
                "Unsupported sync entity type: {entity_type}"
            )));
        };
        if !find_entity_exists(&tx, cfg, tenant_id, &entity_id)? {
            return Err(SyncOpsError::BadRequestWithCode {
                error_code: "SYNC_LOCAL_RECORD_MISSING",
                message: "Local record missing; accept remote to discard the stale queued change"
                    .to_string(),
                details: Some(json!({
                    "entityType": entity_type,
                    "entityId": entity_id,
                    "resolution": resolution,
                })),
            });
        }
    }

    assert_operator_sync_payload(tenant_id, &entity_id, &entity_type, local_data.as_ref())?;
    if resolution != "local_wins" {
        assert_operator_sync_payload(tenant_id, &entity_id, &entity_type, remote_data.as_ref())?;
    }
    if let Some(ref nd) = next_data {
        assert_operator_sync_payload(tenant_id, &entity_id, &entity_type, Some(nd))?;
    }
    for queued_payload in read_unsettled_outbox_payloads(&tx, tenant_id, &entity_type, &entity_id)?
    {
        assert_operator_sync_payload(tenant_id, &entity_id, &entity_type, Some(&queued_payload))?;
    }

    let now = now_iso_utc();
    tx.execute(
        "UPDATE sync_conflicts
         SET status = 'resolved', resolution = ?1, resolved_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND status = 'pending'",
        params![resolution, now, conflict_id, tenant_id],
    )?;
    tx.execute(
        "DELETE FROM sync_outbox
         WHERE tenant_id = ?1 AND entity_type = ?2 AND entity_id = ?3
           AND status NOT IN ('synced', 'local_only')",
        params![tenant_id, entity_type, entity_id],
    )?;

    if let Some(ref nd) = next_data {
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: &entity_type,
                entity_id: &entity_id,
                operation: "update",
                data: nd,
                device_id,
                idempotency_key: None,
                operation_id: None,
            },
        )?;
    }

    let before_val = json!({ "conflictId": conflict_id, "status": status });
    let after_val = json!({
        "conflictId": conflict_id,
        "status": "resolved",
        "resolution": resolution,
    });
    let meta_val = json!({ "entityType": entity_type, "entityId": entity_id });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "sync.conflict.resolve",
            resource_type: "tenant",
            resource_id: tenant_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit().map_err(DbError::from)?;

    let overview = get_sync_overview(conn, tenant_id)?;
    let mut out = match serde_json::to_value(&overview).unwrap_or_else(|_| json!({})) {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    out.insert("success".into(), json!(true));
    out.insert("id".into(), json!(conflict_id));
    out.insert("resolution".into(), json!(resolution));
    Ok(Value::Object(out))
}

fn settle_untransportable_rows(
    conn: &mut Connection,
    tenant_id: &str,
) -> Result<(Vec<String>, bool), SyncOpsError> {
    let now = now_iso_utc();
    let mut local_ids: Vec<String> = Vec::new();
    let mut unsupported_rows: Vec<(String, String)> = Vec::new();

    {
        let mut stmt = conn.prepare(
            "SELECT id, entity_type FROM sync_outbox
             WHERE tenant_id = ?1 AND status IN ('queued', 'retrying')",
        )?;
        let rows = stmt
            .query_map(params![tenant_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (id, et) in rows {
            if is_local_only_entity_type(&et) {
                if (local_ids.len() as i64) < SETTLE_BATCH_SIZE {
                    local_ids.push(id);
                }
            } else if get_sync_entity_config(&et).is_none()
                && (unsupported_rows.len() as i64) < SETTLE_BATCH_SIZE
            {
                unsupported_rows.push((id, et));
            }
        }
    }

    let local_changes = local_ids.len() as i64;
    let unsupported_changes = unsupported_rows.len() as i64;
    let mut unsupported_types = Vec::new();

    if local_changes > 0 || unsupported_changes > 0 {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;
        for id in local_ids {
            tx.execute(
                "UPDATE sync_outbox
                 SET status = 'local_only', last_error = NULL, updated_at = ?1
                 WHERE id = ?2 AND tenant_id = ?3 AND status IN ('queued', 'retrying')",
                params![now, id, tenant_id],
            )?;
        }
        for (id, et) in unsupported_rows {
            let err_json = json!({
                "kind": "UNSUPPORTED_ENTITY",
                "message": format!("Unsupported sync entity type: {et}"),
            })
            .to_string();
            let changed = tx.execute(
                "UPDATE sync_outbox
                 SET status = 'dead_letter', attempts = attempts + 1, last_error = ?1, updated_at = ?2
                 WHERE id = ?3 AND tenant_id = ?4 AND status IN ('queued', 'retrying')",
                params![err_json, now, id, tenant_id],
            )?;
            if changed > 0 {
                unsupported_types.push(et);
            }
        }
        tx.commit().map_err(DbError::from)?;
    }

    let has_more = local_changes.max(unsupported_changes) == SETTLE_BATCH_SIZE;
    Ok((unsupported_types, has_more))
}

fn has_pending_conflict_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    entity_type: &str,
    entity_id: &str,
) -> Result<Option<String>, SyncOpsError> {
    let id: Option<String> = tx
        .query_row(
            "SELECT id FROM sync_conflicts
             WHERE tenant_id = ?1 AND entity_type = ?2 AND entity_id = ?3 AND status = 'pending'
             LIMIT 1",
            params![tenant_id, entity_type, entity_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(id)
}

fn ensure_sync_conflict_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    entity_type: &str,
    entity_id: &str,
    local_data: &Value,
) -> Result<String, SyncOpsError> {
    if let Some(existing) = has_pending_conflict_in_tx(tx, tenant_id, entity_type, entity_id)? {
        return Ok(existing);
    }
    let conflict_id = nanoid_21();
    let local_str = serde_json::to_string(local_data).unwrap_or_else(|_| "{}".into());
    tx.execute(
        "INSERT INTO sync_conflicts (
            id, tenant_id, entity_type, entity_id, local_data, remote_data, status, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, '{}', 'pending', ?6)",
        params![
            conflict_id,
            tenant_id,
            entity_type,
            entity_id,
            local_str,
            now_iso_utc(),
        ],
    )?;
    Ok(conflict_id)
}

fn mark_outbox_failure_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    outbox_id: &str,
    message: &str,
    now: &str,
) -> Result<(), SyncOpsError> {
    let err_json = json!({ "kind": "UNKNOWN", "message": message }).to_string();
    tx.execute(
        "UPDATE sync_outbox
         SET status = 'retrying', attempts = attempts + 1, last_error = ?1, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4",
        params![err_json, now, outbox_id, tenant_id],
    )?;
    Ok(())
}

enum ProcessRowOutcome {
    Skipped,
    Held,
    Processed,
    Failure {
        message: String,
        conflict_id: String,
    },
}

fn process_single_row(
    conn: &mut Connection,
    tenant_id: &str,
    id: &str,
    expected_attempts: i64,
) -> Result<ProcessRowOutcome, SyncOpsError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DbError::from)?;

    let row: Option<(String, i64, String, String, String, String)> = tx
        .query_row(
            "SELECT status, attempts, entity_type, entity_id, operation, payload
             FROM sync_outbox
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;

    let Some((status, attempts, entity_type, entity_id, operation, payload_raw)) = row else {
        return Ok(ProcessRowOutcome::Skipped);
    };
    if status != "queued" && status != "retrying" {
        return Ok(ProcessRowOutcome::Skipped);
    }
    if attempts > expected_attempts {
        return Ok(ProcessRowOutcome::Skipped);
    }
    let Some(cfg) = get_sync_entity_config(&entity_type) else {
        return Ok(ProcessRowOutcome::Skipped);
    };
    let now = now_iso_utc();

    if let Some(conflict_id) = has_pending_conflict_in_tx(&tx, tenant_id, &entity_type, &entity_id)?
    {
        let message = format!("Pending conflict blocks {entity_type}:{entity_id}");
        mark_outbox_failure_in_tx(&tx, tenant_id, id, &message, &now)?;
        tx.commit().map_err(DbError::from)?;
        return Ok(ProcessRowOutcome::Failure {
            message,
            conflict_id,
        });
    }

    if operation != "delete" && !find_entity_exists(&tx, cfg, tenant_id, &entity_id)? {
        let message =
            format!("Unable to sync {entity_type}:{entity_id} because the local record is missing");
        let local_data = serde_json::from_str::<Value>(&payload_raw).unwrap_or_else(|_| json!({}));
        let conflict_id =
            ensure_sync_conflict_in_tx(&tx, tenant_id, &entity_type, &entity_id, &local_data)?;
        mark_outbox_failure_in_tx(&tx, tenant_id, id, &message, &now)?;
        tx.commit().map_err(DbError::from)?;
        return Ok(ProcessRowOutcome::Failure {
            message,
            conflict_id,
        });
    }

    if resolve_sync_outbox_status_in_tx(&tx, tenant_id, &entity_type, &entity_id)? == "local_only" {
        tx.execute(
            "UPDATE sync_outbox SET status = 'local_only', last_error = NULL, updated_at = ?1
             WHERE id = ?2 AND tenant_id = ?3",
            params![now, id, tenant_id],
        )?;
        tx.commit().map_err(DbError::from)?;
        return Ok(ProcessRowOutcome::Held);
    }

    if operation != "delete" {
        mark_entity_as_synced(&tx, cfg, tenant_id, &entity_id, &now)?;
    }
    tx.execute(
        "UPDATE sync_outbox SET status = 'synced', last_error = NULL, updated_at = ?1
         WHERE id = ?2 AND tenant_id = ?3",
        params![now, id, tenant_id],
    )?;
    save_last_sync_at(&tx, tenant_id, &now)?;
    tx.commit().map_err(DbError::from)?;
    Ok(ProcessRowOutcome::Processed)
}

pub fn push_sync_outbox(
    conn: &mut Connection,
    tenant_id: &str,
    limit: i64,
) -> Result<Value, SyncOpsError> {
    let mut unsupported_set = HashSet::new();
    let mut unsupported_ordered = Vec::new();
    let (unsupported, _settled_more) = settle_untransportable_rows(conn, tenant_id)?;
    for et in unsupported {
        if unsupported_set.insert(et.clone()) {
            unsupported_ordered.push(et);
        }
    }

    // Select one batch of transportable rows, ordering conflict-blocked rows last.
    let batch: Vec<(String, i64, bool)> = {
        let mut stmt = conn.prepare(
            "SELECT
                o.id,
                o.attempts,
                ((o.entity_type || ':' || o.entity_id) IN (
                    SELECT c.entity_type || ':' || c.entity_id
                    FROM sync_conflicts c
                    WHERE c.tenant_id = ?1 AND c.status = 'pending'
                )) AS blocked,
                o.entity_type
             FROM sync_outbox o
             WHERE o.tenant_id = ?1 AND o.status IN ('queued', 'retrying')
             ORDER BY blocked ASC, o.priority DESC, o.created_at ASC",
        )?;
        let mut picked = Vec::new();
        let rows = stmt.query_map(params![tenant_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)? != 0,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (id, attempts, blocked, et) = row?;
            if !is_local_only_entity_type(&et) && get_sync_entity_config(&et).is_some() {
                picked.push((id, attempts, blocked));
                if picked.len() as i64 >= limit {
                    break;
                }
            }
        }
        picked
    };

    let mut has_more = (batch.len() as i64) == limit;
    let mut processed_ids = Vec::new();
    let mut conflict_ids = Vec::new();
    let mut errors = Vec::new();

    for (id, attempts, blocked) in batch {
        if blocked {
            has_more = false;
        }
        match process_single_row(conn, tenant_id, &id, attempts)? {
            ProcessRowOutcome::Processed => processed_ids.push(id),
            ProcessRowOutcome::Failure {
                message,
                conflict_id,
            } => {
                errors.push(message);
                conflict_ids.push(conflict_id);
            }
            ProcessRowOutcome::Skipped | ProcessRowOutcome::Held => {}
        }
    }

    let dead_lettered: Vec<String> = unsupported_ordered
        .into_iter()
        .map(|et| format!("Unsupported sync entity type: {et}"))
        .collect();
    let overview = get_sync_overview(conn, tenant_id)?;

    let mut out = match serde_json::to_value(&overview).unwrap_or_else(|_| json!({})) {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    out.insert("success".into(), json!(errors.is_empty()));
    out.insert("synced".into(), json!(processed_ids.len()));
    out.insert("processedIds".into(), json!(processed_ids));
    out.insert("conflictIds".into(), json!(conflict_ids));
    out.insert("errors".into(), json!(errors));
    out.insert("deadLettered".into(), json!(dead_lettered));
    out.insert("hasMore".into(), json!(has_more));
    Ok(Value::Object(out))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncOutboxPeekRow {
    pub id: String,
    pub status: String,
    pub entity_type: String,
    pub entity_id: String,
    pub operation: String,
    pub conflict_policy: String,
    pub payload_version: i64,
    pub idempotency_key: Option<String>,
    pub device_id: Option<String>,
    pub depends_on_operation_id: Option<String>,
    pub operation_event_id: Option<String>,
    pub attempts: i64,
    pub next_retry_at: Option<String>,
    pub last_error: Option<Value>,
    pub priority: f64,
    pub created_at: String,
    pub updated_at: String,
}

pub fn peek_sync_outbox(
    conn: &Connection,
    tenant_id: &str,
    limit: i64,
) -> Result<Vec<SyncOutboxPeekRow>, SyncOpsError> {
    let mut stmt = conn.prepare(
        "SELECT
            id, status, entity_type, entity_id, operation, conflict_policy,
            payload_version, idempotency_key, device_id, depends_on_operation_id,
            operation_event_id, attempts, next_retry_at, last_error, priority,
            created_at, updated_at
         FROM sync_outbox
         WHERE tenant_id = ?1
         ORDER BY priority DESC, created_at ASC
         LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, limit], |r| {
            Ok(SyncOutboxPeekRow {
                id: r.get(0)?,
                status: r.get(1)?,
                entity_type: r.get(2)?,
                entity_id: r.get(3)?,
                operation: r.get(4)?,
                conflict_policy: r.get(5)?,
                payload_version: r.get(6)?,
                idempotency_key: r.get(7)?,
                device_id: r.get(8)?,
                depends_on_operation_id: r.get(9)?,
                operation_event_id: r.get(10)?,
                attempts: r.get(11)?,
                next_retry_at: r.get(12)?,
                last_error: parse_optional_json(r.get(13)?),
                priority: r.get(14)?,
                created_at: r.get(15)?,
                updated_at: r.get(16)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn retry_sync_outbox(
    conn: &mut Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Value, SyncOpsError> {
    let existing: Option<(String, i64, String)> = conn
        .query_row(
            "SELECT status, attempts, updated_at FROM sync_outbox
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((status, attempts, updated_at)) = existing else {
        return Err(SyncOpsError::NotFoundWithCode {
            error_code: "SYNC_OUTBOX_NOT_FOUND",
            message: "sync_outbox row not found",
        });
    };
    if status != "retrying" && status != "dead_letter" {
        return Ok(json!({ "ok": true, "id": id }));
    }

    let now = now_iso_utc();
    let changed = conn.execute(
        "UPDATE sync_outbox
         SET status = 'queued',
             attempts = 0,
             next_retry_at = NULL,
             last_error = NULL,
             claim_token = NULL,
             locked_at = NULL,
             updated_at = ?1
         WHERE id = ?2 AND tenant_id = ?3
           AND status = ?4 AND attempts = ?5 AND updated_at = ?6",
        params![now, id, tenant_id, status, attempts, updated_at],
    )?;
    if changed == 0 {
        let current_status: Option<String> = conn
            .query_row(
                "SELECT status FROM sync_outbox WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if current_status.as_deref() == Some("queued") {
            return Ok(json!({ "ok": true, "id": id }));
        }
        return Err(SyncOpsError::ConflictWithCode {
            error_code: "STALE_VERSION",
            message: "Sync outbox row changed during retry; refresh before retrying again",
        });
    }
    Ok(json!({ "ok": true, "id": id }))
}
