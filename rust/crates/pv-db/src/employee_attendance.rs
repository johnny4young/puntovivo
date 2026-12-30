//! Attendance reports, exports, plan-vs-actual reconciliation, operational labor
//! costs, and immutable attendance corrections (`employeeShifts.attendance.*`),
//! matching:
//! - `packages/server/src/services/labor/attendance-evidence.ts`
//! - `packages/server/src/services/labor/attendance-report.ts`
//! - `packages/server/src/services/labor/attendance-reconciliation-reads.ts`
//! - `packages/server/src/application/workforce/attendance-reconciliation.ts`
//! - `packages/server/src/services/labor/labor-costing.ts`
//! - `packages/server/src/services/labor/attendance-corrections.ts`

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::employee_shifts::EmployeeShiftCommandMeta;
use crate::idempotency::complete_command_in_tx;
use crate::labor_policy::{
    BROAD_QUERY_MARGIN_MS, CostComponent, MAX_LIST_DAYS, MAX_SHIFT_DURATION_MS,
    OperationalCostAttendanceRow, OperationalCostContract, OperationalShiftCostRow,
    OvertimeBreakInput, OvertimeShiftAllocation, OvertimeShiftInput, add_calendar_days_strict,
    aggregate_operational_cost_totals, calculate_overtime, calendar_date_in_tz, duration_seconds,
    estimate_operational_shift_cost, is_overtime_country, labor_week_start_date,
    manager_can_target, parse_iso_ms, profiles_in_range, visible_roles_for_actor,
    zoned_wall_time_to_iso,
};
use crate::locale::{
    BusinessClockError, assert_tenant_business_clock_current, resolve_tenant_business_clock,
    resolve_tenant_locale,
};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, epoch_ms_to_iso_utc, nanoid_21, now_iso_utc};

const CANDIDATE_LIMIT: usize = 20;
const RECONCILIATION_MARGIN_MS: i64 = 36 * 60 * 60 * 1_000;

