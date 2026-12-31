//! Sync outbox enqueue helper mirroring `packages/server/src/services/sync/enqueue.ts`.

use rusqlite::{OptionalExtension, Transaction, params, types::ValueRef};
use serde_json::{Map, Value, json};

use crate::{DbError, nanoid_21, now_iso_utc};

pub const SYNC_PAYLOAD_VERSION: i64 = 4;

pub fn resolve_conflict_policy(entity_type: &str) -> &'static str {
    match entity_type {
        "customers"
        | "products"
        | "categories"
        | "category_x_provider"
        | "units"
        | "providers"
        | "vat_rates"
        | "identification_types"
        | "client_types"
        | "commercial_activities"
        | "regime_types"
        | "person_types"
        | "cities"
        | "countries"
        | "departments"
        | "companies"
        | "sites"
        | "locations"
        | "location_x_site"
        | "logos"
        | "sequentials"
        | "users"
        | "customer_catalogs"
        | "receipt_templates"
        | "site_peripherals" => "auto_lww",
        _ => "manual",
    }
}

pub fn resolve_default_priority(entity_type: &str) -> f64 {
    if entity_type == "audit_logs" {
        return 10.0;
    }
    if resolve_conflict_policy(entity_type) == "manual" {
        5.0
    } else {
        0.0
    }
}

pub fn is_local_only_entity_type(entity_type: &str) -> bool {
    matches!(
        entity_type,
        "inventory_count_sessions"
            | "inventory_count_lines"
            | "inventory_count_identities"
            | "delivery_orders"
            | "restaurant_reservations"
            | "external_orders"
            | "employment_contracts"
            | "employee_time_off"
            | "employee_availability"
            | "employee_schedule_plans"
            | "employee_shift_swaps"
            | "employee_shift_reconciliations"
            | "scheduled_shifts"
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
    )
}

fn table_exists_in_tx(tx: &Transaction<'_>, table_name: &str) -> Result<bool, DbError> {
    let found: Option<String> = tx
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
            params![table_name],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Mirrors `resolveSyncOutboxStatus` in `services/sync/enqueue.ts`:
/// local-only entity types and regulated pharmacy aggregate roots (`products`
/// and `inventory_lots` tied to `pharmacy_product_profiles`) stay `local_only`.
pub fn resolve_sync_outbox_status_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    entity_type: &str,
    entity_id: &str,
) -> Result<&'static str, DbError> {
    if is_local_only_entity_type(entity_type) {
        return Ok("local_only");
    }
    if entity_type != "products" && entity_type != "inventory_lots" {
        return Ok("queued");
    }

    let product_id: Option<String> = if entity_type == "inventory_lots" {
        if !table_exists_in_tx(tx, "inventory_lots")? {
            return Ok("local_only");
        }
        tx.query_row(
            "SELECT product_id FROM inventory_lots WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, entity_id],
            |r| r.get(0),
        )
        .optional()?
    } else {
        Some(entity_id.to_string())
    };
    let Some(product_id) = product_id else {
        // Fail closed when a lot's governing product cannot be resolved.
        return Ok("local_only");
    };

    if !table_exists_in_tx(tx, "pharmacy_product_profiles")? {
        return Ok("queued");
    }
    let regulated: Option<String> = tx
        .query_row(
            "SELECT product_id FROM pharmacy_product_profiles
             WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
            params![tenant_id, product_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(if regulated.is_some() {
        "local_only"
    } else {
        "queued"
    })
}

/// The stored row as a sync payload: every column of `table` under its camelCase name.
pub(crate) fn row_payload_in_tx(
    tx: &Transaction<'_>,
    table: &'static str,
    tenant_id: &str,
    id: &str,
) -> Result<Value, DbError> {
    let mut stmt = tx.prepare(&format!(
        "SELECT * FROM {table} WHERE id = ?1 AND tenant_id = ?2"
    ))?;
    let columns: Vec<String> = stmt.column_names().into_iter().map(camel_case).collect();
    Ok(stmt.query_row(params![id, tenant_id], |r| {
        let mut row = Map::with_capacity(columns.len());
        for (idx, column) in columns.iter().enumerate() {
            let value = match r.get_ref(idx)? {
                ValueRef::Integer(n) => json!(n),
                ValueRef::Real(n) => json!(n),
                ValueRef::Text(_) => json!(r.get::<_, String>(idx)?),
                ValueRef::Null | ValueRef::Blob(_) => Value::Null,
            };
            row.insert(column.clone(), value);
        }
        Ok(Value::Object(row))
    })?)
}

fn camel_case(column: &str) -> String {
    let mut out = String::with_capacity(column.len());
    let mut upper = false;
    for ch in column.chars() {
        if ch == '_' {
            upper = true;
        } else if std::mem::take(&mut upper) {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push(ch);
        }
    }
    out
}

pub struct EnqueueSyncArgs<'a> {
    pub tenant_id: &'a str,
    pub entity_type: &'a str,
    pub entity_id: &'a str,
    pub operation: &'a str,
    pub data: &'a Value,
    pub device_id: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
    pub operation_id: Option<&'a str>,
}

