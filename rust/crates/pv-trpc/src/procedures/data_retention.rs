//! Data retention policy, preview, and on-demand sweep procedures
//! (`dataRetention.{get,preview,update,runNow}`).

use pv_db::data_retention::{
    DATA_RETENTION_LIMITS, DataRetentionPolicy, DataRetentionSweepOutcome,
    get_data_retention_config, preview_data_retention, run_data_retention_sweep_tx,
    update_data_retention_policy_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdatePolicyInput {
    operational_audit_days: i64,
    privacy_audit_days: i64,
    ai_audit_days: i64,
    synced_outbox_days: i64,
}

pub async fn get(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "dataRetention.get") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| get_data_retention_config(conn, &tenant_id))?;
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

pub async fn preview(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "dataRetention.preview") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| preview_data_retention(conn, &tenant_id))?;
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

pub async fn update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "dataRetention.update") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: UpdatePolicyInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid dataRetention.update input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };

    for (field, value, bounds) in [
        (
            "operationalAuditDays",
            parsed.operational_audit_days,
            DATA_RETENTION_LIMITS.operational_audit_days,
        ),
        (
            "privacyAuditDays",
            parsed.privacy_audit_days,
            DATA_RETENTION_LIMITS.privacy_audit_days,
        ),
        (
            "aiAuditDays",
            parsed.ai_audit_days,
            DATA_RETENTION_LIMITS.ai_audit_days,
        ),
        (
            "syncedOutboxDays",
            parsed.synced_outbox_days,
            DATA_RETENTION_LIMITS.synced_outbox_days,
        ),
    ] {
        if value < bounds.min || value > bounds.max {
            let msg = format!("{field} must be between {} and {}", bounds.min, bounds.max);
            return ProcedureOutcome::Handled(Err(
                TrpcError::new(TrpcCode::BadRequest, &msg).with_zod_field_error(field, &msg)
            ));
        }
    }
    if parsed.privacy_audit_days < parsed.operational_audit_days {
        let msg = "Privacy audit retention cannot be shorter than operational audit retention";
        return ProcedureOutcome::Handled(Err(
            TrpcError::new(TrpcCode::BadRequest, msg).with_zod_field_error("privacyAuditDays", msg)
        ));
    }

    let next_policy = DataRetentionPolicy {
        operational_audit_days: parsed.operational_audit_days,
        privacy_audit_days: parsed.privacy_audit_days,
        ai_audit_days: parsed.ai_audit_days,
        synced_outbox_days: parsed.synced_outbox_days,
    };
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let (policy, updated_at) = db.with_immediate_tx(|tx| {
            update_data_retention_policy_tx(tx, anchor.as_ref(), &tenant_id, &user.id, next_policy)
        })?;
        Ok(ProcedureOutput::ok(json!({
            "policy": policy,
            "updatedAt": updated_at,
        })))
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

pub async fn run_now(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "dataRetention.runNow") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res =
        tokio::task::spawn_blocking(move || -> Result<DataRetentionSweepOutcome, TrpcError> {
            Ok(db.with_immediate_tx(|tx| {
                run_data_retention_sweep_tx(tx, anchor.as_ref(), &tenant_id, &user.id)
            })?)
        })
        .await;

    match res {
        Ok(Ok(DataRetentionSweepOutcome::Completed(result))) => {
            match serde_json::to_value(result) {
                Ok(val) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val))),
                Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::InternalServerError,
                    e.to_string(),
                ))),
            }
        }
        Ok(Ok(DataRetentionSweepOutcome::NeedsFastifyChainRedaction)) => {
            ProcedureOutcome::FallbackToFastify
        }
        Ok(Err(err)) => ProcedureOutcome::Handled(Err(err)),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