#[derive(Debug)]
pub enum AttendanceError {
    BadRequest {
        error_code: &'static str,
        message: String,
    },
    Forbidden {
        error_code: &'static str,
        message: &'static str,
    },
    NotFound {
        error_code: &'static str,
        message: &'static str,
    },
    Conflict {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Internal {
        error_code: &'static str,
        message: &'static str,
    },
    Clock(BusinessClockError),
    Db(DbError),
}

impl From<DbError> for AttendanceError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for AttendanceError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

impl From<BusinessClockError> for AttendanceError {
    fn from(e: BusinessClockError) -> Self {
        Self::Clock(e)
    }
}

// ============================================================================
// EFFECTIVE ATTENDANCE EVIDENCE (`attendance-evidence.ts`)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionBreakSnapshot {
    pub id: String,
    pub started_at: String,
    pub ended_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveAttendanceBreak {
    pub id: String,
    pub employee_shift_id: String,
    pub started_at: String,
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OriginalAttendanceEvidence {
    pub clocked_in_at: String,
    pub clocked_out_at: Option<String>,
    pub breaks: Vec<EffectiveAttendanceBreak>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LatestCorrectionMeta {
    pub id: String,
    pub version: i64,
    pub reason: String,
    pub created_by_user_id: String,
    pub created_by_name: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveAttendanceRow {
    pub id: String,
    pub user_id: String,
    pub user_name: String,
    pub user_role: String,
    pub site_id: String,
    pub site_name: String,
    pub clocked_in_at: String,
    pub clocked_out_at: Option<String>,
    pub breaks: Vec<EffectiveAttendanceBreak>,
    pub original: OriginalAttendanceEvidence,
    pub correction: Option<LatestCorrectionMeta>,
}

fn load_effective_attendance_rows_by_ids(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    candidate_ids: &[String],
) -> Result<Vec<EffectiveAttendanceRow>, DbError> {
    let mut unique_ids: Vec<&str> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for id in candidate_ids {
        if seen.insert(id.as_str()) {
            unique_ids.push(id.as_str());
        }
    }
    if unique_ids.is_empty() {
        return Ok(Vec::new());
    }

    let ids_json = serde_json::to_string(&unique_ids).unwrap_or_else(|_| "[]".to_string());
    let roles = visible_roles_for_actor(actor_role);
    let roles_json = serde_json::to_string(&roles).unwrap_or_else(|_| "[]".to_string());

    struct RawShift {
        id: String,
        user_id: String,
        user_name: String,
        user_role: String,
        site_id: String,
        site_name: String,
        clocked_in_at: String,
        clocked_out_at: Option<String>,
    }
    let rows: Vec<RawShift> = {
        let mut stmt = conn.prepare(
            "SELECT es.id, es.user_id, u.name, u.role, es.site_id, s.name,
                    es.clocked_in_at, es.clocked_out_at
             FROM employee_shifts es
             INNER JOIN users u ON es.user_id = u.id AND u.tenant_id = ?1
             INNER JOIN sites s ON es.site_id = s.id AND s.tenant_id = ?1
             WHERE es.tenant_id = ?1
               AND es.id IN (SELECT value FROM json_each(?2))
               AND u.role IN (SELECT value FROM json_each(?3))",
        )?;
        stmt.query_map(params![tenant_id, ids_json, roles_json], |r| {
            Ok(RawShift {
                id: r.get(0)?,
                user_id: r.get(1)?,
                user_name: r.get(2)?,
                user_role: r.get(3)?,
                site_id: r.get(4)?,
                site_name: r.get(5)?,
                clocked_in_at: r.get(6)?,
                clocked_out_at: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    struct CorrectionRow {
        id: String,
        employee_shift_id: String,
        version: i64,
        clocked_in_at: String,
        clocked_out_at: String,
        breaks: Vec<CorrectionBreakSnapshot>,
        reason: String,
        created_by_user_id: String,
        created_at: String,
    }
    let mut latest_by_shift: HashMap<String, CorrectionRow> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, employee_shift_id, version, clocked_in_at, clocked_out_at,
                    breaks_json, reason, created_by_user_id, created_at
             FROM employee_shift_corrections
             WHERE tenant_id = ?1
               AND employee_shift_id IN (SELECT value FROM json_each(?2))
             ORDER BY employee_shift_id ASC, version DESC",
        )?;
        let corr_rows = stmt.query_map(params![tenant_id, ids_json], |r| {
            let breaks_raw: String = r.get(5)?;
            let breaks: Vec<CorrectionBreakSnapshot> =
                serde_json::from_str(&breaks_raw).unwrap_or_default();
            Ok(CorrectionRow {
                id: r.get(0)?,
                employee_shift_id: r.get(1)?,
                version: r.get(2)?,
                clocked_in_at: r.get(3)?,
                clocked_out_at: r.get(4)?,
                breaks,
                reason: r.get(6)?,
                created_by_user_id: r.get(7)?,
                created_at: r.get(8)?,
            })
        })?;
        for res in corr_rows {
            let c = res?;
            latest_by_shift
                .entry(c.employee_shift_id.clone())
                .or_insert(c);
        }
    }

    let creator_ids: Vec<&str> = latest_by_shift
        .values()
        .map(|c| c.created_by_user_id.as_str())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let mut creator_names: HashMap<String, String> = HashMap::new();
    if !creator_ids.is_empty() {
        let cids_json = serde_json::to_string(&creator_ids).unwrap_or_else(|_| "[]".to_string());
        let mut stmt = conn.prepare(
            "SELECT id, name FROM users
             WHERE tenant_id = ?1 AND id IN (SELECT value FROM json_each(?2))",
        )?;
        for res in stmt.query_map(params![tenant_id, cids_json], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (id, name) = res?;
            creator_names.insert(id, name);
        }
    }

    let mut raw_breaks_by_shift: HashMap<String, Vec<EffectiveAttendanceBreak>> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, employee_shift_id, started_at, ended_at
             FROM employee_shift_breaks
             WHERE tenant_id = ?1
               AND employee_shift_id IN (SELECT value FROM json_each(?2))
             ORDER BY started_at ASC, id ASC",
        )?;
        for res in stmt.query_map(params![tenant_id, ids_json], |r| {
            Ok(EffectiveAttendanceBreak {
                id: r.get(0)?,
                employee_shift_id: r.get(1)?,
                started_at: r.get(2)?,
                ended_at: r.get(3)?,
            })
        })? {
            let b = res?;
            raw_breaks_by_shift
                .entry(b.employee_shift_id.clone())
                .or_default()
                .push(b);
        }
    }

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let original_breaks = raw_breaks_by_shift.remove(&row.id).unwrap_or_default();
        let corr = latest_by_shift.remove(&row.id);
        let (eff_in, eff_out, eff_breaks, corr_meta) = if let Some(c) = corr {
            let eff_b: Vec<EffectiveAttendanceBreak> = c
                .breaks
                .into_iter()
                .map(|b| EffectiveAttendanceBreak {
                    id: b.id,
                    employee_shift_id: row.id.clone(),
                    started_at: b.started_at,
                    ended_at: Some(b.ended_at),
                })
                .collect();
            let creator_name = creator_names
                .get(&c.created_by_user_id)
                .cloned()
                .unwrap_or_else(|| c.created_by_user_id.clone());
            (
                c.clocked_in_at,
                Some(c.clocked_out_at),
                eff_b,
                Some(LatestCorrectionMeta {
                    id: c.id,
                    version: c.version,
                    reason: c.reason,
                    created_by_user_id: c.created_by_user_id,
                    created_by_name: creator_name,
                    created_at: c.created_at,
                }),
            )
        } else {
            (
                row.clocked_in_at.clone(),
                row.clocked_out_at.clone(),
                original_breaks.clone(),
                None,
            )
        };
        out.push(EffectiveAttendanceRow {
            id: row.id,
            user_id: row.user_id,
            user_name: row.user_name,
            user_role: row.user_role,
            site_id: row.site_id,
            site_name: row.site_name,
            clocked_in_at: eff_in,
            clocked_out_at: eff_out,
            breaks: eff_breaks,
            original: OriginalAttendanceEvidence {
                clocked_in_at: row.clocked_in_at,
                clocked_out_at: row.clocked_out_at,
                breaks: original_breaks,
            },
            correction: corr_meta,
        });
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn load_effective_attendance_rows(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    from: &str,
    to: &str,
    site_id: Option<&str>,
    user_id: Option<&str>,
    user_ids: Option<&[String]>,
) -> Result<Vec<EffectiveAttendanceRow>, DbError> {
    if let Some(uids) = user_ids
        && uids.is_empty()
    {
        return Ok(Vec::new());
    }
    let roles = visible_roles_for_actor(actor_role);
    let roles_json = serde_json::to_string(&roles).unwrap_or_else(|_| "[]".to_string());
    let uids_json = user_ids.map(|u| serde_json::to_string(u).unwrap_or_else(|_| "[]".to_string()));

    let mut raw_sql = String::from(
        "SELECT es.id
         FROM employee_shifts es
         INNER JOIN users u ON es.user_id = u.id AND u.tenant_id = ?1
         INNER JOIN sites s ON es.site_id = s.id AND s.tenant_id = ?1
         WHERE es.tenant_id = ?1
           AND es.clocked_in_at < ?2
           AND (es.clocked_out_at IS NULL OR es.clocked_out_at > ?3)
           AND u.role IN (SELECT value FROM json_each(?4))",
    );
    let mut raw_bind: Vec<rusqlite::types::Value> = vec![
        rusqlite::types::Value::Text(tenant_id.to_string()),
        rusqlite::types::Value::Text(to.to_string()),
        rusqlite::types::Value::Text(from.to_string()),
        rusqlite::types::Value::Text(roles_json.clone()),
    ];
    if let Some(sid) = site_id {
        raw_bind.push(rusqlite::types::Value::Text(sid.to_string()));
        raw_sql.push_str(&format!(" AND es.site_id = ?{}", raw_bind.len()));
    }
    if let Some(uid) = user_id {
        raw_bind.push(rusqlite::types::Value::Text(uid.to_string()));
        raw_sql.push_str(&format!(" AND es.user_id = ?{}", raw_bind.len()));
    }
    if let Some(ref uj) = uids_json {
        raw_bind.push(rusqlite::types::Value::Text(uj.clone()));
        raw_sql.push_str(&format!(
            " AND es.user_id IN (SELECT value FROM json_each(?{}))",
            raw_bind.len()
        ));
    }

    let mut corr_sql = String::from(
        "SELECT c.employee_shift_id
         FROM employee_shift_corrections c
         INNER JOIN employee_shifts es ON c.employee_shift_id = es.id AND es.tenant_id = ?1
         INNER JOIN users u ON es.user_id = u.id AND u.tenant_id = ?1
         INNER JOIN sites s ON es.site_id = s.id AND s.tenant_id = ?1
         WHERE c.tenant_id = ?1
           AND c.clocked_in_at < ?2
           AND c.clocked_out_at > ?3
           AND u.role IN (SELECT value FROM json_each(?4))",
    );
    let mut corr_bind: Vec<rusqlite::types::Value> = vec![
        rusqlite::types::Value::Text(tenant_id.to_string()),
        rusqlite::types::Value::Text(to.to_string()),
        rusqlite::types::Value::Text(from.to_string()),
        rusqlite::types::Value::Text(roles_json),
    ];
    if let Some(sid) = site_id {
        corr_bind.push(rusqlite::types::Value::Text(sid.to_string()));
        corr_sql.push_str(&format!(" AND es.site_id = ?{}", corr_bind.len()));
    }
    if let Some(uid) = user_id {
        corr_bind.push(rusqlite::types::Value::Text(uid.to_string()));
        corr_sql.push_str(&format!(" AND es.user_id = ?{}", corr_bind.len()));
    }
    if let Some(ref uj) = uids_json {
        corr_bind.push(rusqlite::types::Value::Text(uj.clone()));
        corr_sql.push_str(&format!(
            " AND es.user_id IN (SELECT value FROM json_each(?{}))",
            corr_bind.len()
        ));
    }

    let mut candidate_ids: Vec<String> = Vec::new();
    {
        let mut stmt = conn.prepare(&raw_sql)?;
        for res in stmt.query_map(rusqlite::params_from_iter(raw_bind.iter()), |r| {
            r.get::<_, String>(0)
        })? {
            candidate_ids.push(res?);
        }
    }
    {
        let mut stmt = conn.prepare(&corr_sql)?;
        for res in stmt.query_map(rusqlite::params_from_iter(corr_bind.iter()), |r| {
            r.get::<_, String>(0)
        })? {
            candidate_ids.push(res?);
        }
    }
    if candidate_ids.is_empty() {
        return Ok(Vec::new());
    }

    let mut rows =
        load_effective_attendance_rows_by_ids(conn, tenant_id, actor_role, &candidate_ids)?;
    rows.retain(|row| {
        row.clocked_in_at.as_str() < to && row.clocked_out_at.as_deref().unwrap_or(to) > from
    });
    rows.sort_by(|a, b| {
        a.clocked_in_at
            .cmp(&b.clocked_in_at)
            .then(a.user_name.cmp(&b.user_name))
            .then(a.id.cmp(&b.id))
    });
    Ok(rows)
}

// ============================================================================
// ATTENDANCE LIST / EXPORT (`attendance-report.ts`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct AttendanceReportFilter {
    pub from_date: String,
    pub to_date: String,
    pub site_id: Option<String>,
    pub user_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OvertimePolicyProfileSummary {
    pub id: &'static str,
    pub effective_from: Option<&'static str>,
    pub weekly_regular_seconds: i64,
    pub daily_regular_seconds: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OvertimePolicySummary {
    pub supported: bool,
    pub country_code: String,
    pub calculation_from_date: String,
    pub calculation_to_date: String,
    pub profiles: Vec<OvertimePolicyProfileSummary>,
    pub limitations: Vec<&'static str>,
    pub source_urls: Vec<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttendanceReportRow {
    #[serde(flatten)]
    pub effective: EffectiveAttendanceRow,
    pub status: &'static str,
    pub elapsed_seconds: i64,
    pub break_seconds: i64,
    pub worked_seconds: i64,
    pub overtime: Option<OvertimeShiftAllocation>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttendanceReportResponse {
    pub time_zone: String,
    pub generated_at: String,
    pub overtime_policy: OvertimePolicySummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_page: Option<i64>,
    pub total: usize,
    pub rows: Vec<AttendanceReportRow>,
}

fn assert_attendance_range(
    from_date: &str,
    to_date: &str,
    error_code: &'static str,
    label: &str,
) -> Result<(), AttendanceError> {
    let valid_from = add_calendar_days_strict(from_date, 0).as_deref() == Some(from_date);
    let valid_to = add_calendar_days_strict(to_date, 0).as_deref() == Some(to_date);
    if !valid_from || !valid_to {
        return Err(AttendanceError::BadRequest {
            error_code,
            message: format!("The {label} date range is invalid."),
        });
    }
    let Some(max_to) = add_calendar_days_strict(from_date, MAX_LIST_DAYS) else {
        return Err(AttendanceError::BadRequest {
            error_code,
            message: format!("The {label} date range is invalid."),
        });
    };
    if to_date <= from_date || max_to.as_str() < to_date {
        return Err(AttendanceError::BadRequest {
            error_code,
            message: format!("{label} ranges must span 1 to {MAX_LIST_DAYS} days."),
        });
    }
    Ok(())
}

fn assert_attendance_filters(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    filter: &AttendanceReportFilter,
) -> Result<(), AttendanceError> {
    if let Some(ref sid) = filter.site_id {
        let found: Option<String> = conn
            .query_row(
                "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![sid, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if found.is_none() {
            return Err(AttendanceError::NotFound {
                error_code: "EMPLOYEE_SHIFT_ATTENDANCE_SITE_NOT_FOUND",
                message: "The attendance site was not found.",
            });
        }
    }
    if let Some(ref uid) = filter.user_id {
        let role: Option<String> = conn
            .query_row(
                "SELECT role FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![uid, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if !role
            .as_deref()
            .is_some_and(|r| manager_can_target(actor_role, r))
        {
            return Err(AttendanceError::NotFound {
                error_code: "EMPLOYEE_SHIFT_ATTENDANCE_EMPLOYEE_NOT_FOUND",
                message: "The attendance employee was not found.",
            });
        }
    }
    Ok(())
}

pub fn build_employee_attendance_report(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    filter: &AttendanceReportFilter,
    pagination: Option<(i64, i64)>,
) -> Result<AttendanceReportResponse, AttendanceError> {
    assert_attendance_range(
        &filter.from_date,
        &filter.to_date,
        "EMPLOYEE_SHIFT_ATTENDANCE_RANGE_INVALID",
        "Attendance",
    )?;
    assert_attendance_filters(conn, tenant_id, actor_role, filter)?;

    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let generated_at = now_iso_utc();
    let Some(from_iso) = zoned_wall_time_to_iso(&filter.from_date, "00:00", &locale.timezone)
    else {
        return Err(AttendanceError::BadRequest {
            error_code: "EMPLOYEE_SHIFT_ATTENDANCE_RANGE_INVALID",
            message: "The attendance date range is invalid.".to_string(),
        });
    };
    let Some(to_iso) = zoned_wall_time_to_iso(&filter.to_date, "00:00", &locale.timezone) else {
        return Err(AttendanceError::BadRequest {
            error_code: "EMPLOYEE_SHIFT_ATTENDANCE_RANGE_INVALID",
            message: "The attendance date range is invalid.".to_string(),
        });
    };

    let effective_rows = load_effective_attendance_rows(
        conn,
        tenant_id,
        actor_role,
        &from_iso,
        &to_iso,
        filter.site_id.as_deref(),
        filter.user_id.as_deref(),
        None,
    )?;
    let total = effective_rows.len();
    let visible_rows: Vec<EffectiveAttendanceRow> = if let Some((page, per_page)) = pagination {
        let start = ((page - 1).max(0) as usize).saturating_mul(per_page.max(0) as usize);
        let end = start.saturating_add(per_page.max(0) as usize);
        effective_rows
            .into_iter()
            .skip(start)
            .take(end.saturating_sub(start))
            .collect()
    } else {
        effective_rows
    };

    let visible_user_ids: Vec<String> = visible_rows
        .iter()
        .map(|r| r.user_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let supported = is_overtime_country(&locale.country_code);
    let calc_from_date = labor_week_start_date(&filter.from_date, locale.first_day_of_week)
        .unwrap_or_else(|| filter.from_date.clone());
    let prev_to =
        add_calendar_days_strict(&filter.to_date, -1).unwrap_or_else(|| filter.from_date.clone());
    let calc_to_date = labor_week_start_date(&prev_to, locale.first_day_of_week)
        .and_then(|d| add_calendar_days_strict(&d, 7))
        .unwrap_or_else(|| filter.to_date.clone());

    let overtime_by_shift = if supported && !visible_user_ids.is_empty() {
        let calc_from_iso = zoned_wall_time_to_iso(&calc_from_date, "00:00", &locale.timezone)
            .unwrap_or_else(|| from_iso.clone());
        let calc_to_iso = zoned_wall_time_to_iso(&calc_to_date, "00:00", &locale.timezone)
            .unwrap_or_else(|| to_iso.clone());
        let calc_rows = load_effective_attendance_rows(
            conn,
            tenant_id,
            actor_role,
            &calc_from_iso,
            &calc_to_iso,
            None,
            None,
            Some(&visible_user_ids),
        )?;
        let ot_shifts: Vec<OvertimeShiftInput> = calc_rows
            .into_iter()
            .filter_map(|row| {
                let started_at = if row.clocked_in_at.as_str() < calc_from_iso.as_str() {
                    calc_from_iso.clone()
                } else {
                    row.clocked_in_at
                };
                let obs_end = row.clocked_out_at.unwrap_or_else(|| generated_at.clone());
                let ended_at = if obs_end.as_str() > calc_to_iso.as_str() {
                    calc_to_iso.clone()
                } else {
                    obs_end
                };
                if ended_at <= started_at {
                    return None;
                }
                Some(OvertimeShiftInput {
                    id: row.id,
                    user_id: row.user_id,
                    started_at,
                    ended_at,
                    breaks: row
                        .breaks
                        .into_iter()
                        .map(|b| OvertimeBreakInput {
                            started_at: b.started_at,
                            ended_at: b.ended_at,
                        })
                        .collect(),
                })
            })
            .collect();
        calculate_overtime(
            &locale.country_code,
            &locale.timezone,
            locale.first_day_of_week,
            &ot_shifts,
        )
    } else {
        HashMap::new()
    };

    let policy_profiles = profiles_in_range(&locale.country_code, &calc_from_date, &calc_to_date);
    let mut limitations: Vec<&'static str> = Vec::new();
    let mut source_urls: Vec<&'static str> = Vec::new();
    let mut profile_summaries = Vec::with_capacity(policy_profiles.len());
    for p in policy_profiles {
        profile_summaries.push(OvertimePolicyProfileSummary {
            id: p.id,
            effective_from: if p.effective_from == "0001-01-01" {
                None
            } else {
                Some(p.effective_from)
            },
            weekly_regular_seconds: p.weekly_regular_seconds,
            daily_regular_seconds: p.daily_regular_seconds,
        });
        for &l in p.limitations {
            if !limitations.contains(&l) {
                limitations.push(l);
            }
        }
        for &u in p.source_urls {
            if !source_urls.contains(&u) {
                source_urls.push(u);
            }
        }
    }

    let rows: Vec<AttendanceReportRow> = visible_rows
        .into_iter()
        .map(|row| {
            let obs_end = row.clocked_out_at.as_deref().unwrap_or(&generated_at);
            let break_seconds: i64 = row
                .breaks
                .iter()
                .map(|b| duration_seconds(&b.started_at, b.ended_at.as_deref().unwrap_or(obs_end)))
                .sum();
            let elapsed_seconds = duration_seconds(&row.clocked_in_at, obs_end);
            let status = if row.clocked_out_at.is_some() {
                "closed"
            } else {
                "active"
            };
            let overtime = overtime_by_shift.get(&row.id).cloned();
            AttendanceReportRow {
                effective: row,
                status,
                elapsed_seconds,
                break_seconds,
                worked_seconds: (elapsed_seconds - break_seconds).max(0),
                overtime,
            }
        })
        .collect();

    Ok(AttendanceReportResponse {
        time_zone: locale.timezone,
        generated_at,
        overtime_policy: OvertimePolicySummary {
            supported,
            country_code: locale.country_code,
            calculation_from_date: calc_from_date,
            calculation_to_date: calc_to_date,
            profiles: profile_summaries,
            limitations,
            source_urls,
        },
        page: pagination.map(|(p, _)| p),
        per_page: pagination.map(|(_, pp)| pp),
        total,
        rows,
    })
}

// ============================================================================
// PLAN VS ACTUAL & RECONCILIATION (`attendance-reconciliation*.ts`)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanActualCursor {
    pub starts_at: String,
    pub id: String,
}

#[derive(Debug, Clone)]
pub struct ListPlanActualInput {
    pub from_date: String,
    pub to_date: String,
    pub site_id: Option<String>,
    pub user_id: Option<String>,
    pub cursor: Option<PlanActualCursor>,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanActualReconciliationMeta {
    pub id: String,
    pub version: i64,
    pub outcome: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanActualActualSummary {
    pub id: String,
    pub site_id: String,
    pub site_name: String,
    pub clocked_in_at: String,
    pub clocked_out_at: Option<String>,
    pub break_seconds: i64,
    pub worked_seconds: i64,
    pub correction_version: Option<i64>,
    pub site_mismatch: bool,
    pub late_seconds: i64,
    pub early_departure_seconds: Option<i64>,
    pub overrun_seconds: i64,
    pub variance_seconds: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanActualItem {
    pub scheduled_shift_id: String,
    pub scheduled_shift_version: i64,
    pub user_id: String,
    pub user_name: String,
    pub planned_site_id: String,
    pub planned_site_name: String,
    pub planned_starts_at: String,
    pub planned_ends_at: String,
    pub planned_time_zone: String,
    pub planned_seconds: i64,
    pub can_confirm_no_show: bool,
    pub state: &'static str,
    pub reconciliation: Option<PlanActualReconciliationMeta>,
    pub actual: Option<PlanActualActualSummary>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListPlanActualResponse {
    pub time_zone: String,
    pub generated_at: String,
    pub items: Vec<PlanActualItem>,
    pub next_cursor: Option<PlanActualCursor>,
}

pub fn list_plan_actual(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    input: &ListPlanActualInput,
) -> Result<ListPlanActualResponse, AttendanceError> {
    assert_attendance_range(
        &input.from_date,
        &input.to_date,
        "ATTENDANCE_RECONCILIATION_RANGE_INVALID",
        "Planned-vs-actual",
    )?;
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let from_ms = parse_iso_ms(&format!("{}T00:00:00.000Z", input.from_date)).ok_or_else(|| {
        AttendanceError::BadRequest {
            error_code: "ATTENDANCE_RECONCILIATION_RANGE_INVALID",
            message: "The planned-vs-actual date range is invalid".to_string(),
        }
    })?;
    let to_ms = parse_iso_ms(&format!("{}T00:00:00.000Z", input.to_date)).ok_or_else(|| {
        AttendanceError::BadRequest {
            error_code: "ATTENDANCE_RECONCILIATION_RANGE_INVALID",
            message: "The planned-vs-actual date range is invalid".to_string(),
        }
    })?;
    let lower = epoch_ms_to_iso_utc(from_ms - BROAD_QUERY_MARGIN_MS);
    let upper = epoch_ms_to_iso_utc(to_ms + BROAD_QUERY_MARGIN_MS);
    let roles = visible_roles_for_actor(actor_role);
    let roles_json = serde_json::to_string(&roles).unwrap_or_else(|_| "[]".to_string());

    struct PlanRow {
        id: String,
        user_id: String,
        user_name: String,
        site_id: String,
        site_name: String,
        starts_at: String,
        ends_at: String,
        time_zone: String,
        schedule_version: i64,
        rec_id: Option<String>,
        rec_version: Option<i64>,
        outcome: Option<String>,
        employee_shift_id: Option<String>,
        planned_starts_at: Option<String>,
        planned_ends_at: Option<String>,
        planned_time_zone: Option<String>,
    }

    let mut sql = String::from(
        "SELECT ss.id, ss.user_id, u.name, ss.site_id, s.name,
                ss.starts_at, ss.ends_at, ss.time_zone, ss.version,
                r.id, r.version, r.outcome, r.employee_shift_id,
                r.planned_starts_at, r.planned_ends_at, r.planned_time_zone
         FROM scheduled_shifts ss
         INNER JOIN users u ON u.tenant_id = ?1 AND u.id = ss.user_id
         INNER JOIN sites s ON s.tenant_id = ?1 AND s.id = ss.site_id
         LEFT JOIN employee_shift_reconciliations r
           ON r.tenant_id = ?1 AND r.scheduled_shift_id = ss.id
         WHERE ss.tenant_id = ?1
           AND ss.status = 'scheduled'
           AND u.role IN (SELECT value FROM json_each(?2))
           AND ss.starts_at < ?3
           AND ss.ends_at > ?4",
    );
    let mut bind: Vec<rusqlite::types::Value> = vec![
        rusqlite::types::Value::Text(tenant_id.to_string()),
        rusqlite::types::Value::Text(roles_json),
        rusqlite::types::Value::Text(upper),
        rusqlite::types::Value::Text(lower),
    ];
    if let Some(ref sid) = input.site_id {
        bind.push(rusqlite::types::Value::Text(sid.clone()));
        sql.push_str(&format!(" AND ss.site_id = ?{}", bind.len()));
    }
    if let Some(ref uid) = input.user_id {
        bind.push(rusqlite::types::Value::Text(uid.clone()));
        sql.push_str(&format!(" AND ss.user_id = ?{}", bind.len()));
    }
    if let Some(ref cur) = input.cursor {
        bind.push(rusqlite::types::Value::Text(cur.starts_at.clone()));
        let s_idx = bind.len();
        bind.push(rusqlite::types::Value::Text(cur.id.clone()));
        let id_idx = bind.len();
        sql.push_str(&format!(
            " AND (ss.starts_at > ?{s_idx} OR (ss.starts_at = ?{s_idx} AND ss.id > ?{id_idx}))"
        ));
    }
    sql.push_str(" ORDER BY ss.starts_at ASC, ss.id ASC");

    let mut stmt = conn.prepare(&sql)?;
    let all_rows = stmt.query_map(rusqlite::params_from_iter(bind.iter()), |r| {
        Ok(PlanRow {
            id: r.get(0)?,
            user_id: r.get(1)?,
            user_name: r.get(2)?,
            site_id: r.get(3)?,
            site_name: r.get(4)?,
            starts_at: r.get(5)?,
            ends_at: r.get(6)?,
            time_zone: r.get(7)?,
            schedule_version: r.get(8)?,
            rec_id: r.get(9)?,
            rec_version: r.get(10)?,
            outcome: r.get(11)?,
            employee_shift_id: r.get(12)?,
            planned_starts_at: r.get(13)?,
            planned_ends_at: r.get(14)?,
            planned_time_zone: r.get(15)?,
        })
    })?;

    let mut collected: Vec<PlanRow> = Vec::new();
    for res in all_rows {
        let row = res?;
        let Some(local_start) = calendar_date_in_tz(&row.starts_at, &row.time_zone) else {
            continue;
        };
        let Some(end_ms) = parse_iso_ms(&row.ends_at) else {
            continue;
        };
        let inclusive_end = epoch_ms_to_iso_utc(end_ms - 1);
        let Some(local_end) = calendar_date_in_tz(&inclusive_end, &row.time_zone) else {
            continue;
        };
        if local_start.as_str() < input.to_date.as_str()
            && local_end.as_str() >= input.from_date.as_str()
        {
            collected.push(row);
            if collected.len() > input.limit {
                break;
            }
        }
    }

    let has_more = collected.len() > input.limit;
    let visible: Vec<PlanRow> = collected.into_iter().take(input.limit).collect();
    let actual_ids: Vec<String> = visible
        .iter()
        .filter_map(|r| r.employee_shift_id.clone())
        .collect();
    let actual_rows =
        load_effective_attendance_rows_by_ids(conn, tenant_id, actor_role, &actual_ids)?;
    let actual_by_id: HashMap<String, EffectiveAttendanceRow> =
        actual_rows.into_iter().map(|r| (r.id.clone(), r)).collect();

    let generated_at = now_iso_utc();
    let items: Vec<PlanActualItem> = visible
        .into_iter()
        .map(|row| {
            let planned_starts_at = row.planned_starts_at.unwrap_or(row.starts_at);
            let planned_ends_at = row.planned_ends_at.unwrap_or(row.ends_at);
            let planned_time_zone = row.planned_time_zone.unwrap_or(row.time_zone);
            let planned_seconds = duration_seconds(&planned_starts_at, &planned_ends_at);
            let actual_opt = row
                .employee_shift_id
                .as_deref()
                .and_then(|id| actual_by_id.get(id));

            let state = if row.rec_id.is_some() {
                if row.outcome.as_deref() == Some("no_show") {
                    "no_show"
                } else if actual_opt.and_then(|a| a.clocked_out_at.as_ref()).is_some() {
                    "attended"
                } else {
                    "in_progress"
                }
            } else if planned_ends_at.as_str() <= generated_at.as_str() {
                "needs_review"
            } else {
                "scheduled"
            };

            let reconciliation = match (row.rec_id, row.rec_version, row.outcome) {
                (Some(id), Some(version), Some(outcome)) => Some(PlanActualReconciliationMeta {
                    id,
                    version,
                    outcome,
                }),
                _ => None,
            };

            let actual = actual_opt.map(|a| {
                let obs_end = a.clocked_out_at.as_deref().unwrap_or(&generated_at);
                let break_seconds: i64 = a
                    .breaks
                    .iter()
                    .map(|b| {
                        duration_seconds(&b.started_at, b.ended_at.as_deref().unwrap_or(obs_end))
                    })
                    .sum();
                let elapsed_seconds = duration_seconds(&a.clocked_in_at, obs_end);
                let worked_seconds = (elapsed_seconds - break_seconds).max(0);
                PlanActualActualSummary {
                    id: a.id.clone(),
                    site_id: a.site_id.clone(),
                    site_name: a.site_name.clone(),
                    clocked_in_at: a.clocked_in_at.clone(),
                    clocked_out_at: a.clocked_out_at.clone(),
                    break_seconds,
                    worked_seconds,
                    correction_version: a.correction.as_ref().map(|c| c.version),
                    site_mismatch: a.site_id != row.site_id,
                    late_seconds: duration_seconds(&planned_starts_at, &a.clocked_in_at).max(0),
                    early_departure_seconds: a
                        .clocked_out_at
                        .as_deref()
                        .map(|co| duration_seconds(co, &planned_ends_at).max(0)),
                    overrun_seconds: a
                        .clocked_out_at
                        .as_deref()
                        .map(|co| duration_seconds(&planned_ends_at, co).max(0))
                        .unwrap_or(0),
                    variance_seconds: worked_seconds - planned_seconds,
                }
            });

            PlanActualItem {
                scheduled_shift_id: row.id,
                scheduled_shift_version: row.schedule_version,
                user_id: row.user_id,
                user_name: row.user_name,
                planned_site_id: row.site_id,
                planned_site_name: row.site_name,
                can_confirm_no_show: planned_ends_at.as_str() <= generated_at.as_str(),
                planned_starts_at,
                planned_ends_at,
                planned_time_zone,
                planned_seconds,
                state,
                reconciliation,
                actual,
            }
        })
        .collect();

    let next_cursor = if has_more {
        items.last().map(|last| PlanActualCursor {
            starts_at: last.planned_starts_at.clone(),
            id: last.scheduled_shift_id.clone(),
        })
    } else {
        None
    };

    Ok(ListPlanActualResponse {
        time_zone: locale.timezone,
        generated_at,
        items,
        next_cursor,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconciliationCandidateItem {
    pub id: String,
    pub site_id: String,
    pub site_name: String,
    pub clocked_in_at: String,
    pub clocked_out_at: Option<String>,
    pub break_seconds: i64,
    pub worked_seconds: i64,
    pub correction_version: Option<i64>,
    pub currently_linked: bool,
}

pub fn list_reconciliation_candidates(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    scheduled_shift_id: &str,
) -> Result<Vec<ReconciliationCandidateItem>, AttendanceError> {
    struct SchedInfo {
        id: String,
        user_id: String,
        user_role: String,
        starts_at: String,
        ends_at: String,
        status: String,
        current_employee_shift_id: Option<String>,
    }
    let sched: Option<SchedInfo> = conn
        .query_row(
            "SELECT ss.id, ss.user_id, u.role, ss.starts_at, ss.ends_at, ss.status, r.employee_shift_id
             FROM scheduled_shifts ss
             INNER JOIN users u ON u.tenant_id = ?1 AND u.id = ss.user_id
             LEFT JOIN employee_shift_reconciliations r
               ON r.tenant_id = ?1 AND r.scheduled_shift_id = ss.id
             WHERE ss.tenant_id = ?1 AND ss.id = ?2
             LIMIT 1",
            params![tenant_id, scheduled_shift_id],
            |r| {
                Ok(SchedInfo {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    user_role: r.get(2)?,
                    starts_at: r.get(3)?,
                    ends_at: r.get(4)?,
                    status: r.get(5)?,
                    current_employee_shift_id: r.get(6)?,
                })
            },
        )
        .optional()?;
    let Some(sched) =
        sched.filter(|s| s.status == "scheduled" && manager_can_target(actor_role, &s.user_role))
    else {
        return Err(AttendanceError::NotFound {
            error_code: "ATTENDANCE_RECONCILIATION_NOT_FOUND",
            message: "The scheduled shift is not available for reconciliation",
        });
    };

    let s_ms = parse_iso_ms(&sched.starts_at).unwrap_or(0);
    let e_ms = parse_iso_ms(&sched.ends_at).unwrap_or(s_ms);
    let from = epoch_ms_to_iso_utc(s_ms - BROAD_QUERY_MARGIN_MS);
    let to = epoch_ms_to_iso_utc(e_ms + BROAD_QUERY_MARGIN_MS);

    let rows = load_effective_attendance_rows(
        conn,
        tenant_id,
        actor_role,
        &from,
        &to,
        None,
        Some(&sched.user_id),
        None,
    )?;

    let mut claim_by_attendance: HashMap<String, String> = HashMap::new();
    if !rows.is_empty() {
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        let ids_json = serde_json::to_string(&ids).unwrap_or_else(|_| "[]".to_string());
        let mut stmt = conn.prepare(
            "SELECT employee_shift_id, scheduled_shift_id
             FROM employee_shift_reconciliations
             WHERE tenant_id = ?1
               AND employee_shift_id IN (SELECT value FROM json_each(?2))",
        )?;
        for res in stmt.query_map(params![tenant_id, ids_json], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
        })? {
            let (emp_shift_opt, sched_id) = res?;
            if let Some(es_id) = emp_shift_opt {
                claim_by_attendance.insert(es_id, sched_id);
            }
        }
    }

    let generated_at = now_iso_utc();
    Ok(rows
        .into_iter()
        .filter(|row| {
            claim_by_attendance
                .get(&row.id)
                .is_none_or(|claim| claim == &sched.id)
        })
        .take(CANDIDATE_LIMIT)
        .map(|row| {
            let obs_end = row.clocked_out_at.as_deref().unwrap_or(&generated_at);
            let break_seconds: i64 = row
                .breaks
                .iter()
                .map(|b| duration_seconds(&b.started_at, b.ended_at.as_deref().unwrap_or(obs_end)))
                .sum();
            let elapsed_seconds = duration_seconds(&row.clocked_in_at, obs_end);
            ReconciliationCandidateItem {
                currently_linked: sched.current_employee_shift_id.as_deref()
                    == Some(row.id.as_str()),
                id: row.id,
                site_id: row.site_id,
                site_name: row.site_name,
                clocked_in_at: row.clocked_in_at,
                clocked_out_at: row.clocked_out_at,
                break_seconds,
                worked_seconds: (elapsed_seconds - break_seconds).max(0),
                correction_version: row.correction.map(|c| c.version),
            }
        })
        .collect())
}

#[derive(Debug, Clone)]
pub struct RecordReconciliationInput {
    pub scheduled_shift_id: String,
    pub scheduled_shift_version: i64,
    pub expected_version: i64,
    pub outcome: String,
    pub employee_shift_id: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordReconciliationResult {
    pub id: String,
    pub scheduled_shift_id: String,
    pub outcome: String,
    pub version: i64,
}

#[derive(Debug, Clone)]
struct ReconciliationDbRow {
    id: String,
    scheduled_shift_id: String,
    employee_shift_id: Option<String>,
    outcome: String,
    scheduled_shift_version: i64,
    user_id: String,
    site_id: String,
    planned_starts_at: String,
    planned_ends_at: String,
    planned_time_zone: String,
    version: i64,
    updated_at: String,
}

fn map_reconciliation_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ReconciliationDbRow> {
    Ok(ReconciliationDbRow {
        id: r.get(0)?,
        scheduled_shift_id: r.get(1)?,
        employee_shift_id: r.get(2)?,
        outcome: r.get(3)?,
        scheduled_shift_version: r.get(4)?,
        user_id: r.get(5)?,
        site_id: r.get(6)?,
        planned_starts_at: r.get(7)?,
        planned_ends_at: r.get(8)?,
        planned_time_zone: r.get(9)?,
        version: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

fn reconciliation_snapshot_json(row: &ReconciliationDbRow) -> Value {
    json!({
        "scheduledShiftId": row.scheduled_shift_id,
        "employeeShiftId": row.employee_shift_id,
        "outcome": row.outcome,
        "scheduledShiftVersion": row.scheduled_shift_version,
        "userId": row.user_id,
        "siteId": row.site_id,
        "plannedStartsAt": row.planned_starts_at,
        "plannedEndsAt": row.planned_ends_at,
        "plannedTimeZone": row.planned_time_zone,
        "version": row.version,
    })
}

fn assert_workforce_authority_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
) -> Result<(), AttendanceError> {
    let db_role: Option<String> = tx
        .query_row(
            "SELECT role FROM users WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1",
            params![tenant_id, actor_id],
            |r| r.get(0),
        )
        .optional()?;
    let tenant_ok: Option<String> = tx
        .query_row(
            "SELECT id FROM tenants WHERE id = ?1 AND is_active = 1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if tenant_ok.is_none()
        || db_role.as_deref() != Some(actor_role)
        || !matches!(actor_role, "admin" | "manager")
    {
        return Err(AttendanceError::Forbidden {
            error_code: "AUTH_IDENTITY_CHANGED",
            message: "Workforce authority changed; sign in again",
        });
    }
    Ok(())
}

pub fn record_attendance_reconciliation_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &EmployeeShiftCommandMeta<'_>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    input: &RecordReconciliationInput,
) -> Result<RecordReconciliationResult, AttendanceError> {
    let not_found = || AttendanceError::NotFound {
        error_code: "ATTENDANCE_RECONCILIATION_NOT_FOUND",
        message: "The scheduled or attendance shift is not available for reconciliation",
    };

    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_workforce_authority_in_tx(&tx, tenant_id, actor_id, actor_role)?;
    assert_tenant_business_clock_current(&tx, tenant_id, &clock, Utc::now())?;

    struct SchedRow {
        id: String,
        user_id: String,
        user_role: String,
        site_id: String,
        starts_at: String,
        ends_at: String,
        time_zone: String,
        status: String,
        version: i64,
    }
    let sched: Option<SchedRow> = tx
        .query_row(
            "SELECT ss.id, ss.user_id, u.role, ss.site_id, ss.starts_at, ss.ends_at,
                    ss.time_zone, ss.status, ss.version
             FROM scheduled_shifts ss
             INNER JOIN users u ON u.tenant_id = ?1 AND u.id = ss.user_id
             WHERE ss.tenant_id = ?1 AND ss.id = ?2
             LIMIT 1",
            params![tenant_id, input.scheduled_shift_id],
            |r| {
                Ok(SchedRow {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    user_role: r.get(2)?,
                    site_id: r.get(3)?,
                    starts_at: r.get(4)?,
                    ends_at: r.get(5)?,
                    time_zone: r.get(6)?,
                    status: r.get(7)?,
                    version: r.get(8)?,
                })
            },
        )
        .optional()?;
    let Some(sched) = sched.filter(|s| manager_can_target(actor_role, &s.user_role)) else {
        return Err(not_found());
    };

    let current: Option<ReconciliationDbRow> = tx
        .query_row(
            "SELECT id, scheduled_shift_id, employee_shift_id, outcome, scheduled_shift_version,
                    user_id, site_id, planned_starts_at, planned_ends_at, planned_time_zone,
                    version, updated_at
             FROM employee_shift_reconciliations
             WHERE tenant_id = ?1 AND scheduled_shift_id = ?2
             LIMIT 1",
            params![tenant_id, sched.id],
            map_reconciliation_row,
        )
        .optional()?;

    let current_version = current.as_ref().map(|c| c.version).unwrap_or(0);
    if current_version != input.expected_version {
        return Err(AttendanceError::Conflict {
            error_code: "STALE_VERSION",
            message: format!(
                "Stale attendanceReconciliation version: no row matched version {}",
                input.expected_version
            ),
            details: Some(json!({
                "entity": "attendanceReconciliation",
                "suppliedVersion": input.expected_version,
            })),
        });
    }

    if let Some(ref cur) = current {
        if cur.scheduled_shift_version != input.scheduled_shift_version {
            return Err(not_found());
        }
    } else if sched.status != "scheduled" || sched.version != input.scheduled_shift_version {
        return Err(AttendanceError::Conflict {
            error_code: "ATTENDANCE_RECONCILIATION_PLAN_CHANGED",
            message: "The planned shift changed before it could be reconciled".to_string(),
            details: None,
        });
    }

    let now_iso = now_iso_utc();
    if input.outcome == "no_show" && sched.ends_at.as_str() > now_iso.as_str() {
        return Err(AttendanceError::Conflict {
            error_code: "ATTENDANCE_RECONCILIATION_NO_SHOW_EARLY",
            message: "A no-show can only be confirmed after the planned shift ends".to_string(),
            details: None,
        });
    }

    if input.outcome == "attended" {
        let Some(ref emp_shift_id) = input.employee_shift_id else {
            return Err(not_found());
        };
        let att: Option<(String, String, Option<String>)> = tx
            .query_row(
                "SELECT user_id, clocked_in_at, clocked_out_at
                 FROM employee_shifts
                 WHERE tenant_id = ?1 AND id = ?2
                 LIMIT 1",
                params![tenant_id, emp_shift_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((att_user_id, raw_in, raw_out)) = att else {
            return Err(not_found());
        };
        let corr: Option<(String, String)> = tx
            .query_row(
                "SELECT clocked_in_at, clocked_out_at
                 FROM employee_shift_corrections
                 WHERE tenant_id = ?1 AND employee_shift_id = ?2
                 ORDER BY version DESC
                 LIMIT 1",
                params![tenant_id, emp_shift_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let eff_in = corr.as_ref().map(|(i, _)| i.as_str()).unwrap_or(&raw_in);
        let eff_out = corr
            .as_ref()
            .map(|(_, o)| o.as_str())
            .or(raw_out.as_deref())
            .unwrap_or(&now_iso);

        let (Some(in_ms), Some(out_ms), Some(ss_ms), Some(se_ms)) = (
            parse_iso_ms(eff_in),
            parse_iso_ms(eff_out),
            parse_iso_ms(&sched.starts_at),
            parse_iso_ms(&sched.ends_at),
        ) else {
            return Err(not_found());
        };
        if att_user_id != sched.user_id
            || in_ms >= se_ms + RECONCILIATION_MARGIN_MS
            || out_ms <= ss_ms - RECONCILIATION_MARGIN_MS
        {
            return Err(not_found());
        }

        let claimed_sched: Option<String> = tx
            .query_row(
                "SELECT scheduled_shift_id
                 FROM employee_shift_reconciliations
                 WHERE tenant_id = ?1 AND employee_shift_id = ?2
                 LIMIT 1",
                params![tenant_id, emp_shift_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(other_sched) = claimed_sched
            && other_sched != sched.id
        {
            return Err(AttendanceError::Conflict {
                error_code: "ATTENDANCE_RECONCILIATION_ATTENDANCE_CLAIMED",
                message: "This attendance shift is already reconciled to another planned shift"
                    .to_string(),
                details: None,
            });
        }
    }

    if let Some(ref cur) = current
        && cur.outcome == input.outcome
        && cur.employee_shift_id == input.employee_shift_id
    {
        let out = RecordReconciliationResult {
            id: cur.id.clone(),
            scheduled_shift_id: cur.scheduled_shift_id.clone(),
            outcome: cur.outcome.clone(),
            version: cur.version,
        };
        let val = serde_json::to_value(&out).unwrap_or_else(|_| json!({}));
        complete_command_in_tx(
            &tx,
            &cmd.lookup,
            &cmd.identity,
            cmd.reservation_id,
            cmd.request_hash,
            &val,
        )?;
        tx.commit()?;
        return Ok(out);
    }

    let (saved_row, before_row) = if let Some(cur) = current {
        let next_version = input.expected_version + 1;
        let changed = tx.execute(
            "UPDATE employee_shift_reconciliations
             SET employee_shift_id = ?1,
                 outcome = ?2,
                 version = ?3,
                 updated_by_user_id = ?4,
                 updated_at = ?5
             WHERE tenant_id = ?6 AND id = ?7 AND version = ?8",
            params![
                input.employee_shift_id,
                input.outcome,
                next_version,
                actor_id,
                now_iso,
                tenant_id,
                cur.id,
                input.expected_version,
            ],
        )?;
        if changed != 1 {
            return Err(AttendanceError::Conflict {
                error_code: "STALE_VERSION",
                message: format!(
                    "Stale attendanceReconciliation version: no row matched version {}",
                    input.expected_version
                ),
                details: Some(json!({
                    "entity": "attendanceReconciliation",
                    "suppliedVersion": input.expected_version,
                })),
            });
        }
        let updated = tx
            .query_row(
                "SELECT id, scheduled_shift_id, employee_shift_id, outcome, scheduled_shift_version,
                        user_id, site_id, planned_starts_at, planned_ends_at, planned_time_zone,
                        version, updated_at
                 FROM employee_shift_reconciliations
                 WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
                params![tenant_id, cur.id],
                map_reconciliation_row,
            )
            .optional()?
            .ok_or_else(not_found)?;
        (updated, Some(cur))
    } else {
        let id = nanoid_21();
        tx.execute(
            "INSERT INTO employee_shift_reconciliations (
                id, tenant_id, scheduled_shift_id, employee_shift_id, outcome,
                scheduled_shift_version, user_id, site_id,
                planned_starts_at, planned_ends_at, planned_time_zone,
                version, created_by_user_id, updated_by_user_id, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 1, ?12, ?12, ?13, ?13)",
            params![
                id,
                tenant_id,
                sched.id,
                input.employee_shift_id,
                input.outcome,
                sched.version,
                sched.user_id,
                sched.site_id,
                sched.starts_at,
                sched.ends_at,
                sched.time_zone,
                actor_id,
                now_iso,
            ],
        )?;
        let created = tx
            .query_row(
                "SELECT id, scheduled_shift_id, employee_shift_id, outcome, scheduled_shift_version,
                        user_id, site_id, planned_starts_at, planned_ends_at, planned_time_zone,
                        version, updated_at
                 FROM employee_shift_reconciliations
                 WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
                params![tenant_id, id],
                map_reconciliation_row,
            )
            .optional()?
            .ok_or_else(not_found)?;
        (created, None)
    };

    let before_snap_str = before_row
        .as_ref()
        .map(|b| reconciliation_snapshot_json(b).to_string());
    let after_snap_str = reconciliation_snapshot_json(&saved_row).to_string();
    let event_kind = if before_row.is_some() {
        "revised"
    } else {
        "created"
    };
    tx.execute(
        "INSERT INTO employee_shift_reconciliation_events (
            id, tenant_id, reconciliation_id, version, kind, actor_id,
            operation_id, reason, before_json, after_json, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            nanoid_21(),
            tenant_id,
            saved_row.id,
            saved_row.version,
            event_kind,
            actor_id,
            cmd.operation_id,
            input.reason,
            before_snap_str,
            after_snap_str,
            saved_row.updated_at,
        ],
    )?;

    let audit_before = before_row
        .as_ref()
        .map(|b| json!({ "version": b.version, "outcome": b.outcome }));
    let audit_after = json!({
        "version": saved_row.version,
        "outcome": saved_row.outcome,
        "scheduledShiftId": saved_row.scheduled_shift_id,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "attendance_reconciliation.changed",
            resource_type: "attendance_reconciliation",
            resource_id: &saved_row.id,
            before: audit_before.as_ref(),
            after: Some(&audit_after),
            metadata: None,
            operation_id: Some(cmd.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let result = RecordReconciliationResult {
        id: saved_row.id.clone(),
        scheduled_shift_id: saved_row.scheduled_shift_id,
        outcome: saved_row.outcome,
        version: saved_row.version,
    };
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "employee_shift_reconciliations",
            entity_id: &saved_row.id,
            operation: if before_row.is_some() {
                "update"
            } else {
                "create"
            },
            data: &result_val,
            device_id: Some(cmd.lookup.device_id),
            operation_id: Some(cmd.operation_id),
            idempotency_key: Some(cmd.lookup.idempotency_key),
        },
    )?;
    complete_command_in_tx(
        &tx,
        &cmd.lookup,
        &cmd.identity,
        cmd.reservation_id,
        cmd.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

// ============================================================================
// OPERATIONAL LABOR COST (`labor-costing.ts`)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationalLaborCostResponse {
    pub kind: &'static str,
    pub time_zone: String,
    pub generated_at: String,
    pub from_date: String,
    pub to_date: String,
    pub worked_seconds: i64,
    pub priced_seconds: i64,
    pub unavailable_seconds: i64,
    pub totals: Vec<CostComponent>,
    pub unavailable_total_currencies: Vec<String>,
    pub rows: Vec<OperationalShiftCostRow>,
    pub limitations: [&'static str; 4],
}

pub fn list_operational_labor_cost(
    conn: &Connection,
    tenant_id: &str,
    filter: &AttendanceReportFilter,
) -> Result<OperationalLaborCostResponse, AttendanceError> {
    let attendance = build_employee_attendance_report(conn, tenant_id, "admin", filter, None)?;
    let Some(win_start) = zoned_wall_time_to_iso(&filter.from_date, "00:00", &attendance.time_zone)
    else {
        return Err(AttendanceError::BadRequest {
            error_code: "EMPLOYEE_SHIFT_ATTENDANCE_RANGE_INVALID",
            message: "The attendance date range is invalid.".to_string(),
        });
    };
    let Some(win_end) = zoned_wall_time_to_iso(&filter.to_date, "00:00", &attendance.time_zone)
    else {
        return Err(AttendanceError::BadRequest {
            error_code: "EMPLOYEE_SHIFT_ATTENDANCE_RANGE_INVALID",
            message: "The attendance date range is invalid.".to_string(),
        });
    };

    let user_ids: Vec<String> = attendance
        .rows
        .iter()
        .map(|r| r.effective.user_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let mut contracts_by_user: HashMap<String, Vec<OperationalCostContract>> = HashMap::new();
    if !user_ids.is_empty() {
        let uids_json = serde_json::to_string(&user_ids).unwrap_or_else(|_| "[]".to_string());
        let mut stmt = conn.prepare(
            "SELECT user_id, effective_from, effective_until, time_zone, currency_code,
                    pay_basis, pay_amount, costing_hourly_rate
             FROM employment_contracts
             WHERE tenant_id = ?1
               AND user_id IN (SELECT value FROM json_each(?2))
               AND voided_at IS NULL
               AND effective_from < ?3
               AND (effective_until IS NULL OR effective_until > ?4)",
        )?;
        for res in stmt.query_map(
            params![tenant_id, uids_json, filter.to_date, filter.from_date],
            |r| {
                Ok(OperationalCostContract {
                    user_id: r.get(0)?,
                    effective_from: r.get(1)?,
                    effective_until: r.get(2)?,
                    time_zone: r.get(3)?,
                    currency_code: r.get(4)?,
                    pay_basis: r.get(5)?,
                    pay_amount: r.get(6)?,
                    costing_hourly_rate: r.get(7)?,
                })
            },
        )? {
            let c = res?;
            contracts_by_user
                .entry(c.user_id.clone())
                .or_default()
                .push(c);
        }
    }

    let empty_contracts: Vec<OperationalCostContract> = Vec::new();
    let rows: Vec<OperationalShiftCostRow> = attendance
        .rows
        .iter()
        .map(|r| {
            let att_row = OperationalCostAttendanceRow {
                id: r.effective.id.clone(),
                user_id: r.effective.user_id.clone(),
                user_name: r.effective.user_name.clone(),
                site_id: r.effective.site_id.clone(),
                site_name: r.effective.site_name.clone(),
                clocked_in_at: r.effective.clocked_in_at.clone(),
                clocked_out_at: r.effective.clocked_out_at.clone(),
                breaks: r
                    .effective
                    .breaks
                    .iter()
                    .map(|b| OvertimeBreakInput {
                        started_at: b.started_at.clone(),
                        ended_at: b.ended_at.clone(),
                    })
                    .collect(),
            };
            let user_contracts = contracts_by_user
                .get(&r.effective.user_id)
                .unwrap_or(&empty_contracts);
            estimate_operational_shift_cost(
                &att_row,
                user_contracts,
                &win_start,
                &win_end,
                &attendance.generated_at,
            )
        })
        .collect();

    let (totals, unavailable_total_currencies) = aggregate_operational_cost_totals(&rows);
    let worked_seconds = rows.iter().map(|r| r.worked_seconds).sum();
    let priced_seconds = rows.iter().map(|r| r.priced_seconds).sum();
    let unavailable_seconds = rows.iter().map(|r| r.unavailable_seconds).sum();

    Ok(OperationalLaborCostResponse {
        kind: "regular_operational_estimate",
        time_zone: attendance.time_zone,
        generated_at: attendance.generated_at,
        from_date: filter.from_date.clone(),
        to_date: filter.to_date.clone(),
        worked_seconds,
        priced_seconds,
        unavailable_seconds,
        totals,
        unavailable_total_currencies,
        rows,
        limitations: [
            "regular_time_only",
            "not_payroll",
            "no_statutory_premiums",
            "no_benefits_or_taxes",
        ],
    })
}

// ============================================================================
// ATTENDANCE CORRECTIONS (`attendance-corrections.ts`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct CorrectionBreakInput {
    pub id: Option<String>,
    pub start_date: String,
    pub start_time: String,
    pub end_date: String,
    pub end_time: String,
}

#[derive(Debug, Clone)]
pub struct CreateAttendanceCorrectionInput {
    pub employee_shift_id: String,
    pub expected_version: i64,
    pub start_date: String,
    pub start_time: String,
    pub end_date: String,
    pub end_time: String,
    pub breaks: Vec<CorrectionBreakInput>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttendanceCorrectionListItem {
    pub id: String,
    pub version: i64,
    pub clocked_in_at: String,
    pub clocked_out_at: String,
    pub breaks: Vec<CorrectionBreakSnapshot>,
    pub reason: String,
    pub created_by_user_id: String,
    pub created_by_name: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttendanceCorrectionCreatedRow {
    pub id: String,
    pub tenant_id: String,
    pub employee_shift_id: String,
    pub version: i64,
    pub clocked_in_at: String,
    pub clocked_out_at: String,
    pub breaks: Vec<CorrectionBreakSnapshot>,
    pub reason: String,
    pub created_by_user_id: String,
    pub created_at: String,
}

struct ManageableShiftRow {
    id: String,
    user_name: String,
    user_role: String,
    site_id: String,
    site_name: String,
    clocked_in_at: String,
    clocked_out_at: Option<String>,
}

fn get_manageable_shift(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    shift_id: &str,
) -> Result<ManageableShiftRow, AttendanceError> {
    let row: Option<ManageableShiftRow> = conn
        .query_row(
            "SELECT es.id, u.name, u.role, es.site_id, s.name, es.clocked_in_at, es.clocked_out_at
             FROM employee_shifts es
             INNER JOIN users u ON es.user_id = u.id AND u.tenant_id = ?1
             INNER JOIN sites s ON es.site_id = s.id AND s.tenant_id = ?1
             WHERE es.id = ?2 AND es.tenant_id = ?1
             LIMIT 1",
            params![tenant_id, shift_id],
            |r| {
                Ok(ManageableShiftRow {
                    id: r.get(0)?,
                    user_name: r.get(1)?,
                    user_role: r.get(2)?,
                    site_id: r.get(3)?,
                    site_name: r.get(4)?,
                    clocked_in_at: r.get(5)?,
                    clocked_out_at: r.get(6)?,
                })
            },
        )
        .optional()?;
    match row {
        Some(r) if manager_can_target(actor_role, &r.user_role) => Ok(r),
        _ => Err(AttendanceError::NotFound {
            error_code: "EMPLOYEE_SHIFT_CORRECTION_NOT_FOUND",
            message: "The attendance shift is not available for correction.",
        }),
    }
}

pub fn list_employee_attendance_corrections(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    employee_shift_id: &str,
) -> Result<Vec<AttendanceCorrectionListItem>, AttendanceError> {
    get_manageable_shift(conn, tenant_id, actor_role, employee_shift_id)?;

    struct RawCorr {
        id: String,
        version: i64,
        clocked_in_at: String,
        clocked_out_at: String,
        breaks: Vec<CorrectionBreakSnapshot>,
        reason: String,
        created_by_user_id: String,
        created_at: String,
    }
    let rows: Vec<RawCorr> = {
        let mut stmt = conn.prepare(
            "SELECT id, version, clocked_in_at, clocked_out_at, breaks_json,
                    reason, created_by_user_id, created_at
             FROM employee_shift_corrections
             WHERE tenant_id = ?1 AND employee_shift_id = ?2
             ORDER BY version DESC",
        )?;
        stmt.query_map(params![tenant_id, employee_shift_id], |r| {
            let b_raw: String = r.get(4)?;
            let breaks: Vec<CorrectionBreakSnapshot> =
                serde_json::from_str(&b_raw).unwrap_or_default();
            Ok(RawCorr {
                id: r.get(0)?,
                version: r.get(1)?,
                clocked_in_at: r.get(2)?,
                clocked_out_at: r.get(3)?,
                breaks,
                reason: r.get(5)?,
                created_by_user_id: r.get(6)?,
                created_at: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let creator_ids: Vec<&str> = rows
        .iter()
        .map(|r| r.created_by_user_id.as_str())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let mut names: HashMap<String, String> = HashMap::new();
    if !creator_ids.is_empty() {
        let ids_json = serde_json::to_string(&creator_ids).unwrap_or_else(|_| "[]".to_string());
        let mut stmt = conn.prepare(
            "SELECT id, name FROM users
             WHERE tenant_id = ?1 AND id IN (SELECT value FROM json_each(?2))",
        )?;
        for res in stmt.query_map(params![tenant_id, ids_json], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (id, name) = res?;
            names.insert(id, name);
        }
    }

    Ok(rows
        .into_iter()
        .map(|r| {
            let created_by_name = names
                .get(&r.created_by_user_id)
                .cloned()
                .unwrap_or_else(|| r.created_by_user_id.clone());
            AttendanceCorrectionListItem {
                id: r.id,
                version: r.version,
                clocked_in_at: r.clocked_in_at,
                clocked_out_at: r.clocked_out_at,
                breaks: r.breaks,
                reason: r.reason,
                created_by_user_id: r.created_by_user_id,
                created_by_name,
                created_at: r.created_at,
            }
        })
        .collect())
}

pub fn create_employee_attendance_correction_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &EmployeeShiftCommandMeta<'_>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    input: &CreateAttendanceCorrectionInput,
) -> Result<AttendanceCorrectionCreatedRow, AttendanceError> {
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let win_invalid = || AttendanceError::BadRequest {
        error_code: "EMPLOYEE_SHIFT_CORRECTION_WINDOW_INVALID",
        message: "The corrected shift must be a valid local-time interval of at most 24 hours."
            .to_string(),
    };
    let Some(clocked_in_at) =
        zoned_wall_time_to_iso(&input.start_date, &input.start_time, &locale.timezone)
    else {
        return Err(win_invalid());
    };
    let Some(clocked_out_at) =
        zoned_wall_time_to_iso(&input.end_date, &input.end_time, &locale.timezone)
    else {
        return Err(win_invalid());
    };
    let (Some(in_ms), Some(out_ms)) = (parse_iso_ms(&clocked_in_at), parse_iso_ms(&clocked_out_at))
    else {
        return Err(win_invalid());
    };
    let duration = out_ms - in_ms;
    if duration <= 0 || duration > MAX_SHIFT_DURATION_MS {
        return Err(win_invalid());
    }

    let reason = input.reason.trim().to_string();
    let correction_id = nanoid_21();
    let stale_err = || AttendanceError::Conflict {
        error_code: "STALE_VERSION",
        message: format!(
            "Stale attendance correction version: expected {}.",
            input.expected_version
        ),
        details: Some(json!({
            "entity": "employeeShiftCorrection",
            "suppliedVersion": input.expected_version,
        })),
    };

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let shift = get_manageable_shift(&tx, tenant_id, actor_role, &input.employee_shift_id)?;
    let Some(ref raw_clocked_out_at) = shift.clocked_out_at else {
        return Err(AttendanceError::Conflict {
            error_code: "EMPLOYEE_SHIFT_CORRECTION_ACTIVE",
            message: "An active attendance shift cannot be corrected.".to_string(),
            details: None,
        });
    };

    let latest: Option<(i64, String, String, String)> = tx
        .query_row(
            "SELECT version, clocked_in_at, clocked_out_at, breaks_json
             FROM employee_shift_corrections
             WHERE tenant_id = ?1 AND employee_shift_id = ?2
             ORDER BY version DESC
             LIMIT 1",
            params![tenant_id, shift.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    let current_version = latest.as_ref().map(|(v, _, _, _)| *v).unwrap_or(0);
    if current_version != input.expected_version {
        return Err(stale_err());
    }

    let current_breaks: Vec<CorrectionBreakSnapshot> = if let Some((_, _, _, ref bj)) = latest {
        serde_json::from_str(bj).unwrap_or_default()
    } else {
        let mut stmt = tx.prepare(
            "SELECT id, started_at, ended_at FROM employee_shift_breaks
             WHERE tenant_id = ?1 AND employee_shift_id = ?2
             ORDER BY started_at ASC, id ASC",
        )?;
        stmt.query_map(params![tenant_id, shift.id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter_map(|(id, started_at, ended_opt)| {
            ended_opt.map(|ended_at| CorrectionBreakSnapshot {
                id,
                started_at,
                ended_at,
            })
        })
        .collect()
    };

    let allowed_ids: HashSet<&str> = current_breaks.iter().map(|b| b.id.as_str()).collect();
    let break_invalid = || AttendanceError::BadRequest {
        error_code: "EMPLOYEE_SHIFT_CORRECTION_BREAKS_INVALID",
        message: "Corrected breaks must be valid, non-overlapping intervals inside the shift."
            .to_string(),
    };
    let mut resolved_breaks: Vec<CorrectionBreakSnapshot> = Vec::with_capacity(input.breaks.len());
    for b in &input.breaks {
        let Some(bs) = zoned_wall_time_to_iso(&b.start_date, &b.start_time, &locale.timezone)
        else {
            return Err(break_invalid());
        };
        let Some(be) = zoned_wall_time_to_iso(&b.end_date, &b.end_time, &locale.timezone) else {
            return Err(break_invalid());
        };
        if bs.as_str() < clocked_in_at.as_str()
            || be.as_str() > clocked_out_at.as_str()
            || be.as_str() <= bs.as_str()
        {
            return Err(break_invalid());
        }
        let bid = match b.id.as_deref() {
            Some(existing_id) if allowed_ids.contains(existing_id) => existing_id.to_string(),
            _ => nanoid_21(),
        };
        resolved_breaks.push(CorrectionBreakSnapshot {
            id: bid,
            started_at: bs,
            ended_at: be,
        });
    }
    resolved_breaks.sort_by(|a, b| a.started_at.cmp(&b.started_at).then(a.id.cmp(&b.id)));
    let unique_break_ids: HashSet<&str> = resolved_breaks.iter().map(|b| b.id.as_str()).collect();
    if unique_break_ids.len() != resolved_breaks.len() {
        return Err(break_invalid());
    }
    for pair in resolved_breaks.windows(2) {
        if pair[1].started_at.as_str() < pair[0].ended_at.as_str() {
            return Err(break_invalid());
        }
    }

    let created_version = current_version + 1;
    let created_at = now_iso_utc();
    let breaks_json = serde_json::to_string(&resolved_breaks).unwrap_or_else(|_| "[]".to_string());

    let ins = tx.execute(
        "INSERT INTO employee_shift_corrections (
            id, tenant_id, employee_shift_id, version, clocked_in_at, clocked_out_at,
            breaks_json, reason, created_by_user_id, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            correction_id,
            tenant_id,
            shift.id,
            created_version,
            clocked_in_at,
            clocked_out_at,
            breaks_json,
            reason,
            actor_id,
            created_at,
        ],
    );
    if let Err(err) = ins {
        let msg = err.to_string();
        if msg.contains("idx_employee_shift_corrections_tenant_shift_version")
            || msg.contains("EMPLOYEE_SHIFT_CORRECTION_VERSION")
        {
            return Err(stale_err());
        }
        return Err(AttendanceError::from(err));
    }

    let before_in = latest
        .as_ref()
        .map(|(_, i, _, _)| i.as_str())
        .unwrap_or(&shift.clocked_in_at);
    let before_out = latest
        .as_ref()
        .map(|(_, _, o, _)| o.as_str())
        .unwrap_or(raw_clocked_out_at);
    let before_val = json!({
        "version": current_version,
        "clockedInAt": before_in,
        "clockedOutAt": before_out,
        "breaks": current_breaks,
    });
    let after_val = json!({
        "version": created_version,
        "clockedInAt": clocked_in_at,
        "clockedOutAt": clocked_out_at,
        "breaks": resolved_breaks,
        "reason": reason,
    });
    let metadata = json!({
        "correctionId": correction_id,
        "employeeName": shift.user_name,
        "siteId": shift.site_id,
        "siteName": shift.site_name,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "employee_shift.correct",
            resource_type: "employee_shift",
            resource_id: &shift.id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&metadata),
            operation_id: Some(cmd.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let created = tx
        .query_row(
            "SELECT id, tenant_id, employee_shift_id, version, clocked_in_at, clocked_out_at,
                    breaks_json, reason, created_by_user_id, created_at
             FROM employee_shift_corrections
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![correction_id, tenant_id],
            |r| {
                let b_raw: String = r.get(6)?;
                let breaks: Vec<CorrectionBreakSnapshot> =
                    serde_json::from_str(&b_raw).unwrap_or_default();
                Ok(AttendanceCorrectionCreatedRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    employee_shift_id: r.get(2)?,
                    version: r.get(3)?,
                    clocked_in_at: r.get(4)?,
                    clocked_out_at: r.get(5)?,
                    breaks,
                    reason: r.get(7)?,
                    created_by_user_id: r.get(8)?,
                    created_at: r.get(9)?,
                })
            },
        )
        .optional()?;
    let Some(created) = created.filter(|c| c.version == created_version) else {
        return Err(AttendanceError::Internal {
            error_code: "EMPLOYEE_SHIFT_CORRECTION_PERSIST_FAILED",
            message: "The attendance correction could not be reloaded.",
        });
    };

    let val = serde_json::to_value(&created).unwrap_or_else(|_| json!({}));
    complete_command_in_tx(
        &tx,
        &cmd.lookup,
        &cmd.identity,
        cmd.reservation_id,
        cmd.request_hash,
        &val,
    )?;

    tx.commit()?;
    Ok(created)
}
