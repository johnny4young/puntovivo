//! Remaining cash-session procedures completing 100% native coverage of `cashSessions`:
//! `cashSessions.{myPace,mySigner,myShiftSummary,pace,dayCloseSummary,pendingHandoffs,startHandoff,receiveHandoff,explainDifference,submitCashierClosingNote}`.

use pv_db::auth::{check_staff_pin, register_staff_pin_failure, register_staff_pin_success};
use pv_db::cash_handoffs::{
    CASH_DIFFERENCE_REASONS, CASH_HANDOFF_RECEIVE_MODES, CashHandoffError, ReceiveHandoffTxArgs,
    StartHandoffTxArgs, explain_cash_difference_tx, list_pending_cash_handoffs,
    precheck_receive_handoff, read_staff_pin_hash, receive_cash_handoff_tx, start_cash_handoff_tx,
    submit_cashier_closing_note_tx, validate_handoff_recipient,
};
use pv_db::cash_session_reports::{
    DayCloseSummaryError, compute_cashier_pace_hud, compute_cashier_pace_timing,
    compute_day_close_summary, compute_shift_summary,
};
use pv_db::cash_sessions::{
    CashSessionDenomination, CloseCashSessionError, OpenCashSessionError, is_privileged_cash_role,
};
use pv_db::idempotency::update_operation_summary;
use pv_db::locale::resolve_tenant_locale;
use pv_db::manager_approvals::has_approval_push_subscriber;
use pv_db::{ensure_tenant_site, now_epoch_ms, now_iso_utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, JournalEffect, begin_critical_command, finish_critical_command_err,
    finish_critical_command_ok, publishes_public_event,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};
use crate::security::{argon2_slot, dummy_staff_pin_hash_blocking, verify_password_blocking};

const STAFF_PIN_DOMAIN: &str = "puntovivo:staff-pin:v1:";

fn require_role(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    requested_site_id: Option<&str>,
    allowed: &[&str],
    msg: &'static str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site_id)?;
    if !allowed.contains(&user.role.as_str()) {
        return Err(TrpcError::new(TrpcCode::Forbidden, msg));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn is_valid_staff_pin(pin: &str) -> bool {
    pin.len() == 6 && pin.bytes().all(|b| b.is_ascii_digit())
}

fn validate_denominations(denoms: &[CashSessionDenomination]) -> Result<(), TrpcError> {
    if denoms.len() > 100 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "At most 100 denominations are allowed",
        ));
    }
    for d in denoms {
        if !d.value.is_finite() || d.value <= 0.0 || d.count < 0 {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid cash denomination value or count",
            ));
        }
    }
    Ok(())
}

fn broadcast_operations_invalidated(state: &AppState, tenant_id: &str) {
    state.sse.broadcast(
        "companion.invalidated",
        &json!({
            "scope": "operations",
            "changedAt": now_iso_utc(),
        }),
        tenant_id,
        None,
    );
}

