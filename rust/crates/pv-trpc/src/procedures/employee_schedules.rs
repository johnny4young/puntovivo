//! Scheduled shifts procedures (`employeeShifts.schedule.{context,list,create,update,cancel}`).

use pv_db::employee_schedules::{
    CreateScheduledShiftInput, ListScheduledShiftsInput, ScheduleError, UpdateScheduledShiftInput,
    cancel_scheduled_shift_tx, create_scheduled_shift_tx, get_schedule_context,
    list_scheduled_shifts, update_scheduled_shift_tx,
};
use pv_db::employee_shifts::EmployeeShiftCommandMeta;
use pv_db::labor_policy::{is_yyyy_mm_dd_format, parse_canonical_time};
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

fn sanitize_schedule_err(err: TrpcError) -> TrpcError {
    if err.code == TrpcCode::InternalServerError && err.error_code.is_none() {
        TrpcError::new(
            TrpcCode::InternalServerError,
            "Schedules are temporarily unavailable; retry the same operation",
        )
        .with_error_code("SCHEDULE_TEMPORARILY_UNAVAILABLE")
    } else {
        err
    }
}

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
        BusinessClockError::Db(e) => sanitize_schedule_err(TrpcError::from(e)),
    }
}

fn map_schedule_err(err: ScheduleError) -> TrpcError {
    match err {
        ScheduleError::BadRequest {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code),
        ScheduleError::Forbidden {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code),
        ScheduleError::NotFound {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
        ScheduleError::Conflict {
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
        ScheduleError::Clock(c) => map_clock_err(c),
        ScheduleError::Db(e) => sanitize_schedule_err(TrpcError::from(e)),
    }
}

fn require_manager_or_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    requested_site_id: Option<&str>,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site_id)?;
    if !matches!(user.role.as_str(), "admin" | "manager") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn validate_local_date(val: &str, field: &str) -> Result<(), TrpcError> {
    if !is_yyyy_mm_dd_format(val) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Use YYYY-MM-DD")
            .with_zod_field_error(field, "Use YYYY-MM-DD"));
    }
    Ok(())
}

fn validate_local_time(val: &str, field: &str) -> Result<(), TrpcError> {
    if parse_canonical_time(val).is_none() {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Use a 24-hour HH:mm time")
                .with_zod_field_error(field, "Use a 24-hour HH:mm time"),
        );
    }
    Ok(())
}

