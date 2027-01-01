//! Command Envelope validation, idempotency reservation/replay, and
//! operation-journal lifecycle wrapper for critical mutations in `pv-trpc`.

use chrono::DateTime;
use pv_db::DbPool;
use pv_db::idempotency::{
    CommandActorIdentity, CommandIdentity, DeviceClaimStatus, IdempotencyLookup,
    IdempotencyReservation, assert_current_identity, complete_idempotency_key,
    fail_idempotency_key, has_committed_result, hash_command_request, mark_operation_completed,
    read_completed_result_ref, record_operation_effect, record_operation_error,
    record_operation_start, refine_idempotency_result_ref, reserve_idempotency_key,
    validate_and_claim_device,
};
use pv_db::modules::is_module_active_for_tenant;
use pv_db::now_epoch_ms;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::context::{AuthUser, RequestContext};
use crate::error::{COMMAND_DATABASE_BUSY, COMMAND_IN_PROGRESS, TrpcCode, TrpcError};

pub const COMMAND_ENVELOPE_HEADER: &str = "x-puntovivo-envelope";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandEnvelope {
    pub operation_id: String,
    pub idempotency_key: String,
    pub client_created_at: String,
}

#[derive(Debug, Clone)]
pub struct ActiveCommand {
    pub device_id: String,
    pub user_id: String,
    pub role: String,
    pub session_version: i64,
    pub device_identity_version: i64,
    pub envelope: CommandEnvelope,
    pub operation_event_id: String,
    pub reservation_id: String,
    pub request_hash: String,
}

impl ActiveCommand {
    pub fn identity(&self) -> CommandIdentity<'_> {
        CommandIdentity {
            user_id: &self.user_id,
            role: &self.role,
            session_version: self.session_version,
            device_identity_version: self.device_identity_version,
        }
    }

    pub fn lookup<'a>(
        &'a self,
        tenant_id: &'a str,
        operation_kind: &'a str,
    ) -> IdempotencyLookup<'a> {
        IdempotencyLookup {
            tenant_id,
            device_id: &self.device_id,
            idempotency_key: &self.envelope.idempotency_key,
            operation_kind,
        }
    }
}

pub enum CriticalCommandGate {
    Proceed(ActiveCommand),
    Cached(Value),
}

pub struct JournalEffect {
    pub kind: &'static str,
    pub resource_type: &'static str,
    pub resource_id: String,
    pub effect_data: Option<Value>,
}

fn is_valid_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn parse_command_envelope(raw: Option<&str>) -> Result<CommandEnvelope, TrpcError> {
    let Some(header_val) = raw.filter(|s| !s.trim().is_empty()) else {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "x-puntovivo-envelope header is required for critical commands",
        )
        .with_error_code("MISSING_COMMAND_ENVELOPE"));
    };
    let env: CommandEnvelope = serde_json::from_str(header_val).map_err(|_| {
        TrpcError::new(
            TrpcCode::BadRequest,
            "x-puntovivo-envelope must be valid JSON",
        )
        .with_error_code("MISSING_COMMAND_ENVELOPE")
    })?;
    if !is_valid_uuid(&env.operation_id)
        || !(8..=128).contains(&env.idempotency_key.len())
        || DateTime::parse_from_rfc3339(&env.client_created_at).is_err()
    {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "x-puntovivo-envelope failed schema validation",
        )
        .with_error_code("MISSING_COMMAND_ENVELOPE"));
    }
    Ok(env)
}

/// Only Fastify projects a finished command to the webhook outbox, so while the tenant uses
/// the events API it must run every command that maps to a public event.
pub fn publishes_public_event(db: &DbPool, tenant_id: &str) -> Result<bool, TrpcError> {
    Ok(db.with_conn(|conn| is_module_active_for_tenant(conn, tenant_id, "events-api"))?)
}

/// Whether `begin_critical_command` would find this command already committed. Reserves nothing.
pub fn has_committed_command(
    db: &DbPool,
    ctx: &RequestContext,
    tenant_id: &str,
    operation_kind: &str,
) -> Result<bool, TrpcError> {
    let Some(device_id) = ctx.request_device_id.as_deref() else {
        return Ok(false);
    };
    let envelope = parse_command_envelope(ctx.command_envelope_header.as_deref())?;
    let lookup = IdempotencyLookup {
        tenant_id,
        device_id,
        idempotency_key: &envelope.idempotency_key,
        operation_kind,
    };
    Ok(db.with_conn(|conn| has_committed_result(conn, &lookup, now_epoch_ms()))?)
}