fn map_open_err(err: OpenCashSessionError, tenant_id: &str) -> TrpcError {
    match err {
        OpenCashSessionError::SiteRequired { site_id } => TrpcError::new(
            TrpcCode::BadRequest,
            "An active site is required to open a cash session",
        )
        .with_error_code("CASH_SESSION_SITE_REQUIRED")
        .with_details(json!({ "siteId": site_id })),
        OpenCashSessionError::OpeningFloatInvalid { opening_float } => TrpcError::new(
            TrpcCode::BadRequest,
            "Opening float must be zero or greater",
        )
        .with_error_code("CASH_SESSION_OPENING_FLOAT_INVALID")
        .with_details(json!({ "openingFloat": opening_float })),
        OpenCashSessionError::OpeningFloatMismatch {
            opening_float,
            counted_total,
        } => TrpcError::new(
            TrpcCode::BadRequest,
            "Opening float must match the denomination count total",
        )
        .with_error_code("CASH_SESSION_OPENING_FLOAT_MISMATCH")
        .with_details(json!({
            "openingFloat": opening_float,
            "countedTotal": counted_total,
        })),
        OpenCashSessionError::AlreadyOpenForCashier {
            register_name,
            opened_at,
        } => TrpcError::new(
            TrpcCode::BadRequest,
            "You already have an open cash session for this site",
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
        OpenCashSessionError::Db(e) => TrpcError::from(e),
    }
}

fn map_close_err(err: CloseCashSessionError, tenant_id: &str) -> TrpcError {
    match err {
        CloseCashSessionError::SessionRequired => {
            TrpcError::new(TrpcCode::BadRequest, "An open cash session is required")
                .with_error_code("CASH_SESSION_REQUIRED")
        }
        CloseCashSessionError::SessionAlreadyClosed { session_id } => {
            TrpcError::new(TrpcCode::Conflict, "This cash session is already closed")
                .with_error_code("CASH_SESSION_REQUIRED")
                .with_details(json!({ "sessionId": session_id }))
        }
        CloseCashSessionError::CountInvalid { actual_count } => TrpcError::new(
            TrpcCode::BadRequest,
            "Closing count must be zero or greater",
        )
        .with_error_code("CASH_SESSION_COUNT_INVALID")
        .with_details(json!({ "actualCount": actual_count })),
        CloseCashSessionError::CountMismatch {
            actual_count,
            counted_total,
        } => TrpcError::new(
            TrpcCode::BadRequest,
            "Closing count must match the denomination count total",
        )
        .with_error_code("CASH_SESSION_COUNT_MISMATCH")
        .with_details(json!({
            "actualCount": actual_count,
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
        CloseCashSessionError::Db(e) => TrpcError::from(e),
    }
}

fn map_handoff_err(err: CashHandoffError, tenant_id: &str) -> TrpcError {
    match err {
        CashHandoffError::BadRequest {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        CashHandoffError::Forbidden {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        CashHandoffError::NotFound {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        CashHandoffError::Conflict {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        CashHandoffError::Internal {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::InternalServerError, message).with_error_code(error_code),
        CashHandoffError::Open(e) => map_open_err(e, tenant_id),
        CashHandoffError::Close(e) => map_close_err(e, tenant_id),
        CashHandoffError::Db(e) => TrpcError::from(e),
    }
}

/// Shared staff PIN signer for `startHandoff` and `receiveHandoff`.
/// Returns `"session"` or `"pin"` matching `signAsActor` in `handoffs.ts`.
async fn sign_handoff_as_actor(
    db: &pv_db::DbPool,
    tenant_id: &str,
    user_id: &str,
    pin: Option<&str>,
) -> Result<&'static str, TrpcError> {
    let db_r = db.clone();
    let tid = tenant_id.to_string();
    let uid = user_id.to_string();
    let has_pin_input = pin.is_some();

    let stored_hash = tokio::task::spawn_blocking(move || -> Result<Option<String>, TrpcError> {
        db_r.with_conn(|conn| -> Result<Option<String>, TrpcError> {
            let hash = read_staff_pin_hash(conn, &tid, &uid)?;
            if hash.is_some() && !has_pin_input {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Enter your staff PIN to sign the handoff",
                )
                .with_error_code("CASH_HANDOFF_PIN_REQUIRED"));
            }
            if has_pin_input
                && let Some(rl) = check_staff_pin(conn, &tid, &uid, &uid, now_epoch_ms())?
            {
                return Err(TrpcError::new(
                    TrpcCode::TooManyRequests,
                    format!(
                        "Too many credential attempts. Try again in {} seconds.",
                        rl.seconds_until_reset
                    ),
                )
                .with_error_code("AUTH_RATE_LIMIT_EXCEEDED")
                .with_details(json!({
                    "kind": rl.kind,
                    "max": rl.max,
                    "secondsUntilReset": rl.seconds_until_reset,
                })));
            }
            Ok(hash)
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")))??;

    let Some(pin_str) = pin else {
        // Both stored_hash and pin are None -> session signature.
        return Ok("session");
    };

    let slot = argon2_slot().await;
    let credential = format!("{STAFF_PIN_DOMAIN}{pin_str}");
    let verify_hash = stored_hash.clone();
    let matched = tokio::task::spawn_blocking(move || {
        let hash_ref = match verify_hash.as_deref() {
            Some(h) => h,
            None => dummy_staff_pin_hash_blocking(),
        };
        verify_password_blocking(&slot, hash_ref, &credential)
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")))?;

    let db_w = db.clone();
    let tid = tenant_id.to_string();
    let uid = user_id.to_string();
    let ok = stored_hash.is_some() && matched;
    tokio::task::spawn_blocking(move || -> Result<(), TrpcError> {
        db_w.with_conn(|conn| -> Result<(), TrpcError> {
            if ok {
                register_staff_pin_success(conn, &tid, &uid)?;
                Ok(())
            } else {
                register_staff_pin_failure(conn, &tid, &uid, &uid, now_epoch_ms())?;
                Err(
                    TrpcError::new(TrpcCode::Forbidden, "The staff PIN does not match")
                        .with_error_code("CASH_HANDOFF_PIN_INVALID"),
                )
            }
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")))??;

    Ok("pin")
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OptionalSiteInput {
    site_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DayCloseSummaryInput {
    session_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartHandoffInput {
    actual_count: f64,
    #[serde(default)]
    denominations: Vec<CashSessionDenomination>,
    note: Option<String>,
    to_cashier_id: Option<String>,
    pin: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReceiveHandoffInput {
    handoff_id: String,
    mode: String,
    count: f64,
    #[serde(default)]
    denominations: Vec<CashSessionDenomination>,
    pin: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExplainDifferenceInput {
    session_id: String,
    reason: String,
    note: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubmitClosingNoteInput {
    session_id: String,
    note: String,
}

pub async fn my_pace(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "cashSessions.myPace",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: OptionalSiteInput = match raw_input {
        None | Some(Value::Null) => OptionalSiteInput::default(),
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid myPace input: {e}"),
                )));
            }
        },
    };
    if let Some(ref req_site) = parsed.site_id
        && let Err(err) = require_tenant(&state.db, ctx, "cashSessions.myPace", Some(req_site))
    {
        return ProcedureOutcome::Handled(Err(err));
    }

    let explicit_site = parsed.site_id.clone();
    let Some(site_id) = parsed.site_id.or_else(|| ctx.site_id.clone()) else {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(Value::Null)));
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if explicit_site.is_some() && !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            Ok(compute_cashier_pace_timing(
                conn, &tenant_id, &site_id, &user.id,
            )?)
        })?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn my_signer(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "cashSessions.mySigner",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let has_pin = db
            .with_conn(|conn| read_staff_pin_hash(conn, &tenant_id, &user.id))?
            .is_some();
        Ok(ProcedureOutput::ok(json!({ "hasPin": has_pin })))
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

pub async fn my_shift_summary(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "cashSessions.myShiftSummary",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: OptionalSiteInput = match raw_input {
        None | Some(Value::Null) => OptionalSiteInput::default(),
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid myShiftSummary input: {e}"),
                )));
            }
        },
    };
    if let Some(ref req_site) = parsed.site_id
        && let Err(err) = require_tenant(
            &state.db,
            ctx,
            "cashSessions.myShiftSummary",
            Some(req_site),
        )
    {
        return ProcedureOutcome::Handled(Err(err));
    }

    let explicit_site = parsed.site_id.clone();
    let Some(site_id) = parsed.site_id.or_else(|| ctx.site_id.clone()) else {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(Value::Null)));
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if explicit_site.is_some() && !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            Ok(compute_shift_summary(conn, &tenant_id, &site_id, &user.id)?)
        })?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn pace(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "cashSessions.pace", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let Some(site_id) = ctx.site_id.clone() else {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(Value::Null)));
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out =
            db.with_conn(|conn| compute_cashier_pace_hud(conn, &tenant_id, &site_id, &user.id))?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn day_close_summary(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "cashSessions.dayCloseSummary",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: DayCloseSummaryInput = match raw_input {
        Some(v) => match serde_json::from_value::<DayCloseSummaryInput>(v) {
            Ok(p) if !p.session_id.is_empty() => p,
            Ok(_) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "sessionId is required",
                )));
            }
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid dayCloseSummary input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid dayCloseSummary input",
            )));
        }
    };

    let db = state.db.clone();
    let privileged = is_privileged_cash_role(Some(&user.role));
    let session_id = parsed.session_id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            let locale = resolve_tenant_locale(conn, &tenant_id)?;
            compute_day_close_summary(
                conn,
                &tenant_id,
                &session_id,
                &user.id,
                privileged,
                privileged,
                &locale.timezone,
            )
            .map_err(|err| match err {
                DayCloseSummaryError::NotFound { session_id } => {
                    TrpcError::new(TrpcCode::NotFound, "Cash session not found for this tenant")
                        .with_error_code("CASH_SESSION_NOT_FOUND")
                        .with_details(json!({ "sessionId": session_id }))
                }
                DayCloseSummaryError::NotClosed { session_id } => TrpcError::new(
                    TrpcCode::BadRequest,
                    "The day-close summary is only available for a closed session",
                )
                .with_error_code("CASH_SESSION_NOT_CLOSED")
                .with_details(json!({ "sessionId": session_id })),
                DayCloseSummaryError::Db(e) => TrpcError::from(e),
            })
        })?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn pending_handoffs(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "cashSessions.pendingHandoffs",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let Some(site_id) = ctx.site_id.clone() else {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(Value::Array(Vec::new()))));
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| list_pending_cash_handoffs(conn, &tenant_id, &site_id))?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn start_handoff(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "cashSessions.startHandoff",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    match publishes_public_event(&state.db, &tenant_id) {
        Ok(true) => return ProcedureOutcome::FallbackToFastify,
        Ok(false) => {}
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    }
    match state
        .db
        .with_conn(|conn| has_approval_push_subscriber(conn, &tenant_id, &user.id))
    {
        Ok(true) => return ProcedureOutcome::FallbackToFastify,
        Ok(false) => {}
        Err(err) => return ProcedureOutcome::Handled(Err(TrpcError::from(err))),
    }

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: StartHandoffInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid startHandoff input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid startHandoff input",
            )));
        }
    };
    if !parsed.actual_count.is_finite() || parsed.actual_count < 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Closing count cannot be negative",
        )));
    }
    if let Err(err) = validate_denominations(&parsed.denominations) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let note = parsed.note.map(|n| n.trim().to_string());
    if let Some(ref n) = note
        && n.chars().count() > 500
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Handoff note must be 500 characters or fewer",
        )));
    }
    if let Some(ref target_id) = parsed.to_cashier_id
        && target_id.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "toCashierId must not be empty",
        )));
    }
    let pin = match parsed.pin {
        Some(p) => {
            let trimmed = p.trim().to_string();
            if !is_valid_staff_pin(&trimmed) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Staff PIN must contain exactly 6 digits",
                )));
            }
            Some(trimmed)
        }
        None => None,
    };

    // Phase 1: reserve critical command + validate optional recipient.
    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let user_clone = user.clone();
    let tid_p1 = tenant_id.clone();
    let to_cashier_p1 = parsed.to_cashier_id.clone();

    enum StartGate {
        Cached(Value),
        Proceed(Box<crate::envelope::ActiveCommand>),
    }

    let gate = tokio::task::spawn_blocking(move || -> Result<StartGate, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user_clone,
            &tid_p1,
            "cashSessions.startHandoff",
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(v) => return Ok(StartGate::Cached(v)),
            CriticalCommandGate::Proceed(c) => c,
        };
        if let Some(ref target_id) = to_cashier_p1
            && let Err(err) = db
                .with_conn(|conn| {
                    validate_handoff_recipient(conn, &tid_p1, &user_clone.id, target_id)
                })
                .map_err(|e| map_handoff_err(e, &tid_p1))
        {
            finish_critical_command_err(&db, &tid_p1, "cashSessions.startHandoff", &cmd, &err);
            return Err(err);
        }
        Ok(StartGate::Proceed(Box::new(cmd)))
    })
    .await;

    let cmd = match gate {
        Ok(Ok(StartGate::Cached(v))) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(Ok(StartGate::Proceed(c))) => *c,
        Ok(Err(err)) => return ProcedureOutcome::Handled(Err(err)),
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                format!("task join: {e}"),
            )));
        }
    };

    // Phase 2: sign with staff PIN (or session if unenrolled).
    let signature = match sign_handoff_as_actor(&state.db, &tenant_id, &user.id, pin.as_deref())
        .await
    {
        Ok(sig) => sig,
        Err(err) => {
            let db_e = state.db.clone();
            let tid = tenant_id.clone();
            let err_c = err.clone();
            let _ = tokio::task::spawn_blocking(move || {
                finish_critical_command_err(&db_e, &tid, "cashSessions.startHandoff", &cmd, &err_c);
            })
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    // Phase 3: close cash session + insert handoff atomically.
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let site_id = ctx.site_id.clone();
    let tenant_for_sse = tenant_id.clone();
    let actual_count = parsed.actual_count;
    let denominations = parsed.denominations;
    let to_cashier_id = parsed.to_cashier_id;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let Some(site_id) = site_id.filter(|s| !s.trim().is_empty()) else {
            let err = TrpcError::new(
                TrpcCode::BadRequest,
                "An active site is required before closing a cash session",
            )
            .with_error_code("CASH_SESSION_SITE_REQUIRED");
            finish_critical_command_err(&db, &tenant_id, "cashSessions.startHandoff", &cmd, &err);
            return Err(err);
        };
        let tx_res = db
            .with_conn(|conn| {
                start_cash_handoff_tx(
                    conn,
                    anchor.as_ref(),
                    StartHandoffTxArgs {
                        tenant_id: &tenant_id,
                        site_id: &site_id,
                        actor_id: &user.id,
                        actor_role: Some(&user.role),
                        actual_count,
                        denominations: &denominations,
                        note: note.as_deref(),
                        to_cashier_id: to_cashier_id.as_deref(),
                        from_signature: signature,
                        operation_id: Some(&cmd.envelope.operation_id),
                    },
                )
            })
            .map_err(|e| map_handoff_err(e, &tenant_id));

        match tx_res {
            Ok(outcome) => {
                let val = serde_json::to_value(&outcome.handoff)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                let close = outcome.close_outcome;
                let summary = json!({
                    "cashSessionId": close.record.id,
                    "siteId": close.record.site_id,
                    "expectedCashBalance": close.expected_balance_at_close,
                    "countedCashBalance": close.actual_count,
                    "overShortAmount": close.over_short,
                    "openedAt": close.record.opened_at,
                    "currencyCode": close.currency_code,
                });
                let _ = db.with_conn(|conn| {
                    update_operation_summary(conn, &cmd.operation_event_id, &summary)
                });

                let mut effects = vec![
                    JournalEffect {
                        kind: "session_close",
                        resource_type: "cash_sessions",
                        resource_id: close.record.id.clone(),
                        effect_data: Some(json!({
                            "overShort": close.over_short,
                            "expectedBalance": close.expected_balance_at_close,
                            "actualCount": close.actual_count,
                        })),
                    },
                    JournalEffect {
                        kind: "audit_log",
                        resource_type: "audit_logs",
                        resource_id: close.audit_log_id,
                        effect_data: Some(json!({ "action": "cash_session.close" })),
                    },
                    JournalEffect {
                        kind: "audit_log",
                        resource_type: "audit_logs",
                        resource_id: outcome.handoff_audit_id,
                        effect_data: Some(json!({ "action": "cash_session.handoff" })),
                    },
                ];
                if close.pending.pending_fiscal_documents > 0 {
                    effects.push(JournalEffect {
                        kind: "pending_warning",
                        resource_type: "cash_sessions",
                        resource_id: close.record.id.clone(),
                        effect_data: Some(json!({
                            "category": "fiscal",
                            "count": close.pending.pending_fiscal_documents,
                            "samples": close.pending.fiscal_samples,
                        })),
                    });
                }
                if close.pending.pending_payment_sales > 0 {
                    effects.push(JournalEffect {
                        kind: "pending_warning",
                        resource_type: "cash_sessions",
                        resource_id: close.record.id.clone(),
                        effect_data: Some(json!({
                            "category": "payment",
                            "count": close.pending.pending_payment_sales,
                            "samples": close.pending.payment_samples,
                        })),
                    });
                }
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "cashSessions.startHandoff",
                    &cmd,
                    &val,
                    &effects,
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "cashSessions.startHandoff",
                    &cmd,
                    &err,
                );
                Err(err)
            }
        }
    })
    .await;

    match res {
        Ok(Ok(out)) => {
            broadcast_operations_invalidated(state, &tenant_for_sse);
            ProcedureOutcome::Handled(Ok(out))
        }
        Ok(Err(err)) => ProcedureOutcome::Handled(Err(err)),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn receive_handoff(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "cashSessions.receiveHandoff",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    match publishes_public_event(&state.db, &tenant_id) {
        Ok(true) => return ProcedureOutcome::FallbackToFastify,
        Ok(false) => {}
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    }
    match state
        .db
        .with_conn(|conn| has_approval_push_subscriber(conn, &tenant_id, &user.id))
    {
        Ok(true) => return ProcedureOutcome::FallbackToFastify,
        Ok(false) => {}
        Err(err) => return ProcedureOutcome::Handled(Err(TrpcError::from(err))),
    }

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: ReceiveHandoffInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid receiveHandoff input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid receiveHandoff input",
            )));
        }
    };
    if parsed.handoff_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Handoff id is required",
        )));
    }
    if !CASH_HANDOFF_RECEIVE_MODES.contains(&parsed.mode.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid receiveHandoff mode",
        )));
    }
    if !parsed.count.is_finite() || parsed.count < 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Drawer count cannot be negative",
        )));
    }
    if let Err(err) = validate_denominations(&parsed.denominations) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let pin = match parsed.pin {
        Some(p) => {
            let trimmed = p.trim().to_string();
            if !is_valid_staff_pin(&trimmed) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Staff PIN must contain exactly 6 digits",
                )));
            }
            Some(trimmed)
        }
        None => None,
    };

    // Phase 1: reserve critical command + pre-check handoff receivability and count total.
    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let user_clone = user.clone();
    let tid_p1 = tenant_id.clone();
    let hid_p1 = parsed.handoff_id.clone();
    let raw_count = parsed.count;
    let denoms_p1 = parsed.denominations.clone();

    enum RecvGate {
        Cached(Value),
        Ready {
            cmd: Box<crate::envelope::ActiveCommand>,
            site_id: String,
            register_name: String,
            counted_total: f64,
        },
    }

    let gate = tokio::task::spawn_blocking(move || -> Result<RecvGate, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user_clone,
            &tid_p1,
            "cashSessions.receiveHandoff",
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(v) => return Ok(RecvGate::Cached(v)),
            CriticalCommandGate::Proceed(c) => c,
        };
        let Some(site_id) = ctx_clone
            .site_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string)
        else {
            let err = TrpcError::new(
                TrpcCode::BadRequest,
                "An active site is required for a register handoff",
            )
            .with_error_code("CASH_SESSION_SITE_REQUIRED");
            finish_critical_command_err(&db, &tid_p1, "cashSessions.receiveHandoff", &cmd, &err);
            return Err(err);
        };
        match db
            .with_conn(|conn| {
                precheck_receive_handoff(
                    conn,
                    &tid_p1,
                    &site_id,
                    &user_clone.id,
                    &hid_p1,
                    raw_count,
                    &denoms_p1,
                )
            })
            .map_err(|e| map_handoff_err(e, &tid_p1))
        {
            Ok((target, counted_total)) => Ok(RecvGate::Ready {
                cmd: Box::new(cmd),
                site_id,
                register_name: target.register_name,
                counted_total,
            }),
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tid_p1,
                    "cashSessions.receiveHandoff",
                    &cmd,
                    &err,
                );
                Err(err)
            }
        }
    })
    .await;

    let (cmd, site_id, register_name, counted_total) = match gate {
        Ok(Ok(RecvGate::Cached(v))) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(Ok(RecvGate::Ready {
            cmd,
            site_id,
            register_name,
            counted_total,
        })) => (*cmd, site_id, register_name, counted_total),
        Ok(Err(err)) => return ProcedureOutcome::Handled(Err(err)),
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                format!("task join: {e}"),
            )));
        }
    };

    // Phase 2: sign with staff PIN (or session if unenrolled).
    let signature =
        match sign_handoff_as_actor(&state.db, &tenant_id, &user.id, pin.as_deref()).await {
            Ok(sig) => sig,
            Err(err) => {
                let db_e = state.db.clone();
                let tid = tenant_id.clone();
                let err_c = err.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    finish_critical_command_err(
                        &db_e,
                        &tid,
                        "cashSessions.receiveHandoff",
                        &cmd,
                        &err_c,
                    );
                })
                .await;
                return ProcedureOutcome::Handled(Err(err));
            }
        };

    // Phase 3: open receiver session + reassign drafts + mark handoff received atomically.
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let tenant_for_sse = tenant_id.clone();
    let handoff_id = parsed.handoff_id;
    let mode = parsed.mode;
    let denominations = parsed.denominations;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let tx_res = db
            .with_conn(|conn| {
                receive_cash_handoff_tx(
                    conn,
                    anchor.as_ref(),
                    ReceiveHandoffTxArgs {
                        tenant_id: &tenant_id,
                        site_id: &site_id,
                        actor_id: &user.id,
                        actor_role: Some(&user.role),
                        handoff_id: &handoff_id,
                        register_name: &register_name,
                        mode: &mode,
                        count: counted_total,
                        denominations: &denominations,
                        to_signature: signature,
                        device_id: Some(&cmd.device_id),
                        idempotency_key: Some(&cmd.envelope.idempotency_key),
                        operation_id: Some(&cmd.envelope.operation_id),
                    },
                )
            })
            .map_err(|e| map_handoff_err(e, &tenant_id));

        match tx_res {
            Ok(outcome) => {
                let val = serde_json::to_value(&outcome.result)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                let mut effects = vec![
                    JournalEffect {
                        kind: "session_open",
                        resource_type: "cash_sessions",
                        resource_id: outcome.result.session.record.id.clone(),
                        effect_data: Some(json!({
                            "siteId": site_id,
                            "registerName": outcome.register_name,
                            "openingFloat": outcome.opening_float,
                            "employeeShiftId": outcome.employee_shift_id,
                            "attendanceShiftStarted": outcome.result.session.attendance_shift_started,
                        })),
                    },
                    JournalEffect {
                        kind: "audit_log",
                        resource_type: "audit_logs",
                        resource_id: outcome.open_audit_log_id,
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
                effects.push(JournalEffect {
                    kind: "audit_log",
                    resource_type: "audit_logs",
                    resource_id: outcome.receive_audit_log_id,
                    effect_data: Some(json!({ "action": "cash_session.handoff_receive" })),
                });
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "cashSessions.receiveHandoff",
                    &cmd,
                    &val,
                    &effects,
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "cashSessions.receiveHandoff",
                    &cmd,
                    &err,
                );
                Err(err)
            }
        }
    })
    .await;

    match res {
        Ok(Ok(out)) => {
            broadcast_operations_invalidated(state, &tenant_for_sse);
            ProcedureOutcome::Handled(Ok(out))
        }
        Ok(Err(err)) => ProcedureOutcome::Handled(Err(err)),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn explain_difference(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "cashSessions.explainDifference",
        None,
        &["manager", "admin"],
        "Only managers and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: ExplainDifferenceInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid explainDifference input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid explainDifference input",
            )));
        }
    };
    if parsed.session_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Session id is required",
        )));
    }
    if !CASH_DIFFERENCE_REASONS.contains(&parsed.reason.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid cash difference reason",
        )));
    }
    let note = parsed.note.map(|n| n.trim().to_string());
    if let Some(ref n) = note
        && n.chars().count() > 240
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Note must be 240 characters or fewer",
        )));
    }
    if parsed.reason == "other" && note.as_deref().map_or(0, |s| s.chars().count()) < 3 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Describe the difference when the reason is other",
        )));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let ctx_clone = ctx.clone();
    let session_id = parsed.session_id;
    let reason = parsed.reason;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "cashSessions.explainDifference",
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(v) => return Ok(ProcedureOutput::ok(v)),
            CriticalCommandGate::Proceed(c) => c,
        };

        let tx_res = db
            .with_conn(|conn| {
                explain_cash_difference_tx(
                    conn,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    &session_id,
                    &reason,
                    note.as_deref(),
                    Some(&cmd.envelope.operation_id),
                )
            })
            .map_err(|e| map_handoff_err(e, &tenant_id));

        match tx_res {
            Ok(out_val) => {
                let val = serde_json::to_value(&out_val)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "cashSessions.explainDifference",
                    &cmd,
                    &val,
                    &[],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "cashSessions.explainDifference",
                    &cmd,
                    &err,
                );
                Err(err)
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

pub async fn submit_cashier_closing_note(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "cashSessions.submitCashierClosingNote",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: SubmitClosingNoteInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid submitCashierClosingNote input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid submitCashierClosingNote input",
            )));
        }
    };
    if parsed.session_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Session id is required",
        )));
    }
    let note = parsed.note.trim().to_string();
    if note.chars().count() < 3 || note.chars().count() > 500 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Cashier closing note must be between 3 and 500 characters",
        )));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let ctx_clone = ctx.clone();
    let session_id = parsed.session_id;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "cashSessions.submitCashierClosingNote",
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(v) => return Ok(ProcedureOutput::ok(v)),
            CriticalCommandGate::Proceed(c) => c,
        };

        let tx_res = db
            .with_conn(|conn| {
                let lookup = cmd.lookup(&tenant_id, "cashSessions.submitCashierClosingNote");
                let identity = cmd.identity();
                submit_cashier_closing_note_tx(
                    conn,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    &session_id,
                    &note,
                    &cmd.envelope.operation_id,
                    &lookup,
                    &identity,
                    &cmd.reservation_id,
                    &cmd.request_hash,
                )
            })
            .map_err(|e| map_handoff_err(e, &tenant_id));

        match tx_res {
            Ok(out_val) => {
                let val = serde_json::to_value(&out_val)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "cashSessions.submitCashierClosingNote",
                    &cmd,
                    &val,
                    &[],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "cashSessions.submitCashierClosingNote",
                    &cmd,
                    &err,
                );
                Err(err)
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
