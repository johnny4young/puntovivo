//! Idempotency key persistence, canonical request hashing, and
//! operation-journal (`operation_events`, `operation_effects`, `operation_errors`)
//! mirroring `packages/server/src/services/idempotency/*` and `operation-journal/journal.ts`.

use std::collections::BTreeMap;

use chrono::DateTime;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{DbError, epoch_ms_to_iso_utc, nanoid_21, now_epoch_ms, now_iso_utc};

pub const IDEMPOTENCY_DEFAULT_TTL_MS: i64 = 24 * 60 * 60 * 1_000;
pub const IDEMPOTENCY_PROCESSING_LEASE_MS: i64 = 60 * 1_000;

/// Exact match of `canonicalize()` in `services/idempotency/keyHasher.ts`:
/// recursively sorts object keys and omits whitespace while preserving array order.
pub fn canonicalize_json(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => serde_json::to_string(s).expect("string json"),
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(canonicalize_json).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            let parts: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).expect("key json"),
                        canonicalize_json(v)
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

pub fn hash_canonical_input(input: &Value) -> String {
    let canonical = canonicalize_json(input);
    hex::encode(Sha256::digest(canonical.as_bytes()))
}

#[derive(Debug, Clone)]
pub struct CommandActorIdentity<'a> {
    pub user_id: &'a str,
    pub role: &'a str,
    pub session_version: Option<i64>,
    pub device_identity_version: i64,
}

/// Exact match of `hashCommandRequest` (version 2) in `keyHasher.ts`.
pub fn hash_command_request(
    input: &Value,
    site_id: Option<&str>,
    actor: &CommandActorIdentity<'_>,
) -> String {
    let payload = json!({
        "version": 2,
        "actor": {
            "userId": actor.user_id,
            "role": actor.role,
            "sessionVersion": actor.session_version,
            "deviceIdentityVersion": actor.device_identity_version,
        },
        "input": input,
        "siteId": site_id,
    });
    hash_canonical_input(&payload)
}

#[derive(Debug, Clone)]
pub struct IdempotencyLookup<'a> {
    pub tenant_id: &'a str,
    pub device_id: &'a str,
    pub idempotency_key: &'a str,
    pub operation_kind: &'a str,
}

#[derive(Debug, Clone)]
pub enum IdempotencyReservation {
    Reserved {
        reservation_id: String,
        request_hash: String,
        expires_at: String,
    },
    Cached {
        request_hash: String,
        result_ref: Value,
    },
    Processing {
        reservation_id: String,
        locked_at: String,
    },
    Conflict {
        stored_hash: String,
        provided_hash: String,
        status: String,
    },
}

struct StoredKeyRow {
    id: String,
    request_hash: String,
    status: String,
    result_ref: Option<String>,
    locked_at: String,
    expires_at: String,
}

fn find_key_row(
    conn: &Connection,
    lookup: &IdempotencyLookup<'_>,
) -> Result<Option<StoredKeyRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, request_hash, status, result_ref, locked_at, expires_at
             FROM idempotency_keys
             WHERE tenant_id = ?1 AND device_id = ?2
               AND idempotency_key = ?3 AND operation_kind = ?4
             LIMIT 1",
            params![
                lookup.tenant_id,
                lookup.device_id,
                lookup.idempotency_key,
                lookup.operation_kind
            ],
            |r| {
                Ok(StoredKeyRow {
                    id: r.get(0)?,
                    request_hash: r.get(1)?,
                    status: r.get(2)?,
                    result_ref: r.get(3)?,
                    locked_at: r.get(4)?,
                    expires_at: r.get(5)?,
                })
            },
        )
        .optional()?)
}

fn is_processing_lease_expired(locked_at: &str, now_ms: i64) -> bool {
    let Ok(dt) = DateTime::parse_from_rfc3339(locked_at) else {
        return false;
    };
    now_ms - dt.timestamp_millis() >= IDEMPOTENCY_PROCESSING_LEASE_MS
}

