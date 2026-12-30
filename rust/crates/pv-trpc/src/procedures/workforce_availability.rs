//! Workforce weekly availability procedures (`workforce.availability.*`).

use pv_db::employee_availability::{
    AvailabilityError, CreateAvailabilityInput, ListAvailabilityInput, ReplaceAvailabilityInput,
    create_availability_tx, get_availability, list_availability, list_availability_events,
    replace_availability_tx, void_availability_tx,
};
use pv_db::employee_shifts::EmployeeShiftCommandMeta;
use pv_db::js_string_len;
use pv_db::labor_policy::{
    AvailabilitySlot, is_utc_iso_datetime, parse_workforce_date,
    validate_and_sort_availability_slots,
};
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
use crate::procedures::workforce_time_off::handle_workforce_employees;
use crate::procedures::{
    ProcedureOutcome, ProcedureOutput, deserialize_non_null_option, required_nullable,
};

const MAX_SAFE_VERSION: i64 = 9_007_199_254_740_990;

fn sanitize_availability_err(err: TrpcError) -> TrpcError {
    if err.code == TrpcCode::InternalServerError && err.error_code.is_none() {
        TrpcError::new(
            TrpcCode::InternalServerError,
            "Availability is temporarily unavailable; retry the same operation",
        )
        .with_error_code("AVAILABILITY_TEMPORARILY_UNAVAILABLE")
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
        BusinessClockError::Db(e) => sanitize_availability_err(TrpcError::from(e)),
    }
}

fn map_availability_err(err: AvailabilityError) -> TrpcError {
    match err {
        AvailabilityError::BadRequest {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code),
        AvailabilityError::Forbidden {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code),
        AvailabilityError::NotFound {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
        AvailabilityError::Conflict {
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
        AvailabilityError::Clock(c) => map_clock_err(c),
        AvailabilityError::Db(e) => sanitize_availability_err(TrpcError::from(e)),
    }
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

fn validate_reason(raw: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    let len = js_string_len(trimmed);
    if !(10..=500).contains(&len) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid reason")
            .with_zod_field_error("reason", "Reason must be between 10 and 500 characters"));
    }
    Ok(trimmed.to_string())
}

fn validate_date(raw: &str, field: &str) -> Result<String, TrpcError> {
    if parse_workforce_date(raw).is_none() {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid date")
            .with_zod_field_error(field, "Use YYYY-MM-DD"));
    }
    Ok(raw.to_string())
}

