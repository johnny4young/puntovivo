//! Sync outbox enqueue helper mirroring `packages/server/src/services/sync/enqueue.ts`.

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::Value;

use crate::{DbError, nanoid_21, now_iso_utc};

pub const SYNC_PAYLOAD_VERSION: i64 = 4;

pub fn resolve_conflict_policy(entity_type: &str) -> &'static str {
    match entity_type {
        "categories" | "units" | "locations" | "providers" | "vat_rates" | "customers"
        | "products" | "receipt_templates" => "auto_lww",
        _ => "manual",
    }
}

pub fn resolve_default_priority(entity_type: &str) -> f64 {
    match entity_type {
        "audit_logs" => 10.0,
        "sales"
        | "sale_returns"
        | "cash_sessions"
        | "cash_movements"
        | "inventory_movements"
        | "fiscal_documents" => 5.0,
        _ => 0.0,
    }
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
    let priority = priority_override.unwrap_or_else(|| resolve_default_priority(args.entity_type));

    let res = tx.execute(
        "INSERT INTO sync_outbox (
            id, tenant_id, status, entity_type, entity_id, operation,
            conflict_policy, payload, payload_version, idempotency_key,
            device_id, depends_on_operation_id, operation_event_id,
            attempts, priority, created_at, updated_at
         ) VALUES (?1, ?2, 'queued', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11, 0, ?12, ?13, ?13)",
        params![
            id,
            args.tenant_id,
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
            if code.code == rusqlite::ErrorCode::ConstraintViolation
                && args.idempotency_key.is_some() =>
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
            Ok((existing.unwrap_or(id), true))
        }
        Err(err) => Err(DbError::Sqlite(err)),
    }
}
