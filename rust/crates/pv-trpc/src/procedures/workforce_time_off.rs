//! Workforce time-off procedures (`workforce.timeOff.*`).

use pv_db::employee_shifts::EmployeeShiftCommandMeta;
use pv_db::employee_time_off::{
    AdvanceTimeOffInput, CreateTimeOffInput, ListTimeOffInput, TimeOffError, advance_time_off_tx,
    create_time_off_tx, get_time_off, list_time_off, list_time_off_events,
};
use pv_db::employment_contracts::list_workforce_employees;
use pv_db::labor_policy::{is_utc_iso_datetime, parse_workforce_date};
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
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

const MAX_SAFE_VERSION: i64 = 9_007_199_254_740_990;

fn sanitize_time_off_err(err: TrpcError) -> TrpcError {
    if err.code == TrpcCode::InternalServerError && err.error_code.is_none() {
        TrpcError::new(
            TrpcCode::InternalServerError,
            "Time-off records are temporarily unavailable; retry the same operation",
        )
        .with_error_code("TIME_OFF_TEMPORARILY_UNAVAILABLE")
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
        BusinessClockError::Db(e) => sanitize_time_off_err(TrpcError::from(e)),
    }
}

fn map_time_off_err(err: TimeOffError) -> TrpcError {
    match err {
        TimeOffError::BadRequest {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code),
        TimeOffError::Forbidden {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code),
        TimeOffError::NotFound {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
        TimeOffError::Conflict {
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
        TimeOffError::Clock(c) => map_clock_err(c),
        TimeOffError::Db(e) => sanitize_time_off_err(TrpcError::from(e)),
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

fn validate_identifier(raw: &str, field: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    let len = js_string_len(trimmed);
    if len == 0 || len > 100 {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid identifier")
            .with_zod_field_error(field, "Must be between 1 and 100 characters"));
    }
    Ok(trimmed.to_string())
}

fn validate_reason(raw: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    let len = js_string_len(trimmed);
    if !(10..=500).contains(&len) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid reason")
            .with_zod_field_error("reason", "Reason must be between 10 and 500 characters"));
    }
    Ok(trimmed.to_string())
}

fn validate_time_off_window(from_date: &str, until_date: &str) -> Result<(), TrpcError> {
    let Some(from) = parse_workforce_date(from_date) else {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid fromDate")
            .with_zod_field_error("fromDate", "Use YYYY-MM-DD"));
    };
    let Some(until) = parse_workforce_date(until_date) else {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid untilDate")
            .with_zod_field_error("untilDate", "Use YYYY-MM-DD"));
    };
    if until <= from {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "The end date is exclusive and must follow the start",
        )
        .with_zod_field_error(
            "untilDate",
            "The end date is exclusive and must follow the start",
        ));
    }
    let days = until.signed_duration_since(from).num_days();
    if !(1..=366).contains(&days) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Use a bounded period of at most 366 calendar days",
        )
        .with_zod_field_error(
            "untilDate",
            "Use a bounded period of at most 366 calendar days",
        ));
    }
    Ok(())
}

fn validate_limit(raw: Option<i64>, default: i64) -> Result<i64, TrpcError> {
    let limit = raw.unwrap_or(default);
    if !(1..=100).contains(&limit) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid limit")
            .with_zod_field_error("limit", "Limit must be between 1 and 100"));
    }
    Ok(limit)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WorkforceEmployeesRawInput {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    pub search: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    pub cursor: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    pub limit: Option<i64>,
}

