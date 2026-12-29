//! Web Vitals RUM and privacy-safe task measurement storage mirroring
//! `packages/server/src/trpc/routers/observability.ts`.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

use crate::{DbError, nanoid_21, now_iso_utc};

/// Resolves `tenants.settings.telemetryOptIn`, defaulting to `false` on any
/// read or parse error so best-effort telemetry never fails open or 500s.
pub fn is_telemetry_enabled(conn: &Connection, tenant_id: &str) -> bool {
    let raw: Option<String> = match conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()
    {
        Ok(Some(v)) => v,
        _ => return false,
    };
    raw.as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.get("telemetryOptIn").and_then(Value::as_bool))
        == Some(true)
}

pub struct ReportWebVitalArgs<'a> {
    pub tenant_id: Option<&'a str>,
    pub route: &'a str,
    pub metric: &'a str,
    pub value: f64,
    pub rating: &'a str,
    pub device_class: &'a str,
}

pub fn report_web_vital(conn: &Connection, args: &ReportWebVitalArgs<'_>) -> Result<bool, DbError> {
    if let Some(tid) = args.tenant_id
        && !is_telemetry_enabled(conn, tid)
    {
        return Ok(false);
    }

    let id = nanoid_21();
    let now = now_iso_utc();
    conn.execute(
        "INSERT INTO web_vital_samples (
            id, tenant_id, tenant_plan, route, metric, value, rating, device_class, created_at
         ) VALUES (?1, ?2, 'unknown', ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            id,
            args.tenant_id,
            args.route,
            args.metric,
            args.value,
            args.rating,
            args.device_class,
            now,
        ],
    )?;
    Ok(true)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebVitalSampleDto {
    pub id: String,
    pub route: String,
    pub metric: String,
    pub value: f64,
    pub rating: String,
    pub device_class: String,
    pub tenant_plan: String,
    pub created_at: String,
}

pub fn recent_web_vitals(
    conn: &Connection,
    tenant_id: &str,
    limit: i64,
) -> Result<Vec<WebVitalSampleDto>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, route, metric, value, rating, device_class, tenant_plan, created_at
         FROM web_vital_samples
         WHERE tenant_id = ?1
         ORDER BY created_at DESC
         LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, limit], |r| {
            Ok(WebVitalSampleDto {
                id: r.get(0)?,
                route: r.get(1)?,
                metric: r.get(2)?,
                value: r.get(3)?,
                rating: r.get(4)?,
                device_class: r.get(5)?,
                tenant_plan: r.get(6)?,
                created_at: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub struct ReportTaskMeasurementArgs<'a> {
    pub tenant_id: &'a str,
    pub task: &'a str,
    pub route: &'a str,
    pub task_version: i64,
    pub outcome: &'a str,
    pub recovery_outcome: &'a str,
    pub device_class: &'a str,
    pub duration_ms: i64,
    pub time_to_first_usable_control_ms: Option<i64>,
    pub time_to_first_progress_ms: Option<i64>,
    pub interactions_to_first_progress: Option<i64>,
    pub interaction_count: i64,
    pub backtrack_count: i64,
    pub validation_error_count: i64,
    pub recovery_attempt_count: i64,
}

pub fn report_task_measurement(
    conn: &Connection,
    args: &ReportTaskMeasurementArgs<'_>,
) -> Result<bool, DbError> {
    if !is_telemetry_enabled(conn, args.tenant_id) {
        return Ok(false);
    }

    let id = nanoid_21();
    let now = now_iso_utc();
    conn.execute(
        "INSERT INTO task_measurement_samples (
            id, tenant_id, task, route, task_version, outcome, recovery_outcome,
            device_class, duration_ms, time_to_first_usable_control_ms,
            time_to_first_progress_ms, interactions_to_first_progress,
            interaction_count, backtrack_count, validation_error_count,
            recovery_attempt_count, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        params![
            id,
            args.tenant_id,
            args.task,
            args.route,
            args.task_version,
            args.outcome,
            args.recovery_outcome,
            args.device_class,
            args.duration_ms,
            args.time_to_first_usable_control_ms,
            args.time_to_first_progress_ms,
            args.interactions_to_first_progress,
            args.interaction_count,
            args.backtrack_count,
            args.validation_error_count,
            args.recovery_attempt_count,
            now,
        ],
    )?;
    Ok(true)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskMeasurementSampleDto {
    pub id: String,
    pub task: String,
    pub route: String,
    pub task_version: i64,
    pub outcome: String,
    pub recovery_outcome: String,
    pub device_class: String,
    pub duration_ms: i64,
    pub time_to_first_usable_control_ms: Option<i64>,
    pub time_to_first_progress_ms: Option<i64>,
    pub interactions_to_first_progress: Option<i64>,
    pub interaction_count: i64,
    pub backtrack_count: i64,
    pub validation_error_count: i64,
    pub recovery_attempt_count: i64,
    pub created_at: String,
}

pub fn recent_task_measurements(
    conn: &Connection,
    tenant_id: &str,
    limit: i64,
) -> Result<Vec<TaskMeasurementSampleDto>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, task, route, task_version, outcome, recovery_outcome, device_class,
                duration_ms, time_to_first_usable_control_ms, time_to_first_progress_ms,
                interactions_to_first_progress, interaction_count, backtrack_count,
                validation_error_count, recovery_attempt_count, created_at
         FROM task_measurement_samples
         WHERE tenant_id = ?1
         ORDER BY created_at DESC
         LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, limit], |r| {
            Ok(TaskMeasurementSampleDto {
                id: r.get(0)?,
                task: r.get(1)?,
                route: r.get(2)?,
                task_version: r.get(3)?,
                outcome: r.get(4)?,
                recovery_outcome: r.get(5)?,
                device_class: r.get(6)?,
                duration_ms: r.get(7)?,
                time_to_first_usable_control_ms: r.get(8)?,
                time_to_first_progress_ms: r.get(9)?,
                interactions_to_first_progress: r.get(10)?,
                interaction_count: r.get(11)?,
                backtrack_count: r.get(12)?,
                validation_error_count: r.get(13)?,
                recovery_attempt_count: r.get(14)?,
                created_at: r.get(15)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}
