//! Cash session procedures: `cashSessions.getActive`,
//! `cashSessions.listRecent`, `cashSessions.report`, `cashSessions.movements`,
//! and `cashSessions.recordMovement` (critical command).

use pv_db::cash_sessions::{
    CashSessionDenomination, CloseCashSessionError, OpenCashSessionError, PendingChecksResult,
    RecordCashMovementError, build_empty_cash_session_report, close_cash_session_tx,
    get_active_cash_session, get_cash_session_access, get_cash_session_report,
    get_pending_checks_for_session, is_privileged_cash_role, list_cash_session_movements,
    list_recent_cash_sessions, list_register_assignments_for_site, open_cash_session_tx,
    record_manual_cash_movement_tx,
};
use pv_db::ensure_tenant_site;
use pv_db::idempotency::update_operation_summary;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, JournalEffect, begin_critical_command, finish_critical_command_err,
    finish_critical_command_ok, publishes_public_event,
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPendingChecksInput {
    session_id: Option<String>,
}

pub async fn pending_checks(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: Option<RawPendingChecksInput> = match raw_input {
        None | Some(Value::Null) => None,
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => Some(i),
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid pendingChecks input: {err}"),
                )));
            }
        },
    };
    let session_id = parsed.and_then(|p| p.session_id);
    if session_id.as_deref() == Some("") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "sessionId cannot be empty",
        )
        .with_zod_field_error("sessionId", "sessionId cannot be empty")));
    }

    let (user, tenant_id) = match require_tenant(&state.db, ctx, "cashSessions.pendingChecks", None)
    {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let Some(site_id) = ctx.site_id.clone() else {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(
            serde_json::to_value(PendingChecksResult::default()).unwrap_or(Value::Null),
        )));
    };

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<PendingChecksResult, TrpcError> {
            let resolved_id = if let Some(ref sid) = session_id {
                let target = get_cash_session_access(conn, &tenant_id, sid)?;
                if let Some(ref target) = target
                    && let Some(ref paired) = paired_site_id
                    && target.site_id != *paired
                {
                    return Err(TrpcError::new(
                        TrpcCode::Forbidden,
                        "This paired terminal is confined to its assigned site",
                    )
                    .with_error_code("DEVICE_SITE_CONFINEMENT"));
                }
                let privileged = is_privileged_cash_role(Some(user.role.as_str()));
                match target {
                    Some(t) if t.site_id == site_id && (privileged || t.cashier_id == user.id) => {
                        Some(sid.clone())
                    }
                    _ => None,
                }
            } else {
                pv_db::cash_sessions::get_active_cash_session_id(
                    conn, &tenant_id, &site_id, &user.id,
                )?
            };

            let Some(id) = resolved_id else {
                return Ok(PendingChecksResult::default());
            };
            Ok(get_pending_checks_for_session(conn, &tenant_id, &id)?)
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

pub async fn register_assignments(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_tenant(&state.db, ctx, "cashSessions.registerAssignments", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let Some(site_id) = ctx.site_id.clone() else {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(Value::Array(Vec::new()))));
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items =
            db.with_conn(|conn| list_register_assignments_for_site(conn, &tenant_id, &site_id))?;
        let val = serde_json::to_value(items)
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawOpenCashSessionInput {
    #[serde(default = "default_register_name")]
    register_name: String,
    opening_float: f64,
    #[serde(default)]
    denominations: Vec<CashSessionDenomination>,
}

fn default_register_name() -> String {
    "Main register".to_string()
}

fn validate_denominations_schema(
    denominations: &[CashSessionDenomination],
) -> Result<(), TrpcError> {
    if denominations.len() > 100 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "At most 100 denominations are allowed",
        )
        .with_zod_field_error("denominations", "At most 100 denominations are allowed"));
    }
    for denom in denominations {
        if !denom.value.is_finite() || denom.value <= 0.0 {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Denomination value must be greater than zero",
            )
            .with_zod_field_error(
                "denominations",
                "Denomination value must be greater than zero",
            ));
        }
        if denom.count < 0 {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Denomination count cannot be negative",
            )
            .with_zod_field_error("denominations", "Denomination count cannot be negative"));
        }
    }
    Ok(())
}