pub(crate) async fn handle_workforce_employees(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    input: Option<Value>,
    sanitize: fn(TrpcError) -> TrpcError,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_manager_or_admin(state, ctx, procedure, None) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize(e))),
    };
    let raw: WorkforceEmployeesRawInput =
        match serde_json::from_value(input.unwrap_or_else(|| Value::Object(Default::default()))) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };
    let search = raw.search.unwrap_or_default().trim().to_string();
    if js_string_len(&search) > 100 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid search",
        )
        .with_zod_field_error("search", "Search must be at most 100 characters")));
    }
    let cursor = match raw.cursor {
        None => None,
        Some(c) => match validate_identifier(&c, "cursor") {
            Ok(v) => Some(v),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        },
    };
    let limit = match validate_limit(raw.limit, 20) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let page = list_workforce_employees(
                conn,
                &tenant_id,
                &user.role,
                &search,
                cursor.as_deref(),
                limit,
            )?;
            Ok(serde_json::to_value(page).expect("WorkforceEmployeesPage serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TimeOffCursorRaw {
    created_at: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListTimeOffRawInput {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    user_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    from_date: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    until_date: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cursor: Option<TimeOffCursorRaw>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetTimeOffRawInput {
    id: String,
    site_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListTimeOffEventsRawInput {
    id: String,
    site_id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    before_version: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateTimeOffRawInput {
    user_id: String,
    site_id: String,
    kind: String,
    from_date: String,
    until_date: String,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AdvanceTimeOffRawInput {
    id: String,
    site_id: String,
    expected_version: i64,
    status: String,
    reason: String,
}

pub async fn employees(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    handle_workforce_employees(
        state,
        ctx,
        "workforce.timeOff.employees",
        input,
        sanitize_time_off_err,
    )
    .await
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.timeOff.list", None) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_time_off_err(e))),
        };
    let raw: ListTimeOffRawInput =
        match serde_json::from_value(input.unwrap_or_else(|| Value::Object(Default::default()))) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };
    let parsed = (|| -> Result<ListTimeOffInput, TrpcError> {
        let site_id = raw
            .site_id
            .map(|s| validate_identifier(&s, "siteId"))
            .transpose()?;
        let user_id = raw
            .user_id
            .map(|s| validate_identifier(&s, "userId"))
            .transpose()?;
        if let Some(ref st) = raw.status
            && !matches!(
                st.as_str(),
                "pending" | "approved" | "rejected" | "cancelled"
            )
        {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid status")
                .with_zod_field_error("status", "Invalid time-off status"));
        }
        match (raw.from_date.as_deref(), raw.until_date.as_deref()) {
            (None, None) => {}
            (Some(f), Some(u)) => {
                validate_time_off_window(f, u)?;
            }
            _ => {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Provide both dates and a valid bounded period",
                )
                .with_zod_field_error(
                    "untilDate",
                    "Provide both dates and a valid bounded period",
                ));
            }
        }
        let cursor = match raw.cursor {
            None => None,
            Some(c) => {
                if !is_utc_iso_datetime(&c.created_at) {
                    return Err(
                        TrpcError::new(TrpcCode::BadRequest, "Invalid cursor.createdAt")
                            .with_zod_field_error("cursor", "Invalid ISO datetime"),
                    );
                }
                let id = validate_identifier(&c.id, "cursor.id")?;
                Some((c.created_at, id))
            }
        };
        let limit = validate_limit(raw.limit, 25)?;
        Ok(ListTimeOffInput {
            site_id,
            user_id,
            status: raw.status,
            from_date: raw.from_date,
            until_date: raw.until_date,
            cursor,
            limit,
        })
    })();
    let parsed = match parsed {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            if let Some(ref sid) = parsed.site_id
                && !ensure_tenant_site(conn, &tenant_id, sid)?
            {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let page =
                list_time_off(conn, &tenant_id, &user.role, &parsed).map_err(map_time_off_err)?;
            Ok(serde_json::to_value(page).expect("TimeOffListPage serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_time_off_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn get(state: &AppState, ctx: &RequestContext, input: Option<Value>) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.timeOff.get", None) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_time_off_err(e))),
        };
    let raw: GetTimeOffRawInput = match serde_json::from_value(input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    let (id, site_id) = match (
        validate_identifier(&raw.id, "id"),
        validate_identifier(&raw.site_id, "siteId"),
    ) {
        (Ok(id), Ok(sid)) => (id, sid),
        (Err(e), _) | (_, Err(e)) => return ProcedureOutcome::Handled(Err(e)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let row = get_time_off(conn, &tenant_id, &user.role, &site_id, &id)
                .map_err(map_time_off_err)?;
            Ok(serde_json::to_value(row).expect("TimeOffProjection serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_time_off_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn events(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.timeOff.events", None) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_time_off_err(e))),
        };
    let raw: ListTimeOffEventsRawInput = match serde_json::from_value(input.unwrap_or(Value::Null))
    {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    let (id, site_id, limit) = match (
        validate_identifier(&raw.id, "id"),
        validate_identifier(&raw.site_id, "siteId"),
        validate_limit(raw.limit, 25),
    ) {
        (Ok(id), Ok(sid), Ok(lim)) => (id, sid, lim),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
            return ProcedureOutcome::Handled(Err(e));
        }
    };
    if let Some(bv) = raw.before_version
        && bv < 1
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "beforeVersion must be positive",
        )
        .with_zod_field_error("beforeVersion", "Must be positive")));
    }
    let before_version = raw.before_version;
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let page = list_time_off_events(
                conn,
                &tenant_id,
                &user.role,
                &site_id,
                &id,
                before_version,
                limit,
            )
            .map_err(map_time_off_err)?;
            Ok(serde_json::to_value(page).expect("TimeOffEventsPage serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_time_off_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.timeOff.create", None) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_time_off_err(e))),
        };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "workforce.timeOff.create",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_time_off_err(e))),
    };

    let parsed = (|| -> Result<CreateTimeOffInput, TrpcError> {
        let raw: CreateTimeOffRawInput = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        let user_id = validate_identifier(&raw.user_id, "userId")?;
        let site_id = validate_identifier(&raw.site_id, "siteId")?;
        if !matches!(raw.kind.as_str(), "vacation" | "leave" | "absence") {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid kind")
                .with_zod_field_error("kind", "Must be vacation, leave, or absence"));
        }
        validate_time_off_window(&raw.from_date, &raw.until_date)?;
        let reason = validate_reason(&raw.reason)?;
        Ok(CreateTimeOffInput {
            user_id,
            site_id,
            kind: raw.kind,
            from_date: raw.from_date,
            until_date: raw.until_date,
            reason,
        })
    })();
    let parsed = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "workforce.timeOff.create",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &parsed.site_id)
                .map_err(|e| sanitize_time_off_err(TrpcError::from(e)))?
            {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, "workforce.timeOff.create"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            create_time_off_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &parsed,
            )
            .map_err(map_time_off_err)
        });
        match out {
            Ok(created) => {
                let val = serde_json::to_value(&created).expect("TimeOffMutationResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "workforce.timeOff.create",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "time_off.create",
                        resource_type: "time_off",
                        resource_id: created.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_time_off_err(err);
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "workforce.timeOff.create",
                    &cmd,
                    &sanitized,
                ) {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_time_off_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}

pub async fn advance(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.timeOff.advance", None) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_time_off_err(e))),
        };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "workforce.timeOff.advance",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_time_off_err(e))),
    };

    let parsed = (|| -> Result<AdvanceTimeOffInput, TrpcError> {
        let raw: AdvanceTimeOffRawInput = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        let id = validate_identifier(&raw.id, "id")?;
        let site_id = validate_identifier(&raw.site_id, "siteId")?;
        if !(1..=MAX_SAFE_VERSION).contains(&raw.expected_version) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid expectedVersion")
                    .with_zod_field_error("expectedVersion", "Must be a positive safe integer"),
            );
        }
        if !matches!(raw.status.as_str(), "approved" | "rejected" | "cancelled") {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid status")
                .with_zod_field_error("status", "Must be approved, rejected, or cancelled"));
        }
        let reason = validate_reason(&raw.reason)?;
        Ok(AdvanceTimeOffInput {
            id,
            site_id,
            expected_version: raw.expected_version,
            status: raw.status,
            reason,
        })
    })();
    let parsed = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "workforce.timeOff.advance",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &parsed.site_id)
                .map_err(|e| sanitize_time_off_err(TrpcError::from(e)))?
            {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, "workforce.timeOff.advance"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            advance_time_off_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &parsed,
            )
            .map_err(map_time_off_err)
        });
        match out {
            Ok(updated) => {
                let val = serde_json::to_value(&updated).expect("TimeOffMutationResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "workforce.timeOff.advance",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "time_off.advance",
                        resource_type: "time_off",
                        resource_id: updated.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_time_off_err(err);
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "workforce.timeOff.advance",
                    &cmd,
                    &sanitized,
                ) {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_time_off_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}