/// Atomically reserves `(tenant_id, device_id, idempotency_key, operation_kind)`
/// inside a `BEGIN IMMEDIATE` transaction.
pub fn reserve_idempotency_key(
    conn: &mut Connection,
    lookup: &IdempotencyLookup<'_>,
    request_hash: &str,
    now_ms: i64,
) -> Result<IdempotencyReservation, DbError> {
    let now_iso = epoch_ms_to_iso_utc(now_ms);
    let expires_at = epoch_ms_to_iso_utc(now_ms + IDEMPOTENCY_DEFAULT_TTL_MS);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(existing) = find_key_row(&tx, lookup)? {
        let expired = existing.expires_at.as_str() <= now_iso.as_str();
        if !expired {
            if existing.request_hash != request_hash {
                tx.commit()?;
                return Ok(IdempotencyReservation::Conflict {
                    stored_hash: existing.request_hash,
                    provided_hash: request_hash.to_string(),
                    status: existing.status,
                });
            }
            if existing.status == "completed" {
                let cached = existing
                    .result_ref
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .unwrap_or(Value::Null);
                tx.commit()?;
                return Ok(IdempotencyReservation::Cached {
                    request_hash: existing.request_hash,
                    result_ref: cached,
                });
            }
            if existing.status == "processing"
                && !is_processing_lease_expired(&existing.locked_at, now_ms)
            {
                tx.commit()?;
                return Ok(IdempotencyReservation::Processing {
                    reservation_id: existing.id,
                    locked_at: existing.locked_at,
                });
            }
        }
        // Expired, failed, or stale-lease processing row: replace atomically.
        tx.execute(
            "DELETE FROM idempotency_keys WHERE id = ?1",
            params![existing.id],
        )?;
    }

    let reservation_id = nanoid_21();
    tx.execute(
        "INSERT INTO idempotency_keys (
            id, tenant_id, device_id, idempotency_key, operation_kind,
            request_hash, status, result_ref, locked_at, completed_at, created_at, expires_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'processing', NULL, ?7, NULL, ?7, ?8)",
        params![
            reservation_id,
            lookup.tenant_id,
            lookup.device_id,
            lookup.idempotency_key,
            lookup.operation_kind,
            request_hash,
            now_iso,
            expires_at,
        ],
    )?;
    tx.commit()?;

    Ok(IdempotencyReservation::Reserved {
        reservation_id,
        request_hash: request_hash.to_string(),
        expires_at,
    })
}

pub fn complete_idempotency_key(
    conn: &Connection,
    lookup: &IdempotencyLookup<'_>,
    reservation_id: &str,
    request_hash: &str,
    result_ref: &Value,
) -> Result<(), DbError> {
    let now_ms = now_epoch_ms();
    let now_iso = epoch_ms_to_iso_utc(now_ms);
    let expires_at = epoch_ms_to_iso_utc(now_ms + IDEMPOTENCY_DEFAULT_TTL_MS);
    let serialized = serde_json::to_string(result_ref).unwrap_or_else(|_| "null".to_string());
    conn.execute(
        "UPDATE idempotency_keys
         SET status = 'completed',
             result_ref = ?1,
             completed_at = ?2,
             expires_at = ?3
         WHERE id = ?4
           AND tenant_id = ?5
           AND device_id = ?6
           AND idempotency_key = ?7
           AND operation_kind = ?8
           AND request_hash = ?9",
        params![
            serialized,
            now_iso,
            expires_at,
            reservation_id,
            lookup.tenant_id,
            lookup.device_id,
            lookup.idempotency_key,
            lookup.operation_kind,
            request_hash,
        ],
    )?;
    Ok(())
}

pub fn fail_idempotency_key(
    conn: &Connection,
    lookup: &IdempotencyLookup<'_>,
    reservation_id: &str,
    request_hash: &str,
) -> Result<(), DbError> {
    conn.execute(
        "UPDATE idempotency_keys
         SET status = 'failed',
             completed_at = ?1
         WHERE id = ?2
           AND tenant_id = ?3
           AND device_id = ?4
           AND idempotency_key = ?5
           AND operation_kind = ?6
           AND request_hash = ?7
           AND status = 'processing'",
        params![
            now_iso_utc(),
            reservation_id,
            lookup.tenant_id,
            lookup.device_id,
            lookup.idempotency_key,
            lookup.operation_kind,
            request_hash,
        ],
    )?;
    Ok(())
}

