//! Audit logs procedures: `auditLogs.{verifyChain,list,sensitiveSummary}`.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use chrono::DateTime;
use pv_db::audit::{
    AUDIT_REVIEW_CATEGORIES, ListAuditLogsInput, get_sensitive_audit_summary, list_audit_logs,
    verify_audit_chain,
};
use pv_db::now_epoch_ms;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};
use crate::{AppState, ServerConfig};

#[derive(Debug)]
struct RateBucket {
    count: usize,
    expires_at_ms: i64,
}

fn verify_buckets() -> &'static Mutex<HashMap<String, RateBucket>> {
    static BUCKETS: OnceLock<Mutex<HashMap<String, RateBucket>>> = OnceLock::new();
    BUCKETS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Only a development runtime may ask for it, as for sign-in.
fn is_rate_limit_bypassed(config: &ServerConfig) -> bool {
    if !config.is_development {
        return false;
    }
    let runtime_env = std::env::var("PUNTOVIVO_RUNTIME_ENV")
        .or_else(|_| std::env::var("NODE_ENV"))
        .unwrap_or_default();
    if std::env::var("PUNTOVIVO_E2E").as_deref() == Ok("1") && runtime_env != "production" {
        return true;
    }
    std::env::var("NODE_ENV").as_deref() == Ok("test")
        || std::env::var("VITEST").as_deref() == Ok("true")
        || std::env::var("VITEST_WORKER_ID").is_ok()
}

fn check_verify_rate_limit_in(
    map: &mut HashMap<String, RateBucket>,
    key: String,
    now: i64,
) -> Result<(), TrpcError> {
    map.retain(|_, b| b.expires_at_ms > now);
    if map.len() >= 4096
        && !map.contains_key(&key)
        && let Some(evict_key) = map
            .iter()
            .min_by_key(|(_, b)| b.expires_at_ms)
            .map(|(k, _)| k.clone())
    {
        map.remove(&evict_key);
    }
    let entry = map.entry(key).or_insert(RateBucket {
        count: 0,
        expires_at_ms: now + 60_000,
    });
    if now >= entry.expires_at_ms {
        entry.count = 0;
        entry.expires_at_ms = now + 60_000;
    }
    if entry.count >= 3 {
        return Err(TrpcError::new(
            TrpcCode::TooManyRequests,
            "Too many requests. Please slow down and try again shortly.",
        )
        .with_error_code("AUTH_RATE_LIMIT_EXCEEDED"));
    }
    entry.count += 1;
    Ok(())
}

fn check_verify_rate_limit(
    config: &ServerConfig,
    db_fingerprint: &str,
    tenant_id: &str,
    user_id: &str,
) -> Result<(), TrpcError> {
    if is_rate_limit_bypassed(config) {
        return Ok(());
    }
    let key =
        format!("auditLogs.verifyChain|db={db_fingerprint}|tenant={tenant_id}|user={user_id}");
    let now = now_epoch_ms();
    let mut map = verify_buckets().lock().unwrap_or_else(|e| e.into_inner());
    check_verify_rate_limit_in(&mut map, key, now)
}

