//! Workforce recurring schedule plan procedures (`workforce.schedulePlans.*`).

use std::collections::HashSet;

use chrono::Datelike;
use pv_db::employee_schedule_plans::{
    MAX_RECURRENCE_RULES, SchedulePlanError, ScheduleRecurrenceInput, ScheduleRecurrenceRule,
    create_schedule_plan_tx, discard_schedule_plan_tx, get_schedule_plan_display,
    list_schedule_plans, publish_schedule_plan_tx, regenerate_schedule_plan_tx,
};
use pv_db::employee_shifts::EmployeeShiftCommandMeta;
use pv_db::labor_policy::{
    MAX_LIST_DAYS, is_utc_iso_datetime, parse_canonical_time, parse_workforce_date,
};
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
use crate::procedures::workforce_time_off::handle_workforce_employees;
use crate::procedures::{
    ProcedureOutcome, ProcedureOutput, deserialize_non_null_option, required_nullable,
};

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

fn map_plan_err(err: SchedulePlanError) -> TrpcError {
    match err {
        SchedulePlanError::BadRequest {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code),
        SchedulePlanError::Forbidden {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code),
        SchedulePlanError::NotFound {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
        SchedulePlanError::Conflict {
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
        SchedulePlanError::Clock(c) => map_clock_err(c),
        SchedulePlanError::Db(e) => sanitize_schedule_err(TrpcError::from(e)),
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

fn validate_version(v: i64) -> Result<i64, TrpcError> {
    if !(1..=MAX_SAFE_VERSION).contains(&v) {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid expectedVersion")
                .with_zod_field_error("expectedVersion", "Must be a positive safe integer"),
        );
    }
    Ok(v)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RuleRaw {
    id: String,
    user_id: String,
    weekdays: Vec<i64>,
    interval_weeks: i64,
    start_time: String,
    end_time: String,
    end_day_offset: i64,
    #[serde(deserialize_with = "required_nullable")]
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecurrenceRaw {
    site_id: String,
    from_date: String,
    until_date: String,
    anchor_week_start: String,
    rules: Vec<RuleRaw>,
}

fn parse_recurrence(raw: RecurrenceRaw) -> Result<ScheduleRecurrenceInput, TrpcError> {
    let site_id = validate_identifier(&raw.site_id, "recurrence.siteId")?;
    let Some(from) = parse_workforce_date(&raw.from_date) else {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid fromDate")
            .with_zod_field_error("fromDate", "Use YYYY-MM-DD"));
    };
    let Some(until) = parse_workforce_date(&raw.until_date) else {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid untilDate")
            .with_zod_field_error("untilDate", "Use YYYY-MM-DD"));
    };
    let Some(anchor) = parse_workforce_date(&raw.anchor_week_start) else {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid anchorWeekStart")
                .with_zod_field_error("anchorWeekStart", "Use YYYY-MM-DD"),
        );
    };
    let days = until.signed_duration_since(from).num_days();
    if !(1..=MAX_LIST_DAYS).contains(&days) {
        let msg = format!("Select at most {MAX_LIST_DAYS} starting calendar days");
        return Err(TrpcError::new(TrpcCode::BadRequest, msg.clone())
            .with_zod_field_error("untilDate", &msg));
    }
    if anchor.weekday().number_from_monday() != 1 || anchor > from {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Anchor the recurrence on an ISO Monday at or before its first date",
        )
        .with_zod_field_error(
            "anchorWeekStart",
            "Anchor the recurrence on an ISO Monday at or before its first date",
        ));
    }
    if raw.rules.is_empty() || raw.rules.len() > MAX_RECURRENCE_RULES {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid rules")
            .with_zod_field_error("rules", "Provide between 1 and 100 rules"));
    }

    let mut rule_ids = HashSet::with_capacity(raw.rules.len());
    let mut rules = Vec::with_capacity(raw.rules.len());
    for r in raw.rules {
        let id = validate_identifier(&r.id, "rules.id")?;
        if !rule_ids.insert(id.clone()) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Rule identifiers must be unique")
                    .with_zod_field_error("rules", "Rule identifiers must be unique"),
            );
        }
        let user_id = validate_identifier(&r.user_id, "rules.userId")?;
        if r.weekdays.is_empty() || r.weekdays.len() > 7 {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid weekdays")
                .with_zod_field_error("weekdays", "Select between 1 and 7 weekdays"));
        }
        let mut seen_days = HashSet::with_capacity(r.weekdays.len());
        for &d in &r.weekdays {
            if !(1..=7).contains(&d) || !seen_days.insert(d) {
                return Err(
                    TrpcError::new(TrpcCode::BadRequest, "Weekdays must be unique")
                        .with_zod_field_error("weekdays", "Weekdays must be unique"),
                );
            }
        }
        if !(1..=4).contains(&r.interval_weeks) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid intervalWeeks")
                    .with_zod_field_error("intervalWeeks", "Must be between 1 and 4"),
            );
        }
        if parse_canonical_time(&r.start_time).is_none() {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid startTime")
                .with_zod_field_error("startTime", "Use HH:mm"));
        }
        if parse_canonical_time(&r.end_time).is_none() {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid endTime")
                .with_zod_field_error("endTime", "Use HH:mm"));
        }
        if !matches!(r.end_day_offset, 0 | 1) {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid endDayOffset")
                .with_zod_field_error("endDayOffset", "Must be 0 or 1"));
        }
        if r.end_day_offset == 0 && r.end_time <= r.start_time {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Same-day shifts must end after they start",
            )
            .with_zod_field_error("endTime", "Same-day shifts must end after they start"));
        }
        let notes = match r.notes {
            None => None,
            Some(n) => {
                let trimmed = n.trim();
                if js_string_len(trimmed) > 500 {
                    return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid notes")
                        .with_zod_field_error("notes", "Must be at most 500 characters"));
                }
                Some(trimmed.to_string())
            }
        };
        rules.push(ScheduleRecurrenceRule {
            id,
            user_id,
            weekdays: r.weekdays,
            interval_weeks: r.interval_weeks,
            start_time: r.start_time,
            end_time: r.end_time,
            end_day_offset: r.end_day_offset,
            notes,
        });
    }

    Ok(ScheduleRecurrenceInput {
        site_id,
        from_date: raw.from_date,
        until_date: raw.until_date,
        anchor_week_start: raw.anchor_week_start,
        rules,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CursorRaw {
    created_at: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListPlansRaw {
    site_id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cursor: Option<CursorRaw>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetPlanRaw {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreatePlanRaw {
    title: String,
    recurrence: RecurrenceRaw,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RegeneratePlanRaw {
    id: String,
    expected_version: i64,
    title: String,
    recurrence: RecurrenceRaw,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DiscardPlanRaw {
    id: String,
    expected_version: i64,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PublishPlanRaw {
    id: String,
    expected_version: i64,
}

// ============================================================================
// READ HANDLERS
// ============================================================================

pub async fn employees(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    handle_workforce_employees(
        state,
        ctx,
        "workforce.schedulePlans.employees",
        input,
        sanitize_schedule_err,
    )
    .await
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.schedulePlans.list") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
        };
    let raw: ListPlansRaw = match serde_json::from_value(input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    struct ParsedListPlans {
        site_id: String,
        status: Option<String>,
        cursor: Option<(String, String)>,
        limit: i64,
    }
    let parsed = (|| -> Result<ParsedListPlans, TrpcError> {
        let site_id = validate_identifier(&raw.site_id, "siteId")?;
        if let Some(ref st) = raw.status
            && !matches!(st.as_str(), "draft" | "published" | "discarded")
        {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid status")
                .with_zod_field_error("status", "Must be draft, published, or discarded"));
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
                Some((c.created_at, validate_identifier(&c.id, "cursor.id")?))
            }
        };
        let limit = raw.limit.unwrap_or(20);
        if !(1..=50).contains(&limit) {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid limit")
                .with_zod_field_error("limit", "Limit must be between 1 and 50"));
        }
        Ok(ParsedListPlans {
            site_id,
            status: raw.status,
            cursor,
            limit,
        })
    })();
    let ParsedListPlans {
        site_id,
        status,
        cursor,
        limit,
    } = match parsed {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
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
            let cursor_ref = cursor.as_ref().map(|(a, b)| (a.as_str(), b.as_str()));
            let page = list_schedule_plans(
                conn,
                &tenant_id,
                &user.role,
                &site_id,
                status.as_deref(),
                cursor_ref,
                limit,
            )
            .map_err(map_plan_err)?;
            Ok(serde_json::to_value(page).expect("SchedulePlansListPage serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_schedule_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn get(state: &AppState, ctx: &RequestContext, input: Option<Value>) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.schedulePlans.get") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
        };
    let raw: GetPlanRaw = match serde_json::from_value(input.unwrap_or(Value::Null)) {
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
            let display = get_schedule_plan_display(conn, &tenant_id, &user.role, &id)
                .map_err(map_plan_err)?;
            Ok(serde_json::to_value(display).expect("SchedulePlanDisplayResponse serializes"))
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
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.schedulePlans.create") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
        };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "workforce.schedulePlans.create",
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

    let parsed = (|| -> Result<(String, ScheduleRecurrenceInput), TrpcError> {
        let raw: CreatePlanRaw = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        Ok((
            validate_identifier(&raw.title, "title")?,
            parse_recurrence(raw.recurrence)?,
        ))
    })();
    let (title, recurrence) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "workforce.schedulePlans.create",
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
            if !ensure_tenant_site(conn, &tenant_id, &recurrence.site_id)
                .map_err(|e| sanitize_schedule_err(TrpcError::from(e)))?
            {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, "workforce.schedulePlans.create"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            create_schedule_plan_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &title,
                &recurrence,
            )
            .map_err(map_plan_err)
        });
        match out {
            Ok(created) => {
                let val =
                    serde_json::to_value(&created).expect("SchedulePlanMutationResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "workforce.schedulePlans.create",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "schedule_plan.create",
                        resource_type: "schedule_plan",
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
                    "workforce.schedulePlans.create",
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

pub async fn regenerate(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.schedulePlans.regenerate") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
        };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "workforce.schedulePlans.regenerate",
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

    let parsed =
        (|| -> Result<(String, i64, String, ScheduleRecurrenceInput, String), TrpcError> {
            let raw: RegeneratePlanRaw = serde_json::from_value(raw_for_hash)
                .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
            Ok((
                validate_identifier(&raw.id, "id")?,
                validate_version(raw.expected_version)?,
                validate_identifier(&raw.title, "title")?,
                parse_recurrence(raw.recurrence)?,
                validate_reason(&raw.reason)?,
            ))
        })();
    let (id, expected_version, title, recurrence, reason) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "workforce.schedulePlans.regenerate",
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
            if !ensure_tenant_site(conn, &tenant_id, &recurrence.site_id)
                .map_err(|e| sanitize_schedule_err(TrpcError::from(e)))?
            {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, "workforce.schedulePlans.regenerate"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            regenerate_schedule_plan_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &id,
                expected_version,
                &title,
                &recurrence,
                &reason,
            )
            .map_err(map_plan_err)
        });
        match out {
            Ok(updated) => {
                let val =
                    serde_json::to_value(&updated).expect("SchedulePlanMutationResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "workforce.schedulePlans.regenerate",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "schedule_plan.regenerate",
                        resource_type: "schedule_plan",
                        resource_id: updated.id,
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
                    "workforce.schedulePlans.regenerate",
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

pub async fn discard(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.schedulePlans.discard") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
        };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "workforce.schedulePlans.discard",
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

    let parsed = (|| -> Result<(String, i64, String), TrpcError> {
        let raw: DiscardPlanRaw = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        Ok((
            validate_identifier(&raw.id, "id")?,
            validate_version(raw.expected_version)?,
            validate_reason(&raw.reason)?,
        ))
    })();
    let (id, expected_version, reason) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "workforce.schedulePlans.discard",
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
                lookup: cmd.lookup(&tenant_id, "workforce.schedulePlans.discard"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            discard_schedule_plan_tx(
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
            .map_err(map_plan_err)
        });
        match out {
            Ok(updated) => {
                let val =
                    serde_json::to_value(&updated).expect("SchedulePlanMutationResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "workforce.schedulePlans.discard",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "schedule_plan.discard",
                        resource_type: "schedule_plan",
                        resource_id: updated.id,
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
                    "workforce.schedulePlans.discard",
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

pub async fn publish(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.schedulePlans.publish") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_schedule_err(e))),
        };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "workforce.schedulePlans.publish",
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

    let parsed = (|| -> Result<(String, i64), TrpcError> {
        let raw: PublishPlanRaw = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        Ok((
            validate_identifier(&raw.id, "id")?,
            validate_version(raw.expected_version)?,
        ))
    })();
    let (id, expected_version) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "workforce.schedulePlans.publish",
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
                lookup: cmd.lookup(&tenant_id, "workforce.schedulePlans.publish"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            publish_schedule_plan_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &id,
                expected_version,
            )
            .map_err(map_plan_err)
        });
        match out {
            Ok(published) => {
                let val = serde_json::to_value(&published)
                    .expect("SchedulePlanMutationResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "workforce.schedulePlans.publish",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "schedule_plan.publish",
                        resource_type: "schedule_plan",
                        resource_id: published.id,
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
                    "workforce.schedulePlans.publish",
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
