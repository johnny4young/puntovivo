//! Cash session procedures: `cashSessions.getActive`,
//! `cashSessions.listRecent`, `cashSessions.report`, `cashSessions.movements`,
//! and `cashSessions.recordMovement` (critical command).

use pv_db::cash_sessions::{
    RecordCashMovementError, build_empty_cash_session_report, get_active_cash_session,
    get_cash_session_report, list_cash_session_movements, list_recent_cash_sessions,
    record_manual_cash_movement_tx,
};
use pv_db::ensure_tenant_site;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, JournalEffect, begin_critical_command, finish_critical_command_err,
    finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetActiveInput {
    site_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReportInput {
    #[serde(default = "default_report_limit")]
    limit: i64,
}

fn default_report_limit() -> i64 {
    6
}

impl Default for ReportInput {
    fn default() -> Self {
        Self {
            limit: default_report_limit(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MovementsInput {
    session_id: Option<String>,
    #[serde(default = "default_movements_limit")]
    limit: i64,
}

fn default_movements_limit() -> i64 {
    20
}

impl Default for MovementsInput {
    fn default() -> Self {
        Self {
            session_id: None,
            limit: default_movements_limit(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordMovementInput {
    r#type: String,
    amount: f64,
    note: String,
}

pub async fn get_active(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: GetActiveInput = match raw_input {
        None | Some(Value::Null) => GetActiveInput::default(),
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid getActive input: {err}"),
                )));
            }
        },
    };

    let (user, tenant_id) = match require_tenant(
        &state.db,
        ctx,
        "cashSessions.getActive",
        parsed.site_id.as_deref(),
    ) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let explicit_site = parsed.site_id.clone();
    let effective_site = parsed.site_id.or_else(|| ctx.site_id.clone());
    let Some(site_id) = effective_site else {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(Value::Null)));
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let session = db.with_conn(|conn| -> Result<_, TrpcError> {
            if explicit_site.is_some() && !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(
                    TrpcError::new(TrpcCode::Forbidden, "Site not found or inactive")
                        .with_error_code("SITE_INVALID"),
                );
            }
            Ok(get_active_cash_session(
                conn,
                &tenant_id,
                &site_id,
                &user.id,
                Some(user.role.as_str()),
            )?)
        })?;
        let val = serde_json::to_value(session)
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

pub async fn list_recent(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "cashSessions.listRecent", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    if !matches!(user.role.as_str(), "admin" | "manager") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Manager or admin permissions required",
        )));
    }

    let paired_site_id = ctx.paired_site_id.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| {
            list_recent_cash_sessions(conn, &tenant_id, paired_site_id.as_deref())
        })?;
        let val = serde_json::to_value(rows)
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

pub async fn report(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: ReportInput = match raw_input {
        None | Some(Value::Null) => ReportInput::default(),
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid report input: {err}"),
                )));
            }
        },
    };
    if !(1..=20).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 20",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 20")));
    }

    let (user, tenant_id) = match require_tenant(&state.db, ctx, "cashSessions.report", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let Some(site_id) = ctx.site_id.clone() else {
        let val =
            serde_json::to_value(build_empty_cash_session_report()).unwrap_or_else(|_| json!({}));
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rep = db.with_conn(|conn| {
            get_cash_session_report(
                conn,
                &tenant_id,
                &site_id,
                &user.id,
                Some(user.role.as_str()),
                parsed.limit,
            )
        })?;
        let val = serde_json::to_value(rep)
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

pub async fn movements(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: MovementsInput = match raw_input {
        None | Some(Value::Null) => MovementsInput::default(),
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid movements input: {err}"),
                )));
            }
        },
    };
    if !(1..=100).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 100",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 100")));
    }
    if parsed.session_id.as_deref() == Some("") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "sessionId cannot be empty",
        )
        .with_zod_field_error("sessionId", "sessionId cannot be empty")));
    }

    let (user, tenant_id) = match require_tenant(&state.db, ctx, "cashSessions.movements", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let Some(site_id) = ctx.site_id.clone() else {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(Value::Array(Vec::new()))));
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| {
            list_cash_session_movements(
                conn,
                &tenant_id,
                &site_id,
                &user.id,
                Some(user.role.as_str()),
                parsed.session_id.as_deref(),
                parsed.limit,
            )
        })?;
        let val = serde_json::to_value(rows)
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