fn require_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if user.role != "admin" {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListAuditLogsInput {
    limit: Option<i64>,
    action: Option<String>,
    resource_type: Option<String>,
    resource_id: Option<String>,
    actor_id: Option<String>,
    created_after: Option<String>,
    created_before: Option<String>,
    sensitive_category: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawSensitiveSummaryInput {
    created_after: Option<String>,
    created_before: Option<String>,
}

fn validate_iso_datetime(val: &str, field: &str) -> Result<(), TrpcError> {
    if DateTime::parse_from_rfc3339(val).is_err() {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid ISO datetime")
            .with_zod_field_error(field, "Invalid ISO datetime"));
    }
    Ok(())
}

pub async fn verify_chain(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "auditLogs.verifyChain") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let Err(err) = check_verify_rate_limit(
        &state.config,
        state.db.db_path_fingerprint(),
        &tenant_id,
        &user.id,
    ) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| verify_audit_chain(conn, anchor.as_ref(), &tenant_id))?;
        let val = serde_json::to_value(out)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
    })
    .await;
    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListAuditLogsInput = match raw_input {
        None | Some(Value::Null) => RawListAuditLogsInput::default(),
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid auditLogs.list input: {e}"),
                )));
            }
        },
    };
    if let Some(lim) = parsed.limit
        && !(1..=500).contains(&lim)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 500",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 500")));
    }
    if let Some(ref rid) = parsed.resource_id
        && rid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "resourceId cannot be empty",
        )));
    }
    if let Some(ref aid) = parsed.actor_id
        && aid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "actorId cannot be empty",
        )));
    }
    if let Some(ref after) = parsed.created_after
        && let Err(err) = validate_iso_datetime(after, "createdAfter")
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    if let Some(ref before) = parsed.created_before
        && let Err(err) = validate_iso_datetime(before, "createdBefore")
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    if parsed.action.is_some() || parsed.resource_type.is_some() {
        // Delegate enum-filtered queries to Fastify when proxying so Drizzle's
        // canonical `auditLogActionEnum` / `auditLogResourceTypeEnum` Zod validation
        // remains the single source of truth without enum drift.
        if state.proxy.is_some() {
            return ProcedureOutcome::FallbackToFastify;
        }
        if let Some(ref action) = parsed.action
            && (action.is_empty()
                || !action.contains('.')
                || !action.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.'
                }))
        {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid audit log action",
            )
            .with_zod_field_error("action", "Invalid audit log action")));
        }
        if let Some(ref rt) = parsed.resource_type
            && (rt.is_empty()
                || !rt
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
        {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid audit log resourceType",
            )
            .with_zod_field_error("resourceType", "Invalid audit log resourceType")));
        }
    }
    if let Some(ref cat) = parsed.sensitive_category
        && !AUDIT_REVIEW_CATEGORIES.contains(&cat.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid sensitiveCategory",
        )
        .with_zod_field_error("sensitiveCategory", "Invalid sensitiveCategory")));
    }

    let (_, tenant_id) = match require_admin(state, ctx, "auditLogs.list") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let input = ListAuditLogsInput {
        limit: parsed.limit,
        action: parsed.action,
        resource_type: parsed.resource_type,
        resource_id: parsed.resource_id,
        actor_id: parsed.actor_id,
        created_after: parsed.created_after,
        created_before: parsed.created_before,
        sensitive_category: parsed.sensitive_category,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| list_audit_logs(conn, &tenant_id, &input))?;
        let val = serde_json::to_value(items)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(json!({ "items": val })))
    })
    .await;
    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn sensitive_summary(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawSensitiveSummaryInput = match raw_input {
        None | Some(Value::Null) => RawSensitiveSummaryInput::default(),
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid auditLogs.sensitiveSummary input: {e}"),
                )));
            }
        },
    };
    if let Some(ref after) = parsed.created_after
        && let Err(err) = validate_iso_datetime(after, "createdAfter")
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    if let Some(ref before) = parsed.created_before
        && let Err(err) = validate_iso_datetime(before, "createdBefore")
    {
        return ProcedureOutcome::Handled(Err(err));
    }

    let (_, tenant_id) = match require_admin(state, ctx, "auditLogs.sensitiveSummary") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            get_sensitive_audit_summary(
                conn,
                &tenant_id,
                parsed.created_after.as_deref(),
                parsed.created_before.as_deref(),
            )
        })?;
        let val = serde_json::to_value(out)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
    })
    .await;
    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_chain_rate_limit_uses_auth_code_and_evicts_single_bucket_at_cap() {
        let mut map = HashMap::new();
        let now = 10_000;
        let victim = "auditLogs.verifyChain|db=d1|tenant=t1|user=u1".to_string();
        for _ in 0..3 {
            assert!(check_verify_rate_limit_in(&mut map, victim.clone(), now + 500).is_ok());
        }
        let err = check_verify_rate_limit_in(&mut map, victim.clone(), now + 500).unwrap_err();
        assert_eq!(err.error_code.as_deref(), Some("AUTH_RATE_LIMIT_EXCEEDED"));

        // Fill up to 4096 with an older bucket at `now` that should be evicted first.
        for i in 0..4095 {
            let k = format!("auditLogs.verifyChain|db=d1|tenant=t-other|user=u-{i}");
            let ts = if i == 0 { now } else { now + 1000 };
            assert!(check_verify_rate_limit_in(&mut map, k, ts).is_ok());
        }
        assert_eq!(map.len(), 4096);
        assert!(
            check_verify_rate_limit_in(
                &mut map,
                "auditLogs.verifyChain|db=d1|tenant=t-new|user=u-new".to_string(),
                now + 1000,
            )
            .is_ok()
        );
        // Active throttled bucket must survive cap eviction instead of a global map clear.
        assert!(check_verify_rate_limit_in(&mut map, victim, now + 1000).is_err());
    }
}