fn validate_expected_version(v: i64) -> Result<i64, TrpcError> {
    if !(1..=MAX_SAFE_VERSION).contains(&v) {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid expectedVersion")
                .with_zod_field_error("expectedVersion", "Must be a positive safe integer"),
        );
    }
    Ok(v)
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
struct CursorRaw {
    created_at: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListAvailabilityRawInput {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    user_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    include_voided: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cursor: Option<CursorRaw>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetAvailabilityRawInput {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListEventsRawInput {
    id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    before_version: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateAvailabilityRawInput {
    user_id: String,
    from_date: String,
    #[serde(deserialize_with = "required_nullable")]
    until_date: Option<String>,
    slots: Vec<AvailabilitySlot>,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReplaceAvailabilityRawInput {
    id: String,
    expected_version: i64,
    from_date: String,
    slots: Vec<AvailabilitySlot>,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VoidAvailabilityRawInput {
    id: String,
    expected_version: i64,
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
        "workforce.availability.employees",
        input,
        sanitize_availability_err,
    )
    .await
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.availability.list") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_availability_err(e))),
        };
    let raw: ListAvailabilityRawInput =
        match serde_json::from_value(input.unwrap_or_else(|| Value::Object(Default::default()))) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };
    let parsed = (|| -> Result<ListAvailabilityInput, TrpcError> {
        let user_id = raw
            .user_id
            .map(|s| validate_identifier(&s, "userId"))
            .transpose()?;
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
        Ok(ListAvailabilityInput {
            user_id,
            include_voided: raw.include_voided.unwrap_or(false),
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
            let page = list_availability(conn, &tenant_id, &user.role, &parsed)
                .map_err(map_availability_err)?;
            Ok(serde_json::to_value(page).expect("AvailabilityListPage serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_availability_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn get(state: &AppState, ctx: &RequestContext, input: Option<Value>) -> ProcedureOutcome {
    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "workforce.availability.get")
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_availability_err(e))),
    };
    let raw: GetAvailabilityRawInput = match serde_json::from_value(input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    let id = match validate_identifier(&raw.id, "id") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let row = get_availability(conn, &tenant_id, &user.role, &id)
                .map_err(map_availability_err)?;
            Ok(serde_json::to_value(row).expect("AvailabilityProjection serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_availability_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn events(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.availability.events") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_availability_err(e))),
        };
    let raw: ListEventsRawInput = match serde_json::from_value(input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    let (id, limit) = match (
        validate_identifier(&raw.id, "id"),
        validate_limit(raw.limit, 25),
    ) {
        (Ok(id), Ok(lim)) => (id, lim),
        (Err(e), _) | (_, Err(e)) => return ProcedureOutcome::Handled(Err(e)),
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
            let page =
                list_availability_events(conn, &tenant_id, &user.role, &id, before_version, limit)
                    .map_err(map_availability_err)?;
            Ok(serde_json::to_value(page).expect("AvailabilityEventsPage serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_availability_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.availability.create") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_availability_err(e))),
        };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "workforce.availability.create",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_availability_err(e))),
    };

    let parsed = (|| -> Result<CreateAvailabilityInput, TrpcError> {
        let raw: CreateAvailabilityRawInput = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        let user_id = validate_identifier(&raw.user_id, "userId")?;
        let from_date = validate_date(&raw.from_date, "fromDate")?;
        let until_date = match raw.until_date {
            None => None,
            Some(u) => {
                let valid = validate_date(&u, "untilDate")?;
                if valid <= from_date {
                    return Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "End date must follow start date",
                    )
                    .with_zod_field_error("untilDate", "End date must follow start date"));
                }
                Some(valid)
            }
        };
        let slots = validate_and_sort_availability_slots(&raw.slots).map_err(|msg| {
            TrpcError::new(TrpcCode::BadRequest, msg).with_zod_field_error("slots", msg)
        })?;
        let reason = validate_reason(&raw.reason)?;
        Ok(CreateAvailabilityInput {
            user_id,
            from_date,
            until_date,
            slots,
            reason,
        })
    })();
    let parsed = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "workforce.availability.create",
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
                lookup: cmd.lookup(&tenant_id, "workforce.availability.create"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            create_availability_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &parsed,
            )
            .map_err(map_availability_err)
        });
        match out {
            Ok(created) => {
                let val =
                    serde_json::to_value(&created).expect("AvailabilityMutationResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "workforce.availability.create",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "availability.create",
                        resource_type: "availability",
                        resource_id: created.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_availability_err(err);
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "workforce.availability.create",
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
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_availability_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}

pub async fn replace(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.availability.replace") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_availability_err(e))),
        };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "workforce.availability.replace",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_availability_err(e))),
    };

    let parsed = (|| -> Result<ReplaceAvailabilityInput, TrpcError> {
        let raw: ReplaceAvailabilityRawInput = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        let id = validate_identifier(&raw.id, "id")?;
        let expected_version = validate_expected_version(raw.expected_version)?;
        let from_date = validate_date(&raw.from_date, "fromDate")?;
        let slots = validate_and_sort_availability_slots(&raw.slots).map_err(|msg| {
            TrpcError::new(TrpcCode::BadRequest, msg).with_zod_field_error("slots", msg)
        })?;
        let reason = validate_reason(&raw.reason)?;
        Ok(ReplaceAvailabilityInput {
            id,
            expected_version,
            from_date,
            slots,
            reason,
        })
    })();
    let parsed = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "workforce.availability.replace",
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
                lookup: cmd.lookup(&tenant_id, "workforce.availability.replace"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            replace_availability_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &parsed,
            )
            .map_err(map_availability_err)
        });
        match out {
            Ok(replaced) => {
                let val =
                    serde_json::to_value(&replaced).expect("AvailabilityReplaceResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "workforce.availability.replace",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "availability.replace",
                        resource_type: "availability",
                        resource_id: replaced.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_availability_err(err);
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "workforce.availability.replace",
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
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_availability_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}

pub async fn void_availability(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.availability.void") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_availability_err(e))),
        };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "workforce.availability.void",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_availability_err(e))),
    };

    let parsed = (|| -> Result<(String, i64, String), TrpcError> {
        let raw: VoidAvailabilityRawInput = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        let id = validate_identifier(&raw.id, "id")?;
        let expected_version = validate_expected_version(raw.expected_version)?;
        let reason = validate_reason(&raw.reason)?;
        Ok((id, expected_version, reason))
    })();
    let (id, expected_version, reason) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "workforce.availability.void",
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
                lookup: cmd.lookup(&tenant_id, "workforce.availability.void"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            void_availability_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &id,
                expected_version,
                &reason,
            )
            .map_err(map_availability_err)
        });
        match out {
            Ok(voided) => {
                let val =
                    serde_json::to_value(&voided).expect("AvailabilityMutationResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "workforce.availability.void",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "availability.void",
                        resource_type: "availability",
                        resource_id: voided.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_availability_err(err);
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "workforce.availability.void",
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
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_availability_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}