pub async fn record_movement(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "cashSessions.recordMovement", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    if !matches!(user.role.as_str(), "admin" | "manager" | "cashier") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Cashier, manager, or admin permissions required",
        )));
    }

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: RecordMovementInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid cash movement input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Cash movement input is required",
            )));
        }
    };

    if !matches!(
        parsed.r#type.as_str(),
        "paid_in" | "paid_out" | "skim" | "replenishment"
    ) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Unsupported cash movement type",
        )
        .with_zod_field_error("type", "Invalid movement type")));
    }
    if !parsed.amount.is_finite() || parsed.amount <= 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Cash movement amount must be greater than zero",
        )
        .with_zod_field_error("amount", "Cash movement amount must be greater than zero")));
    }
    let note = parsed.note.trim().to_string();
    let note_len = note.chars().count();
    if !(3..=240).contains(&note_len) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Cash movement note must be between 3 and 240 characters",
        )
        .with_zod_field_error(
            "note",
            "Cash movement note must be between 3 and 240 characters",
        )));
    }

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let movement_type = parsed.r#type;
    let amount = parsed.amount;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "cashSessions.recordMovement",
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(active) => active,
        };

        let Some(ref site_id) = ctx_clone.site_id else {
            let err = TrpcError::new(
                TrpcCode::BadRequest,
                "An active site is required before recording a cash movement",
            )
            .with_error_code("CASH_SESSION_SITE_REQUIRED");
            finish_critical_command_err(&db, &tenant_id, "cashSessions.recordMovement", &cmd, &err);
            return Err(err);
        };

        let write_res = db.with_conn(|conn| {
            record_manual_cash_movement_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                site_id,
                &user.id,
                &movement_type,
                amount,
                &note,
                Some(&cmd.envelope.operation_id),
            )
        });

        match write_res {
            Ok((movement, audit_log_id)) => {
                let val = serde_json::to_value(&movement)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                let effects = vec![
                    JournalEffect {
                        kind: "cash_movement",
                        resource_type: "cash_movements",
                        resource_id: movement.id.clone(),
                        effect_data: Some(json!({
                            "sessionId": movement.session_id,
                            "type": movement.r#type,
                            "amount": movement.amount,
                        })),
                    },
                    JournalEffect {
                        kind: "audit_log",
                        resource_type: "audit_logs",
                        resource_id: audit_log_id,
                        effect_data: Some(json!({ "action": "cash_session.movement" })),
                    },
                ];
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "cashSessions.recordMovement",
                    &cmd,
                    &val,
                    &effects,
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let trpc_err = match err {
                    RecordCashMovementError::NotPayableUnit { currency_code } => TrpcError::new(
                        TrpcCode::BadRequest,
                        "Cash movement amounts must use the currency payable unit",
                    )
                    .with_error_code("SALE_TENDER_NOT_PAYABLE_UNIT")
                    .with_details(json!({ "currencyCode": currency_code })),
                    RecordCashMovementError::SessionRequired => TrpcError::new(
                        TrpcCode::BadRequest,
                        "An open cash session is required before recording a cash movement",
                    )
                    .with_error_code("CASH_SESSION_REQUIRED"),
                    RecordCashMovementError::PersistFailed => TrpcError::new(
                        TrpcCode::InternalServerError,
                        "Failed to persist cash movement",
                    )
                    .with_error_code("CASH_MOVEMENT_PERSIST_FAILED"),
                    RecordCashMovementError::Db(db_err) => TrpcError::from(db_err),
                };
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "cashSessions.recordMovement",
                    &cmd,
                    &trpc_err,
                );
                Err(trpc_err)
            }
        }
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
