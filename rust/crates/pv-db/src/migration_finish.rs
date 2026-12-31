//! What the barcode migration records but SQL cannot do. Mirrors
//! `packages/server/src/services/pending-migration-work.ts`.

use std::collections::{BTreeMap, HashSet};

use rusqlite::{Transaction, params, types::Type};
use serde_json::{Map, Value, json};

use crate::audit::{
    AuditAnchorKey, WriteAuditLogArgs, advance_chain, canonical_audit_payload, open_chain,
    sha256_hex, write_audit_log_in_tx,
};
use crate::products_write::enqueue_stored_product_update;
use crate::{DbError, nanoid_21, now_iso_utc};

const MIGRATION: &str = "0125_unique_product_barcodes";
const FINISHED_KEY: &str = "migration:0125_unique_product_barcodes:finished_at";
const FINISH_ID_PREFIX: &str = "0125_unique_product_barcodes:finished:";

/// Links the migration's audit rows and queues its products, all or nothing and only once.
pub fn finish_pending_work(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<(), DbError> {
    let has_pending: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_audit_chain_rows)
             OR EXISTS (SELECT 1 FROM pending_product_sync)",
        [],
        |r| r.get(0),
    )?;
    let is_finished: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM app_settings WHERE key = ?1)",
        [FINISHED_KEY],
        |r| r.get(0),
    )?;
    let has_chained_rows: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM audit_logs
         WHERE chain_hash IS NOT NULL AND substr(id, 1, ?1) = ?2 || ':')",
        params![MIGRATION.len() as i64 + 1, MIGRATION],
        |r| r.get(0),
    )?;
    if !is_finished {
        tx.execute(
            "INSERT INTO app_settings (key, value) VALUES (?1, ?2)",
            // The column holds JSON.
            [FINISHED_KEY, &json!(now_iso_utc()).to_string()],
        )?;
    }
    // The migration runs once, so pending work after its finish was not written by it.
    if is_finished || has_chained_rows {
        return write_finish_proofs(tx, anchor_key, is_finished);
    }
    if has_pending {
        // Before the finish no proof can exist yet, so a business with one was tampered with.
        let planted = tx
            .prepare("SELECT DISTINCT tenant_id FROM audit_logs WHERE substr(id, 1, ?1) = ?2")?
            .query_map(
                params![FINISH_ID_PREFIX.len() as i64, FINISH_ID_PREFIX],
                |r| r.get(0),
            )?
            .collect::<Result<HashSet<String>, _>>()?;
        chain_migration_rows(tx, anchor_key, &planted)?;
        let changed = tx
            .prepare(
                "SELECT product.id, product.tenant_id FROM products AS product
                 INNER JOIN pending_product_sync AS pending
                    ON pending.product_id = product.id AND pending.tenant_id = product.tenant_id",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<(String, String)>, _>>()?;
        for (product_id, tenant_id) in changed {
            enqueue_stored_product_update(tx, &tenant_id, &product_id)?;
        }
        tx.execute("DELETE FROM pending_audit_chain_rows", [])?;
        tx.execute("DELETE FROM pending_product_sync", [])?;
    }
    write_finish_proofs(tx, anchor_key, false)
}

