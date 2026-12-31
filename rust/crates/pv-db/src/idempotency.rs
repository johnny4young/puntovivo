//! Idempotency key persistence, canonical request hashing, and
//! operation-journal (`operation_events`, `operation_effects`, `operation_errors`)
//! mirroring `packages/server/src/services/idempotency/*` and `operation-journal/journal.ts`.

use std::collections::BTreeMap;

use chrono::DateTime;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::audit::js_number;
use crate::{DbError, epoch_ms_to_iso_utc, nanoid_21, now_epoch_ms, now_iso_utc};

pub const IDEMPOTENCY_DEFAULT_TTL_MS: i64 = 24 * 60 * 60 * 1_000;
pub const IDEMPOTENCY_PROCESSING_LEASE_MS: i64 = 60 * 1_000;

/// Exact match of `canonicalize()` in `services/idempotency/keyHasher.ts`:
/// recursively sorts object keys and omits whitespace while preserving array order.
pub fn canonicalize_json(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::Number(n) => js_number(n),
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

/// Who reserved a command, rechecked before its transaction commits.
#[derive(Debug, Clone, Copy)]
pub struct CommandIdentity<'a> {
    pub user_id: &'a str,
    pub role: &'a str,
    pub session_version: i64,
    pub device_identity_version: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct TxIdempotencyGuard<'a> {
    pub device_id: &'a str,
    pub identity: CommandIdentity<'a>,
    pub idempotency_key: &'a str,
    pub operation_kind: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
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

/// Whether the command already committed, without reserving its key.
pub fn has_committed_result(
    conn: &Connection,
    lookup: &IdempotencyLookup<'_>,
    now_ms: i64,
) -> Result<bool, DbError> {
    let now_iso = epoch_ms_to_iso_utc(now_ms);
    Ok(find_key_row(conn, lookup)?
        .is_some_and(|row| row.status == "succeeded" && row.expires_at > now_iso))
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
            if existing.status == "succeeded" {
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
) -> Result<bool, DbError> {
    let now_ms = now_epoch_ms();
    let now_iso = epoch_ms_to_iso_utc(now_ms);
    let expires_at = epoch_ms_to_iso_utc(now_ms + IDEMPOTENCY_DEFAULT_TTL_MS);
    let serialized = serde_json::to_string(result_ref).unwrap_or_else(|_| "null".to_string());
    let changed = conn.execute(
        "UPDATE idempotency_keys
         SET status = 'succeeded',
             result_ref = ?1,
             completed_at = ?2,
             expires_at = ?3
         WHERE id = ?4
           AND tenant_id = ?5
           AND device_id = ?6
           AND idempotency_key = ?7
           AND operation_kind = ?8
           AND request_hash = ?9
           AND status = 'processing'",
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
    Ok(changed == 1)
}

/// Completes a command as the last write of its transaction. An error must roll the
/// transaction back: the actor changed, or a retry took over the reservation.
pub fn complete_command_in_tx(
    tx: &Transaction<'_>,
    lookup: &IdempotencyLookup<'_>,
    identity: &CommandIdentity<'_>,
    reservation_id: &str,
    request_hash: &str,
    result_ref: &Value,
) -> Result<(), DbError> {
    assert_current_identity(tx, lookup.tenant_id, lookup.device_id, identity)?;
    if !complete_idempotency_key(tx, lookup, reservation_id, request_hash, result_ref)? {
        return Err(DbError::CommandLeaseLost);
    }
    Ok(())
}

/// The stored result of this reservation, when its command committed.
pub fn read_completed_result_ref(
    conn: &Connection,
    lookup: &IdempotencyLookup<'_>,
    reservation_id: &str,
    request_hash: &str,
) -> Result<Option<Value>, DbError> {
    Ok(find_key_row(conn, lookup)?
        .filter(|row| {
            row.id == reservation_id
                && row.request_hash == request_hash
                && row.status == "succeeded"
        })
        .map(|row| {
            row.result_ref
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or(Value::Null)
        }))
}

/// Refines `result_ref` on an already-succeeded idempotency row without touching status.
pub fn refine_idempotency_result_ref(
    conn: &Connection,
    lookup: &IdempotencyLookup<'_>,
    reservation_id: &str,
    request_hash: &str,
    result_ref: &Value,
) -> Result<(), DbError> {
    let serialized = serde_json::to_string(result_ref).unwrap_or_else(|_| "null".to_string());
    conn.execute(
        "UPDATE idempotency_keys
         SET result_ref = ?1
         WHERE id = ?2
           AND tenant_id = ?3
           AND device_id = ?4
           AND idempotency_key = ?5
           AND operation_kind = ?6
           AND request_hash = ?7
           AND status = 'succeeded'",
        params![
            serialized,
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

fn is_current_actor(
    conn: &Connection,
    tenant_id: &str,
    identity: &CommandIdentity<'_>,
) -> Result<bool, DbError> {
    Ok(conn.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM users
            WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1
              AND session_version = ?3 AND role = ?4
         )",
        params![
            identity.user_id,
            tenant_id,
            identity.session_version,
            identity.role
        ],
        |r| r.get(0),
    )?)
}

/// Fails when the user, their session or role, or the device owner changed since the
/// command was reserved.
pub fn assert_current_identity(
    conn: &Connection,
    tenant_id: &str,
    device_id: &str,
    identity: &CommandIdentity<'_>,
) -> Result<(), DbError> {
    let device_is_current: bool = conn.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM devices
            WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1
              AND active_user_id = ?3 AND identity_version = ?4
         )",
        params![
            device_id,
            tenant_id,
            identity.user_id,
            identity.device_identity_version
        ],
        |r| r.get(0),
    )?;
    if device_is_current && is_current_actor(conn, tenant_id, identity)? {
        Ok(())
    } else {
        Err(DbError::AuthIdentityChanged)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceClaimStatus {
    Active {
        identity_version: i64,
    },
    DifferentUser {
        active_user_id: String,
        identity_version: i64,
    },
    NotRegistered,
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

/// Validates active device registration for a critical command. A device nobody owns is
/// adopted under the writer lock, and only by an actor whose session is still current.
pub fn validate_and_claim_device(
    conn: &mut Connection,
    tenant_id: &str,
    device_id: &str,
    user_id: &str,
    role: &str,
    session_version: i64,
) -> Result<DeviceClaimStatus, DbError> {
    let mut status = read_device_claim(conn, tenant_id, device_id, user_id)?;
    if status.is_none() {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        status = read_device_claim(&tx, tenant_id, device_id, user_id)?;
        if status.is_none() {
            let actor = CommandIdentity {
                user_id,
                role,
                session_version,
                device_identity_version: 0,
            };
            if !is_current_actor(&tx, tenant_id, &actor)? {
                return Err(DbError::AuthIdentityChanged);
            }
            tx.execute(
                "UPDATE devices
                 SET active_user_id = ?1, identity_version = identity_version + 1, updated_at = ?2
                 WHERE id = ?3 AND tenant_id = ?4",
                params![user_id, now_iso_utc(), device_id, tenant_id],
            )?;
            status = read_device_claim(&tx, tenant_id, device_id, user_id)?;
        }
        tx.commit()?;
    }
    let status = status.unwrap_or(DeviceClaimStatus::NotRegistered);
    if matches!(status, DeviceClaimStatus::Active { .. }) {
        let _ = conn.execute(
            "UPDATE devices SET last_seen_at = ?1 WHERE id = ?2 AND tenant_id = ?3",
            params![now_iso_utc(), device_id, tenant_id],
        );
    }
    Ok(status)
}

/// `None` means the device is registered but nobody owns it.
fn read_device_claim(
    conn: &Connection,
    tenant_id: &str,
    device_id: &str,
    user_id: &str,
) -> Result<Option<DeviceClaimStatus>, DbError> {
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
    Ok(match row {
        None => Some(DeviceClaimStatus::NotRegistered),
        Some((None, _)) => None,
        Some((Some(owner), identity_version)) if owner == user_id => {
            Some(DeviceClaimStatus::Active { identity_version })
        }
        Some((Some(active_user_id), identity_version)) => Some(DeviceClaimStatus::DifferentUser {
            active_user_id,
            identity_version,
        }),
    })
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

/// A command that succeeded stays so: a slower attempt of it may still fail later.
pub fn mark_operation_completed(
    conn: &Connection,
    operation_event_id: &str,
    status: &str,
) -> Result<(), DbError> {
    conn.execute(
        "UPDATE operation_events SET status = ?1, completed_at = ?2
         WHERE id = ?3 AND status <> 'succeeded'",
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

    #[test]
    fn canonicalize_normalizes_whole_floats_like_js() {
        let f: Value = serde_json::from_str(r#"{"total":100.0,"nested":[5.0,1.25]}"#).unwrap();
        let i: Value = serde_json::from_str(r#"{"total":100,"nested":[5,1.25]}"#).unwrap();
        assert_eq!(canonicalize_json(&f), r#"{"nested":[5,1.25],"total":100}"#);
        assert_eq!(hash_canonical_input(&f), hash_canonical_input(&i));
    }

    #[test]
    fn idempotency_uses_succeeded_status_and_replays_ts_rows() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE idempotency_keys (
                id TEXT PRIMARY KEY,
                tenant_id TEXT NOT NULL,
                device_id TEXT NOT NULL,
                idempotency_key TEXT NOT NULL,
                operation_kind TEXT NOT NULL,
                request_hash TEXT NOT NULL,
                status TEXT NOT NULL,
                result_ref TEXT,
                locked_at TEXT NOT NULL,
                completed_at TEXT,
                created_at TEXT NOT NULL,
                expires_at TEXT NOT NULL
            );",
        )
        .unwrap();

        let lookup = IdempotencyLookup {
            tenant_id: "t1",
            device_id: "d1",
            idempotency_key: "key-12345678",
            operation_kind: "sales.create",
        };
        let now_ms = now_epoch_ms();
        let reserved = reserve_idempotency_key(&mut conn, &lookup, "hash1", now_ms).unwrap();
        let reservation_id = match reserved {
            IdempotencyReservation::Reserved { reservation_id, .. } => reservation_id,
            other => panic!("expected Reserved, got {other:?}"),
        };

        let completed = complete_idempotency_key(
            &conn,
            &lookup,
            &reservation_id,
            "hash1",
            &json!({"saleId": "s1"}),
        )
        .unwrap();
        assert!(completed);

        let status: String = conn
            .query_row(
                "SELECT status FROM idempotency_keys WHERE id = ?1",
                params![reservation_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "succeeded");

        // Second complete call must return false because status is no longer 'processing'.
        assert!(
            !complete_idempotency_key(&conn, &lookup, &reservation_id, "hash1", &json!({}))
                .unwrap()
        );

        // Replay must return Cached without deleting the succeeded row.
        match reserve_idempotency_key(&mut conn, &lookup, "hash1", now_ms + 1000).unwrap() {
            IdempotencyReservation::Cached { result_ref, .. } => {
                assert_eq!(result_ref, json!({"saleId": "s1"}));
            }
            other => panic!("expected Cached, got {other:?}"),
        }
    }

    #[test]
    fn validate_and_claim_device_rejects_different_active_user() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE users (
                id TEXT PRIMARY KEY, tenant_id TEXT, is_active INTEGER,
                session_version INTEGER, role TEXT
            );
            INSERT INTO users VALUES ('u1', 't1', 1, 5, 'cashier');
            CREATE TABLE devices (
                id TEXT PRIMARY KEY,
                tenant_id TEXT NOT NULL,
                is_active INTEGER NOT NULL,
                active_user_id TEXT,
                identity_version INTEGER NOT NULL DEFAULT 1,
                last_seen_at TEXT,
                updated_at TEXT
            );
            INSERT INTO devices (id, tenant_id, is_active, active_user_id, identity_version)
            VALUES ('d1', 't1', 1, 'u2', 3), ('d2', 't1', 1, NULL, 1);",
        )
        .unwrap();

        assert_eq!(
            validate_and_claim_device(&mut conn, "t1", "d1", "u1", "cashier", 5).unwrap(),
            DeviceClaimStatus::DifferentUser {
                active_user_id: "u2".to_string(),
                identity_version: 3,
            }
        );
        assert_eq!(
            validate_and_claim_device(&mut conn, "t1", "d1", "u2", "cashier", 5).unwrap(),
            DeviceClaimStatus::Active {
                identity_version: 3
            }
        );
        assert!(matches!(
            validate_and_claim_device(&mut conn, "t1", "d2", "u1", "cashier", 4),
            Err(DbError::AuthIdentityChanged)
        ));
        assert_eq!(
            validate_and_claim_device(&mut conn, "t1", "d2", "u1", "cashier", 5).unwrap(),
            DeviceClaimStatus::Active {
                identity_version: 2
            }
        );
        assert_eq!(
            validate_and_claim_device(&mut conn, "t1", "d2", "u2", "cashier", 5).unwrap(),
            DeviceClaimStatus::DifferentUser {
                active_user_id: "u1".to_string(),
                identity_version: 2,
            }
        );
    }
}