pub async fn context(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "employeeShifts.schedule.context", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| get_schedule_context(conn, &tenant_id, &user.role))
            .map_err(|e| sanitize_schedule_err(TrpcError::from(e)))?;
        let val = serde_json::to_value(out).map_err(|e| {
            sanitize_schedule_err(TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
        })?;
        Ok(ProcedureOutput::ok(val))
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_schedule_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawListScheduleInput {
    from_date: String,
    to_date: String,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    site_id: Option<String>,
    #[serde(default)]
    include_cancelled: bool,
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "employeeShifts.schedule.list", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: RawListScheduleInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid employeeShifts.schedule.list input: {e}"),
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
    if let Err(err) = validate_local_date(&parsed.from_date, "fromDate")
        .and_then(|()| validate_local_date(&parsed.to_date, "toDate"))
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    let site_id = match parsed.site_id {
        None => None,
        Some(raw) => {
            let t = raw.trim().to_string();
            if t.is_empty() {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "siteId cannot be empty",
                )
                .with_zod_field_error("siteId", "siteId cannot be empty")));
            }
            Some(t)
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
        if let Some(ref sid) = site_id {
            let ok = db
                .with_conn(|conn| ensure_tenant_site(conn, &tenant_id, sid))
                .map_err(|e| sanitize_schedule_err(TrpcError::from(e)))?;
            if !ok {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found")
                    .with_error_code("SITE_NOT_FOUND"));
            }
        }
        let rows = db
            .with_conn(|conn| {
                list_scheduled_shifts(
                    conn,
                    &tenant_id,
                    &user.role,
                    &ListScheduledShiftsInput {
                        from_date: parsed.from_date,
                        to_date: parsed.to_date,
                        site_id,
                        include_cancelled: parsed.include_cancelled,
                    },
                )
            })
            .map_err(map_schedule_err)?;
        let val = serde_json::to_value(rows).map_err(|e| {
            sanitize_schedule_err(TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
        })?;
        Ok(ProcedureOutput::ok(val))
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_schedule_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCreateScheduleInput {
    user_id: String,
    site_id: String,
    start_date: String,
    start_time: String,
    end_date: String,
    end_time: String,
    #[serde(default)]
    notes: Option<String>,
}

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "employeeShifts.schedule.create", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "employeeShifts.schedule.create",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(err))),
    };

    let parse_res = (|| -> Result<CreateScheduledShiftInput, TrpcError> {
        let parsed: RawCreateScheduleInput = match raw_input {
            Some(v) => serde_json::from_value(v).map_err(|e| {
                TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid employeeShifts.schedule.create input: {e}"),
                )
            })?,
            None => {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Schedule input is required",
                ));
            }
        };
        let user_id = parsed.user_id.trim().to_string();
        let site_id = parsed.site_id.trim().to_string();
        if user_id.is_empty() || site_id.is_empty() {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "userId and siteId are required",
            ));
        }
        validate_local_date(&parsed.start_date, "startDate")?;
        validate_local_time(&parsed.start_time, "startTime")?;
        validate_local_date(&parsed.end_date, "endDate")?;
        validate_local_time(&parsed.end_time, "endTime")?;
        if let Some(ref n) = parsed.notes
            && js_string_len(n.trim()) > 500
        {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "notes must be at most 500 characters",
            )
            .with_zod_field_error("notes", "notes must be at most 500 characters"));
        }
        Ok(CreateScheduledShiftInput {
            user_id,
            site_id,
            start_date: parsed.start_date,
            start_time: parsed.start_time,
            end_date: parsed.end_date,
            end_time: parsed.end_time,
            notes: parsed.notes,
        })
    })();
    let input = match parse_res {
        Ok(i) => i,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "employeeShifts.schedule.create",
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
        let out = (|| -> Result<pv_db::employee_schedules::ScheduledShiftRow, TrpcError> {
            let site_ok = db
                .with_conn(|conn| ensure_tenant_site(conn, &tenant_id, &input.site_id))
                .map_err(|e| sanitize_schedule_err(TrpcError::from(e)))?;
            if !site_ok {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found")
                    .with_error_code("SITE_NOT_FOUND"));
            }
            db.with_conn(|conn| {
                let meta = EmployeeShiftCommandMeta {
                    lookup: cmd.lookup(&tenant_id, "employeeShifts.schedule.create"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                create_scheduled_shift_tx(
                    conn,
                    anchor.as_ref(),
                    &meta,
                    &tenant_id,
                    &user.id,
                    &user.role,
                    &input,
                )
            })
            .map_err(map_schedule_err)
        })();

        match out {
            Ok(row) => {
                let val = serde_json::to_value(&row).map_err(|e| {
                    sanitize_schedule_err(TrpcError::new(
                        TrpcCode::InternalServerError,
                        e.to_string(),
                    ))
                })?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "employeeShifts.schedule.create",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "scheduled_shift.create",
                        resource_type: "scheduled_shift",
                        resource_id: row.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "employeeShifts.schedule.create",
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
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_schedule_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawUpdateScheduleInput {
    id: String,
    version: i64,
    user_id: String,
    site_id: String,
    start_date: String,
    start_time: String,
    end_date: String,
    end_time: String,
    #[serde(default)]
    notes: Option<String>,
}

pub async fn update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "employeeShifts.schedule.update", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "employeeShifts.schedule.update",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(err))),
    };

    let parse_res = (|| -> Result<UpdateScheduledShiftInput, TrpcError> {
        let parsed: RawUpdateScheduleInput = match raw_input {
            Some(v) => serde_json::from_value(v).map_err(|e| {
                TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid employeeShifts.schedule.update input: {e}"),
                )
            })?,
            None => {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Schedule update input is required",
                ));
            }
        };
        let id = parsed.id.trim().to_string();
        let user_id = parsed.user_id.trim().to_string();
        let site_id = parsed.site_id.trim().to_string();
        if id.is_empty() || user_id.is_empty() || site_id.is_empty() {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "id, userId and siteId are required",
            ));
        }
        if !(1..=MAX_SAFE_VERSION).contains(&parsed.version) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "version must be a positive integer",
            ));
        }
        validate_local_date(&parsed.start_date, "startDate")?;
        validate_local_time(&parsed.start_time, "startTime")?;
        validate_local_date(&parsed.end_date, "endDate")?;
        validate_local_time(&parsed.end_time, "endTime")?;
        if let Some(ref n) = parsed.notes
            && js_string_len(n.trim()) > 500
        {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "notes must be at most 500 characters",
            )
            .with_zod_field_error("notes", "notes must be at most 500 characters"));
        }
        Ok(UpdateScheduledShiftInput {
            id,
            version: parsed.version,
            user_id,
            site_id,
            start_date: parsed.start_date,
            start_time: parsed.start_time,
            end_date: parsed.end_date,
            end_time: parsed.end_time,
            notes: parsed.notes,
        })
    })();
    let input = match parse_res {
        Ok(i) => i,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "employeeShifts.schedule.update",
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
        let out = (|| -> Result<pv_db::employee_schedules::ScheduledShiftRow, TrpcError> {
            let site_ok = db
                .with_conn(|conn| ensure_tenant_site(conn, &tenant_id, &input.site_id))
                .map_err(|e| sanitize_schedule_err(TrpcError::from(e)))?;
            if !site_ok {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found")
                    .with_error_code("SITE_NOT_FOUND"));
            }
            db.with_conn(|conn| {
                let meta = EmployeeShiftCommandMeta {
                    lookup: cmd.lookup(&tenant_id, "employeeShifts.schedule.update"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                update_scheduled_shift_tx(
                    conn,
                    anchor.as_ref(),
                    &meta,
                    &tenant_id,
                    &user.id,
                    &user.role,
                    &input,
                )
            })
            .map_err(map_schedule_err)
        })();

        match out {
            Ok(row) => {
                let val = serde_json::to_value(&row).map_err(|e| {
                    sanitize_schedule_err(TrpcError::new(
                        TrpcCode::InternalServerError,
                        e.to_string(),
                    ))
                })?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "employeeShifts.schedule.update",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "scheduled_shift.update",
                        resource_type: "scheduled_shift",
                        resource_id: row.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "employeeShifts.schedule.update",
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
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_schedule_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCancelScheduleInput {
    id: String,
    version: i64,
}

pub async fn cancel(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "employeeShifts.schedule.cancel", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "employeeShifts.schedule.cancel",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(err))),
    };

    let parse_res = (|| -> Result<(String, i64), TrpcError> {
        let parsed: RawCancelScheduleInput = match raw_input {
            Some(v) => serde_json::from_value(v).map_err(|e| {
                TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid employeeShifts.schedule.cancel input: {e}"),
                )
            })?,
            None => {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Schedule cancel input is required",
                ));
            }
        };
        let id = parsed.id.trim().to_string();
        if id.is_empty() || !(1..=MAX_SAFE_VERSION).contains(&parsed.version) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "id and positive version are required",
            ));
        }
        Ok((id, parsed.version))
    })();
    let (id, version) = match parse_res {
        Ok(pair) => pair,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "employeeShifts.schedule.cancel",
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
                    lookup: cmd.lookup(&tenant_id, "employeeShifts.schedule.cancel"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                cancel_scheduled_shift_tx(
                    conn,
                    anchor.as_ref(),
                    &meta,
                    &tenant_id,
                    &user.id,
                    &user.role,
                    &id,
                    version,
                )
            })
            .map_err(map_schedule_err);

        match out {
            Ok(row) => {
                let val = serde_json::to_value(&row).map_err(|e| {
                    sanitize_schedule_err(TrpcError::new(
                        TrpcCode::InternalServerError,
                        e.to_string(),
                    ))
                })?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "employeeShifts.schedule.cancel",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "scheduled_shift.cancel",
                        resource_type: "scheduled_shift",
                        resource_id: row.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "employeeShifts.schedule.cancel",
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
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_schedule_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}