/// Validates active device registration for a critical command and claims
/// `active_user_id` if unset, returning `identity_version`.
pub fn validate_and_claim_device(
    conn: &Connection,
    tenant_id: &str,
    device_id: &str,
    user_id: &str,
) -> Result<Option<i64>, DbError> {
    let row: Option<(Option<String>, i64)> = conn
        .query_row(
            "SELECT active_user_id, identity_version
             FROM devices
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1
             LIMIT 1",
            params![device_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((active_user_id, identity_version)) = row else {
        return Ok(None);
    };
    let now_iso = now_iso_utc();
    if active_user_id.is_none() {
        let _ = conn.execute(
            "UPDATE devices
             SET active_user_id = ?1, last_seen_at = ?2, updated_at = ?2
             WHERE id = ?3 AND tenant_id = ?4 AND active_user_id IS NULL",
            params![user_id, now_iso, device_id, tenant_id],
        );
    } else {
        let _ = conn.execute(
            "UPDATE devices SET last_seen_at = ?1 WHERE id = ?2 AND tenant_id = ?3",
            params![now_iso, device_id, tenant_id],
        );
    }
    Ok(Some(identity_version))
}

pub fn record_operation_start(
    conn: &Connection,
    tenant_id: &str,
    operation_id: &str,
    operation_kind: &str,
    device_id: &str,
    user_id: &str,
    request_hash: &str,
) -> Result<String, DbError> {
    let existing: Option<(String, String, String, String, String, String)> = conn
        .query_row(
            "SELECT id, status, operation_kind, device_id, user_id, request_hash
             FROM operation_events
             WHERE tenant_id = ?1 AND operation_id = ?2
             LIMIT 1",
            params![tenant_id, operation_id],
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

    let now_iso = now_iso_utc();
    if let Some((id, status, kind, dev, usr, hash)) = existing {
        if status == "failed"
            && kind == operation_kind
            && dev == device_id
            && usr == user_id
            && hash == request_hash
        {
            conn.execute(
                "UPDATE operation_events SET status = 'started', completed_at = NULL WHERE id = ?1",
                params![id],
            )?;
        }
        return Ok(id);
    }

    let id = nanoid_21();
    conn.execute(
        "INSERT INTO operation_events (
            id, tenant_id, operation_id, operation_kind, device_id, user_id,
            request_hash, status, summary, started_at, completed_at, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'started', NULL, ?8, NULL, ?8)",
        params![
            id,
            tenant_id,
            operation_id,
            operation_kind,
            device_id,
            user_id,
            request_hash,
            now_iso
        ],
    )?;
    Ok(id)
}

pub fn record_operation_effect(
    conn: &Connection,
    operation_event_id: &str,
    kind: &str,
    resource_type: &str,
    resource_id: &str,
    effect_data: Option<&Value>,
) -> Result<(), DbError> {
    let data_json = effect_data.map(|v| serde_json::to_string(v).unwrap_or_else(|_| "null".into()));
    conn.execute(
        "INSERT INTO operation_effects (
            id, operation_event_id, kind, resource_type, resource_id, effect_data, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            nanoid_21(),
            operation_event_id,
            kind,
            resource_type,
            resource_id,
            data_json,
            now_iso_utc()
        ],
    )?;
    Ok(())
}

pub fn record_operation_error(
    conn: &Connection,
    operation_event_id: &str,
    error_code: &str,
    message: &str,
    recoverable: bool,
) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO operation_errors (
            id, operation_event_id, error_code, message, recoverable, error_data, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
        params![
            nanoid_21(),
            operation_event_id,
            error_code,
            message,
            i64::from(recoverable),
            now_iso_utc()
        ],
    )?;
    Ok(())
}

pub fn mark_operation_completed(
    conn: &Connection,
    operation_event_id: &str,
    status: &str,
) -> Result<(), DbError> {
    conn.execute(
        "UPDATE operation_events SET status = ?1, completed_at = ?2 WHERE id = ?3",
        params![status, now_iso_utc(), operation_event_id],
    )?;
    Ok(())
}

pub fn update_operation_summary(
    conn: &Connection,
    operation_event_id: &str,
    summary: &Value,
) -> Result<(), DbError> {
    let summary_json = serde_json::to_string(summary).unwrap_or_else(|_| "null".into());
    conn.execute(
        "UPDATE operation_events SET summary = ?1 WHERE id = ?2",
        params![summary_json, operation_event_id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalize_is_key_order_independent() {
        let a = json!({"b": 2, "a": [1, {"z": true, "y": null}]});
        let b = json!({"a": [1, {"y": null, "z": true}], "b": 2});
        assert_eq!(canonicalize_json(&a), canonicalize_json(&b));
        assert_eq!(hash_canonical_input(&a), hash_canonical_input(&b));
    }
}
