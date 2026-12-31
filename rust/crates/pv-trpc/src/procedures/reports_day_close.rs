//! Comprehensive day-close preview and immutable manager sign-off procedures:
//! - `reports.dayClose.preview`
//! - `reports.dayClose.signOff`

use chrono::NaiveDate;
use pv_db::auth::{check_staff_pin, register_staff_pin_failure, register_staff_pin_success};
use pv_db::reports::has_other_active_site;
use pv_db::reports_day_close::{
    DayCloseActionError, compute_comprehensive_day_close_report, has_day_sealed_push_subscriber,
    load_day_close_signer, sign_day_close_tx,
};
use pv_db::{now_epoch_ms, now_iso_utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, begin_critical_command_async, finish_critical_command_err_async,
    finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};
use crate::security::{
    argon2_slot, dummy_staff_pin_hash_blocking, is_valid_staff_pin, staff_pin_credential,
    verify_password_blocking,
};

fn require_manager_or_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn validate_calendar_day(date: &str) -> Result<(), TrpcError> {
    let ok = date.len() == 10
        && date.as_bytes()[4] == b'-'
        && date.as_bytes()[7] == b'-'
        && NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok();
    if !ok {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Expected a valid calendar day")
                .with_zod_field_error("date", "Expected a valid calendar day"),
        );
    }
    Ok(())
}

/// Validates SVG drawn signature path: `^M\d+(?:\.\d+)? \d+(?:\.\d+)?(?:[ML]\d+(?:\.\d+)? \d+(?:\.\d+)?)*$`
fn is_valid_signature_path(s: &str) -> bool {
    if s.is_empty() || s.len() > 24_000 {
        return false;
    }
    let bytes = s.as_bytes();
    let mut i = 0;
    let consume_number = |pos: &mut usize| -> bool {
        let start = *pos;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            *pos += 1;
        }
        if *pos == start {
            return false;
        }
        if *pos < bytes.len() && bytes[*pos] == b'.' {
            *pos += 1;
            let frac_start = *pos;
            while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
                *pos += 1;
            }
            if *pos == frac_start {
                return false;
            }
        }
        true
    };

    if bytes.get(i) != Some(&b'M') {
        return false;
    }
    i += 1;
    if !consume_number(&mut i) || bytes.get(i) != Some(&b' ') {
        return false;
    }
    i += 1;
    if !consume_number(&mut i) {
        return false;
    }

    while i < bytes.len() {
        if !matches!(bytes[i], b'M' | b'L') {
            return false;
        }
        i += 1;
        if !consume_number(&mut i) || bytes.get(i) != Some(&b' ') {
            return false;
        }
        i += 1;
        if !consume_number(&mut i) {
            return false;
        }
    }
    true
}

fn map_day_close_action_err(err: DayCloseActionError) -> TrpcError {
    match err {
        DayCloseActionError::InvalidCalendarDay => {
            TrpcError::new(TrpcCode::BadRequest, "Expected a valid calendar day")
                .with_zod_field_error("date", "Expected a valid calendar day")
        }
        DayCloseActionError::TenantTimezoneInvalid => TrpcError::new(
            TrpcCode::PreconditionFailed,
            "Tenant business timezone is unsupported",
        )
        .with_error_code("TENANT_TIMEZONE_INVALID"),
        DayCloseActionError::FutureDate { date, time_zone } => TrpcError::new(
            TrpcCode::BadRequest,
            "Cannot build a day-close report for a future date",
        )
        .with_error_code("DAY_CLOSE_FUTURE_DATE")
        .with_details(json!({ "date": date, "timeZone": time_zone })),
        DayCloseActionError::AlreadySigned { date, signoff_id } => {
            let mut details = serde_json::Map::new();
            details.insert("date".to_string(), json!(date));
            if let Some(sid) = signoff_id {
                details.insert("signoffId".to_string(), json!(sid));
            }
            TrpcError::new(
                TrpcCode::Conflict,
                "The business day already has an immutable manager sign-off",
            )
            .with_error_code("DAY_CLOSE_ALREADY_SIGNED")
            .with_details(Value::Object(details))
        }
        DayCloseActionError::SignerNotFound => TrpcError::new(
            TrpcCode::Unauthorized,
            "The authenticated signer no longer exists in this tenant",
        )
        .with_error_code("AUTH_USER_NOT_FOUND"),
        DayCloseActionError::NotReady { date, blockers } => TrpcError::new(
            TrpcCode::Conflict,
            "The day-close report still has blocking reconciliation items",
        )
        .with_error_code("DAY_CLOSE_NOT_READY")
        .with_details(json!({ "date": date, "blockers": blockers })),
        DayCloseActionError::Internal(msg) => TrpcError::new(TrpcCode::InternalServerError, msg),
        DayCloseActionError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Deserialize)]
