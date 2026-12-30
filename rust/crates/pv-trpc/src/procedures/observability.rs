//! Observability procedures (`observability.{reportWebVital,recentWebVitals,reportTaskMeasurement,recentTaskMeasurements}`).

use pv_db::js_string_len;
use pv_db::observability::{
    ReportTaskMeasurementArgs, ReportWebVitalArgs, recent_task_measurements, recent_web_vitals,
    report_task_measurement, report_web_vital,
};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

const WEB_VITAL_METRICS: &[&str] = &["LCP", "CLS", "INP", "TTFB", "FCP"];
const WEB_VITAL_RATINGS: &[&str] = &["good", "needs-improvement", "poor"];
const DEVICE_CLASSES: &[&str] = &["low", "mid", "high", "unknown"];
const TASK_OUTCOMES: &[&str] = &["success", "abandoned", "failed"];
const TASK_RECOVERY_OUTCOMES: &[&str] = &["not_needed", "succeeded", "failed", "abandoned"];
const MAX_TASK_DURATION_MS: i64 = 86_400_000;
const MAX_TASK_COUNT: i64 = 100_000;

fn default_recent_limit() -> i64 {
    50
}

fn required_nullable_i64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Option::deserialize(d)
}

fn expected_route_for_task(task: &str) -> Option<&'static str> {
    match task {
        "complete_sale" => Some("/sales"),
        "create_product" => Some("/products"),
        "close_day" => Some("/day-close"),
        "receive_stock" => Some("/purchases"),
        "recover_operation" => Some("/operations"),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReportWebVitalInput {
    metric: String,
    value: f64,
    rating: String,
    route: String,
    device_class: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecentLimitInput {
    #[serde(default = "default_recent_limit")]
    limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReportTaskMeasurementInput {
    task: String,
    route: String,
    task_version: i64,
    outcome: String,
    recovery_outcome: String,
    device_class: String,
    duration_ms: i64,
    #[serde(deserialize_with = "required_nullable_i64")]
    time_to_first_usable_control_ms: Option<i64>,
    #[serde(deserialize_with = "required_nullable_i64")]
    time_to_first_progress_ms: Option<i64>,
    #[serde(deserialize_with = "required_nullable_i64")]
    interactions_to_first_progress: Option<i64>,
    interaction_count: i64,
    backtrack_count: i64,
    validation_error_count: i64,
    recovery_attempt_count: i64,
}

pub async fn report_web_vital_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    // Public procedure: tenant_id is derived from the session (None on anonymous loads),
    // never from client input.
    let parsed: ReportWebVitalInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid observability.reportWebVital input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };

    if !WEB_VITAL_METRICS.contains(&parsed.metric.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid web vital metric",
        )
        .with_zod_field_error("metric", "Invalid enum value")));
    }
    if !parsed.value.is_finite() || !(0.0..=1e7).contains(&parsed.value) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Web vital value out of bounds",
        )
        .with_zod_field_error("value", "Number must be between 0 and 10000000")));
    }
    if !WEB_VITAL_RATINGS.contains(&parsed.rating.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid web vital rating",
        )
        .with_zod_field_error("rating", "Invalid enum value")));
    }
    let route_len = js_string_len(&parsed.route);
    if route_len == 0 || route_len > 256 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid route length",
        )
        .with_zod_field_error("route", "Route must be between 1 and 256 characters")));
    }
    if !DEVICE_CLASSES.contains(&parsed.device_class.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid deviceClass",
        )
        .with_zod_field_error("deviceClass", "Invalid enum value")));
    }

    let tenant_id = ctx.tenant_id.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let accepted = db.with_conn(|conn| {
            report_web_vital(
                conn,
                &ReportWebVitalArgs {
                    tenant_id: tenant_id.as_deref(),
                    route: &parsed.route,
                    metric: &parsed.metric,
                    value: parsed.value,
                    rating: &parsed.rating,
                    device_class: &parsed.device_class,
                },
            )
        })?;
        Ok(ProcedureOutput::ok(json!({ "accepted": accepted })))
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

pub async fn recent_web_vitals_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "observability.recentWebVitals", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        )));
    }

    let parsed: RecentLimitInput = match raw_input {
        None | Some(Value::Null) => RecentLimitInput { limit: 50 },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid observability.recentWebVitals input: {e}"),
                )));
            }
        },
    };
    if !(1..=200).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 200")));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| recent_web_vitals(conn, &tenant_id, parsed.limit))?;
        let val = serde_json::to_value(rows)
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

