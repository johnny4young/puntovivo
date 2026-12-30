//! Companion PWA read-only snapshot procedure (`companion.snapshot`).

use pv_db::companion::{CompanionError, get_companion_snapshot};
use pv_db::modules::is_module_active_for_tenant;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotInput {
    date: String,
}

fn is_valid_calendar_date(s: &str) -> bool {
    if s.len() != 10 {
        return false;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let Ok(y) = s[0..4].parse::<i32>() else {
        return false;
    };
    let Ok(m) = s[5..7].parse::<u32>() else {
        return false;
    };
    let Ok(d) = s[8..10].parse::<u32>() else {
        return false;
    };
    chrono::NaiveDate::from_ymd_opt(y, m, d).is_some()
}

pub async fn snapshot(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "companion.snapshot", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "admin" | "manager" | "viewer") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators, managers, and viewers can read the companion snapshot",
        )));
    }

    let db_mod = state.db.clone();
    let tid_mod = tenant_id.clone();
    let active = match tokio::task::spawn_blocking(move || {
        db_mod.with_conn(|conn| is_module_active_for_tenant(conn, &tid_mod, "companion"))
    })
    .await
    {
        Ok(Ok(flag)) => flag,
        Ok(Err(e)) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                format!("task join: {e}"),
            )));
        }
    };
    if !active {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Module 'companion' is not activated for this tenant",
        )
        .with_error_code("MODULE_NOT_ACTIVATED")
        .with_details(json!({ "moduleId": "companion" }))));
    }

    let parsed: SnapshotInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid companion.snapshot input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "date is required",
            )));
        }
    };
    if !is_valid_calendar_date(&parsed.date) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Date must be YYYY-MM-DD",
        )
        .with_zod_field_error("date", "Date must be YYYY-MM-DD")));
    }

    let db = state.db.clone();
    let date = parsed.date;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| get_companion_snapshot(conn, &tenant_id, &date))
            .map_err(|err| match err {
                CompanionError::InvalidDate(d) => {
                    TrpcError::new(TrpcCode::BadRequest, format!("Invalid date: {d}"))
                }
                CompanionError::InvalidTimezone => TrpcError::new(
                    TrpcCode::PreconditionFailed,
                    "Tenant business timezone is unsupported",
                )
                .with_error_code("TENANT_TIMEZONE_INVALID"),
                CompanionError::DayCloseIntegrity { signoff_id, date } => TrpcError::new(
                    TrpcCode::InternalServerError,
                    "The signed day-close snapshot failed schema or hash verification",
                )
                .with_error_code("DAY_CLOSE_SIGNOFF_INTEGRITY_FAILED")
                .with_details(json!({ "signoffId": signoff_id, "date": date })),
                CompanionError::Db(e) => TrpcError::from(e),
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
