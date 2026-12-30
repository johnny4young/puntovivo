//! Workforce shift-swap procedures (`workforce.shiftSwaps.*`).

use pv_db::employee_shift_swaps::{
    AdvanceShiftSwapInput, CreateShiftSwapInput, ShiftSwapError, advance_shift_swap_tx,
    create_shift_swap_tx, list_manager_shift_swaps, list_my_shift_swaps, list_my_swappable_shifts,
    list_shift_swap_candidates, list_shift_swap_events,
};
use pv_db::employee_shifts::EmployeeShiftCommandMeta;
use pv_db::js_string_len;
use pv_db::labor_policy::is_utc_iso_datetime;
use pv_db::locale::BusinessClockError;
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

fn map_swap_err(err: ShiftSwapError) -> TrpcError {
    match err {
        ShiftSwapError::BadRequest {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code),
        ShiftSwapError::Forbidden {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code),
        ShiftSwapError::NotFound {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
        ShiftSwapError::Conflict {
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
        ShiftSwapError::Clock(c) => map_clock_err(c),
        ShiftSwapError::Db(e) => sanitize_schedule_err(TrpcError::from(e)),
    }
}

fn require_employee(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if !matches!(
        user.role.as_str(),
        "admin" | "manager" | "cashier" | "viewer"
    ) {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only active employees can request exchanges",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn require_manager_or_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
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

fn validate_version(v: i64, field: &str) -> Result<i64, TrpcError> {
    if !(1..=MAX_SAFE_VERSION).contains(&v) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid version")
            .with_zod_field_error(field, "Must be a positive safe integer"));
    }
    Ok(v)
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

fn validate_limit(raw: Option<i64>) -> Result<i64, TrpcError> {
    let limit = raw.unwrap_or(20);
    if !(1..=50).contains(&limit) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid limit")
            .with_zod_field_error("limit", "Limit must be between 1 and 50"));
    }
    Ok(limit)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ShiftCursorRaw {
    starts_at: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RequestCursorRaw {
    created_at: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListMyShiftsRaw {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cursor: Option<ShiftCursorRaw>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListCandidatesRaw {
    offered_shift_id: String,
    offered_version: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cursor: Option<ShiftCursorRaw>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListSwapsRaw {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cursor: Option<RequestCursorRaw>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListEventsRaw {
    id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    before_version: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateSwapRaw {
    offered_shift_id: String,
    requested_shift_id: String,
    offered_version: i64,
    requested_version: i64,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase", deny_unknown_fields)]
enum RespondSwapRaw {
    #[serde(rename_all = "camelCase")]
    Accepted { id: String, expected_version: i64 },
    #[serde(rename_all = "camelCase")]
    Rejected {
        id: String,
        expected_version: i64,
        reason: String,
    },
    #[serde(rename_all = "camelCase")]
    Cancelled {
        id: String,
        expected_version: i64,
        reason: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase", deny_unknown_fields)]
enum DecideSwapRaw {
    #[serde(rename_all = "camelCase")]
    Approved { id: String, expected_version: i64 },
    #[serde(rename_all = "camelCase")]
    Rejected {
        id: String,
        expected_version: i64,
        reason: String,
    },
}

fn parse_shift_cursor(raw: Option<ShiftCursorRaw>) -> Result<Option<(String, String)>, TrpcError> {
    match raw {
        None => Ok(None),
        Some(c) => {
            if !is_utc_iso_datetime(&c.starts_at) {
                return Err(
                    TrpcError::new(TrpcCode::BadRequest, "Invalid cursor.startsAt")
                        .with_zod_field_error("cursor", "Invalid ISO datetime"),
                );
            }
            let id = validate_identifier(&c.id, "cursor.id")?;
            Ok(Some((c.starts_at, id)))
        }
    }
}

fn parse_request_cursor(
    raw: Option<RequestCursorRaw>,
) -> Result<Option<(String, String)>, TrpcError> {
    match raw {
        None => Ok(None),
        Some(c) => {
            if !is_utc_iso_datetime(&c.created_at) {
                return Err(
                    TrpcError::new(TrpcCode::BadRequest, "Invalid cursor.createdAt")
                        .with_zod_field_error("cursor", "Invalid ISO datetime"),
                );
            }
            let id = validate_identifier(&c.id, "cursor.id")?;
            Ok(Some((c.created_at, id)))
        }
    }
}

// ============================================================================
// READ HANDLERS
// ============================================================================

pub async fn my_shifts(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_employee(state, ctx, "workforce.shiftSwaps.myShifts") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
    };
    let raw: ListMyShiftsRaw =
        match serde_json::from_value(input.unwrap_or_else(|| Value::Object(Default::default()))) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };
    let (cursor, limit) = match (parse_shift_cursor(raw.cursor), validate_limit(raw.limit)) {
        (Ok(c), Ok(l)) => (c, l),
        (Err(e), _) | (_, Err(e)) => return ProcedureOutcome::Handled(Err(e)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let cursor_ref = cursor.as_ref().map(|(a, b)| (a.as_str(), b.as_str()));
            let page = list_my_swappable_shifts(conn, &tenant_id, &user.id, cursor_ref, limit)
                .map_err(map_swap_err)?;
            Ok(serde_json::to_value(page).expect("SwappableShiftsPage serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_schedule_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn candidates(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_employee(state, ctx, "workforce.shiftSwaps.candidates") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
    };
    let raw: ListCandidatesRaw = match serde_json::from_value(input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    struct ParsedCandidates {
        offered_shift_id: String,
        offered_version: i64,
        cursor: Option<(String, String)>,
        limit: i64,
    }
    let parsed = (|| -> Result<ParsedCandidates, TrpcError> {
        Ok(ParsedCandidates {
            offered_shift_id: validate_identifier(&raw.offered_shift_id, "offeredShiftId")?,
            offered_version: validate_version(raw.offered_version, "offeredVersion")?,
            cursor: parse_shift_cursor(raw.cursor)?,
            limit: validate_limit(raw.limit)?,
        })
    })();
    let ParsedCandidates {
        offered_shift_id,
        offered_version,
        cursor,
        limit,
    } = match parsed {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let cursor_ref = cursor.as_ref().map(|(a, b)| (a.as_str(), b.as_str()));
            let page = list_shift_swap_candidates(
                conn,
                &tenant_id,
                &user.id,
                &user.role,
                &offered_shift_id,
                offered_version,
                cursor_ref,
                limit,
            )
            .map_err(map_swap_err)?;
            Ok(serde_json::to_value(page).expect("SwappableShiftsPage serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_schedule_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn mine(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_employee(state, ctx, "workforce.shiftSwaps.mine") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
    };
    let raw: ListSwapsRaw =
        match serde_json::from_value(input.unwrap_or_else(|| Value::Object(Default::default()))) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };
    if let Some(ref st) = raw.status
        && !matches!(
            st.as_str(),
            "requested" | "accepted" | "approved" | "rejected" | "cancelled"
        )
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid status",
        )
        .with_zod_field_error("status", "Invalid swap status")));
    }
    let (cursor, limit) = match (parse_request_cursor(raw.cursor), validate_limit(raw.limit)) {
        (Ok(c), Ok(l)) => (c, l),
        (Err(e), _) | (_, Err(e)) => return ProcedureOutcome::Handled(Err(e)),
    };
    let status = raw.status;
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let cursor_ref = cursor.as_ref().map(|(a, b)| (a.as_str(), b.as_str()));
            let page = list_my_shift_swaps(
                conn,
                &tenant_id,
                &user.id,
                status.as_deref(),
                cursor_ref,
                limit,
            )
            .map_err(map_swap_err)?;
            Ok(serde_json::to_value(page).expect("ShiftSwapsPage serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_schedule_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn manager_inbox(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.shiftSwaps.managerInbox") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
        };
    let raw: ListSwapsRaw =
        match serde_json::from_value(input.unwrap_or_else(|| Value::Object(Default::default()))) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };
    if let Some(ref st) = raw.status
        && !matches!(st.as_str(), "requested" | "accepted")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid status",
        )
        .with_zod_field_error("status", "Must be requested or accepted")));
    }
    let (cursor, limit) = match (parse_request_cursor(raw.cursor), validate_limit(raw.limit)) {
        (Ok(c), Ok(l)) => (c, l),
        (Err(e), _) | (_, Err(e)) => return ProcedureOutcome::Handled(Err(e)),
    };
    let status = raw.status;
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let cursor_ref = cursor.as_ref().map(|(a, b)| (a.as_str(), b.as_str()));
            let page = list_manager_shift_swaps(
                conn,
                &tenant_id,
                &user.id,
                &user.role,
                status.as_deref(),
                cursor_ref,
                limit,
            )
            .map_err(map_swap_err)?;
            Ok(serde_json::to_value(page).expect("ShiftSwapsPage serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_schedule_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn events(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_employee(state, ctx, "workforce.shiftSwaps.events") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
    };
    let raw: ListEventsRaw = match serde_json::from_value(input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    let parsed = (|| -> Result<(String, Option<i64>, i64), TrpcError> {
        let id = validate_identifier(&raw.id, "id")?;
        let bv = raw
            .before_version
            .map(|v| validate_version(v, "beforeVersion"))
            .transpose()?;
        let limit = validate_limit(raw.limit)?;
        Ok((id, bv, limit))
    })();
    let (id, before_version, limit) = match parsed {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let page = list_shift_swap_events(
                conn,
                &tenant_id,
                &user.id,
                &user.role,
                &id,
                before_version,
                limit,
            )
            .map_err(map_swap_err)?;
            Ok(serde_json::to_value(page).expect("ShiftSwapEventsPage serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_schedule_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

// ============================================================================
// MUTATION HANDLERS
// ============================================================================

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_employee(state, ctx, "workforce.shiftSwaps.create") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "workforce.shiftSwaps.create",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
    };

    let parsed = (|| -> Result<CreateShiftSwapInput, TrpcError> {
        let raw: CreateSwapRaw = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        Ok(CreateShiftSwapInput {
            offered_shift_id: validate_identifier(&raw.offered_shift_id, "offeredShiftId")?,
            requested_shift_id: validate_identifier(&raw.requested_shift_id, "requestedShiftId")?,
            offered_version: validate_version(raw.offered_version, "offeredVersion")?,
            requested_version: validate_version(raw.requested_version, "requestedVersion")?,
            reason: validate_reason(&raw.reason)?,
        })
    })();
    let parsed = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "workforce.shiftSwaps.create",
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
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, "workforce.shiftSwaps.create"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            create_shift_swap_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &parsed,
            )
            .map_err(map_swap_err)
        });
        match out {
            Ok(created) => {
                let val =
                    serde_json::to_value(&created).expect("ShiftSwapMutationResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "workforce.shiftSwaps.create",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "shift_swap.create",
                        resource_type: "shift_swap",
                        resource_id: created.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_schedule_err(err);
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "workforce.shiftSwaps.create",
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
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_schedule_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}

async fn execute_advance(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &'static str,
    user: AuthUser,
    tenant_id: String,
    raw_for_hash: Value,
    parsed_res: Result<AdvanceShiftSwapInput, TrpcError>,
) -> ProcedureOutcome {
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        procedure,
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
    };

    let parsed = match parsed_res {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(&state.db, &tenant_id, procedure, cmd, &err).await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, procedure),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            advance_shift_swap_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &parsed,
            )
            .map_err(map_swap_err)
        });
        match out {
            Ok(updated) => {
                let val =
                    serde_json::to_value(&updated).expect("ShiftSwapMutationResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    procedure,
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "shift_swap.advance",
                        resource_type: "shift_swap",
                        resource_id: updated.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_schedule_err(err);
                if let Some(committed) =
                    finish_critical_command_err(&db, &tenant_id, procedure, &cmd, &sanitized)
                {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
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

pub async fn respond(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_employee(state, ctx, "workforce.shiftSwaps.respond") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
    };
    let raw_for_hash = input.unwrap_or(Value::Null);
    let parsed_res = (|| -> Result<AdvanceShiftSwapInput, TrpcError> {
        let raw: RespondSwapRaw = serde_json::from_value(raw_for_hash.clone())
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        match raw {
            RespondSwapRaw::Accepted {
                id,
                expected_version,
            } => Ok(AdvanceShiftSwapInput {
                id: validate_identifier(&id, "id")?,
                expected_version: validate_version(expected_version, "expectedVersion")?,
                status: "accepted".to_string(),
                reason: None,
            }),
            RespondSwapRaw::Rejected {
                id,
                expected_version,
                reason,
            } => Ok(AdvanceShiftSwapInput {
                id: validate_identifier(&id, "id")?,
                expected_version: validate_version(expected_version, "expectedVersion")?,
                status: "rejected".to_string(),
                reason: Some(validate_reason(&reason)?),
            }),
            RespondSwapRaw::Cancelled {
                id,
                expected_version,
                reason,
            } => Ok(AdvanceShiftSwapInput {
                id: validate_identifier(&id, "id")?,
                expected_version: validate_version(expected_version, "expectedVersion")?,
                status: "cancelled".to_string(),
                reason: Some(validate_reason(&reason)?),
            }),
        }
    })();
    execute_advance(
        state,
        ctx,
        "workforce.shiftSwaps.respond",
        user,
        tenant_id,
        raw_for_hash,
        parsed_res,
    )
    .await
}

pub async fn decide(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.shiftSwaps.decide") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
        };
    let raw_for_hash = input.unwrap_or(Value::Null);
    let parsed_res = (|| -> Result<AdvanceShiftSwapInput, TrpcError> {
        let raw: DecideSwapRaw = serde_json::from_value(raw_for_hash.clone())
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        match raw {
            DecideSwapRaw::Approved {
                id,
                expected_version,
            } => Ok(AdvanceShiftSwapInput {
                id: validate_identifier(&id, "id")?,
                expected_version: validate_version(expected_version, "expectedVersion")?,
                status: "approved".to_string(),
                reason: None,
            }),
            DecideSwapRaw::Rejected {
                id,
                expected_version,
                reason,
            } => Ok(AdvanceShiftSwapInput {
                id: validate_identifier(&id, "id")?,
                expected_version: validate_version(expected_version, "expectedVersion")?,
                status: "rejected".to_string(),
                reason: Some(validate_reason(&reason)?),
            }),
        }
    })();
    execute_advance(
        state,
        ctx,
        "workforce.shiftSwaps.decide",
        user,
        tenant_id,
        raw_for_hash,
        parsed_res,
    )
    .await
}
