//! Attendance report, export, plan-vs-actual reconciliation, operational labor
//! costs, and immutable corrections procedures (`employeeShifts.attendance.*`).

use pv_db::employee_attendance::{
    AttendanceError, AttendanceReportFilter, CorrectionBreakInput, CreateAttendanceCorrectionInput,
    ListPlanActualInput, PlanActualCursor, RecordReconciliationInput,
    build_employee_attendance_report, create_employee_attendance_correction_tx,
    list_employee_attendance_corrections, list_operational_labor_cost, list_plan_actual,
    list_reconciliation_candidates, record_attendance_reconciliation_tx,
};
use pv_db::employee_shifts::EmployeeShiftCommandMeta;
use pv_db::labor_policy::{is_utc_iso_datetime, is_yyyy_mm_dd_format, parse_canonical_time};
use pv_db::locale::BusinessClockError;
use pv_db::{ensure_tenant_site, js_string_len};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, JournalEffect, begin_critical_command_async, finish_critical_command_err,
    finish_critical_command_err_async, finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

const MAX_SAFE_VERSION: i64 = 9_007_199_254_740_990;

fn map_clock_err(err: BusinessClockError) -> TrpcError {
    match err {
        BusinessClockError::InvalidTimezone => TrpcError::new(
            TrpcCode::PreconditionFailed,
            "Tenant business timezone is unsupported",
        )
        .with_error_code("TENANT_TIMEZONE_INVALID"),
        BusinessClockError::StaleLocale | BusinessClockError::StaleBusinessDate => TrpcError::new(
            TrpcCode::Conflict,
            "Tenant locale settings changed while processing this command",
        )
        .with_error_code("STALE_VERSION"),
        BusinessClockError::Db(e) => TrpcError::from(e),
    }
}

fn map_att_err(err: AttendanceError) -> TrpcError {
    match err {
        AttendanceError::BadRequest {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code),
        AttendanceError::Forbidden {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code),
        AttendanceError::NotFound {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
        AttendanceError::Conflict {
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
        AttendanceError::Internal {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::InternalServerError, message).with_error_code(error_code),
        AttendanceError::Clock(c) => map_clock_err(c),
        AttendanceError::Db(e) => TrpcError::from(e),
    }
}

fn require_role(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    admin_only: bool,
    requested_site_id: Option<&str>,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site_id)?;
    let allowed = if admin_only {
        user.role == "admin"
    } else {
        matches!(user.role.as_str(), "admin" | "manager")
    };
    if !allowed {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            if admin_only {
                "Only administrators can perform this action"
            } else {
                "Only administrators and managers can perform this action"
            },
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn validate_date(val: &str, field: &str) -> Result<(), TrpcError> {
    if !is_yyyy_mm_dd_format(val) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Use YYYY-MM-DD")
            .with_zod_field_error(field, "Use YYYY-MM-DD"));
    }
    Ok(())
}

fn validate_time(val: &str, field: &str) -> Result<(), TrpcError> {
    if parse_canonical_time(val).is_none() {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Use a 24-hour HH:mm time")
                .with_zod_field_error(field, "Use a 24-hour HH:mm time"),
        );
    }
    Ok(())
}

fn opt_trimmed_non_empty(raw: Option<String>, field: &str) -> Result<Option<String>, TrpcError> {
    match raw {
        None => Ok(None),
        Some(s) => {
            let t = s.trim().to_string();
            if t.is_empty() {
                Err(
                    TrpcError::new(TrpcCode::BadRequest, format!("{field} cannot be empty"))
                        .with_zod_field_error(field, "Cannot be empty"),
                )
            } else {
                Ok(Some(t))
            }
        }
    }
}