/// Validates device registration + Command Envelope + atomic idempotency reservation.
pub fn begin_critical_command(
    db: &DbPool,
    ctx: &RequestContext,
    user: &AuthUser,
    tenant_id: &str,
    operation_kind: &str,
    raw_input: &Value,
) -> Result<CriticalCommandGate, TrpcError> {
    let Some(ref device_id) = ctx.request_device_id else {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "x-device-id header is required for critical commands",
        )
        .with_error_code("DEVICE_NOT_REGISTERED"));
    };

    let envelope = parse_command_envelope(ctx.command_envelope_header.as_deref())?;

    db.with_conn(|conn| -> Result<CriticalCommandGate, TrpcError> {
        let device_identity_version = match validate_and_claim_device(
            conn,
            tenant_id,
            device_id,
            &user.id,
            &user.role,
            user.session_version,
        )? {
            DeviceClaimStatus::Active { identity_version } => identity_version,
            DeviceClaimStatus::DifferentUser { active_user_id, .. } => {
                return Err(TrpcError::new(
                    TrpcCode::Unauthorized,
                    "Another staff member is active on this device. Switch user or sign in again.",
                )
                .with_error_code("AUTH_IDENTITY_CHANGED")
                .with_details(json!({
                    "deviceId": device_id,
                    "activeUserId": active_user_id,
                })));
            }
            DeviceClaimStatus::NotRegistered => {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Device is missing, inactive, or belongs to another tenant",
                )
                .with_error_code("DEVICE_NOT_REGISTERED")
                .with_details(json!({ "deviceId": device_id })));
            }
        };

        let request_hash = hash_command_request(
            raw_input,
            ctx.site_id.as_deref(),
            &CommandActorIdentity {
                user_id: &user.id,
                role: &user.role,
                session_version: Some(user.session_version),
                device_identity_version,
            },
        );

        let lookup = IdempotencyLookup {
            tenant_id,
            device_id,
            idempotency_key: &envelope.idempotency_key,
            operation_kind,
        };

        match reserve_idempotency_key(conn, &lookup, &request_hash, now_epoch_ms())? {
            IdempotencyReservation::Cached { result_ref, .. } => {
                assert_current_identity(
                    conn,
                    tenant_id,
                    device_id,
                    &CommandIdentity {
                        user_id: &user.id,
                        role: &user.role,
                        session_version: user.session_version,
                        device_identity_version,
                    },
                )?;
                Ok(CriticalCommandGate::Cached(result_ref))
            }
            IdempotencyReservation::Processing { locked_at, .. } => Err(TrpcError::new(
                TrpcCode::Conflict,
                "Command is already being processed",
            )
            .with_error_code(COMMAND_IN_PROGRESS)
            .with_details(json!({ "lockedAt": locked_at }))),
            IdempotencyReservation::Conflict {
                stored_hash,
                provided_hash,
                status,
            } => Err(TrpcError::new(
                TrpcCode::Conflict,
                "Idempotency key already used with a different payload",
            )
            .with_error_code("IDEMPOTENCY_KEY_CONFLICT")
            .with_details(json!({
                "storedHash": stored_hash,
                "providedHash": provided_hash,
                "status": status,
            }))),
            IdempotencyReservation::Reserved {
                reservation_id,
                request_hash,
                ..
            } => {
                let operation_event_id = record_operation_start(
                    conn,
                    tenant_id,
                    &envelope.operation_id,
                    operation_kind,
                    device_id,
                    &user.id,
                    &request_hash,
                )?;
                Ok(CriticalCommandGate::Proceed(ActiveCommand {
                    device_id: device_id.clone(),
                    user_id: user.id.clone(),
                    role: user.role.clone(),
                    session_version: user.session_version,
                    device_identity_version,
                    envelope,
                    operation_event_id,
                    reservation_id,
                    request_hash,
                }))
            }
        }
    })
}

pub fn finish_critical_command_ok(
    db: &DbPool,
    tenant_id: &str,
    operation_kind: &str,
    cmd: &ActiveCommand,
    result_value: &Value,
    effects: &[JournalEffect],
) {
    let _ = db.with_conn(|conn| -> Result<(), pv_db::DbError> {
        let lookup = cmd.lookup(tenant_id, operation_kind);
        let completed = complete_idempotency_key(
            conn,
            &lookup,
            &cmd.reservation_id,
            &cmd.request_hash,
            result_value,
        )?;
        if !completed {
            let _ = refine_idempotency_result_ref(
                conn,
                &lookup,
                &cmd.reservation_id,
                &cmd.request_hash,
                result_value,
            );
        }
        for ef in effects {
            let _ = record_operation_effect(
                conn,
                &cmd.operation_event_id,
                ef.kind,
                ef.resource_type,
                &ef.resource_id,
                ef.effect_data.as_ref(),
            );
        }
        let _ = mark_operation_completed(conn, &cmd.operation_event_id, "succeeded");
        Ok(())
    });
}