pub async fn open(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "cashSessions.open", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Cashier, manager, or admin role required",
        )));
    }

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: RawOpenCashSessionInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid open cash session input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Open cash session input is required",
            )));
        }
    };

    let register_name = parsed.register_name.trim().to_string();
    let name_len = register_name.chars().count();
    if !(1..=80).contains(&name_len) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Register name must be between 1 and 80 characters",
        )
        .with_zod_field_error(
            "registerName",
            "Register name must be between 1 and 80 characters",
        )));
    }
    if !parsed.opening_float.is_finite() || parsed.opening_float < 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Opening float cannot be negative",
        )
        .with_zod_field_error("openingFloat", "Opening float cannot be negative")));
    }
    if let Err(err) = validate_denominations_schema(&parsed.denominations) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let opening_float = parsed.opening_float;
    let denominations = parsed.denominations;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "cashSessions.open",
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(active) => active,
        };

        let Some(ref site_id) = ctx_clone.site_id else {
            let err = TrpcError::new(
                TrpcCode::BadRequest,
                "An active site is required before opening a cash session",
            )
            .with_error_code("CASH_SESSION_SITE_REQUIRED");
            finish_critical_command_err(&db, &tenant_id, "cashSessions.open", &cmd, &err);
            return Err(err);
        };

        let write_res = db.with_conn(|conn| {
            open_cash_session_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                site_id,
                &user.id,
                Some(user.role.as_str()),
                &register_name,
                opening_float,
                &denominations,
                Some(&cmd.envelope.operation_id),
            )
        });

        match write_res {
            Ok(outcome) => {
                let mut val = serde_json::to_value(&outcome.record)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert(
                        "attendanceShiftStarted".to_string(),
                        Value::Bool(outcome.attendance_shift_started),
                    );
                }

                let mut effects = vec![
                    JournalEffect {
                        kind: "session_open",
                        resource_type: "cash_sessions",
                        resource_id: outcome.record.id.clone(),
                        effect_data: Some(json!({
                            "siteId": site_id,
                            "registerName": outcome.register_name,
                            "openingFloat": outcome.opening_float,
                            "employeeShiftId": outcome.employee_shift_id,
                            "attendanceShiftStarted": outcome.attendance_shift_started,
                        })),
                    },
                    JournalEffect {
                        kind: "audit_log",
                        resource_type: "audit_logs",
                        resource_id: outcome.audit_log_id,
                        effect_data: Some(json!({ "action": "cash_session.open" })),
                    },
                ];
                if let Some(shift_audit) = outcome.employee_shift_audit_log_id {
                    effects.push(JournalEffect {
                        kind: "audit_log",
                        resource_type: "audit_logs",
                        resource_id: shift_audit,
                        effect_data: Some(json!({ "action": "employee_shift.clock_in" })),
                    });
                }
                for sup_id in outcome.superseded_audit_log_ids {
                    effects.push(JournalEffect {
                        kind: "audit_log",
                        resource_type: "audit_logs",
                        resource_id: sup_id,
                        effect_data: Some(json!({ "action": "cash_session.handoff_superseded" })),
                    });
                }

                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "cashSessions.open",
                    &cmd,
                    &val,
                    &effects,
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let trpc_err = match err {
                    OpenCashSessionError::SiteRequired { site_id: sid } => {
                        let e = TrpcError::new(
                            TrpcCode::BadRequest,
                            "An active site is required before opening a cash session",
                        )
                        .with_error_code("CASH_SESSION_SITE_REQUIRED");
                        match sid {
                            Some(s) => e.with_details(json!({ "siteId": s })),
                            None => e,
                        }
                    }
                    OpenCashSessionError::OpeningFloatInvalid { opening_float: f } => {
                        TrpcError::new(
                            TrpcCode::BadRequest,
                            "Opening float must be zero or greater",
                        )
                        .with_error_code("CASH_SESSION_OPENING_FLOAT_INVALID")
                        .with_details(json!({ "openingFloat": f }))
                    }
                    OpenCashSessionError::OpeningFloatMismatch {
                        opening_float: f,
                        counted_total,
                    } => TrpcError::new(
                        TrpcCode::BadRequest,
                        "Opening float must match the denomination count total",
                    )
                    .with_error_code("CASH_SESSION_OPENING_FLOAT_MISMATCH")
                    .with_details(json!({
                        "openingFloat": f,
                        "countedTotal": counted_total,
                    })),
                    OpenCashSessionError::AlreadyOpenForCashier {
                        register_name,
                        opened_at,
                    } => TrpcError::new(
                        TrpcCode::BadRequest,
                        "This cashier already has an open cash session for the active site",
                    )
                    .with_error_code("CASH_SESSION_ALREADY_OPEN_FOR_CASHIER")
                    .with_details(json!({
                        "registerName": register_name,
                        "openedAt": opened_at,
                    })),
                    OpenCashSessionError::AlreadyOpenForRegister {
                        register_name,
                        cashier_id,
                        opened_at,
                    } => TrpcError::new(
                        TrpcCode::BadRequest,
                        "The selected register already has an open cash session",
                    )
                    .with_error_code("CASH_SESSION_ALREADY_OPEN_FOR_REGISTER")
                    .with_details(json!({
                        "registerName": register_name,
                        "cashierId": cashier_id,
                        "openedAt": opened_at,
                    })),
                    OpenCashSessionError::ShiftSiteMismatch {
                        shift_id,
                        shift_site_id,
                        shift_site_name,
                        requested_site_id,
                        requested_site_name,
                    } => TrpcError::new(
                        TrpcCode::Conflict,
                        "Clock out at the other site before opening this register.",
                    )
                    .with_error_code("CASH_SESSION_SHIFT_SITE_MISMATCH")
                    .with_details(json!({
                        "shiftId": shift_id,
                        "shiftSiteId": shift_site_id,
                        "shiftSiteName": shift_site_name,
                        "requestedSiteId": requested_site_id,
                        "requestedSiteName": requested_site_name,
                    })),
                    OpenCashSessionError::EmployeeBreakActive {
                        break_id,
                        shift_id,
                        started_at,
                    } => TrpcError::new(
                        TrpcCode::Conflict,
                        "End the active break before opening a register.",
                    )
                    .with_error_code("CASH_SESSION_EMPLOYEE_BREAK_ACTIVE")
                    .with_details(json!({
                        "breakId": break_id,
                        "shiftId": shift_id,
                        "startedAt": started_at,
                    })),
                    OpenCashSessionError::LoadFailed { session_id } => TrpcError::new(
                        TrpcCode::InternalServerError,
                        "Failed to load the created cash session",
                    )
                    .with_error_code("CASH_SESSION_LOAD_FAILED")
                    .with_details(json!({
                        "tenantId": tenant_id,
                        "sessionId": session_id,
                        "operation": "open",
                    })),
                    OpenCashSessionError::Db(db_err) => TrpcError::from(db_err),
                };
                finish_critical_command_err(&db, &tenant_id, "cashSessions.open", &cmd, &trpc_err);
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCloseCashSessionInput {
    actual_count: f64,
    #[serde(default)]
    denominations: Vec<CashSessionDenomination>,
}

pub async fn close(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "cashSessions.close", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Cashier, manager, or admin role required",
        )));
    }

    match publishes_public_event(&state.db, &tenant_id) {
        Ok(false) => {}
        Ok(true) => return ProcedureOutcome::FallbackToFastify,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    }

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: RawCloseCashSessionInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid close cash session input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Close cash session input is required",
            )));
        }
    };

    if !parsed.actual_count.is_finite() || parsed.actual_count < 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Closing count cannot be negative",
        )
        .with_zod_field_error("actualCount", "Closing count cannot be negative")));
    }
    if let Err(err) = validate_denominations_schema(&parsed.denominations) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let actual_count = parsed.actual_count;
    let denominations = parsed.denominations;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "cashSessions.close",
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(active) => active,
        };

        let Some(ref site_id) = ctx_clone.site_id else {
            let err = TrpcError::new(
                TrpcCode::BadRequest,
                "An active site is required before closing a cash session",
            )
            .with_error_code("CASH_SESSION_SITE_REQUIRED");
            finish_critical_command_err(&db, &tenant_id, "cashSessions.close", &cmd, &err);
            return Err(err);
        };

        let write_res = db.with_conn(|conn| {
            close_cash_session_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                site_id,
                &user.id,
                Some(user.role.as_str()),
                actual_count,
                &denominations,
                Some(&cmd.envelope.operation_id),
            )
        });

        match write_res {
            Ok(outcome) => {
                let val = serde_json::to_value(&outcome.record)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;

                let summary = json!({
                    "cashSessionId": outcome.record.id,
                    "siteId": outcome.record.site_id,
                    "expectedCashBalance": outcome.expected_balance_at_close,
                    "countedCashBalance": outcome.actual_count,
                    "overShortAmount": outcome.over_short,
                    "openedAt": outcome.record.opened_at,
                    "currencyCode": outcome.currency_code,
                });
                let _ = db.with_conn(|conn| {
                    update_operation_summary(conn, &cmd.operation_event_id, &summary)
                });

                let mut effects = vec![
                    JournalEffect {
                        kind: "session_close",
                        resource_type: "cash_sessions",
                        resource_id: outcome.record.id.clone(),
                        effect_data: Some(json!({
                            "overShort": outcome.over_short,
                            "expectedBalance": outcome.expected_balance_at_close,
                            "actualCount": outcome.actual_count,
                        })),
                    },
                    JournalEffect {
                        kind: "audit_log",
                        resource_type: "audit_logs",
                        resource_id: outcome.audit_log_id,
                        effect_data: Some(json!({ "action": "cash_session.close" })),
                    },
                ];
                if outcome.pending.pending_fiscal_documents > 0 {
                    effects.push(JournalEffect {
                        kind: "pending_warning",
                        resource_type: "cash_sessions",
                        resource_id: outcome.record.id.clone(),
                        effect_data: Some(json!({
                            "category": "fiscal",
                            "count": outcome.pending.pending_fiscal_documents,
                            "samples": outcome.pending.fiscal_samples,
                        })),
                    });
                }
                if outcome.pending.pending_payment_sales > 0 {
                    effects.push(JournalEffect {
                        kind: "pending_warning",
                        resource_type: "cash_sessions",
                        resource_id: outcome.record.id.clone(),
                        effect_data: Some(json!({
                            "category": "payment",
                            "count": outcome.pending.pending_payment_sales,
                            "samples": outcome.pending.payment_samples,
                        })),
                    });
                }

                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "cashSessions.close",
                    &cmd,
                    &val,
                    &effects,
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let trpc_err = match err {
                    CloseCashSessionError::SessionRequired => TrpcError::new(
                        TrpcCode::BadRequest,
                        "An open cash session is required before closing the register",
                    )
                    .with_error_code("CASH_SESSION_REQUIRED"),
                    CloseCashSessionError::SessionAlreadyClosed { session_id } => {
                        TrpcError::new(TrpcCode::Conflict, "This cash session is already closed")
                            .with_error_code("CASH_SESSION_REQUIRED")
                            .with_details(json!({ "sessionId": session_id }))
                    }
                    CloseCashSessionError::CountInvalid { actual_count: c } => TrpcError::new(
                        TrpcCode::BadRequest,
                        "Closing count must be zero or greater",
                    )
                    .with_error_code("CASH_SESSION_COUNT_INVALID")
                    .with_details(json!({ "actualCount": c })),
                    CloseCashSessionError::CountMismatch {
                        actual_count: c,
                        counted_total,
                    } => TrpcError::new(
                        TrpcCode::BadRequest,
                        "Closing count must match the denomination count total",
                    )
                    .with_error_code("CASH_SESSION_COUNT_MISMATCH")
                    .with_details(json!({
                        "actualCount": c,
                        "countedTotal": counted_total,
                    })),
                    CloseCashSessionError::LoadFailed { session_id } => TrpcError::new(
                        TrpcCode::InternalServerError,
                        "Failed to load the closed cash session",
                    )
                    .with_error_code("CASH_SESSION_LOAD_FAILED")
                    .with_details(json!({
                        "tenantId": tenant_id,
                        "sessionId": session_id,
                        "operation": "close",
                    })),
                    CloseCashSessionError::Db(db_err) => TrpcError::from(db_err),
                };
                finish_critical_command_err(&db, &tenant_id, "cashSessions.close", &cmd, &trpc_err);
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