fn default_page() -> i64 {
    1
}
fn default_per_page() -> i64 {
    50
}
fn default_plan_limit() -> usize {
    50
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawListAttendanceInput {
    from_date: String,
    to_date: String,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    site_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    user_id: Option<String>,
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_role(state, ctx, "employeeShifts.attendance.list", false, None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: RawListAttendanceInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid employeeShifts.attendance.list input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "fromDate and toDate are required",
            )));
        }
    };
    if let Err(err) = validate_date(&parsed.from_date, "fromDate")
        .and_then(|()| validate_date(&parsed.to_date, "toDate"))
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    if parsed.page < 1 || !(1..=100).contains(&parsed.per_page) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid pagination bounds",
        )));
    }
    let site_id = match opt_trimmed_non_empty(parsed.site_id, "siteId") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let user_id = match opt_trimmed_non_empty(parsed.user_id, "userId") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let (Some(paired), Some(req_site)) = (ctx.paired_site_id.as_deref(), site_id.as_deref())
        && req_site != paired
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "This terminal is paired to a different site and cannot operate on the requested site",
        )
        .with_error_code("DEVICE_PAIRED_SITE_MISMATCH")));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                build_employee_attendance_report(
                    conn,
                    &tenant_id,
                    &user.role,
                    &AttendanceReportFilter {
                        from_date: parsed.from_date,
                        to_date: parsed.to_date,
                        site_id,
                        user_id,
                    },
                    Some((parsed.page, parsed.per_page)),
                )
            })
            .map_err(map_att_err)?;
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawExportAttendanceInput {
    from_date: String,
    to_date: String,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    site_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    user_id: Option<String>,
}

pub async fn export(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_role(state, ctx, "employeeShifts.attendance.export", false, None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: RawExportAttendanceInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid employeeShifts.attendance.export input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "fromDate and toDate are required",
            )));
        }
    };
    if let Err(err) = validate_date(&parsed.from_date, "fromDate")
        .and_then(|()| validate_date(&parsed.to_date, "toDate"))
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    let site_id = match opt_trimmed_non_empty(parsed.site_id, "siteId") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let user_id = match opt_trimmed_non_empty(parsed.user_id, "userId") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let (Some(paired), Some(req_site)) = (ctx.paired_site_id.as_deref(), site_id.as_deref())
        && req_site != paired
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "This terminal is paired to a different site and cannot operate on the requested site",
        )
        .with_error_code("DEVICE_PAIRED_SITE_MISMATCH")));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                build_employee_attendance_report(
                    conn,
                    &tenant_id,
                    &user.role,
                    &AttendanceReportFilter {
                        from_date: parsed.from_date,
                        to_date: parsed.to_date,
                        site_id,
                        user_id,
                    },
                    None,
                )
            })
            .map_err(map_att_err)?;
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

pub async fn costs(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) =
        match require_role(state, ctx, "employeeShifts.attendance.costs", true, None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: RawExportAttendanceInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid employeeShifts.attendance.costs input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "fromDate and toDate are required",
            )));
        }
    };
    if let Err(err) = validate_date(&parsed.from_date, "fromDate")
        .and_then(|()| validate_date(&parsed.to_date, "toDate"))
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    let site_id = match opt_trimmed_non_empty(parsed.site_id, "siteId") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let user_id = match opt_trimmed_non_empty(parsed.user_id, "userId") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let (Some(paired), Some(req_site)) = (ctx.paired_site_id.as_deref(), site_id.as_deref())
        && req_site != paired
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "This terminal is paired to a different site and cannot operate on the requested site",
        )
        .with_error_code("DEVICE_PAIRED_SITE_MISMATCH")));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        if let Some(ref sid) = site_id
            && !db.with_conn(|conn| ensure_tenant_site(conn, &tenant_id, sid))?
        {
            return Err(TrpcError::new(TrpcCode::NotFound, "Site not found")
                .with_error_code("SITE_NOT_FOUND"));
        }
        let out = db
            .with_conn(|conn| {
                list_operational_labor_cost(
                    conn,
                    &tenant_id,
                    &AttendanceReportFilter {
                        from_date: parsed.from_date,
                        to_date: parsed.to_date,
                        site_id,
                        user_id,
                    },
                )
            })
            .map_err(map_att_err)?;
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawPlanActualCursor {
    starts_at: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawListPlanActualInput {
    from_date: String,
    to_date: String,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    site_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    user_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    cursor: Option<RawPlanActualCursor>,
    #[serde(default = "default_plan_limit")]
    limit: usize,
}

pub async fn plan_actual_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "employeeShifts.attendance.planActual.list",
        false,
        None,
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawListPlanActualInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid planActual.list input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "fromDate and toDate are required",
            )));
        }
    };
    if let Err(err) = validate_date(&parsed.from_date, "fromDate")
        .and_then(|()| validate_date(&parsed.to_date, "toDate"))
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    if !(1..=100).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 100",
        )));
    }
    let site_id = match opt_trimmed_non_empty(parsed.site_id, "siteId") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let user_id = match opt_trimmed_non_empty(parsed.user_id, "userId") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let cursor = match parsed.cursor {
        None => None,
        Some(c) => {
            let cid = c.id.trim().to_string();
            if cid.is_empty() || !is_utc_iso_datetime(&c.starts_at) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Invalid planActual cursor",
                )));
            }
            Some(PlanActualCursor {
                starts_at: c.starts_at,
                id: cid,
            })
        }
    };
    if let (Some(paired), Some(req_site)) = (ctx.paired_site_id.as_deref(), site_id.as_deref())
        && req_site != paired
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "This terminal is paired to a different site and cannot operate on the requested site",
        )
        .with_error_code("DEVICE_PAIRED_SITE_MISMATCH")));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        if let Some(ref sid) = site_id
            && !db.with_conn(|conn| ensure_tenant_site(conn, &tenant_id, sid))?
        {
            return Err(TrpcError::new(TrpcCode::NotFound, "Site not found")
                .with_error_code("SITE_NOT_FOUND"));
        }
        let out = db
            .with_conn(|conn| {
                list_plan_actual(
                    conn,
                    &tenant_id,
                    &user.role,
                    &ListPlanActualInput {
                        from_date: parsed.from_date,
                        to_date: parsed.to_date,
                        site_id,
                        user_id,
                        cursor,
                        limit: parsed.limit,
                    },
                )
            })
            .map_err(map_att_err)?;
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCandidatesInput {
    scheduled_shift_id: String,
}

