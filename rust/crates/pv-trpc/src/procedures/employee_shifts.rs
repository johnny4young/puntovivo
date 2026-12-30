//! Employee shift procedures (`employeeShifts.{current,clockIn,clockOut}`).

use pv_db::employee_breaks::{
    EmployeeBreakError, end_employee_break_in_tx, get_open_employee_break,
    start_employee_break_in_tx,
};
use pv_db::employee_shifts::{
    EmployeeShiftCommandMeta, EmployeeShiftError, clock_in_employee_shift_in_tx,
    clock_out_employee_shift_in_tx, get_current_employee_shift,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, JournalEffect, begin_critical_command_async, finish_critical_command_err,
    finish_critical_command_err_async, finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn map_err(err: EmployeeShiftError) -> TrpcError {
    match err {
        EmployeeShiftError::SiteNotFound => {
            TrpcError::new(TrpcCode::NotFound, "Site not found").with_error_code("SITE_NOT_FOUND")
        }
        EmployeeShiftError::SiteInactive { site_id } => {
            TrpcError::new(TrpcCode::BadRequest, "Clock-in requires an active site.")
                .with_error_code("EMPLOYEE_SHIFT_SITE_INACTIVE")
                .with_details(json!({ "siteId": site_id }))
        }
        EmployeeShiftError::AlreadyClockedIn {
            shift_id,
            site_id,
            clocked_in_at,
        } => TrpcError::new(
            TrpcCode::Conflict,
            "The employee already has an open shift.",
        )
        .with_error_code("EMPLOYEE_SHIFT_ALREADY_CLOCKED_IN")
        .with_details(json!({
            "shiftId": shift_id,
            "siteId": site_id,
            "clockedInAt": clocked_in_at,
        })),
        EmployeeShiftError::NotClockedIn => TrpcError::new(
            TrpcCode::Conflict,
            "The employee does not have an open shift.",
        )
        .with_error_code("EMPLOYEE_SHIFT_NOT_CLOCKED_IN"),
        EmployeeShiftError::CashSessionOpen {
            cash_session_id,
            site_id,
            register_name,
            opened_at,
        } => TrpcError::new(
            TrpcCode::Conflict,
            "Close the open register before clocking out.",
        )
        .with_error_code("EMPLOYEE_SHIFT_CASH_SESSION_OPEN")
        .with_details(json!({
            "cashSessionId": cash_session_id,
            "siteId": site_id,
            "registerName": register_name,
            "openedAt": opened_at,
        })),
        EmployeeShiftError::BreakActive => TrpcError::new(
            TrpcCode::Conflict,
            "End the active break before clocking out.",
        )
        .with_error_code("EMPLOYEE_SHIFT_BREAK_ACTIVE"),
        EmployeeShiftError::PersistFailed {
            shift_id,
            operation,
        } => TrpcError::new(
            TrpcCode::InternalServerError,
            if operation == "clock_in" {
                "The clock-in record could not be reloaded."
            } else {
                "The clock-out record could not be reloaded."
            },
        )
        .with_error_code("EMPLOYEE_SHIFT_PERSIST_FAILED")
        .with_details(json!({ "shiftId": shift_id, "operation": operation })),
        EmployeeShiftError::Db(e) => TrpcError::from(e),
    }
}

fn require_sales_role(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClockInInput {
    site_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClockOutInput {}

pub async fn current(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_sales_role(state, ctx, "employeeShifts.current") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| get_current_employee_shift(conn, &tenant_id, &user.id))?;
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

pub async fn clock_in(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_sales_role(state, ctx, "employeeShifts.clockIn") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "employeeShifts.clockIn",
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

    let parsed: ClockInInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                let err = TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid employeeShifts.clockIn input: {e}"),
                );
                finish_critical_command_err_async(
                    &state.db,
                    &tenant_id,
                    "employeeShifts.clockIn",
                    cmd,
                    &err,
                )
                .await;
                return ProcedureOutcome::Handled(Err(err));
            }
        },
        None => {
            let err = TrpcError::new(TrpcCode::BadRequest, "Site is required")
                .with_zod_field_error("siteId", "Site is required");
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "employeeShifts.clockIn",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };
    let site_id = parsed.site_id.trim().to_string();
    if site_id.is_empty() {
        let err = TrpcError::new(TrpcCode::BadRequest, "Site is required")
            .with_zod_field_error("siteId", "Site is required");
        finish_critical_command_err_async(
            &state.db,
            &tenant_id,
            "employeeShifts.clockIn",
            cmd,
            &err,
        )
        .await;
        return ProcedureOutcome::Handled(Err(err));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| {
                let meta = EmployeeShiftCommandMeta {
                    lookup: cmd.lookup(&tenant_id, "employeeShifts.clockIn"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                clock_in_employee_shift_in_tx(
                    tx,
                    anchor.as_ref(),
                    &meta,
                    &tenant_id,
                    &user.id,
                    &site_id,
                )
            })
            .map_err(map_err);
        match out {
            Ok(row) => {
                let val = serde_json::to_value(&row)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "employeeShifts.clockIn",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "employee_shift.clock_in",
                        resource_type: "employee_shift",
                        resource_id: row.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "employeeShifts.clockIn", &cmd, &err);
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

pub async fn clock_out(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_sales_role(state, ctx, "employeeShifts.clockOut") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let raw_for_hash = raw_input.clone().unwrap_or_else(|| json!({}));
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "employeeShifts.clockOut",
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

    let is_valid = raw_input.is_some_and(|v| serde_json::from_value::<ClockOutInput>(v).is_ok());
    if !is_valid {
        let err = TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid employeeShifts.clockOut input",
        );
        finish_critical_command_err_async(
            &state.db,
            &tenant_id,
            "employeeShifts.clockOut",
            cmd,
            &err,
        )
        .await;
        return ProcedureOutcome::Handled(Err(err));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| {
                let meta = EmployeeShiftCommandMeta {
                    lookup: cmd.lookup(&tenant_id, "employeeShifts.clockOut"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                clock_out_employee_shift_in_tx(tx, anchor.as_ref(), &meta, &tenant_id, &user.id)
            })
            .map_err(map_err);
        match out {
            Ok(row) => {
                let val = serde_json::to_value(&row)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "employeeShifts.clockOut",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "employee_shift.clock_out",
                        resource_type: "employee_shift",
                        resource_id: row.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "employeeShifts.clockOut", &cmd, &err);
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

fn map_break_err(err: EmployeeBreakError) -> TrpcError {
    match err {
        EmployeeBreakError::NotClockedIn => TrpcError::new(
            TrpcCode::Conflict,
            "The employee does not have an open shift.",
        )
        .with_error_code("EMPLOYEE_SHIFT_NOT_CLOCKED_IN"),
        EmployeeBreakError::AlreadyActive {
            break_id,
            shift_id,
            started_at,
        } => TrpcError::new(
            TrpcCode::Conflict,
            "The employee already has an active break.",
        )
        .with_error_code("EMPLOYEE_SHIFT_BREAK_ALREADY_ACTIVE")
        .with_details(json!({
            "breakId": break_id,
            "shiftId": shift_id,
            "startedAt": started_at,
        })),
        EmployeeBreakError::NotActive => TrpcError::new(
            TrpcCode::Conflict,
            "The employee does not have an active break.",
        )
        .with_error_code("EMPLOYEE_SHIFT_BREAK_NOT_ACTIVE"),
        EmployeeBreakError::PersistFailed {
            break_id,
            operation,
        } => TrpcError::new(
            TrpcCode::InternalServerError,
            "The employee break record could not be reloaded.",
        )
        .with_error_code("EMPLOYEE_SHIFT_BREAK_PERSIST_FAILED")
        .with_details(json!({ "breakId": break_id, "operation": operation })),
        EmployeeBreakError::Db(e) => TrpcError::from(e),
    }
}

pub async fn breaks_current(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_sales_role(state, ctx, "employeeShifts.breaks.current") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| get_open_employee_break(conn, &tenant_id, &user.id))?;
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

pub async fn breaks_start(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_sales_role(state, ctx, "employeeShifts.breaks.start") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let raw_for_hash = raw_input.clone().unwrap_or_else(|| json!({}));
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "employeeShifts.breaks.start",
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
    let is_valid = raw_input.is_some_and(|v| serde_json::from_value::<ClockOutInput>(v).is_ok());
    if !is_valid {
        let err = TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid employeeShifts.breaks.start input",
        );
        finish_critical_command_err_async(
            &state.db,
            &tenant_id,
            "employeeShifts.breaks.start",
            cmd,
            &err,
        )
        .await;
        return ProcedureOutcome::Handled(Err(err));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| {
                let meta = EmployeeShiftCommandMeta {
                    lookup: cmd.lookup(&tenant_id, "employeeShifts.breaks.start"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                start_employee_break_in_tx(tx, anchor.as_ref(), &meta, &tenant_id, &user.id)
            })
            .map_err(map_break_err);
        match out {
            Ok(row) => {
                let val = serde_json::to_value(&row)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "employeeShifts.breaks.start",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "employee_shift_break.start",
                        resource_type: "employee_shift_break",
                        resource_id: row.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "employeeShifts.breaks.start",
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

pub async fn breaks_end(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_sales_role(state, ctx, "employeeShifts.breaks.end") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let raw_for_hash = raw_input.clone().unwrap_or_else(|| json!({}));
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "employeeShifts.breaks.end",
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
    let is_valid = raw_input.is_some_and(|v| serde_json::from_value::<ClockOutInput>(v).is_ok());
    if !is_valid {
        let err = TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid employeeShifts.breaks.end input",
        );
        finish_critical_command_err_async(
            &state.db,
            &tenant_id,
            "employeeShifts.breaks.end",
            cmd,
            &err,
        )
        .await;
        return ProcedureOutcome::Handled(Err(err));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| {
                let meta = EmployeeShiftCommandMeta {
                    lookup: cmd.lookup(&tenant_id, "employeeShifts.breaks.end"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                end_employee_break_in_tx(tx, anchor.as_ref(), &meta, &tenant_id, &user.id)
            })
            .map_err(map_break_err);
        match out {
            Ok(row) => {
                let val = serde_json::to_value(&row)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "employeeShifts.breaks.end",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "employee_shift_break.end",
                        resource_type: "employee_shift_break",
                        resource_id: row.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "employeeShifts.breaks.end",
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
