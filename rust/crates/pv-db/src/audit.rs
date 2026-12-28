//! Tamper-evident audit-log hash chain and HMAC-SHA256 head anchoring,
//! cryptographically compatible with `packages/server/src/services/audit-logs.ts`
//! and `packages/server/src/services/audit-anchor.ts`.

use hmac::{Hmac, Mac};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::{DbError, nanoid_21, now_iso_utc};

type HmacSha256 = Hmac<Sha256>;

pub const AUDIT_CHAIN_GENESIS: &str = "genesis";

#[derive(Debug, Clone)]
pub struct WriteAuditLogArgs<'a> {
    pub tenant_id: &'a str,
    pub actor_id: &'a str,
    pub action: &'a str,
    pub resource_type: &'a str,
    pub resource_id: &'a str,
    pub before: Option<&'a Value>,
    pub after: Option<&'a Value>,
    pub metadata: Option<&'a Value>,
    pub operation_id: Option<&'a str>,
    pub id: Option<&'a str>,
    pub created_at: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct AuditAnchorKey {
    key: [u8; 32],
}

impl AuditAnchorKey {
    /// Mirrors `deriveAuditAnchorKey(source)` in `services/audit-anchor.ts`.
    pub fn from_source(source: &str) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"puntovivo:audit-anchor:v1");
        hasher.update(source.as_bytes());
        Self {
            key: hasher.finalize().into(),
        }
    }

    pub fn compute_head_mac(&self, tenant_id: &str, head_hash: &str, counter: i64) -> String {
        let payload = format!("audit-head-v2\n{tenant_id}\n{counter}\n{head_hash}");
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC accepts 32-byte key");
        mac.update(payload.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    pub fn verify_head_mac(
        &self,
        tenant_id: &str,
        head_hash: &str,
        counter: i64,
        actual_hex: &str,
    ) -> bool {
        let expected = self.compute_head_mac(tenant_id, head_hash, counter);
        if equals_hex_ct(&expected, actual_hex) {
            return true;
        }
        // Accept v1 stamp only at the migration-0048 counter=0 boundary.
        if counter != 0 {
            return false;
        }
        let legacy_payload = format!("{tenant_id}\n{head_hash}");
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC accepts 32-byte key");
        mac.update(legacy_payload.as_bytes());
        let legacy_hex = hex::encode(mac.finalize().into_bytes());
        equals_hex_ct(&legacy_hex, actual_hex)
    }
}

fn equals_hex_ct(expected: &str, actual: &str) -> bool {
    let Ok(a) = hex::decode(expected) else {
        return false;
    };
    let Ok(b) = hex::decode(actual) else {
        return false;
    };
    a.len() == b.len() && bool::from(a.ct_eq(&b))
}

pub fn sha256_hex(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

/// Normalizes whole-valued floats (e.g. `15000.0`) to JSON integers (`15000`) so
/// Rust `serde_json` matches JavaScript `JSON.stringify` byte-for-byte when
/// Fastify's `verifyAuditChain` re-parses and re-hashes stored JSON snapshots.
pub(crate) fn normalize_js_json(value: &Value) -> Value {
    match value {
        Value::Number(n) => {
            if let Some(f) = n.as_f64()
                && f.is_finite()
                && f.fract() == 0.0
                && f.abs() <= 9_007_199_254_740_991.0
            {
                return Value::Number(serde_json::Number::from(f as i64));
            }
            Value::Number(n.clone())
        }
        Value::Array(arr) => Value::Array(arr.iter().map(normalize_js_json).collect()),
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), normalize_js_json(v));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Exact match of `canonicalAuditPayload` in `services/audit-logs.ts`.
#[allow(clippy::too_many_arguments)]
pub fn canonical_audit_payload(
    id: &str,
    tenant_id: &str,
    actor_id: &str,
    action: &str,
    resource_type: &str,
    resource_id: &str,
    before: Option<&Value>,
    after: Option<&Value>,
    metadata: Option<&Value>,
    operation_id: Option<&str>,
    created_at: &str,
) -> String {
    serde_json::to_string(&json!([
        id,
        tenant_id,
        actor_id,
        action,
        resource_type,
        resource_id,
        before.map(normalize_js_json).unwrap_or(Value::Null),
        after.map(normalize_js_json).unwrap_or(Value::Null),
        metadata.map(normalize_js_json).unwrap_or(Value::Null),
        operation_id,
        created_at,
    ]))
    .expect("canonical audit JSON serializes")
}

#[derive(Debug)]
struct ChainHeadRow {
    head_hash: String,
    head_mac: Option<String>,
    anchor_counter: i64,
    version: i64,
}

/// Writes a single chained audit row and advances `audit_chain_heads` inside
/// the caller's `BEGIN IMMEDIATE` transaction.
pub fn write_audit_log_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    args: &WriteAuditLogArgs<'_>,
) -> Result<String, DbError> {
    let id = args.id.map(ToString::to_string).unwrap_or_else(nanoid_21);
    let created_at = args
        .created_at
        .map(ToString::to_string)
        .unwrap_or_else(now_iso_utc);

    let head: Option<ChainHeadRow> = tx
        .query_row(
            "SELECT head_hash, head_mac, anchor_counter, version
             FROM audit_chain_heads
             WHERE tenant_id = ?1
             LIMIT 1",
            params![args.tenant_id],
            |r| {
                Ok(ChainHeadRow {
                    head_hash: r.get(0)?,
                    head_mac: r.get(1)?,
                    anchor_counter: r.get(2)?,
                    version: r.get(3)?,
                })
            },
        )
        .optional()?;

    if let (Some(h), Some(key)) = (&head, anchor_key) {
        let valid_mac = h.head_mac.as_deref().is_some_and(|m| {
            key.verify_head_mac(args.tenant_id, &h.head_hash, h.anchor_counter, m)
        });
        if !valid_mac {
            return Err(DbError::Sqlite(rusqlite::Error::ToSqlConversionFailure(
                "AUDIT_CHAIN_HEAD_UNTRUSTED".into(),
            )));
        }
    }

    let before_norm = args.before.map(normalize_js_json);
    let after_norm = args.after.map(normalize_js_json);
    let metadata_norm = args.metadata.map(normalize_js_json);

    let prev_hash = head
        .as_ref()
        .map_or(AUDIT_CHAIN_GENESIS, |h| h.head_hash.as_str());
    let canonical = canonical_audit_payload(
        &id,
        args.tenant_id,
        args.actor_id,
        args.action,
        args.resource_type,
        args.resource_id,
        before_norm.as_ref(),
        after_norm.as_ref(),
        metadata_norm.as_ref(),
        args.operation_id,
        &created_at,
    );
    let content_hash = sha256_hex(&canonical);
    let chain_hash = sha256_hex(&format!("{prev_hash}\n{content_hash}"));

    let before_json = before_norm
        .as_ref()
        .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "null".to_string()));
    let after_json = after_norm
        .as_ref()
        .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "null".to_string()));
    let metadata_json = metadata_norm
        .as_ref()
        .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "null".to_string()));

    let sql = if args.id.is_some() {
        "INSERT OR IGNORE INTO audit_logs (
            id, tenant_id, actor_id, action, resource_type, resource_id,
            before, after, metadata, operation_id, content_hash, prev_hash, chain_hash, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"
    } else {
        "INSERT INTO audit_logs (
            id, tenant_id, actor_id, action, resource_type, resource_id,
            before, after, metadata, operation_id, content_hash, prev_hash, chain_hash, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"
    };

    let inserted = tx.execute(
        sql,
        params![
            id,
            args.tenant_id,
            args.actor_id,
            args.action,
            args.resource_type,
            args.resource_id,
            before_json,
            after_json,
            metadata_json,
            args.operation_id,
            content_hash,
            prev_hash,
            chain_hash,
            created_at,
        ],
    )?;

    if inserted == 0 {
        return Ok(id);
    }

    let next_counter = head.as_ref().map_or(1, |h| h.anchor_counter + 1);
    let next_mac =
        anchor_key.map(|k| k.compute_head_mac(args.tenant_id, &chain_hash, next_counter));

    match head {
        Some(h) => {
            let changed = tx.execute(
                "UPDATE audit_chain_heads
                 SET head_hash = ?1,
                     head_mac = ?2,
                     anchor_counter = ?3,
                     version = ?4,
                     updated_at = ?5
                 WHERE tenant_id = ?6 AND version = ?7 AND head_hash = ?8",
                params![
                    chain_hash,
                    next_mac,
                    next_counter,
                    h.version + 1,
                    created_at,
                    args.tenant_id,
                    h.version,
                    h.head_hash,
                ],
            )?;
            if changed != 1 {
                return Err(DbError::Sqlite(rusqlite::Error::ToSqlConversionFailure(
                    "AUDIT_CHAIN_HEAD_CONFLICT_RETRY_REQUIRED".into(),
                )));
            }
        }
        None => {
            tx.execute(
                "INSERT INTO audit_chain_heads (
                    tenant_id, head_hash, head_mac, anchor_counter, version, adopted_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5)",
                params![
                    args.tenant_id,
                    chain_hash,
                    next_mac,
                    next_counter,
                    created_at
                ],
            )?;
        }
    }

    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DatabaseConfig, DbPool};

    #[test]
    fn writes_chained_rows_and_verifies_v2_mac() {
        let pool = DbPool::open(&DatabaseConfig::new(":memory:")).unwrap();
        let key = AuditAnchorKey::from_source("0123456789abcdef".repeat(4).as_str());

        pool.with_immediate_tx(|tx| -> Result<(), DbError> {
            tx.execute_batch(
                "CREATE TABLE audit_logs (
                    id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    actor_id TEXT NOT NULL,
                    action TEXT NOT NULL,
                    resource_type TEXT NOT NULL,
                    resource_id TEXT NOT NULL,
                    before TEXT,
                    after TEXT,
                    metadata TEXT,
                    operation_id TEXT,
                    content_hash TEXT,
                    prev_hash TEXT,
                    chain_hash TEXT,
                    redacted_at TEXT,
                    created_at TEXT NOT NULL
                );
                CREATE TABLE audit_chain_heads (
                    tenant_id TEXT PRIMARY KEY,
                    head_hash TEXT NOT NULL,
                    head_mac TEXT,
                    anchor_counter INTEGER NOT NULL DEFAULT 0,
                    version INTEGER NOT NULL DEFAULT 0,
                    adopted_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );",
            )?;
            let after1 = json!({"status": "open"});
            let id1 = write_audit_log_in_tx(
                tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t1",
                    actor_id: "u1",
                    action: "cash_session.open",
                    resource_type: "cash_session",
                    resource_id: "cs1",
                    before: None,
                    after: Some(&after1),
                    metadata: None,
                    operation_id: None,
                    id: None,
                    created_at: Some("2026-12-28T00:00:00.000Z"),
                },
            )?;
            let id2 = write_audit_log_in_tx(
                tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t1",
                    actor_id: "u1",
                    action: "cash_session.close",
                    resource_type: "cash_session",
                    resource_id: "cs1",
                    before: Some(&after1),
                    after: None,
                    metadata: None,
                    operation_id: None,
                    id: None,
                    created_at: Some("2026-12-28T01:00:00.000Z"),
                },
            )?;
            assert_ne!(id1, id2);
            let (head_hash, head_mac, counter, version): (String, String, i64, i64) = tx.query_row(
                "SELECT head_hash, head_mac, anchor_counter, version FROM audit_chain_heads WHERE tenant_id = 't1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            assert_eq!(counter, 2);
            assert_eq!(version, 2);
            assert!(key.verify_head_mac("t1", &head_hash, counter, &head_mac));
            Ok(())
        })
        .unwrap();
    }
}