pub async fn plan_actual_candidates(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "employeeShifts.attendance.planActual.candidates",
        false,
        None,
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawCandidatesInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid planActual.candidates input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "scheduledShiftId is required",
            )));
        }
    };
    let sid = parsed.scheduled_shift_id.trim().to_string();
    if sid.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "scheduledShiftId is required",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| list_reconciliation_candidates(conn, &tenant_id, &user.role, &sid))
            .map_err(map_att_err)?;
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawRecordReconciliationInput {
    scheduled_shift_id: String,
    scheduled_shift_version: i64,
    expected_version: i64,
    outcome: String,
    #[serde(default)]
    employee_shift_id: Option<String>,
    reason: String,
}

pub async fn plan_actual_record(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "employeeShifts.attendance.planActual.record",
        false,
        None,
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "employeeShifts.attendance.planActual.record",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parse_res = (|| -> Result<RecordReconciliationInput, TrpcError> {
        let parsed: RawRecordReconciliationInput = match raw_input {
            Some(v) => serde_json::from_value(v).map_err(|e| {
                TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid planActual.record input: {e}"),
                )
            })?,
            None => {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Reconciliation input is required",
                ));
            }
        };
        let sched_id = parsed.scheduled_shift_id.trim().to_string();
        if sched_id.is_empty() {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "scheduledShiftId is required",
            ));
        }
        if !(1..=MAX_SAFE_VERSION).contains(&parsed.scheduled_shift_version)
            || !(0..=MAX_SAFE_VERSION).contains(&parsed.expected_version)
        {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid version bounds",
            ));
        }
        let reason = parsed.reason.trim().to_string();
        let reason_len = js_string_len(&reason);
        if !(10..=500).contains(&reason_len) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "reason must be between 10 and 500 characters",
            )
            .with_zod_field_error("reason", "reason must be between 10 and 500 characters"));
        }
        let emp_shift_id = match parsed.outcome.as_str() {
            "attended" => {
                let s = parsed
                    .employee_shift_id
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if s.is_empty() {
                    return Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "employeeShiftId is required for attended outcome",
                    ));
                }
                Some(s)
            }
            "no_show" => {
                if parsed.employee_shift_id.is_some() {
                    return Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "employeeShiftId must be null for no_show outcome",
                    ));
                }
                None
            }
            _ => {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "outcome must be attended or no_show",
                ));
            }
        };
        Ok(RecordReconciliationInput {
            scheduled_shift_id: sched_id,
            scheduled_shift_version: parsed.scheduled_shift_version,
            expected_version: parsed.expected_version,
            outcome: parsed.outcome,
            employee_shift_id: emp_shift_id,
            reason,
        })
    })();
    let input = match parse_res {
        Ok(i) => i,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "employeeShifts.attendance.planActual.record",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                let meta = EmployeeShiftCommandMeta {
                    lookup: cmd.lookup(&tenant_id, "employeeShifts.attendance.planActual.record"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                record_attendance_reconciliation_tx(
                    conn,
                    anchor.as_ref(),
                    &meta,
                    &tenant_id,
                    &user.id,
                    &user.role,
                    &input,
                )
            })
            .map_err(map_att_err);

        match out {
            Ok(rec) => {
                let val = serde_json::to_value(&rec)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "employeeShifts.attendance.planActual.record",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "attendance_reconciliation.changed",
                        resource_type: "attendance_reconciliation",
                        resource_id: rec.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "employeeShifts.attendance.planActual.record",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(committed));
                }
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawListCorrectionsInput {
    employee_shift_id: String,
}

pub async fn corrections_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "employeeShifts.attendance.corrections.list",
        false,
        None,
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawListCorrectionsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid corrections.list input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "employeeShiftId is required",
            )));
        }
    };
    let shift_id = parsed.employee_shift_id.trim().to_string();
    if shift_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "employeeShiftId is required",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                list_employee_attendance_corrections(conn, &tenant_id, &user.role, &shift_id)
            })
            .map_err(map_att_err)?;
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCorrectionBreakInput {
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    id: Option<String>,
    start_date: String,
    start_time: String,
    end_date: String,
    end_time: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCreateCorrectionInput {
    employee_shift_id: String,
    expected_version: i64,
    start_date: String,
    start_time: String,
    end_date: String,
    end_time: String,
    breaks: Vec<RawCorrectionBreakInput>,
    reason: String,
}

pub async fn corrections_create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "employeeShifts.attendance.corrections.create",
        false,
        None,
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "employeeShifts.attendance.corrections.create",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parse_res = (|| -> Result<CreateAttendanceCorrectionInput, TrpcError> {
        let parsed: RawCreateCorrectionInput = match raw_input {
            Some(v) => serde_json::from_value(v).map_err(|e| {
                TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid corrections.create input: {e}"),
                )
            })?,
            None => {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Correction input is required",
                ));
            }
        };
        let shift_id = parsed.employee_shift_id.trim().to_string();
        if shift_id.is_empty() || parsed.expected_version < 0 {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "employeeShiftId and non-negative expectedVersion are required",
            ));
        }
        validate_date(&parsed.start_date, "startDate")?;
        validate_time(&parsed.start_time, "startTime")?;
        validate_date(&parsed.end_date, "endDate")?;
        validate_time(&parsed.end_time, "endTime")?;
        if parsed.breaks.len() > 12 {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "At most 12 breaks may be included in a correction",
            ));
        }
        let mut breaks = Vec::with_capacity(parsed.breaks.len());
        for b in parsed.breaks {
            let bid = opt_trimmed_non_empty(b.id, "breaks.id")?;
            validate_date(&b.start_date, "breaks.startDate")?;
            validate_time(&b.start_time, "breaks.startTime")?;
            validate_date(&b.end_date, "breaks.endDate")?;
            validate_time(&b.end_time, "breaks.endTime")?;
            breaks.push(CorrectionBreakInput {
                id: bid,
                start_date: b.start_date,
                start_time: b.start_time,
                end_date: b.end_date,
                end_time: b.end_time,
            });
        }
        let reason = parsed.reason.trim().to_string();
        let rlen = js_string_len(&reason);
        if !(10..=500).contains(&rlen) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "reason must be between 10 and 500 characters",
            )
            .with_zod_field_error("reason", "reason must be between 10 and 500 characters"));
        }
        Ok(CreateAttendanceCorrectionInput {
            employee_shift_id: shift_id,
            expected_version: parsed.expected_version,
            start_date: parsed.start_date,
            start_time: parsed.start_time,
            end_date: parsed.end_date,
            end_time: parsed.end_time,
            breaks,
            reason,
        })
    })();
    let input = match parse_res {
        Ok(i) => i,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "employeeShifts.attendance.corrections.create",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                let meta = EmployeeShiftCommandMeta {
                    lookup: cmd.lookup(&tenant_id, "employeeShifts.attendance.corrections.create"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                create_employee_attendance_correction_tx(
                    conn,
                    anchor.as_ref(),
                    &meta,
                    &tenant_id,
                    &user.id,
                    &user.role,
                    &input,
                )
            })
            .map_err(map_att_err);

        match out {
            Ok(row) => {
                let val = serde_json::to_value(&row)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "employeeShifts.attendance.corrections.create",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "employee_shift.correct",
                        resource_type: "employee_shift",
                        resource_id: row.employee_shift_id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "employeeShifts.attendance.corrections.create",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(committed));
                }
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