/// Inserts a `sync_outbox` row inside the caller's transaction, collapsing
/// idempotent retries cleanly when `(tenant, entity_type, entity_id, operation, idempotency_key)` collides.
pub fn enqueue_sync_in_tx(
    tx: &Transaction<'_>,
    args: &EnqueueSyncArgs<'_>,
) -> Result<(String, bool), DbError> {
    enqueue_sync_with_priority_in_tx(tx, args, None)
}

/// Same as `enqueue_sync_in_tx` with an optional explicit outbox priority override.
pub fn enqueue_sync_with_priority_in_tx(
    tx: &Transaction<'_>,
    args: &EnqueueSyncArgs<'_>,
    priority_override: Option<f64>,
) -> Result<(String, bool), DbError> {
    let operation_event_id: Option<String> = if let Some(op_id) = args.operation_id {
        tx.query_row(
            "SELECT id FROM operation_events WHERE tenant_id = ?1 AND operation_id = ?2 LIMIT 1",
            params![args.tenant_id, op_id],
            |r| r.get(0),
        )
        .optional()?
    } else {
        None
    };

    let id = nanoid_21();
    let now_iso = now_iso_utc();
    let payload_str = serde_json::to_string(args.data).unwrap_or_else(|_| "{}".to_string());
    let conflict_policy = resolve_conflict_policy(args.entity_type);
    let outbox_status =
        resolve_sync_outbox_status_in_tx(tx, args.tenant_id, args.entity_type, args.entity_id)?;
    let priority = priority_override.unwrap_or_else(|| resolve_default_priority(args.entity_type));

    let res = tx.execute(
        "INSERT INTO sync_outbox (
            id, tenant_id, status, entity_type, entity_id, operation,
            conflict_policy, payload, payload_version, idempotency_key,
            device_id, depends_on_operation_id, operation_event_id,
            attempts, priority, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, NULL, ?12, 0, ?13, ?14, ?14)",
        params![
            id,
            args.tenant_id,
            outbox_status,
            args.entity_type,
            args.entity_id,
            args.operation,
            conflict_policy,
            payload_str,
            SYNC_PAYLOAD_VERSION,
            args.idempotency_key,
            args.device_id,
            operation_event_id,
            priority,
            now_iso,
        ],
    );

    match res {
        Ok(_) => Ok((id, false)),
        Err(rusqlite::Error::SqliteFailure(code, _))
            if code.extended_code == 2067 && args.idempotency_key.is_some() =>
        {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT id FROM sync_outbox
                     WHERE tenant_id = ?1 AND entity_type = ?2 AND entity_id = ?3
                       AND operation = ?4 AND idempotency_key = ?5
                     LIMIT 1",
                    params![
                        args.tenant_id,
                        args.entity_type,
                        args.entity_id,
                        args.operation,
                        args.idempotency_key
                    ],
                    |r| r.get(0),
                )
                .optional()?;
            match existing {
                Some(existing_id) => Ok((existing_id, true)),
                None => Err(DbError::Sqlite(rusqlite::Error::SqliteFailure(code, None))),
            }
        }
        Err(err) => Err(DbError::Sqlite(err)),
    }
}