struct RawDateInput {
    date: String,
}

pub async fn preview(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "reports.dayClose.preview") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: RawDateInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reports.dayClose.preview input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Expected YYYY-MM-DD",
            )
            .with_zod_field_error("date", "Expected YYYY-MM-DD")));
        }
    };
    if let Err(err) = validate_calendar_day(&parsed.date) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let audit_key = state.audit_anchor.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        if let Some(ref psid) = paired_site_id
            && db.with_conn(|conn| has_other_active_site(conn, &tenant_id, psid))?
        {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "A site-paired terminal cannot access tenant-wide operations across other sites",
            )
            .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
        }
        let (report, _) = db
            .with_conn(|conn| {
                compute_comprehensive_day_close_report(
                    conn,
                    &tenant_id,
                    &parsed.date,
                    audit_key.as_ref(),
                )
            })
            .map_err(map_day_close_action_err)?;
        let val = serde_json::to_value(report)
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
#[serde(tag = "method")]
enum RawDayCloseSignature {
    #[serde(rename = "pin")]
    Pin { pin: String },
    #[serde(rename = "drawn")]
    Drawn { path: String },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSignOffInput {
    date: String,
    attestation_accepted: bool,
    #[serde(default)]
    signature: Option<RawDayCloseSignature>,
}

pub async fn sign_off(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "reports.dayClose.signOff") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let raw_value = raw_input.unwrap_or(Value::Null);
    let parsed: RawSignOffInput = match serde_json::from_value(raw_value.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid reports.dayClose.signOff input: {err}"),
            )));
        }
    };
    if let Err(err) = validate_calendar_day(&parsed.date) {
        return ProcedureOutcome::Handled(Err(err));
    }
    if !parsed.attestation_accepted {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "attestationAccepted must be true",
        )
        .with_zod_field_error("attestationAccepted", "Expected true")));
    }

    let (sig_method, sig_pin, sig_path) = match parsed.signature {
        None => ("session", None, None),
        Some(RawDayCloseSignature::Pin { pin }) => {
            if !is_valid_staff_pin(&pin) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Expected 6-digit staff PIN",
                )
                .with_zod_field_error("signature.pin", "Expected 6-digit staff PIN")));
            }
            ("pin", Some(pin), None)
        }
        Some(RawDayCloseSignature::Drawn { path }) => {
            if !is_valid_signature_path(&path) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Expected signature path data",
                )
                .with_zod_field_error("signature.path", "Expected signature path data")));
            }
            ("drawn", None, Some(path))
        }
    };

    if let Some(ref psid) = ctx.paired_site_id {
        let db_check = state.db.clone();
        let tid_check = tenant_id.clone();
        let psid_check = psid.clone();
        let mismatch = tokio::task::spawn_blocking(move || {
            db_check.with_conn(|conn| has_other_active_site(conn, &tid_check, &psid_check))
        })
        .await;
        match mismatch {
            Ok(Ok(true)) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::Forbidden,
                    "A site-paired terminal cannot access tenant-wide operations across other sites",
                )
                .with_error_code("DEVICE_PAIRED_SITE_MISMATCH")));
            }
            Ok(Ok(false)) => {}
            Ok(Err(e)) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::InternalServerError,
                    format!("task join: {e}"),
                )));
            }
        }
    }

    // Fastify owns VAPID keys and delivers the `day_sealed` owner push notification.
    if state.proxy.is_some() {
        let db_push = state.db.clone();
        let tid_push = tenant_id.clone();
        let uid_push = user.id.clone();
        match tokio::task::spawn_blocking(move || {
            db_push.with_conn(|conn| has_day_sealed_push_subscriber(conn, &tid_push, &uid_push))
        })
        .await
        {
            Ok(Ok(true)) => return ProcedureOutcome::FallbackToFastify,
            Ok(Ok(false)) => {}
            Ok(Err(e)) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::InternalServerError,
                    format!("task join: {e}"),
                )));
            }
        }
    }

    let active = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "reports.dayClose.signOff",
        &raw_value,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(cmd)) => cmd,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let pin_slot = if sig_pin.is_some() {
        Some(argon2_slot().await)
    } else {
        None
    };

    let db = state.db.clone();
    let audit_key = state.audit_anchor.clone();
    let tenant_for_task = tenant_id.clone();
    let actor_id = user.id.clone();
    let date = parsed.date.clone();
    let active_for_task = active.clone();
    let op_id = active.envelope.operation_id.clone();

    let task_res = tokio::task::spawn_blocking(move || -> Result<Value, TrpcError> {
        let signer = db
            .with_conn(|conn| load_day_close_signer(conn, &tenant_for_task, &actor_id, &date))
            .map_err(map_day_close_action_err)?;

        if let (Some(pin), Some(slot)) = (sig_pin, pin_slot) {
            if let Some(rl) = db.with_conn(|conn| {
                check_staff_pin(
                    conn,
                    &tenant_for_task,
                    &signer.id,
                    &signer.id,
                    now_epoch_ms(),
                )
            })? {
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

            let credential = staff_pin_credential(&pin);
            let dummy = dummy_staff_pin_hash_blocking();
            let hash_ref = signer.staff_pin_hash.as_deref().unwrap_or(dummy);
            let matches = verify_password_blocking(&slot, hash_ref, &credential);
            if signer.staff_pin_hash.is_none() || !matches {
                db.with_conn(|conn| {
                    register_staff_pin_failure(
                        conn,
                        &tenant_for_task,
                        &signer.id,
                        &signer.id,
                        now_epoch_ms(),
                    )
                })?;
                return Err(
                    TrpcError::new(TrpcCode::Forbidden, "The staff PIN does not match")
                        .with_error_code("DAY_CLOSE_PIN_INVALID"),
                );
            }
            let _ =
                db.with_conn(|conn| register_staff_pin_success(conn, &tenant_for_task, &signer.id));
        }

        let out = db
            .with_conn(|conn| {
                sign_day_close_tx(
                    conn,
                    &tenant_for_task,
                    &signer,
                    &date,
                    &op_id,
                    sig_method,
                    sig_path.as_deref(),
                    audit_key.as_ref(),
                )
            })
            .map_err(map_day_close_action_err)?;
        let val = serde_json::to_value(out)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        finish_critical_command_ok(
            &db,
            &tenant_for_task,
            "reports.dayClose.signOff",
            &active_for_task,
            &val,
            &[],
        );
        Ok(val)
    })
    .await;

    match task_res {
        Ok(Ok(val)) => {
            state.sse.broadcast(
                "companion.invalidated",
                &json!({
                    "scope": "day_close",
                    "changedAt": now_iso_utc(),
                }),
                &tenant_id,
                None,
            );
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
        }
        Ok(Err(err)) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "reports.dayClose.signOff",
                active,
                &err,
            )
            .await;
            ProcedureOutcome::Handled(Err(err))
        }
        Err(e) => {
            let err = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "reports.dayClose.signOff",
                active,
                &err,
            )
            .await;
            ProcedureOutcome::Handled(Err(err))
        }
    }
}
