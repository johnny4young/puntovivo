//! Document sequentials repository mirroring `packages/server/src/trpc/routers/sequentials.ts`
//! and `packages/server/src/services/sequential-issued.ts`.

use rusqlite::{Connection, OptionalExtension, Transaction, params, types::Value as SqlValue};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

#[derive(Debug)]
pub enum SequentialError {
    NotFound(&'static str),
    Conflict {
        error_code: &'static str,
        message: String,
        details: Value,
    },
    BadRequest {
        error_code: &'static str,
        message: String,
        details: Value,
    },
    Db(DbError),
}

impl From<DbError> for SequentialError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for SequentialError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

#[derive(Debug, Clone, Default)]
pub struct ListSequentialsInput {
    pub site_id: Option<String>,
    pub document_type: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SequentialRow {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub document_type: String,
    pub prefix: String,
    pub current_value: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SequentialListItem {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub document_type: String,
    pub prefix: String,
    pub current_value: i64,
    pub created_at: String,
    pub updated_at: String,
    pub site_name: String,
}

#[derive(Debug, Clone)]
pub struct UpsertSequentialInput {
    pub site_id: String,
    pub document_type: String,
    pub prefix: String,
    pub current_value: Option<i64>,
}

fn map_sequential_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SequentialRow> {
    Ok(SequentialRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        site_id: r.get(2)?,
        document_type: r.get(3)?,
        prefix: r.get(4)?,
        current_value: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

fn sequential_audit_snapshot(row: &SequentialRow) -> Value {
    json!({
        "siteId": row.site_id,
        "documentType": row.document_type,
        "prefix": row.prefix,
        "currentValue": row.current_value,
    })
}

fn site_exists_for_tenant(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<bool, DbError> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![site_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Highest counter value already issued as `<prefix><digits>` for a document type.
/// Numbers are unique per tenant (not per site), so the scan is tenant-wide.
pub fn get_highest_issued_sequential_value(
    conn: &Connection,
    tenant_id: &str,
    document_type: &str,
    prefix: &str,
) -> Result<i64, DbError> {
    let (table, number_col) = match document_type {
        "sale" => ("sales", "sale_number"),
        "purchase" => ("purchases", "purchase_number"),
        "order" => ("orders", "order_number"),
        "quotation" => ("quotations", "quotation_number"),
        _ => return Ok(0),
    };
    let prefix_char_len = prefix.chars().count() as i64;
    let suffix_start = prefix_char_len + 1;
    let sql = format!(
        "SELECT MAX(CAST(substr({number_col}, ?1) AS INTEGER))
         FROM {table}
         WHERE tenant_id = ?2
           AND substr({number_col}, 1, ?3) = ?4
           AND substr({number_col}, ?1) <> ''
           AND substr({number_col}, ?1) NOT GLOB '*[^0-9]*'"
    );
    let highest: Option<i64> = conn
        .query_row(
            &sql,
            params![suffix_start, tenant_id, prefix_char_len, prefix],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(highest.unwrap_or(0))
}

pub fn list_sequentials(
    conn: &Connection,
    tenant_id: &str,
    input: &ListSequentialsInput,
) -> Result<Vec<SequentialListItem>, SequentialError> {
    let mut conds = vec!["sq.tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(ref site_id) = input.site_id
        && !site_id.is_empty()
    {
        if !site_exists_for_tenant(conn, tenant_id, site_id)? {
            return Err(SequentialError::NotFound("Site not found"));
        }
        conds.push("sq.site_id = ?".to_string());
        vals.push(SqlValue::Text(site_id.clone()));
    }
    if let Some(ref doc_type) = input.document_type {
        conds.push("sq.document_type = ?".to_string());
        vals.push(SqlValue::Text(doc_type.clone()));
    }

    let sql = format!(
        "SELECT sq.id, sq.tenant_id, sq.site_id, sq.document_type, sq.prefix,
                sq.current_value, sq.created_at, sq.updated_at, s.name
         FROM sequentials sq
         INNER JOIN sites s ON s.id = sq.site_id
         WHERE {}
         ORDER BY s.name ASC, sq.document_type ASC",
        conds.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(vals), |r| {
            Ok(SequentialListItem {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                document_type: r.get(3)?,
                prefix: r.get(4)?,
                current_value: r.get(5)?,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
                site_name: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

pub fn upsert_sequential_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    input: &UpsertSequentialInput,
) -> Result<SequentialRow, SequentialError> {
    if !site_exists_for_tenant(tx, tenant_id, &input.site_id)? {
        return Err(SequentialError::NotFound("Site not found"));
    }

    let existing: Option<SequentialRow> = tx
        .query_row(
            "SELECT id, tenant_id, site_id, document_type, prefix, current_value, created_at, updated_at
             FROM sequentials
             WHERE tenant_id = ?1 AND site_id = ?2 AND document_type = ?3
             LIMIT 1",
            params![tenant_id, input.site_id, input.document_type],
            map_sequential_row,
        )
        .optional()?;

    let colliding_site_name: Option<String> = tx
        .query_row(
            "SELECT s.name
             FROM sequentials sq
             INNER JOIN sites s ON s.id = sq.site_id
             WHERE sq.tenant_id = ?1
               AND sq.document_type = ?2
               AND sq.prefix = ?3
               AND sq.site_id <> ?4
             LIMIT 1",
            params![tenant_id, input.document_type, input.prefix, input.site_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(site_name) = colliding_site_name {
        return Err(SequentialError::Conflict {
            error_code: "SEQUENTIAL_PREFIX_DUPLICATE",
            message: format!(
                "Another site ({site_name}) already uses this prefix for {} numbering",
                input.document_type
            ),
            details: json!({
                "siteName": site_name,
                "prefix": input.prefix,
                "documentType": input.document_type,
            }),
        });
    }

    let current_value = input
        .current_value
        .or_else(|| existing.as_ref().map(|e| e.current_value))
        .unwrap_or(0);

    let needs_issued_check = match &existing {
        None => true,
        Some(e) => e.prefix != input.prefix || e.current_value != current_value,
    };
    if needs_issued_check {
        let highest_issued = get_highest_issued_sequential_value(
            tx,
            tenant_id,
            &input.document_type,
            &input.prefix,
        )?;
        if current_value < highest_issued {
            return Err(SequentialError::BadRequest {
                error_code: "SEQUENTIAL_BELOW_ISSUED",
                message: format!(
                    "The last used number cannot be lower than {highest_issued}, already issued"
                ),
                details: json!({ "highestIssued": highest_issued }),
            });
        }
    }

    let now = now_iso_utc();
    if let Some(existing) = existing {
        let mut sync_map = Map::new();
        sync_map.insert("id".to_string(), Value::String(existing.id.clone()));
        sync_map.insert("prefix".to_string(), Value::String(input.prefix.clone()));
        if let Some(cv) = input.current_value {
            sync_map.insert("currentValue".to_string(), json!(cv));
            tx.execute(
                "UPDATE sequentials SET prefix = ?1, current_value = ?2, updated_at = ?3
                 WHERE id = ?4 AND tenant_id = ?5",
                params![input.prefix, cv, now, existing.id, tenant_id],
            )?;
        } else {
            tx.execute(
                "UPDATE sequentials SET prefix = ?1, updated_at = ?2
                 WHERE id = ?3 AND tenant_id = ?4",
                params![input.prefix, now, existing.id, tenant_id],
            )?;
        }
        sync_map.insert("updatedAt".to_string(), Value::String(now));

        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "sequentials",
                entity_id: &existing.id,
                operation: "update",
                data: &Value::Object(sync_map),
                device_id,
                idempotency_key: None,
                operation_id: None,
            },
        )?;

        let updated = tx.query_row(
            "SELECT id, tenant_id, site_id, document_type, prefix, current_value, created_at, updated_at
             FROM sequentials WHERE id = ?1 LIMIT 1",
            params![existing.id],
            map_sequential_row,
        )?;

        if existing.prefix != updated.prefix || existing.current_value != updated.current_value {
            let before = sequential_audit_snapshot(&existing);
            let after = sequential_audit_snapshot(&updated);
            write_audit_log_in_tx(
                tx,
                anchor_key,
                &WriteAuditLogArgs {
                    tenant_id,
                    actor_id,
                    action: "sequential.adjust",
                    resource_type: "sequential",
                    resource_id: &existing.id,
                    before: Some(&before),
                    after: Some(&after),
                    metadata: None,
                    operation_id: None,
                    id: None,
                    created_at: None,
                },
            )?;
        }
        return Ok(updated);
    }

    let id = nanoid_21();
    tx.execute(
        "INSERT INTO sequentials (
            id, tenant_id, site_id, document_type, prefix, current_value, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![
            id,
            tenant_id,
            input.site_id,
            input.document_type,
            input.prefix,
            current_value,
            now,
        ],
    )?;

    let sync_data = json!({
        "id": id,
        "siteId": input.site_id,
        "documentType": input.document_type,
        "prefix": input.prefix,
        "currentValue": current_value,
    });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sequentials",
            entity_id: &id,
            operation: "create",
            data: &sync_data,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let created = tx.query_row(
        "SELECT id, tenant_id, site_id, document_type, prefix, current_value, created_at, updated_at
         FROM sequentials WHERE id = ?1 LIMIT 1",
        params![id],
        map_sequential_row,
    )?;

    let after = sequential_audit_snapshot(&created);
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "sequential.create",
            resource_type: "sequential",
            resource_id: &id,
            before: None,
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(created)
}

pub fn delete_sequential_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    id: &str,
) -> Result<(), SequentialError> {
    let existing: Option<SequentialRow> = tx
        .query_row(
            "SELECT id, tenant_id, site_id, document_type, prefix, current_value, created_at, updated_at
             FROM sequentials WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            map_sequential_row,
        )
        .optional()?;
    let Some(existing) = existing else {
        return Err(SequentialError::NotFound(
            "Sequential configuration not found",
        ));
    };

    tx.execute(
        "DELETE FROM sequentials WHERE id = ?1 AND tenant_id = ?2",
        params![id, tenant_id],
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sequentials",
            entity_id: id,
            operation: "delete",
            data: &json!({ "id": id }),
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let before = sequential_audit_snapshot(&existing);
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "sequential.delete",
            resource_type: "sequential",
            resource_id: id,
            before: Some(&before),
            after: None,
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE sites (
                id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, company_id TEXT NOT NULL,
                name TEXT NOT NULL, is_active INTEGER DEFAULT 1
             );
             CREATE TABLE sequentials (
                id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, site_id TEXT NOT NULL,
                document_type TEXT NOT NULL, prefix TEXT NOT NULL DEFAULT '',
                current_value INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE sales (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, sale_number TEXT NOT NULL);
             CREATE TABLE sync_outbox (
                id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, status TEXT NOT NULL,
                entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, operation TEXT NOT NULL,
                conflict_policy TEXT NOT NULL, payload TEXT NOT NULL, payload_version INTEGER NOT NULL,
                idempotency_key TEXT, device_id TEXT, depends_on_operation_id TEXT,
                operation_event_id TEXT, attempts INTEGER NOT NULL, priority REAL NOT NULL,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE audit_logs (
                id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, actor_id TEXT NOT NULL,
                action TEXT NOT NULL, resource_type TEXT NOT NULL, resource_id TEXT NOT NULL,
                before TEXT, after TEXT, metadata TEXT, operation_id TEXT,
                content_hash TEXT, prev_hash TEXT, chain_hash TEXT, redacted_at TEXT,
                created_at TEXT NOT NULL
             );
             CREATE TABLE audit_chain_heads (
                tenant_id TEXT PRIMARY KEY, head_hash TEXT NOT NULL, head_mac TEXT,
                anchor_counter INTEGER NOT NULL DEFAULT 0, version INTEGER NOT NULL DEFAULT 0,
                adopted_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             INSERT INTO sites VALUES ('s1', 't1', 'c1', 'Main', 1);
             INSERT INTO sites VALUES ('s2', 't1', 'c1', 'Branch', 1);
             INSERT INTO sales VALUES ('sale1', 't1', 'POS-000012');",
        )
        .unwrap();
        conn
    }

    #[test]
    fn sequential_upsert_enforces_highest_issued_and_prefix_uniqueness() {
        let mut conn = setup_db();
        let tx = conn.transaction().unwrap();
        let err = upsert_sequential_tx(
            &tx,
            None,
            "t1",
            "u1",
            None,
            &UpsertSequentialInput {
                site_id: "s1".to_string(),
                document_type: "sale".to_string(),
                prefix: "POS-".to_string(),
                current_value: Some(11),
            },
        )
        .unwrap_err();
        assert!(matches!(
            err,
            SequentialError::BadRequest {
                error_code: "SEQUENTIAL_BELOW_ISSUED",
                ..
            }
        ));

        let created = upsert_sequential_tx(
            &tx,
            None,
            "t1",
            "u1",
            None,
            &UpsertSequentialInput {
                site_id: "s1".to_string(),
                document_type: "sale".to_string(),
                prefix: "POS-".to_string(),
                current_value: Some(12),
            },
        )
        .unwrap();
        assert_eq!(created.current_value, 12);

        let dup = upsert_sequential_tx(
            &tx,
            None,
            "t1",
            "u1",
            None,
            &UpsertSequentialInput {
                site_id: "s2".to_string(),
                document_type: "sale".to_string(),
                prefix: "POS-".to_string(),
                current_value: Some(20),
            },
        )
        .unwrap_err();
        assert!(matches!(
            dup,
            SequentialError::Conflict {
                error_code: "SEQUENTIAL_PREFIX_DUPLICATE",
                ..
            }
        ));

        delete_sequential_tx(&tx, None, "t1", "u1", None, &created.id).unwrap();
        tx.commit().unwrap();
    }
}