/// Links only untouched rows with the migration's exact shape that equal their pending copy.
fn chain_migration_rows(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    excluded_tenants: &HashSet<String>,
) -> Result<(), DbError> {
    struct Row {
        id: String,
        actor_id: String,
        resource_id: String,
        before: Value,
        after: Value,
        metadata: Value,
        created_at: String,
    }
    let mut by_tenant: BTreeMap<String, Vec<Row>> = BTreeMap::new();
    let mut stmt = tx.prepare(
        "SELECT id, tenant_id, actor_id, resource_id, before, after, metadata, created_at
         FROM audit_logs
         WHERE chain_hash IS NULL AND content_hash IS NULL AND prev_hash IS NULL
           AND operation_id IS NULL AND redacted_at IS NULL
           AND action = 'product.update' AND resource_type = 'product'
           AND substr(id, 1, length(?1) + 1) = ?1 || ':'
           AND json_extract(metadata, '$.source') = 'migration'
           AND json_extract(metadata, '$.migration') = ?1
           AND json_extract(metadata, '$.reason') = 'duplicate_active_barcode'
           AND id IN (?1 || ':product:' || resource_id,
                      ?1 || ':packaging:' || json_extract(metadata, '$.packagingId'))
           AND after = '{\"barcode\":null}'
           AND json_valid(before) AND json_type(before, '$.barcode') = 'text'
           AND (SELECT count(*) FROM json_each(before)) = 1
           AND (id, tenant_id, actor_id, action, resource_type, resource_id,
                before, after, metadata, created_at) IN (
             SELECT id, tenant_id, actor_id, action, resource_type, resource_id,
                    before, after, metadata, created_at
             FROM pending_audit_chain_rows)
         ORDER BY id",
    )?;
    let snapshot = |r: &rusqlite::Row<'_>, index: usize| {
        serde_json::from_str::<Value>(&r.get::<_, String>(index)?)
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(e)))
    };
    let rows = stmt.query_map([MIGRATION], |r| {
        let row = Row {
            id: r.get(0)?,
            actor_id: r.get(2)?,
            resource_id: r.get(3)?,
            before: snapshot(r, 4)?,
            after: snapshot(r, 5)?,
            metadata: snapshot(r, 6)?,
            created_at: r.get(7)?,
        };
        Ok((r.get::<_, String>(1)?, row))
    })?;
    for row in rows {
        let (tenant_id, row) = row?;
        if !excluded_tenants.contains(&tenant_id) {
            by_tenant.entry(tenant_id).or_default().push(row);
        }
    }
    for (tenant_id, rows) in by_tenant {
        let head = open_chain(tx, anchor_key, &tenant_id)?;
        let mut head_hash = head.point().head_hash;
        for row in &rows {
            let content_hash = sha256_hex(&canonical_audit_payload(
                &row.id,
                &tenant_id,
                &row.actor_id,
                "product.update",
                "product",
                &row.resource_id,
                Some(&row.before),
                Some(&row.after),
                Some(&row.metadata),
                None,
                &row.created_at,
            ));
            let chain_hash = sha256_hex(&format!("{head_hash}\n{content_hash}"));
            tx.execute(
                "UPDATE audit_logs SET content_hash = ?1, prev_hash = ?2, chain_hash = ?3
                 WHERE id = ?4",
                [&content_hash, &head_hash, &chain_hash, &row.id],
            )?;
            head_hash = chain_hash;
        }
        let updated_at = rows.last().map_or("", |row| &row.created_at);
        advance_chain(tx, anchor_key, &tenant_id, head, &head_hash, updated_at)?;
    }
    Ok(())
}

/// Without its chained entry, a business could have the pending work reopened by deleting
/// the settings record.
fn write_finish_proofs(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    only_missing: bool,
) -> Result<(), DbError> {
    let tenants = tx
        .prepare(
            "SELECT tenant.id, (
               SELECT id FROM users WHERE tenant_id = tenant.id
               ORDER BY (role = 'admin') DESC, is_active DESC, created_at ASC, id ASC
               LIMIT 1
             ) AS actor_id
             FROM tenants AS tenant
             WHERE actor_id IS NOT NULL AND (NOT ?1 OR NOT EXISTS (
               SELECT 1 FROM audit_logs
               WHERE tenant_id = tenant.id AND action = 'data_migration.finished'
                 AND chain_hash IS NOT NULL AND substr(id, 1, ?2) = ?3
             ))
             ORDER BY tenant.id",
        )?
        .query_map(
            params![
                only_missing,
                FINISH_ID_PREFIX.len() as i64,
                FINISH_ID_PREFIX
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<Result<Vec<(String, String)>, _>>()?;
    for (tenant_id, actor_id) in tenants {
        record_finish_proof(tx, anchor_key, &tenant_id, &actor_id)?;
    }
    Ok(())
}

/// Writes the chained finish entry of one business. Setup and every start call it.
pub(crate) fn record_finish_proof(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
) -> Result<(), DbError> {
    let mut stmt = tx.prepare(
        "SELECT id FROM audit_logs
         WHERE tenant_id = ?1 AND substr(id, 1, ?2) = ?3
         ORDER BY id ASC",
    )?;
    let tampered: Vec<String> = stmt
        .query_map(
            params![tenant_id, FINISH_ID_PREFIX.len() as i64, FINISH_ID_PREFIX],
            |r| r.get(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let mut meta = Map::new();
    meta.insert("source".to_string(), json!("migration"));
    meta.insert("migration".to_string(), json!(MIGRATION));
    if !tampered.is_empty() {
        meta.insert("tamperedIds".to_string(), json!(tampered));
    }
    let meta_val = Value::Object(meta);
    let proof_id = format!("{FINISH_ID_PREFIX}{tenant_id}:{}", nanoid_21());
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "data_migration.finished",
            resource_type: "tenant",
            resource_id: tenant_id,
            before: None,
            after: None,
            metadata: Some(&meta_val),
            operation_id: None,
            id: Some(&proof_id),
            created_at: None,
        },
    )?;
    Ok(())
}