pub async fn report_task_measurement_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_tenant(&state.db, ctx, "observability.reportTaskMeasurement", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: ReportTaskMeasurementInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid observability.reportTaskMeasurement input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };

    let Some(expected_route) = expected_route_for_task(&parsed.task) else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid task",
        )
        .with_zod_field_error("task", "Invalid enum value")));
    };
    if !matches!(
        parsed.route.as_str(),
        "/sales" | "/products" | "/day-close" | "/purchases" | "/operations"
    ) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid route",
        )
        .with_zod_field_error("route", "Invalid enum value")));
    }
    if !(1..=1000).contains(&parsed.task_version) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "taskVersion must be between 1 and 1000",
        )
        .with_zod_field_error("taskVersion", "Number must be between 1 and 1000")));
    }
    if !TASK_OUTCOMES.contains(&parsed.outcome.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid outcome",
        )
        .with_zod_field_error("outcome", "Invalid enum value")));
    }
    if !TASK_RECOVERY_OUTCOMES.contains(&parsed.recovery_outcome.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid recoveryOutcome",
        )
        .with_zod_field_error("recoveryOutcome", "Invalid enum value")));
    }
    if !DEVICE_CLASSES.contains(&parsed.device_class.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid deviceClass",
        )
        .with_zod_field_error("deviceClass", "Invalid enum value")));
    }
    if !(0..=MAX_TASK_DURATION_MS).contains(&parsed.duration_ms) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "durationMs out of bounds",
        )
        .with_zod_field_error("durationMs", "Number out of bounds")));
    }
    if let Some(v) = parsed.time_to_first_usable_control_ms
        && !(0..=MAX_TASK_DURATION_MS).contains(&v)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "timeToFirstUsableControlMs out of bounds",
        )
        .with_zod_field_error("timeToFirstUsableControlMs", "Number out of bounds")));
    }
    if let Some(v) = parsed.time_to_first_progress_ms
        && !(0..=MAX_TASK_DURATION_MS).contains(&v)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "timeToFirstProgressMs out of bounds",
        )
        .with_zod_field_error("timeToFirstProgressMs", "Number out of bounds")));
    }
    if let Some(v) = parsed.interactions_to_first_progress
        && !(0..=MAX_TASK_COUNT).contains(&v)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "interactionsToFirstProgress out of bounds",
        )
        .with_zod_field_error("interactionsToFirstProgress", "Number out of bounds")));
    }
    for (field, value) in [
        ("interactionCount", parsed.interaction_count),
        ("backtrackCount", parsed.backtrack_count),
        ("validationErrorCount", parsed.validation_error_count),
        ("recoveryAttemptCount", parsed.recovery_attempt_count),
    ] {
        if !(0..=MAX_TASK_COUNT).contains(&value) {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("{field} out of bounds"),
            )
            .with_zod_field_error(field, "Number out of bounds")));
        }
    }

    // Cross-field invariants matching `reportTaskMeasurementInput.superRefine`.
    if parsed.route != expected_route {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Route does not match the measured task",
        )
        .with_zod_field_error("route", "Route does not match the measured task")));
    }
    if parsed
        .time_to_first_usable_control_ms
        .is_some_and(|v| v > parsed.duration_ms)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Usable-control timing cannot exceed task duration",
        )
        .with_zod_field_error(
            "timeToFirstUsableControlMs",
            "Usable-control timing cannot exceed task duration",
        )));
    }
    if parsed
        .time_to_first_progress_ms
        .is_some_and(|v| v > parsed.duration_ms)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "First-progress timing cannot exceed task duration",
        )
        .with_zod_field_error(
            "timeToFirstProgressMs",
            "First-progress timing cannot exceed task duration",
        )));
    }
    if parsed.time_to_first_progress_ms.is_none() != parsed.interactions_to_first_progress.is_none()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "First-progress timing and interaction count must both be present or absent",
        )
        .with_zod_field_error(
            "interactionsToFirstProgress",
            "First-progress timing and interaction count must both be present or absent",
        )));
    }
    if parsed
        .interactions_to_first_progress
        .is_some_and(|v| v > parsed.interaction_count)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "First-progress interactions cannot exceed total interactions",
        )
        .with_zod_field_error(
            "interactionsToFirstProgress",
            "First-progress interactions cannot exceed total interactions",
        )));
    }
    if (parsed.recovery_attempt_count == 0 && parsed.recovery_outcome != "not_needed")
        || (parsed.recovery_attempt_count > 0 && parsed.recovery_outcome == "not_needed")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Recovery outcome must match whether recovery was attempted",
        )
        .with_zod_field_error(
            "recoveryOutcome",
            "Recovery outcome must match whether recovery was attempted",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let accepted = db.with_conn(|conn| {
            report_task_measurement(
                conn,
                &ReportTaskMeasurementArgs {
                    tenant_id: &tenant_id,
                    task: &parsed.task,
                    route: &parsed.route,
                    task_version: parsed.task_version,
                    outcome: &parsed.outcome,
                    recovery_outcome: &parsed.recovery_outcome,
                    device_class: &parsed.device_class,
                    duration_ms: parsed.duration_ms,
                    time_to_first_usable_control_ms: parsed.time_to_first_usable_control_ms,
                    time_to_first_progress_ms: parsed.time_to_first_progress_ms,
                    interactions_to_first_progress: parsed.interactions_to_first_progress,
                    interaction_count: parsed.interaction_count,
                    backtrack_count: parsed.backtrack_count,
                    validation_error_count: parsed.validation_error_count,
                    recovery_attempt_count: parsed.recovery_attempt_count,
                },
            )
        })?;
        Ok(ProcedureOutput::ok(json!({ "accepted": accepted })))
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

pub async fn recent_task_measurements_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "observability.recentTaskMeasurements", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        )));
    }

    let parsed: RecentLimitInput = match raw_input {
        None | Some(Value::Null) => RecentLimitInput { limit: 50 },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid observability.recentTaskMeasurements input: {e}"),
                )));
            }
        },
    };
    if !(1..=200).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 200")));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| recent_task_measurements(conn, &tenant_id, parsed.limit))?;
        let val = serde_json::to_value(rows)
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