/// Settles a command that returned an error. If its transaction had already committed, the
/// operation is journaled as succeeded and its stored result is handed back.
pub fn finish_critical_command_err(
    db: &DbPool,
    tenant_id: &str,
    operation_kind: &str,
    cmd: &ActiveCommand,
    err: &TrpcError,
) -> Option<Value> {
    // Whoever took the lease over shares this journal entry and will settle it.
    if err.error_code.as_deref() == Some(COMMAND_IN_PROGRESS) {
        return None;
    }
    db.with_conn(|conn| -> Result<Option<Value>, pv_db::DbError> {
        let lookup = cmd.lookup(tenant_id, operation_kind);
        if let Ok(Some(result_ref)) =
            read_completed_result_ref(conn, &lookup, &cmd.reservation_id, &cmd.request_hash)
        {
            tracing::error!(error = %err.message, operation_kind, "command failed after its commit");
            let _ = mark_operation_completed(conn, &cmd.operation_event_id, "succeeded");
            return Ok(Some(result_ref));
        }
        let _ = fail_idempotency_key(conn, &lookup, &cmd.reservation_id, &cmd.request_hash);
        let code = err.error_code.as_deref().unwrap_or(err.code.as_str());
        let recoverable = code == COMMAND_DATABASE_BUSY;
        // Serde quotes the rejected value, which can be a password or a wage.
        let message = if err.code == TrpcCode::BadRequest && err.error_code.is_none() {
            "Invalid command input"
        } else {
            err.message.as_str()
        };
        let _ = record_operation_error(
            conn,
            &cmd.operation_event_id,
            code,
            message,
            recoverable,
        );
        let _ = mark_operation_completed(conn, &cmd.operation_event_id, "failed");
        Ok(None)
    })
    .ok()
    .flatten()
}

/// Releases an in-flight idempotency reservation and marks the operation row failed
/// without appending an `operation_errors` entry so Fastify can reopen and finish
/// the command cleanly after a post-reservation fallback.
pub fn abort_critical_command_for_fallback(
    db: &DbPool,
    tenant_id: &str,
    operation_kind: &str,
    cmd: &ActiveCommand,
) {
    let _ = try_abort_critical_command_for_fallback(db, tenant_id, operation_kind, cmd);
}

/// Checked variant of `abort_critical_command_for_fallback` for TOCTOU recheck paths
/// that must never forward to Fastify while an idempotency lease could still be live.
pub fn try_abort_critical_command_for_fallback(
    db: &DbPool,
    tenant_id: &str,
    operation_kind: &str,
    cmd: &ActiveCommand,
) -> Result<(), TrpcError> {
    db.with_conn(|conn| -> Result<(), pv_db::DbError> {
        let lookup = cmd.lookup(tenant_id, operation_kind);
        fail_idempotency_key(conn, &lookup, &cmd.reservation_id, &cmd.request_hash)?;
        mark_operation_completed(conn, &cmd.operation_event_id, "failed")?;
        Ok(())
    })
    .map_err(|err| TrpcError::from(err).for_command())
}

/// Offloads `begin_critical_command` onto Tokio's blocking pool so async worker
/// threads never block on SQLite `busy_timeout` or pool checkout.
pub async fn begin_critical_command_async(
    db: &DbPool,
    ctx: &RequestContext,
    user: &AuthUser,
    tenant_id: &str,
    operation_kind: &'static str,
    raw_input: &Value,
) -> Result<CriticalCommandGate, TrpcError> {
    let db = db.clone();
    let ctx = ctx.clone();
    let user = user.clone();
    let tenant_id = tenant_id.to_string();
    let raw_input = raw_input.clone();
    tokio::task::spawn_blocking(move || {
        begin_critical_command(&db, &ctx, &user, &tenant_id, operation_kind, &raw_input)
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")))?
}

/// Offloads `finish_critical_command_err` onto Tokio's blocking pool for validation
/// errors discovered before entering the main blocking DB task.
pub async fn finish_critical_command_err_async(
    db: &DbPool,
    tenant_id: &str,
    operation_kind: &'static str,
    cmd: ActiveCommand,
    err: &TrpcError,
) {
    let db = db.clone();
    let tenant_id = tenant_id.to_string();
    let err = err.clone();
    let _ = tokio::task::spawn_blocking(move || {
        finish_critical_command_err(&db, &tenant_id, operation_kind, &cmd, &err);
    })
    .await;
}