/// The outbox payload of a create: the validated input with its defaults, without the keys
/// the schema does not know and without the optional ones the caller left out.
pub fn validated_payload<T: serde::Serialize>(
    input: &T,
    raw: &Value,
) -> Result<serde_json::Map<String, Value>, DbError> {
    let Value::Object(mut payload) = serde_json::to_value(input)
        .map_err(|e| DbError::Sqlite(rusqlite::Error::ToSqlConversionFailure(Box::new(e))))?
    else {
        return Ok(serde_json::Map::new());
    };
    payload.retain(|key, value| !value.is_null() || raw.get(key).is_some());
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{Connection, TransactionBehavior};
    use serde_json::json;

    #[test]
    fn sync_outbox_enforces_local_only_policies_priorities_and_fk_errors() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE tenants (id TEXT PRIMARY KEY);
             INSERT INTO tenants (id) VALUES ('t1');
             CREATE TABLE pharmacy_product_profiles (
                product_id TEXT PRIMARY KEY,
                tenant_id TEXT NOT NULL
             );
             INSERT INTO pharmacy_product_profiles (product_id, tenant_id) VALUES ('p-reg', 't1');
             CREATE TABLE sync_outbox (
                id TEXT PRIMARY KEY,
                tenant_id TEXT NOT NULL REFERENCES tenants(id),
                status TEXT NOT NULL,
                entity_type TEXT NOT NULL,
                entity_id TEXT NOT NULL,
                operation TEXT NOT NULL,
                conflict_policy TEXT NOT NULL,
                payload TEXT NOT NULL,
                payload_version INTEGER NOT NULL,
                idempotency_key TEXT,
                device_id TEXT,
                depends_on_operation_id TEXT,
                operation_event_id TEXT,
                attempts INTEGER NOT NULL,
                priority REAL NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
             );
             CREATE UNIQUE INDEX ux_sync_outbox_idem
             ON sync_outbox(tenant_id, entity_type, entity_id, operation, idempotency_key)
             WHERE idempotency_key IS NOT NULL;",
        )
        .unwrap();

        assert_eq!(resolve_conflict_policy("sites"), "auto_lww");
        assert_eq!(resolve_conflict_policy("users"), "auto_lww");
        assert_eq!(resolve_default_priority("sites"), 0.0);
        assert_eq!(resolve_default_priority("purchases"), 5.0);
        assert_eq!(resolve_default_priority("audit_logs"), 10.0);

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();

        let (reg_id, dup) = enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: "t1",
                entity_type: "products",
                entity_id: "p-reg",
                operation: "update",
                data: &json!({"id": "p-reg"}),
                device_id: None,
                idempotency_key: Some("idem-1"),
                operation_id: None,
            },
        )
        .unwrap();
        assert!(!dup);
        let status: String = tx
            .query_row(
                "SELECT status FROM sync_outbox WHERE id = ?1",
                params![reg_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "local_only");

        // Duplicate idempotency key deduplicates cleanly.
        let (dup_id, is_dup) = enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: "t1",
                entity_type: "products",
                entity_id: "p-reg",
                operation: "update",
                data: &json!({"id": "p-reg"}),
                device_id: None,
                idempotency_key: Some("idem-1"),
                operation_id: None,
            },
        )
        .unwrap();
        assert!(is_dup);
        assert_eq!(dup_id, reg_id);

        // Foreign key violation must NEVER be swallowed as idempotent dedup.
        let fk_err = enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: "missing-tenant",
                entity_type: "sites",
                entity_id: "s1",
                operation: "update",
                data: &json!({"id": "s1"}),
                device_id: None,
                idempotency_key: Some("idem-fk"),
                operation_id: None,
            },
        );
        assert!(fk_err.is_err());
        tx.commit().unwrap();
    }
}
